//! Vault change watcher (#6).
//!
//! Okilum edits notes only through explicit, approved actions (source editing,
//! rename/move, Tasks, Board); most changes still come from other editors, a
//! `git checkout` or Syncthing. Those reach the reader only through this
//! watcher, so it is not a convenience.
//!
//! Design, stated so it is not rediscovered:
//!
//! - **Events are coalesced, not forwarded.** Editors write a file several
//!   times per save (temp file, rename, chmod), and a `git checkout` or a
//!   Syncthing sync lands hundreds of files inside a second. The watcher
//!   collects paths for a 300 ms quiet window after relevant events and hands
//!   over one batch. Ignored activity does not extend it; repeated writes to an
//!   already-pending note do. A 2 s maximum age bounds ordinary batches. Bulk
//!   topology changes use a longer quiet window and the 12 s maximum.
//! - **The watcher does not rescan or reindex.** It reports which notes
//!   changed; the caller decides whether that is an incremental index update
//!   (the shell batches it through `Searcher::update_snapshot_batch`) or a
//!   full rescan. A vault scan is 0.8–1.6 s on ~4000 notes, and only
//!   the caller knows whether it is worth paying.
//! - **Notes and directory topology matter.** Service directories and non-note
//!   file writes are excluded unless they feed a view; ordinary dot/underscore
//!   folders remain searchable.
//!   Creating or removing a non-note file reports its folder as a hint, because
//!   the tree lists attachments too (#8). Directory events report scope hints: a populated tree can arrive before
//!   recursive watches observe its individual files. Only lost events force rescan. The legacy in-vault
//!   index directory is excluded to avoid reacting to its own writes.
//! - **Network roots are polled, explicitly.** Native APIs do not report
//!   another SMB/NFS client's writes, so [`VaultWatcher::polling`] walks the
//!   vault's metadata on its own thread at an adaptive interval and feeds the
//!   differences through the same coalescing (#516). The reader says so in
//!   its header; it is never a silent substitute for native events.
//! - **Directory links are not followed (#3734).** The vault scan and the
//!   polling backend skip directory symlinks; [`native_watcher`] keeps the
//!   native backends in line. inotify registers recursive watches by walking
//!   the tree, so it is configured not to descend into links, including those
//!   inside a folder created or moved in after registration (and link
//!   cycles). FSEvents and `ReadDirectoryChangesW` report the real tree and
//!   never cross a link or junction into its target.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// A native watcher that never descends into directory symlinks (#3734).
/// Use it instead of `notify::recommended_watcher` for any recursive watch
/// over a vault.
pub fn native_watcher<F: notify::EventHandler>(handler: F) -> notify::Result<RecommendedWatcher> {
    RecommendedWatcher::new(
        handler,
        notify::Config::default().with_follow_symlinks(false),
    )
}

/// One coalesced batch of changes, as vault-relative note paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Owning contexts whose service metadata changed. Never note/index input.
    pub metadata: BTreeSet<String>,
    /// Notes that were written or created and still exist on disk.
    pub changed: BTreeSet<String>,
    /// Notes that no longer exist on disk.
    pub removed: BTreeSet<String>,
    /// Directory hints: inspect their children; discover new/removed subtrees.
    pub directories: BTreeSet<String>,
    /// Dropped events require a complete metadata scan.
    pub rescan: bool,
    /// The vault's language policy ([`crate::agent_language::POLICY_PATH`])
    /// was written, created or removed. Never note/index input; agent-file
    /// language checks re-read the policy.
    pub language_policy: bool,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.metadata.is_empty() && !self.language_policy && self.notes_empty()
    }

    pub fn notes_empty(&self) -> bool {
        !self.rescan
            && self.changed.is_empty()
            && self.removed.is_empty()
            && self.directories.is_empty()
    }

    /// A batch this large is a bulk operation (checkout, sync, restore), and
    /// a full rescan is cheaper than that many single updates.
    pub fn is_bulk(&self) -> bool {
        self.rescan || self.changed.len() + self.removed.len() >= BULK_THRESHOLD
    }

    /// Mass removal/rename batches are cheaper to reconcile from inventory.
    pub fn bulk_topology(&self) -> bool {
        (!self.removed.is_empty() && self.changed.len() + self.removed.len() >= BULK_THRESHOLD)
            || self.directories.len() >= BULK_THRESHOLD
    }

    pub fn archive_cutover(&self) -> bool {
        self.directories.contains(".brain-read-only")
    }
}

/// Above this many notes in one batch, tell the caller to rescan instead.
pub const BULK_THRESHOLD: usize = 50;

/// How long the vault must be quiet before a batch is released.
pub const QUIET_WINDOW: Duration = Duration::from_millis(300);

/// Bound delivery during sustained writes; callers retain normal bulk handling.
pub const MAX_BATCH_AGE: Duration = Duration::from_secs(2);
const BULK_QUIET_WINDOW: Duration = Duration::from_millis(900);
const BULK_MAX_BATCH_AGE: Duration = Duration::from_secs(12);

#[cfg(target_os = "linux")]
mod mounts;
mod polling;

pub use polling::{PollStatus, MAX_POLL_INTERVAL, MIN_POLL_INTERVAL};

/// Keep native watches on remote FUSE, but do not promise other clients' writes.
/// This preparation-worker probe never starts a scan or a periodic timer.
pub fn is_remote_fuse_root(root: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        std::fs::read("/proc/self/mountinfo")
            .is_ok_and(|info| mounts::remote_fuse_mount(&root, &info))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        false
    }
}

/// Native local watchers cannot promise visibility of another network client's
/// writes. Probe on the preparation worker, never on the UI thread.
pub fn is_network_root(root: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        match root.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                    let name = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
                    unsafe { GetDriveTypeW(name.as_ptr()) == 4 } // DRIVE_REMOTE
                }
                _ => false,
            },
            _ => false,
        }
    }
    #[cfg(target_os = "linux")]
    {
        rustix::fs::statfs(root)
            .is_ok_and(|stat| matches!(i128::from(stat.f_type), 0x6969 | 0xff53_4d42 | 0xfe53_4d42))
        // NFS, CIFS, SMB2
    }
    #[cfg(target_os = "macos")]
    {
        rustix::fs::statfs(root).is_ok_and(|stat| {
            let name: Vec<u8> = stat
                .f_fstypename
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8)
                .collect();
            matches!(name.as_slice(), b"smbfs" | b"nfs" | b"afpfs" | b"webdav")
        })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = root;
        false
    }
}

/// Where events come from. Dropping either stops it.
enum Backend {
    Native(RecommendedWatcher),
    /// Network roots (#516): periodic metadata walks, see [`polling`].
    Polling(polling::Poller),
}

pub struct VaultWatcher {
    root: PathBuf,
    rx: mpsc::Receiver<notify::Result<Event>>,
    backend: Backend,
    folders: Option<BTreeSet<String>>,
    pending: Changes,
    last_event: Option<Instant>,
    first_event: Option<Instant>,
}

impl VaultWatcher {
    /// Start watching `root` recursively. Returns immediately; poll with
    /// [`poll`](Self::poll).
    pub fn new(root: &Path) -> notify::Result<VaultWatcher> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = native_watcher(move |ev| {
            let _ = tx.send(ev);
        })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        Ok(VaultWatcher {
            root: root.to_path_buf(),
            rx,
            backend: Backend::Native(watcher),
            folders: None,
            pending: Changes::default(),
            last_event: None,
            first_event: None,
        })
    }

    /// Watch only explicitly browsed folders, including attachment changes.
    /// Uses the same debounce and Changes delivery as a full vault, without
    /// enrolling unexpanded subtrees or reading source bodies.
    pub fn for_folders(root: &Path) -> notify::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let watcher = native_watcher(move |ev| {
            let _ = tx.send(ev);
        })?;
        Ok(Self {
            root: root.to_path_buf(),
            rx,
            backend: Backend::Native(watcher),
            folders: Some(BTreeSet::new()),
            pending: Changes::default(),
            last_event: None,
            first_event: None,
        })
    }

    /// Watch a network root by periodic metadata walks instead of native
    /// events, which do not report other clients' writes (#516). The
    /// baseline walk runs on the calling (preparation) thread before this
    /// returns, so register before enumerating the inventory; later walks run
    /// on their own thread and arrive through [`poll`](Self::poll) like native
    /// events. Never fails on an unreachable share: walks skip until it
    /// answers, and a baseline missed at registration requests one rescan.
    pub fn polling(root: &Path) -> std::io::Result<VaultWatcher> {
        Self::polling_with(root, polling::Config::default())
    }

    pub(crate) fn polling_with(root: &Path, config: polling::Config) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let poller = polling::Poller::start(root, tx, config)?;
        Ok(VaultWatcher {
            root: root.to_path_buf(),
            rx,
            backend: Backend::Polling(poller),
            folders: None,
            pending: Changes::default(),
            last_event: None,
            first_event: None,
        })
    }

    /// `Some` for the network polling fallback: interval and availability.
    pub fn polling_status(&self) -> Option<PollStatus> {
        match &self.backend {
            Backend::Polling(poller) => Some(poller.status()),
            Backend::Native(_) => None,
        }
    }

    /// Register before enumeration; a new subscription also refreshes that
    /// folder to cover changes between its previous listing and registration.
    pub fn watch_folders(&mut self, folders: &BTreeSet<String>) -> notify::Result<()> {
        let Some(watched) = self.folders.as_mut() else {
            return Ok(());
        };
        let Backend::Native(native) = &mut self.backend else {
            return Ok(());
        };
        // Release obsolete subscriptions even if another folder cannot be added.
        for folder in watched.difference(folders).cloned().collect::<Vec<_>>() {
            let _ = native.unwatch(&self.root.join(&folder));
            watched.remove(&folder);
        }
        let mut first_error = None;
        for folder in folders.difference(watched).cloned().collect::<Vec<_>>() {
            let path = self.root.join(&folder);
            let registration = (|| {
                let resolved = path.canonicalize().map_err(notify::Error::io)?;
                if resolved != path || !resolved.starts_with(&self.root) {
                    return Err(notify::Error::generic(
                        "Folder watch escaped the viewer root",
                    ));
                }
                native.watch(&resolved, RecursiveMode::NonRecursive)
            })();
            match registration {
                Ok(()) => {
                    watched.insert(folder.clone());
                    self.pending.directories.insert(folder);
                    self.last_event.get_or_insert_with(Instant::now);
                    self.first_event.get_or_insert_with(Instant::now);
                }
                Err(error) => {
                    // Disappearance between enumeration and subscription is an
                    // inventory change. Refresh its parent without resetting
                    // the quiet window on every retry or starving other folders.
                    let missing = match &error.kind {
                        notify::ErrorKind::Io(io) => io.kind() == std::io::ErrorKind::NotFound,
                        notify::ErrorKind::PathNotFound => true,
                        _ => false,
                    };
                    if missing && !folder.is_empty() {
                        if let Some(parent) = Path::new(&folder).parent() {
                            self.pending
                                .directories
                                .insert(crate::vault::note_path(parent));
                            self.last_event.get_or_insert_with(Instant::now);
                            self.first_event.get_or_insert_with(Instant::now);
                        }
                    } else if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// A path the vault cares about, made vault-relative. `None` for anything
    /// the reader must never react to.
    fn relevant(&self, p: &Path) -> Option<String> {
        if p.extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
            .as_deref()
            != Some("md")
        {
            return None;
        }
        let rel = p.strip_prefix(&self.root).ok()?;
        if crate::vault::service_path(rel) {
            return None;
        }
        Some(crate::vault::note_path(rel))
    }

    /// Drain whatever the OS has delivered, then release a batch if the vault
    /// has been quiet for [`QUIET_WINDOW`]. Non-blocking; call it from a timer.
    pub fn poll(&mut self) -> Option<Changes> {
        // Check before taking another event so a continuously filled queue
        // cannot hide an expired batch behind an unbounded drain.
        while !self.batch_expired() {
            let Ok(ev) = self.rx.try_recv() else { break };
            let ev = match ev {
                Ok(ev) => ev,
                Err(_) => {
                    self.pending.rescan = true;
                    self.relevant_event();
                    continue;
                }
            };
            // Rescan is an explicit lost-events flag, not a Create/Remove
            // event kind. It applies to the whole watch even on a service path.
            let mut relevant = ev.need_rescan();
            if relevant {
                self.pending.rescan = true;
                self.relevant_event();
            }
            // Only writes count. notify's inotify backend also subscribes to
            // OPEN and CLOSE_NOWRITE, so a plain read of a note arrives here as
            // an Access event. Treating those as changes made the reader chase
            // its own tail: opening a note reads every note for backlinks,
            // that read is a "bulk change", the index rebuild reads every note
            // again, and the vault rebuilt itself forever at 300% CPU.
            if matches!(ev.kind, EventKind::Access(_)) {
                continue;
            }
            // A typed removal (including a polling diff) can describe the
            // retired spelling of a case-only rename. An untyped Windows
            // removal can also be a notification for a replaced file.
            let removing = matches!(ev.kind, EventKind::Remove(_))
                && !(cfg!(windows)
                    && matches!(ev.kind, EventKind::Remove(notify::event::RemoveKind::Any)));
            for p in &ev.paths {
                let Some(relative) = p.strip_prefix(&self.root).ok() else {
                    continue;
                };
                if let Some(context) = metadata_context(relative, ev.kind) {
                    self.pending.metadata.insert(context);
                    relevant = true;
                }
                if is_language_policy(relative) {
                    self.pending.language_policy = true;
                    relevant = true;
                }
                if relative.ends_with(".okilum/vault.json")
                    || (relative != Path::new(".obsidian") && relative.ends_with(".obsidian"))
                {
                    self.pending.rescan = true;
                    relevant = true;
                }
                // `.okilum-edit-check-*`: the empty probe of the shell's
                // `check_edit_location`, removed at once (#4373).
                if crate::vault::service_path(relative)
                    || p.file_name().is_some_and(|name| {
                        let name = name.to_string_lossy();
                        name.starts_with(".okilum-save-") || name.starts_with(".okilum-edit-check-")
                    })
                {
                    continue;
                }
                if let Some(folders) = &self.folders {
                    let parent = relative.parent().map(crate::vault::note_path);
                    if let Some(parent) = parent.filter(|parent| folders.contains(parent)) {
                        self.pending.directories.insert(parent);
                        relevant = true;
                    }
                    let path = crate::vault::note_path(relative);
                    if folders.contains(&path) {
                        self.pending.directories.insert(path);
                        relevant = true;
                    }
                    continue;
                }
                if relative == Path::new(".brain-read-only") {
                    self.pending.directories.insert(".brain-read-only".into());
                    relevant = true;
                    continue;
                }
                if relative == Path::new(crate::control_plane::ROLLUP_PATH)
                    || relative == Path::new(crate::ai_news::PATH)
                    || relative == Path::new(crate::life_today::PATH)
                    || relative == Path::new(crate::project_template::STATE_PATH)
                {
                    self.pending
                        .directories
                        .insert(crate::vault::note_path(relative));
                    relevant = true;
                    continue;
                }
                // View schemas and JSONL sources are attachments. Reconcile
                // their parent without adding them to the Markdown source bank.
                if (relative.starts_with("@Schema")
                    && crate::records::FieldSchema::FILES
                        .contains(&crate::vault::note_path(relative).as_str()))
                    || relative.extension().is_some_and(|ext| ext == "jsonl")
                    || crate::vault::note_path(relative) == crate::now_feed::SNAPSHOT_PATH
                    || crate::vault::note_path(relative) == crate::now_feed::PEOPLE_PATH
                    || crate::vault::note_path(relative) == crate::ai_digest::INDEX_PATH
                    || crate::vault::note_path(relative) == crate::ideas_ranked::SNAPSHOT_PATH
                {
                    let parent = relative.parent().unwrap_or(Path::new(""));
                    self.pending
                        .directories
                        .insert(crate::vault::note_path(parent));
                    let noted = crate::vault::note_path(relative);
                    if noted == crate::now_feed::SNAPSHOT_PATH
                        || noted == crate::now_feed::PEOPLE_PATH
                        || noted == crate::ai_digest::INDEX_PATH
                        || noted == crate::ideas_ranked::SNAPSHOT_PATH
                    {
                        self.pending.directories.insert(noted);
                    }
                    relevant = true;
                }
                // Newly created/moved trees may arrive as a directory event only,
                // before recursive watches can observe their individual files.
                // A rename source may already be gone, so its file type cannot
                // be recovered with stat. Known Markdown endpoints use a source
                // batch; moved trees report both directory scopes.
                // ReadDirectoryChangesW uses Modify(Any) for directory
                // attribute updates, including access-time changes from reads.
                let directory = p.is_dir();
                if directory
                    && cfg!(windows)
                    && matches!(ev.kind, EventKind::Modify(notify::event::ModifyKind::Any))
                {
                    continue;
                }
                if directory
                    // Windows removes entries without their old type. Once
                    // gone, stat and the extension cannot identify a folder.
                    || matches!(
                        ev.kind,
                        EventKind::Remove(notify::event::RemoveKind::Any)
                    )
                    || matches!(
                        ev.kind,
                        EventKind::Create(notify::event::CreateKind::Folder)
                            | EventKind::Remove(notify::event::RemoveKind::Folder)
                    )
                    || (matches!(
                        ev.kind,
                        EventKind::Modify(notify::event::ModifyKind::Name(_))
                    ) && p
                        .extension()
                        .is_none_or(|ext| !ext.eq_ignore_ascii_case("md"))
                        && !ev.paths.iter().any(|endpoint| {
                            endpoint.is_file()
                                && endpoint
                                    .extension()
                                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                        }))
                {
                    self.pending
                        .directories
                        .insert(crate::vault::note_path(relative));
                    relevant = true;
                } else if matches!(ev.kind, EventKind::Create(_) | EventKind::Remove(_))
                    && p.extension()
                        .is_none_or(|ext| !ext.eq_ignore_ascii_case("md"))
                {
                    // An attachment appearing or disappearing changes the
                    // listed inventory (#8); its content writes still do not.
                    let parent = relative.parent().unwrap_or(Path::new(""));
                    self.pending
                        .directories
                        .insert(crate::vault::note_path(parent));
                    relevant = true;
                }
                let Some(rel) = self.relevant(p) else {
                    continue;
                };
                relevant = true;
                if removing || !p.is_file() {
                    self.pending.changed.remove(&rel);
                    self.pending.removed.insert(rel);
                } else {
                    self.pending.removed.remove(&rel);
                    self.pending.changed.insert(rel);
                }
            }
            if relevant {
                self.relevant_event();
            }
        }
        let quiet_window = if self.pending.bulk_topology() {
            BULK_QUIET_WINDOW
        } else {
            QUIET_WINDOW
        };
        let quiet = self.last_event.is_some_and(|t| t.elapsed() >= quiet_window);
        if (quiet || self.batch_expired()) && !self.pending.is_empty() {
            self.last_event = None;
            self.first_event = None;
            return Some(std::mem::take(&mut self.pending));
        }
        None
    }

    /// Drain scan-time events without waiting for the UI debounce window.
    /// A background preparation owner reconciles this batch before publication.
    pub fn drain_preparation_changes(&mut self) -> Option<Changes> {
        if let Some(changes) = self.poll() {
            return Some(changes);
        }
        if self.pending.is_empty() {
            return None;
        }
        self.last_event = None;
        self.first_event = None;
        Some(std::mem::take(&mut self.pending))
    }

    fn relevant_event(&mut self) {
        let now = Instant::now();
        self.first_event.get_or_insert(now);
        self.last_event = Some(now);
    }

    fn batch_expired(&self) -> bool {
        let max_age = if self.pending.bulk_topology() {
            BULK_MAX_BATCH_AGE
        } else {
            MAX_BATCH_AGE
        };
        !self.pending.is_empty() && self.first_event.is_some_and(|t| t.elapsed() >= max_age)
    }

    /// Block until a batch is ready or `timeout` passes. For tests and CLIs;
    /// a UI polls instead.
    pub fn wait(&mut self, timeout: Duration) -> Option<Changes> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(c) = self.poll() {
                return Some(c);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The exact policy file only, so an ordinary YAML write never wakes the check.
fn is_language_policy(relative: &Path) -> bool {
    relative == Path::new(crate::agent_language::POLICY_PATH)
}

/// Only service-set changes, never ordinary ops notes/runbooks. Directory
/// endpoints cover whole-layout rename/delete and absent-directory creation.
fn metadata_context(path: &Path, kind: EventKind) -> Option<String> {
    let components: Vec<_> = path.components().collect();
    for (index, component) in components.iter().enumerate() {
        let name = component.as_os_str();
        if name != ".okilum" && name != "ops" {
            continue;
        }
        let service = components
            .get(index + 1)
            .map(|v| v.as_os_str().to_string_lossy());
        // An ops directory mtime also changes for ordinary knowledge writes.
        // Only topology/unknown events can replace the whole service layout;
        // exact service-file events remain relevant for every write kind.
        let topology = !matches!(
            kind,
            EventKind::Access(_)
                | EventKind::Modify(
                    notify::event::ModifyKind::Any
                        | notify::event::ModifyKind::Data(_)
                        | notify::event::ModifyKind::Metadata(_)
                )
        );
        let relevant = service.as_deref().map_or(topology, |name| {
            matches!(
                name,
                "project.toml"
                    | "project.yaml"
                    | "board.toml"
                    | "board.yaml"
                    | "board-local.toml"
                    | "board-local.yaml"
                    | "board-context.toml"
                    | "board-delivery.toml"
                    | "thread-ids.md"
                    | "service-migration.json"
                    | ".service-layout-generation"
            ) || name.contains(".sync-conflict-")
        });
        if relevant {
            let context: PathBuf = components[..index].iter().map(|c| c.as_os_str()).collect();
            return Some(crate::vault::note_path(&context));
        }
    }
    None
}

#[cfg(test)]
mod service_metadata_tests {
    use super::*;

    #[test]
    fn hidden_metadata_and_legacy_registry_notify_without_becoming_notes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Areas/App/.okilum")).unwrap();
        std::fs::create_dir_all(root.join("Areas/Legacy/ops")).unwrap();
        let mut watcher = VaultWatcher::new(&root).unwrap();
        // FSEvents can deliver the fixture's already-created directory events
        // after registration. Establish a quiet startup baseline before
        // measuring a metadata-only write; topology hints must stay enabled.
        let baseline_deadline = Instant::now() + Duration::from_secs(8);
        while watcher.wait(Duration::from_secs(2)).is_some() {
            assert!(
                Instant::now() < baseline_deadline,
                "fixture startup must become quiet"
            );
        }
        for path in [
            "Areas/App/.okilum/project.yaml",
            "Areas/App/.okilum/board-local.toml",
            "Areas/Legacy/ops/thread-ids.md",
        ] {
            std::fs::write(root.join(path), "synthetic metadata").unwrap();
            let changes = watcher
                .wait(Duration::from_secs(5))
                .expect("real metadata write must fire");
            assert!(
                changes.notes_empty(),
                "metadata is not note/index input: {changes:?}"
            );
            assert_eq!(changes.metadata.len(), 1);
            assert!(!changes.is_empty());
        }
        std::fs::remove_file(root.join("Areas/App/.okilum/project.yaml")).unwrap();
        let changes = watcher.wait(Duration::from_secs(5)).unwrap();
        assert!(changes.metadata.contains("Areas/App") && changes.notes_empty());
        std::fs::write(
            root.join("Areas/Legacy/ops/runbook.md"),
            "# ordinary knowledge",
        )
        .unwrap();
        let changes = watcher
            .wait(Duration::from_secs(5))
            .expect("ordinary ops note control must fire");
        assert!(changes.changed.contains("Areas/Legacy/ops/runbook.md"));
        assert!(
            changes.metadata.is_empty(),
            "never classify the whole ops folder as application metadata"
        );
    }

    #[test]
    fn language_policy_write_is_delivered_without_becoming_a_note() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("@Schema")).unwrap();
        std::fs::create_dir_all(root.join("_Schema")).unwrap();
        std::fs::write(root.join("@Schema/language.yaml"), "backlog: []\n").unwrap();
        std::fs::write(root.join("@Schema/other.yaml"), "x: 0\n").unwrap();
        std::fs::write(root.join("_Schema/language.yaml"), "backlog: []\n").unwrap();
        let mut watcher = VaultWatcher::new(&root).unwrap();
        let baseline_deadline = Instant::now() + Duration::from_secs(8);
        while watcher.wait(Duration::from_secs(2)).is_some() {
            assert!(
                Instant::now() < baseline_deadline,
                "fixture must become quiet"
            );
        }
        // Windows may also report a parent directory event for the write.
        // Neither that hint nor the file itself is a language-policy edit.
        std::fs::write(root.join("@Schema/other.yaml"), "x: 1\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while let Some(changes) = watcher.wait(deadline.saturating_duration_since(Instant::now())) {
            assert!(
                !changes.language_policy
                    && changes.changed.is_empty()
                    && changes.removed.is_empty(),
                "{changes:?}"
            );
            assert!(
                changes.directories.iter().all(|path| path == "@Schema"),
                "{changes:?}"
            );
            if Instant::now() >= deadline {
                break;
            }
        }
        // #2847: an `_Schema` copy is an ordinary file, not the policy.
        std::fs::write(root.join("_Schema/language.yaml"), "backlog: [x]\n").unwrap();
        let ordinary = watcher.wait(Duration::from_secs(5));
        assert!(
            ordinary
                .as_ref()
                .is_none_or(|changes| !changes.language_policy),
            "{ordinary:?}"
        );
        std::fs::write(
            root.join("@Schema/language.yaml"),
            "backlog:\n  - pattern: 'x'\n    good: y\n",
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let changes = loop {
            let changes = watcher
                .wait(deadline.saturating_duration_since(Instant::now()))
                .expect("a policy-only write must be delivered");
            if changes.language_policy {
                break changes;
            }
            assert!(Instant::now() < deadline, "{changes:?}");
        };
        assert!(
            changes.changed.is_empty()
                && changes.removed.is_empty()
                && !changes.rescan
                && changes.metadata.is_empty(),
            "{changes:?}"
        );
        assert!(
            changes.directories.iter().all(|path| path == "@Schema"),
            "{changes:?}"
        );
        assert!(!changes.is_empty());
        assert!(is_language_policy(Path::new("@Schema/language.yaml")));
        assert!(!is_language_policy(Path::new("@Schema")));
        assert!(!is_language_policy(Path::new("_Schema/language.yaml")));
        assert!(!is_language_policy(Path::new("Area/@Schema/language.yaml")));
        assert!(!is_language_policy(Path::new("@Schema/other.yaml")));
    }

    #[test]
    fn parent_mtime_is_not_a_service_edit_but_directory_replacement_is() {
        for kind in [
            EventKind::Modify(notify::event::ModifyKind::Any),
            EventKind::Modify(notify::event::ModifyKind::Metadata(
                notify::event::MetadataKind::WriteTime,
            )),
        ] {
            assert!(metadata_context(Path::new("Areas/App/ops"), kind).is_none());
            assert_eq!(
                metadata_context(Path::new("Areas/App/ops/board-context.toml"), kind).as_deref(),
                Some("Areas/App")
            );
        }
        for kind in [
            EventKind::Create(notify::event::CreateKind::Folder),
            EventKind::Remove(notify::event::RemoveKind::Folder),
            EventKind::Modify(notify::event::ModifyKind::Name(
                notify::event::RenameMode::Both,
            )),
        ] {
            assert_eq!(
                metadata_context(Path::new("Areas/App/ops"), kind).as_deref(),
                Some("Areas/App")
            );
        }
    }

    #[test]
    fn directory_location_switch_and_conflict_names_invalidate_the_owning_context() {
        for path in [
            "Areas/App/.okilum",
            "Areas/App/ops",
            "Areas/App/.okilum/project.sync-conflict-peer.yaml",
            "Areas/App/.okilum/service-migration.json",
        ] {
            assert_eq!(
                metadata_context(
                    Path::new(path),
                    EventKind::Create(notify::event::CreateKind::Folder)
                )
                .as_deref(),
                Some("Areas/App")
            );
        }
        assert!(metadata_context(
            Path::new("Areas/App/ops/daily/2026-01-01.md"),
            EventKind::Any
        )
        .is_none());
        assert!(metadata_context(Path::new("Areas/App/ops/runbook.md"), EventKind::Any).is_none());
    }
}

#[cfg(test)]
mod topology_tests {
    use super::*;
    fn controlled_watcher(root: &Path) -> (VaultWatcher, mpsc::Sender<notify::Result<Event>>) {
        let mut watcher = VaultWatcher::new(root).unwrap();
        let (tx, rx) = mpsc::channel();
        watcher.rx = rx;
        (watcher, tx)
    }

    fn write_event(path: PathBuf) -> notify::Result<Event> {
        Ok(
            Event::new(EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Any,
            )))
            .add_path(path),
        )
    }

    #[test]
    fn ignored_events_do_not_postpone_an_already_quiet_note() {
        let temp = tempfile::tempdir().unwrap();
        let note = temp.path().join("a.md");
        std::fs::write(&note, "note").unwrap();
        let (mut watcher, tx) = controlled_watcher(temp.path());
        tx.send(write_event(note)).unwrap();
        assert!(watcher.poll().is_none());
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        let topology = [
            EventKind::Create(notify::event::CreateKind::File),
            EventKind::Remove(notify::event::RemoveKind::File),
        ];
        let write = EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Any,
        ));
        for (path, kinds) in [
            (
                temp.path().join(".git/index"),
                &[topology[0], topology[1], write][..],
            ),
            // An attachment's content write is ignored; its creation and
            // removal are inventory changes (#8).
            (temp.path().join("image.png"), &[write][..]),
            (
                temp.path().join(".okilum-save-test"),
                &[topology[0], topology[1], write][..],
            ),
            (
                temp.path().parent().unwrap().join("outside.md"),
                &[topology[0], topology[1], write][..],
            ),
        ] {
            for kind in kinds.iter().copied() {
                let event = Event::new(kind).add_path(path.clone());
                assert!(
                    !event.need_rescan(),
                    "ordinary event kind is not a lost-events flag"
                );
                tx.send(Ok(event)).unwrap();
            }
        }
        let batch = watcher
            .poll()
            .expect("ignored activity must not reset quiet time");
        assert_eq!(batch.changed, BTreeSet::from(["a.md".into()]));
        assert!(batch.removed.is_empty() && batch.directories.is_empty());
        assert!(watcher.first_event.is_none());
    }

    /// #8: a file another application creates or deletes in an open folder
    /// must reach the listed inventory. Content writes stay ignored.
    #[test]
    fn attachment_creation_and_removal_report_their_folder() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("docs")).unwrap();
        let (mut watcher, tx) = controlled_watcher(temp.path());
        let data = EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Any,
        ));
        tx.send(Ok(
            Event::new(data).add_path(temp.path().join("docs/report.pdf"))
        ))
        .unwrap();
        assert!(watcher.poll().is_none());
        assert!(
            watcher.pending.is_empty() && watcher.last_event.is_none(),
            "an attachment content write is not inventory"
        );
        std::fs::write(temp.path().join("docs/report.pdf"), b"pdf").unwrap();
        tx.send(Ok(Event::new(EventKind::Create(
            notify::event::CreateKind::File,
        ))
        .add_path(temp.path().join("docs/report.pdf"))))
            .unwrap();
        tx.send(Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::File,
        ))
        .add_path(temp.path().join("gone.txt"))))
            .unwrap();
        assert!(watcher.poll().is_none());
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        let batch = watcher.poll().expect("attachment topology is relevant");
        assert_eq!(
            batch.directories,
            BTreeSet::from(["".to_string(), "docs".to_string()])
        );
        assert!(batch.changed.is_empty() && batch.removed.is_empty() && !batch.rescan);
    }

    #[test]
    fn explicit_lost_events_flag_requires_rescan_even_on_an_ignored_path() {
        let temp = tempfile::tempdir().unwrap();
        let (mut watcher, tx) = controlled_watcher(temp.path());
        tx.send(Ok(Event::new(EventKind::Other)
            .add_path(temp.path().join(".git/index"))
            .set_flag(notify::event::Flag::Rescan)))
            .unwrap();
        assert!(watcher.poll().is_none());
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        assert!(
            watcher.poll().unwrap().rescan,
            "lost-event recovery cannot be filtered by its path"
        );
    }

    #[test]
    fn repeated_relevant_writes_extend_quiet_time_but_not_maximum_batch_age() {
        let temp = tempfile::tempdir().unwrap();
        let note = temp.path().join("a.md");
        std::fs::write(&note, "note").unwrap();
        let (mut watcher, tx) = controlled_watcher(temp.path());
        tx.send(write_event(note.clone())).unwrap();
        watcher.poll();
        let first = watcher.first_event;
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        tx.send(write_event(note.clone())).unwrap();
        assert!(
            watcher.poll().is_none(),
            "repeat of the SAME note still extends quiet time"
        );
        assert_eq!(watcher.first_event, first);
        assert!(watcher.last_event.unwrap().elapsed() < QUIET_WINDOW);
        // Even queued relevant writes cannot postpone delivery past the limit.
        watcher.first_event = Some(Instant::now() - MAX_BATCH_AGE);
        tx.send(write_event(note)).unwrap();
        let batch = watcher
            .poll()
            .expect("maximum age bounds a continuous write stream");
        assert_eq!(batch.changed, BTreeSet::from(["a.md".into()]));
        assert!(watcher.first_event.is_none());
        assert!(
            watcher.poll().is_none(),
            "queued write begins the next batch"
        );
        assert!(watcher.first_event.is_some());
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        assert_eq!(
            watcher.poll().unwrap().changed,
            BTreeSet::from(["a.md".into()])
        );
    }

    #[test]
    fn browsed_folders_report_attachments_without_enrolling_descendants() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("child")).unwrap();
        let mut watcher = VaultWatcher::for_folders(&root).unwrap();
        watcher
            .watch_folders(&BTreeSet::from([String::new()]))
            .unwrap();
        watcher.pending = Changes::default();
        let (tx, rx) = mpsc::channel();
        watcher.rx = rx;
        for path in ["image.png", "child/hidden.md"] {
            tx.send(Ok(Event::new(EventKind::Create(
                notify::event::CreateKind::File,
            ))
            .add_path(root.join(path))))
                .unwrap();
        }
        watcher.poll();
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        assert_eq!(
            watcher.poll().unwrap().directories,
            BTreeSet::from([String::new()])
        );
        watcher
            .watch_folders(&BTreeSet::from([String::new(), "child".into()]))
            .unwrap();
        assert!(
            watcher.pending.directories.contains("child"),
            "new registration closes listing race"
        );
        watcher.pending = Changes::default();
        tx.send(Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::File,
        ))
        .add_path(root.join("child/removed.txt"))))
            .unwrap();
        watcher.poll();
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        assert_eq!(
            watcher.poll().unwrap().directories,
            BTreeSet::from(["child".into()])
        );
    }

    #[test]
    fn missing_browsed_folder_does_not_starve_other_subscriptions_or_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for folder in ["old", "z-valid"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        let mut watcher = VaultWatcher::for_folders(&root).unwrap();
        watcher
            .watch_folders(&BTreeSet::from([String::new(), "old".into()]))
            .unwrap();
        std::fs::remove_dir(root.join("old")).unwrap();
        watcher.pending = Changes::default();
        let requested = BTreeSet::from([String::new(), "a-missing".into(), "z-valid".into()]);
        watcher.watch_folders(&requested).unwrap();
        assert_eq!(
            watcher.folders.as_ref().unwrap(),
            &BTreeSet::from([String::new(), "z-valid".into()])
        );
        assert!(
            watcher.pending.directories.contains(""),
            "missing folder refreshes its parent"
        );
        assert!(
            watcher.pending.directories.contains("z-valid"),
            "later folder still registered"
        );
        let deadline = watcher.last_event;
        watcher.watch_folders(&requested).unwrap();
        assert_eq!(
            watcher.last_event, deadline,
            "retries must not postpone the quiet window"
        );
    }

    #[cfg(unix)]
    #[test]
    fn invalid_folder_reports_error_after_other_subscriptions_and_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for folder in ["old", "z-valid"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        std::os::unix::fs::symlink(temp.path(), root.join("a-outside")).unwrap();
        let mut watcher = VaultWatcher::for_folders(&root).unwrap();
        watcher
            .watch_folders(&BTreeSet::from([String::new(), "old".into()]))
            .unwrap();
        assert!(watcher
            .watch_folders(&BTreeSet::from([
                String::new(),
                "a-outside".into(),
                "z-valid".into()
            ]))
            .is_err());
        assert_eq!(
            watcher.folders.as_ref().unwrap(),
            &BTreeSet::from([String::new(), "z-valid".into()])
        );
    }

    #[test]
    fn deleted_folder_untyped_event_keeps_topology_hint() {
        let temp = tempfile::tempdir().unwrap();
        let mut watcher = VaultWatcher::new(temp.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        watcher.rx = rx;
        // Windows reports FILE_ACTION_REMOVED without the old entry's type.
        // Include a .md directory: an extension is not proof it was a file.
        for name in ["mytpl", "folder.md"] {
            let folder = temp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("Note.md"), "# Note").unwrap();
            std::fs::remove_dir_all(&folder).unwrap();
            tx.send(Ok(Event::new(EventKind::Remove(
                notify::event::RemoveKind::Any,
            ))
            .add_path(folder)))
                .unwrap();
        }
        // A regular note removal remains visible too (positive control).
        tx.send(Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::Any,
        ))
        .add_path(temp.path().join("Ordinary.md"))))
            .unwrap();
        watcher.poll();
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        let changes = watcher.poll().expect("removed note positive control");
        assert!(changes.removed.contains("Ordinary.md"));
        assert!(changes.directories.contains("mytpl"));
        assert!(changes.directories.contains("folder.md"));
        assert!(!changes.rescan);
    }

    #[test]
    fn parent_metadata_is_a_hint_but_dropped_events_require_rescan() {
        let temp = tempfile::tempdir().unwrap();
        let mut watcher = VaultWatcher::new(temp.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        watcher.rx = rx;
        tx.send(Ok(Event::new(EventKind::Modify(
            notify::event::ModifyKind::Metadata(notify::event::MetadataKind::Any),
        ))
        .add_path(temp.path().to_owned())))
            .unwrap();
        watcher.poll();
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        let hint = watcher.poll().unwrap();
        assert_eq!(hint.directories, BTreeSet::from([String::new()]));
        assert!(!hint.rescan);
        tx.send(Err(notify::Error::generic("lost events positive control")))
            .unwrap();
        watcher.poll();
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        assert!(watcher.poll().unwrap().rescan);
    }

    #[test]
    fn cloud_materialization_metadata_is_forwarded_as_a_source_change() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Pending.md");
        std::fs::write(&path, [0xff]).unwrap();
        let mut watcher = VaultWatcher::new(temp.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        watcher.rx = rx;
        // Metadata routing uses only the path/file metadata, not source bytes
        // (these bytes deliberately are not a valid Markdown UTF-8 source).
        tx.send(Ok(Event::new(EventKind::Modify(
            notify::event::ModifyKind::Metadata(notify::event::MetadataKind::Any),
        ))
        .add_path(path)))
            .unwrap();
        watcher.poll();
        watcher.last_event = Some(Instant::now() - QUIET_WINDOW);
        let changes = watcher
            .poll()
            .expect("metadata notification must reach reconciliation");
        assert_eq!(changes.changed, BTreeSet::from(["Pending.md".into()]));
        assert!(!changes.rescan);
    }
}

#[cfg(all(test, unix))]
mod directory_link_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// Wait until the watcher has been quiet for one batch window and return
    /// every note it reported meanwhile.
    fn drain(watcher: &mut VaultWatcher) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Some(changes) = watcher.wait(Duration::from_secs(2)) {
            seen.extend(changes.changed);
            assert!(Instant::now() < deadline, "watcher must become quiet");
        }
        seen
    }

    #[test]
    fn native_watcher_does_not_follow_directory_links() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("vault");
        let outside = base.join("outside");
        let later_outside = base.join("later-outside");
        let stage = base.join("stage");
        for dir in [&root.join("real"), &outside, &later_outside, &stage] {
            std::fs::create_dir_all(dir).unwrap();
        }
        symlink(&outside, root.join("link")).unwrap();
        symlink(&root, root.join("real/cycle")).unwrap();
        let mut watcher = VaultWatcher::new(&root).unwrap();
        drain(&mut watcher);

        // Positive control: the real tree is watched.
        std::fs::write(root.join("real/a.md"), "# a").unwrap();
        let seen = drain(&mut watcher);
        assert!(seen.contains("real/a.md"), "control must fire: {seen:?}");

        // A link present at registration.
        std::fs::write(outside.join("x.md"), "# x").unwrap();
        let seen = drain(&mut watcher);
        assert!(
            !seen.iter().any(|p| p.starts_with("link/")),
            "directory link followed at registration: {seen:?}"
        );

        // A folder moved in after registration, carrying a link: notify
        // registers the new subtree by walking it.
        symlink(&later_outside, stage.join("inner-link")).unwrap();
        std::fs::rename(&stage, root.join("later")).unwrap();
        drain(&mut watcher);
        std::fs::write(later_outside.join("y.md"), "# y").unwrap();
        std::fs::write(root.join("later/real.md"), "# real").unwrap();
        let seen = drain(&mut watcher);
        assert!(
            seen.contains("later/real.md"),
            "moved-in folder control must fire: {seen:?}"
        );
        assert!(
            !seen.iter().any(|p| p.starts_with("later/inner-link/")),
            "directory link followed after registration: {seen:?}"
        );
    }
}
