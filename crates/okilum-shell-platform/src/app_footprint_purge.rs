//! Pure uninstall purge and unsaved-draft settlement engine (#974, #3307, epic #3241).
//!
//! Removes owned app directories and stale search sessions while keeping
//! recorded vaults, user notes, Sync's retained identity, and any unsaved
//! editor draft whose durable export could not be confirmed.
use crate::path_resolution::{inside, resolve_final, resolved_forms};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Prefix of the per-run full-text search sessions in the system temp dir.
pub const SEARCH_SESSION_PREFIX: &str = "okilum-search-session-";
/// Unsaved drafts are exported here before the app's state is removed.
pub const DRAFT_EXPORT_FOLDER: &str = "Okilum unsaved drafts";

/// What an uninstall removed, kept or could not remove; printed for support.
#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub removed: Vec<PathBuf>,
    pub exported_drafts: Vec<PathBuf>,
    pub kept_holding_vault: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
    /// Roots emptied around Sync's retained identity instead of removed (#588).
    pub kept_for_sync: Vec<PathBuf>,
    /// Draft journals whose export was not confirmed: left in place (#3307).
    pub kept_drafts: Vec<KeptDraft>,
    /// Roots emptied around those journals, or left whole, instead of removed.
    pub kept_for_drafts: Vec<PathBuf>,
    /// What still holds kept drafts after the purge, resolved: the drafts
    /// folder and the targets of linked journals. Later cleanup keeps them.
    pub drafts_left: Vec<PathBuf>,
}

/// An unsaved draft the purge left where the app stores it, and why.
#[derive(Debug, PartialEq)]
pub struct KeptDraft {
    /// The journal (or, when it cannot be listed, the whole drafts folder).
    pub source: PathBuf,
    /// The note the draft belongs to, when the journal says.
    pub note: Option<PathBuf>,
    pub reason: String,
}

/// Notice sizes: the Linux terminal lists every draft; a dialog (the macOS
/// prompt, the Windows fallback message box) lists what fits and counts the
/// rest. Both always name the folder.
pub const NOTICE_ALL: usize = usize::MAX;
pub const NOTICE_DIALOG: usize = 4000;

/// What the user is told when drafts were kept instead of exported, or `None`
/// when every unsaved draft was exported. It always names the folders that
/// hold the kept drafts, and lists drafts up to `max_chars` characters.
pub fn kept_drafts_notice(report: &Report, max_chars: usize) -> Option<String> {
    if report.kept_drafts.is_empty() {
        return None;
    }
    let folders: BTreeSet<String> = report
        .kept_drafts
        .iter()
        .map(|kept| {
            kept.source
                .parent()
                .unwrap_or(&kept.source)
                .display()
                .to_string()
        })
        .collect();
    let total = report.kept_drafts.len();
    let mut notice = format!(
        "{total} unsaved draft(s) could not be saved to Documents/{DRAFT_EXPORT_FOLDER} and \
         were kept in {}:\n",
        folders.into_iter().collect::<Vec<_>>().join(", ")
    );
    let mut listed = 0;
    let mut used = 0;
    for kept in &report.kept_drafts {
        let note = kept
            .note
            .as_deref()
            .map(|note| note.display().to_string())
            .unwrap_or_else(|| "unknown note".into());
        let entry = format!(
            "\n• {note}\n  {}\n  ({})\n",
            kept.source.display(),
            kept.reason
        );
        // An entry too long for what is left is counted; shorter ones that
        // still fit are listed.
        let length = entry.chars().count();
        if used + length > max_chars {
            continue;
        }
        used += length;
        notice.push_str(&entry);
        listed += 1;
    }
    if listed < total {
        notice.push_str(&format!(
            "\n…and {} more in the same folder.\n",
            total - listed
        ));
    }
    notice.push_str(
        "\nThe draft text is the \"text\" field of each file. Installing Okilum again \
         and opening the note also offers to recover it.",
    );
    Some(notice)
}

/// Vault roots recorded in the state dir. Windows stores verbatim prefixes.
pub fn recorded_vaults(state: &Path) -> Vec<PathBuf> {
    let mut vaults = Vec::new();
    let mut add = |value: &serde_json::Value| {
        if let Some(path) = value.as_str() {
            let plain = path
                .strip_prefix(r"\\?\UNC\")
                .map(|rest| format!(r"\\{rest}"))
                .unwrap_or_else(|| path.strip_prefix(r"\\?\").unwrap_or(path).to_owned());
            vaults.push(PathBuf::from(plain));
        }
    };
    if let Some(session) = read_json(&state.join("update-session.json")) {
        for key in ["recent_roots", "quick_roots"] {
            for root in session[key].as_array().into_iter().flatten() {
                add(root);
            }
        }
        for root in session["last_documents"].as_object().into_iter().flatten() {
            add(&serde_json::Value::String(root.0.clone()));
        }
    }
    if let Some(ui) = read_json(&state.join("reader-ui.json")) {
        for key in ["vaults", "vault_colors"] {
            for root in ui[key].as_object().into_iter().flatten() {
                let root = root.0.strip_prefix("reader:").unwrap_or(root.0);
                add(&serde_json::Value::String(root.to_owned()));
            }
        }
    }
    vaults
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The editor's recovery journal (`okilum_core::file_editor::Draft`), read
/// as strictly as the editor reads it: a journal the editor would refuse is
/// not a draft the purge may judge, so it is kept.
#[derive(serde::Deserialize)]
#[allow(dead_code)] // `base` is only validated.
struct Journal {
    path: PathBuf,
    base: String,
    text: String,
    #[serde(default)]
    pending_input: bool,
}

/// The editor's drafts folder and what the root purge must not remove while
/// its journals are settled one by one (#3307): the folder entry itself (a
/// link or junction stays a link), the folder it leads to, and the target of
/// every linked journal, all resolved like the plan's roots.
/// The folder is protected even while it does not exist: an editor that
/// starts its first draft during the purge creates it inside a root that is
/// then emptied around it, not removed with it.
#[derive(Debug, Default)]
pub struct DraftGuard {
    /// `<state>/editor-drafts` as the app spells it.
    folder: Option<PathBuf>,
    /// The folder entry resolved without following it.
    resolved: Option<PathBuf>,
    /// The folder it leads to (itself when not a link), when it exists.
    target: Option<PathBuf>,
    pub protected: Vec<PathBuf>,
    /// A protected path could not be resolved, or the folder could not be
    /// fully inspected: no root may be removed.
    pub unresolved: bool,
}

impl DraftGuard {
    pub fn of(state: &Path) -> Self {
        let folder = state.join("editor-drafts");
        let mut guard = Self::default();
        match resolve_final(&folder) {
            Ok(resolved) => {
                guard.protected.push(resolved.clone());
                guard.resolved = Some(resolved);
            }
            Err(_) => guard.unresolved = true,
        }
        match std::fs::symlink_metadata(&folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => guard.unresolved = true,
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    guard.protect(std::fs::canonicalize(&folder));
                }
                guard.target = std::fs::canonicalize(&folder).ok();
                // A linked journal keeps what it leads to; an entry that
                // cannot be inspected might be one, so nothing is removed.
                match std::fs::read_dir(&folder) {
                    Ok(entries) => {
                        for entry in entries {
                            match entry.and_then(|entry| Ok((entry.file_type()?, entry.path()))) {
                                Ok((kind, path)) if kind.is_symlink() => {
                                    guard.protect(std::fs::canonicalize(path))
                                }
                                Ok(_) => {}
                                Err(_) => guard.unresolved = true,
                            }
                        }
                    }
                    Err(_) => guard.unresolved = true,
                }
            }
        }
        guard.folder = Some(folder);
        guard
    }
    fn protect(&mut self, resolved: std::io::Result<PathBuf>) {
        match resolved {
            Ok(path) => self.protected.push(path),
            Err(_) => self.unresolved = true,
        }
    }
    /// Where to settle the journals: the folder as the app spells it while
    /// that path still leads there, else the folder it resolved to (a link
    /// on the way, inside a removed root, may be gone).
    fn settle_at(&self) -> Option<PathBuf> {
        let folder = self.folder.as_ref()?;
        if std::fs::symlink_metadata(folder).is_ok() {
            return Some(folder.clone());
        }
        self.target.clone().or_else(|| self.resolved.clone())
    }
    /// Whether `root` holds a protected path, also through a symlinked root.
    /// A root that cannot be resolved is assumed to hold one.
    fn within(&self, root: &Path) -> bool {
        if self.protected.is_empty() {
            return false;
        }
        let Some(forms) = resolved_forms(root) else {
            return true;
        };
        self.protected
            .iter()
            .any(|kept| forms.iter().any(|form| inside(kept, form, IGNORE_CASE)))
    }
}

/// Why drafts must not be exported to `export`: the folder lies inside, or
/// holds, something this uninstall removes (Documents redirected into
/// Okilum's own data, or into what is removed after the purge), so the
/// export would be removed with it.
pub fn export_refused(
    export: &Path,
    plan: &Plan,
    sessions: &[PathBuf],
    later: &[PathBuf],
) -> Option<String> {
    let Some(target) = resolved_forms(export) else {
        return Some("the folder cannot be resolved".into());
    };
    let removed = plan
        .roots
        .iter()
        .filter(|(_, step)| *step != Step::Leave)
        .map(|(root, _)| root)
        .chain(sessions)
        .chain(
            later
                .iter()
                .filter(|path| std::fs::symlink_metadata(path).is_ok()),
        );
    for root in removed {
        let Some(forms) = resolved_forms(root) else {
            return Some(format!("{} cannot be resolved", root.display()));
        };
        let overlaps = target.iter().any(|t| {
            forms
                .iter()
                .any(|f| inside(t, f, IGNORE_CASE) || inside(f, t, IGNORE_CASE))
        });
        if overlaps {
            return Some(format!(
                "the folder overlaps {}, which uninstall removes",
                root.display()
            ));
        }
    }
    None
}

/// After the roots are purged, settle every journal in the drafts folder:
/// one that equals its note, or whose export was written, flushed and read
/// back, is removed exactly as it was judged; any other is kept and
/// reported. Removal moves the journal aside atomically and compares it
/// again, so a revision a still-running editor published meanwhile is never
/// removed unjudged: it is settled in the next round. The editor's own
/// bookkeeping beside them (`editor_bookkeeping`) is removed unless it holds
/// a protected path; anything else is left alone.
fn settle_drafts(
    folder: &Path,
    export: &Path,
    refused: Option<&str>,
    protected: &[PathBuf],
    report: &mut Report,
) {
    const ROUNDS: usize = 5;
    let mut skip = BTreeSet::new();
    // The export folder is created (and flushed) once; a failure there keeps
    // every draft that needed it, also on later rounds.
    let mut export_folder = None;
    fn keep(report: &mut Report, skip: &mut BTreeSet<PathBuf>, kept: KeptDraft) {
        skip.insert(kept.source.clone());
        report.kept_drafts.push(kept);
    }
    for _ in 0..ROUNDS {
        let entries = match std::fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                let kept = KeptDraft {
                    source: folder.to_path_buf(),
                    note: None,
                    reason: format!("cannot list the drafts folder: {error}"),
                };
                keep(report, &mut skip, kept);
                return;
            }
        };
        let mut changed = false;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    // An entry that cannot be listed may be a draft.
                    if !skip.contains(folder) {
                        let kept = KeptDraft {
                            source: folder.to_path_buf(),
                            note: None,
                            reason: format!("cannot list the drafts folder: {error}"),
                        };
                        keep(report, &mut skip, kept);
                    }
                    continue;
                }
            };
            let path = entry.path();
            if skip.contains(&path) {
                continue;
            }
            let kind = entry.file_type();
            if !is_journal(&path) {
                let holds = protected
                    .iter()
                    .any(|kept| resolve_final(&path).is_ok_and(|p| inside(kept, &p, IGNORE_CASE)));
                if editor_bookkeeping(&entry.file_name()) && !holds {
                    match remove_entry(&path, kind.as_ref().ok()) {
                        Ok(()) => report.removed.push(path.clone()),
                        Err(error) => report.failed.push((path.clone(), error.to_string())),
                    }
                }
                skip.insert(path);
                continue;
            }
            if !kind.is_ok_and(|kind| kind.is_file()) {
                let leads = std::fs::canonicalize(&path)
                    .map(|target| format!("; it leads to {}", target.display()))
                    .unwrap_or_default();
                let kept = KeptDraft {
                    source: path,
                    note: None,
                    reason: format!(
                        "the draft is not a plain file and was kept with what it leads to{leads}"
                    ),
                };
                keep(report, &mut skip, kept);
                continue;
            }
            match settle_journal(&path, export, refused, &mut export_folder, report) {
                Settled::Removed => {}
                Settled::Changed => changed = true,
                Settled::Stuck(claim) => {
                    skip.insert(claim);
                }
                Settled::Kept { note, reason } => {
                    let kept = KeptDraft {
                        source: path,
                        note,
                        reason,
                    };
                    keep(report, &mut skip, kept);
                }
            }
        }
        if !changed {
            return;
        }
    }
    // Still changing after every round: whatever is left stays.
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if is_journal(&path) && !skip.contains(&path) {
            let kept = KeptDraft {
                source: path,
                note: None,
                reason: "the draft kept changing while Okilum was uninstalled".into(),
            };
            keep(report, &mut skip, kept);
        }
    }
}

/// A recovery journal: `*.json`, any case (case-insensitive volumes open
/// `<key>.JSON` as the editor's `<key>.json`), and what a journal write in
/// flight or interrupted leaves beside it (`.tmp*`; on Windows
/// `.okilum-save-*.prepared`, `.previous`, `.raced`), which hold journal
/// bytes too.
pub fn is_journal(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.ends_with(".json")
        // A journal write in flight (`tempfile` in the drafts folder): once
        // flushed it holds a whole newer revision, so it is judged too; a
        // partial one does not parse and is kept.
        || name.starts_with(".tmp")
        || (name.starts_with(".okilum-save-")
            && [".prepared", ".previous", ".raced"]
                .iter()
                .any(|suffix| name.ends_with(suffix)))
}

/// What the editor keeps beside its journals: note locks (`*.lock`) and the
/// saved-version history (`source-history`).
fn editor_bookkeeping(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.ends_with(".lock") || name == "source-history"
}

enum Settled {
    Removed,
    /// The journal was replaced while it was judged; the newer revision was
    /// moved aside under a new `.json` name and is settled next round.
    Changed,
    /// Judged and moved aside, but not removable; reported as a failure.
    Stuck(PathBuf),
    Kept {
        note: Option<PathBuf>,
        reason: String,
    },
}

/// Test-only: runs at `"guarded"` (after the drafts guard, before any
/// removal; the state folder), `"claim"` (just before a judged journal is
/// moved aside; the journal), standing in for a racing editor, and
/// `"purged"` (when the purge has finished; the state folder).
#[cfg(any(test, feature = "test-support"))]
pub type PurgeHook = Box<dyn FnMut(&'static str, &Path)>;
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PURGE_HOOK: std::cell::RefCell<Option<PurgeHook>> = std::cell::RefCell::new(None);
}
#[cfg(any(test, feature = "test-support"))]
pub fn set_purge_hook(hook: Option<PurgeHook>) {
    PURGE_HOOK.with(|slot| *slot.borrow_mut() = hook);
}
#[cfg(any(test, feature = "test-support"))]
fn purge_hook(event: &'static str, path: &Path) {
    PURGE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(event, path)
        }
    });
}

fn settle_journal(
    path: &Path,
    export: &Path,
    refused: Option<&str>,
    export_folder: &mut Option<Result<(), String>>,
    report: &mut Report,
) -> Settled {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Settled::Kept {
                note: None,
                reason: format!("cannot read the draft: {error}"),
            }
        }
    };
    let journal: Journal = match serde_json::from_slice(&bytes) {
        Ok(journal) => journal,
        Err(error) => {
            let note = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| value["path"].as_str().map(PathBuf::from));
            return Settled::Kept {
                note,
                reason: format!("cannot parse the draft: {error}"),
            };
        }
    };
    // Pending input (an Undo back to the saved text, say) is a newer intent
    // than the file even when the bytes match: a save still in flight can
    // publish an older revision over it. It is exported like any change.
    let saved = !journal.pending_input
        && std::fs::read(&journal.path).is_ok_and(|disk| disk == journal.text.as_bytes());
    if !saved {
        let failed = |error: &dyn std::fmt::Display| Settled::Kept {
            note: Some(journal.path.clone()),
            reason: format!("cannot save it to {}: {error}", export.display()),
        };
        if let Some(refused) = refused {
            return failed(&refused);
        }
        let ready = export_folder
            .get_or_insert_with(|| create_folders_durably(export).map_err(|e| e.to_string()));
        if let Err(error) = ready {
            return failed(&*error);
        }
        let name = journal
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "draft.md".into());
        match export_durably(export, &name, journal.text.as_bytes()) {
            Ok(target) => report.exported_drafts.push(target),
            Err(error) => return failed(&error),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    purge_hook("claim", path);
    let Some(claim) = claim_name(path) else {
        return Settled::Kept {
            note: Some(journal.path),
            reason: "no free name to remove it under".into(),
        };
    };
    if let Err(error) = std::fs::rename(path, &claim) {
        return Settled::Kept {
            note: Some(journal.path),
            reason: format!("cannot remove the draft: {error}"),
        };
    }
    match std::fs::read(&claim) {
        Ok(claimed) if claimed == bytes => match std::fs::remove_file(&claim) {
            Ok(()) => Settled::Removed,
            Err(error) => {
                report.failed.push((claim.clone(), error.to_string()));
                Settled::Stuck(claim)
            }
        },
        _ => Settled::Changed,
    }
}

/// A free `<stem>.uninstall-<random>.json` beside `path`, unique to this
/// uninstall so a concurrent one never renames onto it. It keeps the
/// `.json` extension: a claim an interrupted uninstall left behind is still
/// settled as a journal by the next one.
fn claim_name(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let folder = path.parent()?;
    (0..8)
        .map(|_| {
            folder.join(format!(
                "{stem}.uninstall-{}.json",
                uuid::Uuid::new_v4().simple()
            ))
        })
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
}

/// Remove one directory entry; a link or junction is removed as a link.
fn remove_entry(path: &Path, kind: Option<&std::fs::FileType>) -> std::io::Result<()> {
    match kind {
        Some(kind) if kind.is_dir() => std::fs::remove_dir_all(path),
        Some(kind) if cfg!(windows) && kind.is_symlink() => {
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
        _ => std::fs::remove_file(path),
    }
}

/// Test-only faults injected into `export_durably` after its file exists.
#[cfg(test)]
#[derive(Clone, Copy)]
enum ExportFault {
    /// The volume is full: the write fails.
    Full,
    /// Only half of the text reaches the file: verification must catch it.
    Short,
    /// The text is written but flushing it to disk fails.
    Flush,
    /// The first flush of the export folder chain fails; later ones work.
    FolderFlush,
}
#[cfg(test)]
thread_local! {
    static EXPORT_FAULT: std::cell::Cell<Option<ExportFault>> = const { std::cell::Cell::new(None) };
}

/// Write `text` to a new file in the existing `folder` (see
/// `create_folders_durably`) named after `name`, flush it to disk with its
/// folder entry and read it back. Any failure removes the partial file and
/// returns the error; the draft's journal is then kept.
fn export_durably(folder: &Path, name: &str, text: &[u8]) -> std::io::Result<PathBuf> {
    let (file, target) = create_unique(folder, name)?;
    match write_verified(file, &target, text) {
        Ok(()) => Ok(target),
        Err(error) => {
            let _ = std::fs::remove_file(&target);
            Err(error)
        }
    }
}

/// `create_dir_all`, then flush the export folder, Documents and the folder
/// that holds Documents, also when they already existed: an earlier run may
/// have created them and failed before its flush.
fn create_folders_durably(folder: &Path) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut existing = folder;
    loop {
        match std::fs::metadata(existing) {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} is not a folder", existing.display()),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(existing);
                existing = existing.parent().ok_or(error)?;
            }
            Err(error) => return Err(error),
        }
    }
    for created in missing.into_iter().rev() {
        match std::fs::create_dir(created) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && created.is_dir() => {
            }
            Err(error) => return Err(error),
        }
    }
    for dir in folder.ancestors().take(3) {
        #[cfg(test)]
        if EXPORT_FAULT.with(|fault| {
            let once = matches!(fault.get(), Some(ExportFault::FolderFlush));
            if once {
                fault.set(None);
            }
            once
        }) {
            return Err(std::io::Error::other("injected folder flush failure"));
        }
        sync_directory(dir)?;
    }
    Ok(())
}

fn write_verified(mut file: std::fs::File, target: &Path, text: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(test)]
    match EXPORT_FAULT.with(std::cell::Cell::get) {
        Some(ExportFault::Full) => return Err(std::io::ErrorKind::StorageFull.into()),
        Some(ExportFault::Short) => file.write_all(&text[..text.len() / 2])?,
        Some(ExportFault::Flush) => {
            file.write_all(text)?;
            return Err(std::io::Error::other("injected flush failure"));
        }
        Some(ExportFault::FolderFlush) | None => file.write_all(text)?,
    }
    #[cfg(not(test))]
    file.write_all(text)?;
    file.sync_all()?;
    drop(file);
    if std::fs::read(target)? != text {
        return Err(std::io::Error::other(
            "the saved copy does not match the draft",
        ));
    }
    sync_directory(target.parent().unwrap_or(target))
}

/// Flush a folder's entries; NTFS commits them with the file's own flush.
fn sync_directory(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(folder)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

/// Create a new file `name`, or `stem (n).ext`, never replacing one.
fn create_unique(folder: &Path, name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, "md"));
    let candidates = std::iter::once(folder.join(name))
        .chain((2..10_000).map(|n| folder.join(format!("{stem} ({n}).{extension}"))));
    for candidate in candidates {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free file name",
    ))
}

/// Remove `roots` and stale search sessions in `temp`, keeping vaults.
// Linux `--uninstall-data`; macOS and the Windows hook use `purge_planned`.
pub fn purge_with_after_purge(
    roots: &[PathBuf],
    state: Option<&Path>,
    temp: &Path,
    documents: &Path,
    after_purge: impl FnOnce() -> Vec<PathBuf>,
) -> Report {
    purge_planned_with_after_purge(
        &Plan::remove_all(roots),
        state,
        temp,
        documents,
        after_purge,
    )
}

/// What the purge does to each root, decided before anything changes (#588).
#[derive(Debug)]
pub struct Plan {
    roots: Vec<(PathBuf, Step)>,
    pub keep: Vec<PathBuf>,
    /// Leave the (empty) drafts folder for a cleanup after quit: the app
    /// still runs its editors, whose next journal write needs it (#3307).
    leave_drafts_folder: bool,
}
#[derive(Debug, PartialEq)]
enum Step {
    Remove,
    /// A symlinked root where Sync's identity may live, or a root that is
    /// itself (inside) a kept folder: never followed, enumerated or removed.
    Leave,
    /// Empty this resolved directory around the kept paths.
    EmptyAround(PathBuf),
}
impl Plan {
    pub fn remove_all(roots: &[PathBuf]) -> Self {
        Self {
            roots: roots
                .iter()
                .map(|root| (root.clone(), Step::Remove))
                .collect(),
            keep: Vec::new(),
            leave_drafts_folder: false,
        }
    }
    /// Sync's retained identity survives even when a root contains it: on
    /// macOS `Application Support/okilum` (config) is the same folder as
    /// `Application Support/Okilum`, the parent of `Sync/` (#588), and on
    /// Windows `%LOCALAPPDATA%\okilum` (state) is the same NTFS folder as
    /// `%LOCALAPPDATA%\Okilum` (#3109). Roots and kept paths are compared
    /// canonically (symlinked HOME or XDG folders, NTFS junctions, 8.3 names,
    /// case-insensitive names); any path that cannot be resolved refuses.
    pub fn keeping(roots: &[PathBuf], keep: &[PathBuf]) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        // Each kept path in two forms: the path itself (final component not
        // followed) and, when it is a symlink, the folder it leads to. A kept
        // `Sync` linked into another root keeps that root too.
        let mut resolved_keep = Vec::new();
        for kept in keep {
            resolved_keep.push(
                resolve_final(kept)
                    .with_context(|| format!("cannot resolve {}", kept.display()))?,
            );
            match std::fs::symlink_metadata(kept) {
                Ok(metadata) if metadata.file_type().is_symlink() => resolved_keep.push(
                    std::fs::canonicalize(kept)
                        .with_context(|| format!("cannot resolve {}", kept.display()))?,
                ),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot inspect {}", kept.display()))
                }
            }
        }
        let mut steps = Vec::new();
        for root in roots {
            // Also for a missing root: a dangling symlink among its ancestors
            // (a broken XDG_CONFIG_HOME, say) cannot be resolved and refuses.
            let resolved = resolve_final(root)
                .with_context(|| format!("cannot resolve {}", root.display()))?;
            let metadata = match std::fs::symlink_metadata(root) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    steps.push((root.clone(), Step::Remove));
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot inspect {}", root.display()))
                }
                Ok(metadata) => metadata,
            };
            let within_kept = resolved_keep
                .iter()
                .any(|kept| inside(&resolved, kept, IGNORE_CASE));
            let holds_kept = resolved_keep
                .iter()
                .any(|kept| inside(kept, &resolved, IGNORE_CASE));
            let step = if within_kept {
                Step::Leave
            } else if metadata.file_type().is_symlink() {
                // A link or junction root is never followed by the purge, but
                // its target must resolve: a dangling one refuses (#3109).
                std::fs::canonicalize(root)
                    .with_context(|| format!("cannot resolve the target of {}", root.display()))?;
                // Removing a link never touches its target; keep the link when
                // Sync's identity is reached through it.
                if holds_kept || keep.iter().any(|kept| inside(kept, root, IGNORE_CASE)) {
                    Step::Leave
                } else {
                    Step::Remove
                }
            } else if holds_kept {
                Step::EmptyAround(resolved)
            } else {
                Step::Remove
            };
            steps.push((root.clone(), step));
        }
        Ok(Self {
            roots: steps,
            keep: resolved_keep,
            leave_drafts_folder: false,
        })
    }
    /// See `leave_drafts_folder`.
    pub fn leaving_drafts_folder(mut self) -> Self {
        self.leave_drafts_folder = true;
        self
    }
}

/// Run a `Plan`: remove roots and stale search sessions in `temp`, keeping
/// vaults and the plan's kept paths. The editor's drafts folder is never
/// removed with its root (#3307): roots and sessions are emptied around it,
/// then each journal is settled on its own (`settle_drafts`), and folders
/// left only for the drafts go once they are empty.
pub fn purge_planned_with_after_purge(
    plan: &Plan,
    state: Option<&Path>,
    temp: &Path,
    documents: &Path,
    after_purge: impl FnOnce() -> Vec<PathBuf>,
) -> Report {
    let report = purge_and_settle(plan, state, temp, documents, after_purge);
    #[cfg(any(test, feature = "test-support"))]
    if let Some(state) = state {
        purge_hook("purged", state);
    }
    report
}

fn purge_and_settle(
    plan: &Plan,
    state: Option<&Path>,
    temp: &Path,
    documents: &Path,
    after_purge: impl FnOnce() -> Vec<PathBuf>,
) -> Report {
    let mut report = Report::default();
    let vaults = state.map(recorded_vaults).unwrap_or_default();
    let guard = state.map(DraftGuard::of).unwrap_or_default();
    #[cfg(any(test, feature = "test-support"))]
    if let Some(state) = state {
        purge_hook("guarded", state);
    }
    let sessions = search_sessions(temp);
    let export = documents.join(DRAFT_EXPORT_FOLDER);
    let later = after_purge();
    let refused = export_refused(&export, plan, &sessions, &later);
    // Roots and sessions emptied around the drafts folder (with their resolved
    // form), or (linked) left whole for it; removed at the end when nothing
    // else is left in them.
    let mut emptied = Vec::new();
    let mut linked = Vec::new();
    let mut around_sync = Vec::new();
    for (root, step) in &plan.roots {
        if *step == Step::Leave {
            report.kept_for_sync.push(root.clone());
            continue;
        }
        if !root.exists() {
            continue;
        }
        // Records can be lost (an earlier purge, a reset state dir), so a
        // root that holds notes is kept even when no record names it.
        if vaults
            .iter()
            .any(|vault| inside(vault, root, cfg!(windows)))
            || holds_user_notes(root)
        {
            report.kept_holding_vault.push(root.clone());
            continue;
        }
        // A drafts path that cannot be resolved keeps every root.
        if guard.unresolved {
            report.kept_for_drafts.push(root.clone());
            continue;
        }
        if let Step::EmptyAround(resolved) = step {
            let keep: Vec<PathBuf> = plan.keep.iter().chain(&guard.protected).cloned().collect();
            remove_except(resolved, &keep, &mut report);
            report.kept_for_sync.push(root.clone());
            if guard.within(root) {
                around_sync.push((root.clone(), resolved.clone()));
            }
            continue;
        }
        if guard.within(root) {
            empty_around_drafts(root, &guard, &mut emptied, &mut linked, &mut report);
            continue;
        }
        // Removes a symlinked root's link, never its target.
        match std::fs::remove_dir_all(root) {
            Ok(()) => report.removed.push(root.clone()),
            Err(error) => report.failed.push((root.clone(), error.to_string())),
        }
    }
    for session in sessions {
        if guard.unresolved {
            report.kept_for_drafts.push(session);
        } else if guard.within(&session) {
            empty_around_drafts(&session, &guard, &mut emptied, &mut linked, &mut report);
        } else {
            match std::fs::remove_dir_all(&session) {
                Ok(()) => report.removed.push(session),
                Err(error) => report.failed.push((session, error.to_string())),
            }
        }
    }
    let Some(folder) = guard.settle_at() else {
        return report;
    };
    settle_drafts(
        &folder,
        &export,
        refused.as_deref(),
        &guard.protected,
        &mut report,
    );
    // An empty drafts folder goes (a linked one as a link, its target
    // stays), then the folders between it and an emptied root, then the root.
    match std::fs::symlink_metadata(&folder) {
        Ok(_) if plan.leave_drafts_folder => {}
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if std::fs::read_dir(&folder).is_ok_and(|mut entries| entries.next().is_none()) {
                let _ = remove_entry(&folder, Some(&metadata.file_type()));
            }
        }
        _ => {
            let _ = std::fs::remove_dir(&folder);
        }
    }
    let drafts_left = std::fs::symlink_metadata(&folder).is_ok();
    if drafts_left {
        report.drafts_left = std::fs::canonicalize(&folder)
            .into_iter()
            .chain(
                guard
                    .protected
                    .iter()
                    .filter_map(|path| std::fs::canonicalize(path).ok()),
            )
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    for (root, resolved) in &emptied {
        prune_up_to(guard.resolved.as_deref(), resolved);
        match std::fs::remove_dir(resolved) {
            Ok(()) => {
                report
                    .removed
                    .retain(|path| !inside(path, resolved, IGNORE_CASE) && !path.starts_with(root));
                report.removed.push(root.clone());
            }
            Err(_) => report.kept_for_drafts.push(root.clone()),
        }
    }
    for root in linked {
        if drafts_left {
            report.kept_for_drafts.push(root);
            continue;
        }
        // Removing a link never touches its target.
        let removed = std::fs::symlink_metadata(&root)
            .and_then(|metadata| remove_entry(&root, Some(&metadata.file_type())));
        match removed {
            Ok(()) => report.removed.push(root),
            Err(error) => report.failed.push((root, error.to_string())),
        }
    }
    for (root, resolved) in around_sync {
        prune_up_to(guard.resolved.as_deref(), &resolved);
        if drafts_left {
            report.kept_for_drafts.push(root);
        }
    }
    report
}

/// Remove the empty folders from the drafts folder's parent up to, not
/// including, the resolved `root`; stops at the first that is not empty.
fn prune_up_to(drafts: Option<&Path>, root: &Path) {
    let mut dir = drafts.and_then(Path::parent);
    while let Some(current) = dir {
        if !inside(current, root, IGNORE_CASE) || inside(root, current, IGNORE_CASE) {
            break;
        }
        if std::fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}

/// Empty `root` around the drafts folder; a symlinked or unresolvable root
/// is never followed and stays whole.
fn empty_around_drafts(
    root: &Path,
    guard: &DraftGuard,
    emptied: &mut Vec<(PathBuf, PathBuf)>,
    linked: &mut Vec<PathBuf>,
    report: &mut Report,
) {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() => linked.push(root.to_path_buf()),
        _ => match resolve_final(root) {
            Ok(resolved) => {
                remove_except(&resolved, &guard.protected, report);
                emptied.push((root.to_path_buf(), resolved));
            }
            Err(_) => report.kept_for_drafts.push(root.to_path_buf()),
        },
    }
}

/// macOS (APFS default) and Windows compare names without case.
pub const IGNORE_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// Remove everything in the resolved directory `dir` except the resolved
/// paths in `keep` and their ancestors. Symlinks are removed as links and
/// never followed; a symlink on the way to a kept path is left alone.
fn remove_except(dir: &Path, keep: &[PathBuf], report: &mut Report) {
    // An unreadable folder fails safe (nothing is removed) but is reported.
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            report.failed.push((dir.to_path_buf(), error.to_string()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report.failed.push((dir.to_path_buf(), error.to_string()));
                continue;
            }
        };
        let path = entry.path();
        if keep.iter().any(|kept| inside(&path, kept, IGNORE_CASE)) {
            continue;
        }
        let kind = entry.file_type();
        if keep.iter().any(|kept| inside(kept, &path, IGNORE_CASE)) {
            if kind.as_ref().is_ok_and(|kind| kind.is_dir()) {
                remove_except(&path, keep, report);
            }
            continue;
        }
        let removed = match kind {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            // A directory symlink or junction on Windows is removed as a
            // directory entry; its target is never touched.
            Ok(kind) if cfg!(windows) && kind.is_symlink() => {
                std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path))
            }
            _ => std::fs::remove_file(&path),
        };
        match removed {
            Ok(()) => report.removed.push(path),
            Err(error) => report.failed.push((path, error.to_string())),
        }
    }
}

/// App directories hold JSON, logs and index files, never notes; Markdown or
/// an Obsidian folder inside one means a user put their vault there.
pub fn holds_user_notes(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == ".obsidian" {
                return true;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
            {
                return true;
            }
        }
    }
    false
}

pub fn search_sessions(temp: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(SEARCH_SESSION_PREFIX)
        })
        .map(|e| e.path())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn purge(roots: &[PathBuf], state: Option<&Path>, temp: &Path, documents: &Path) -> Report {
        purge_with_after_purge(roots, state, temp, documents, Vec::new)
    }

    fn purge_planned(plan: &Plan, state: Option<&Path>, temp: &Path, documents: &Path) -> Report {
        purge_planned_with_after_purge(plan, state, temp, documents, Vec::new)
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn purge_removes_owned_dirs_and_sessions_but_never_a_vault_or_unsaved_text() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path();
        let state = base.join("state/okilum");
        let config = base.join("config/okilum");
        let temp = base.join("tmp");
        let documents = base.join("Documents");
        let vault = base.join("Notes");
        write(&vault.join("saved.md"), "same text");
        write(&vault.join("edited.md"), "old text");
        // A vault that lives inside a root keeps that whole root.
        let inner_vault = base.join("cache/okilum/inner-vault");
        write(&inner_vault.join("note.md"), "inner");
        write(
            &state.join("update-session.json"),
            &serde_json::json!({
                "recent_roots": [vault, inner_vault],
                "last_documents": {},
            })
            .to_string(),
        );
        write(&state.join("reader-ui.json"), "{}");
        for (key, note, text) in [
            ("a", vault.join("saved.md"), "same text"),
            ("b", vault.join("edited.md"), "unsaved שלום text"),
            ("c", vault.join("deleted.md"), "orphan draft"),
        ] {
            write(
                &state.join(format!("editor-drafts/{key}.json")),
                &serde_json::json!({"path": note, "base": "", "text": text}).to_string(),
            );
        }
        write(&config.join("reader-layout.json"), "{}");
        write(
            &temp.join(format!("{SEARCH_SESSION_PREFIX}x/meta.json")),
            "{}",
        );
        write(&temp.join("someone-else/keep.txt"), "not ours");
        let roots = vec![state.clone(), config.clone(), base.join("cache/okilum")];
        let report = purge(&roots, Some(&state), &temp, &documents);

        assert!(!state.exists() && !config.exists(), "{report:?}");
        assert_eq!(report.kept_holding_vault, vec![base.join("cache/okilum")]);
        assert!(
            inner_vault.join("note.md").exists(),
            "a root holding a vault stays"
        );
        assert_eq!(
            std::fs::read_to_string(vault.join("edited.md")).unwrap(),
            "old text"
        );
        assert!(
            vault.join("saved.md").exists(),
            "vault files are never touched"
        );
        assert!(!temp.join(format!("{SEARCH_SESSION_PREFIX}x")).exists());
        assert!(
            temp.join("someone-else/keep.txt").exists(),
            "positive control"
        );
        let exported: BTreeSet<String> = report
            .exported_drafts
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        assert_eq!(
            exported,
            BTreeSet::from(["unsaved שלום text".to_owned(), "orphan draft".to_owned()]),
            "only drafts that differ from disk are exported"
        );
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        // A second run has lost the vault records with the state dir, yet
        // still keeps the root holding notes and changes nothing else.
        let again = purge(&roots, Some(&state), &temp, &documents);
        assert!(
            again.removed.is_empty() && again.exported_drafts.is_empty(),
            "{again:?}"
        );
        assert_eq!(again.kept_holding_vault, vec![base.join("cache/okilum")]);
        assert!(inner_vault.join("note.md").exists());
    }

    /// #3307: a state root whose only unsaved draft must reach Documents.
    struct DraftFixture {
        _dir: tempfile::TempDir,
        base: PathBuf,
        state: PathBuf,
        documents: PathBuf,
        note: PathBuf,
        journal: PathBuf,
        journal_text: String,
    }
    impl DraftFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().to_path_buf();
            // Native separators: the notice names the journal as the purge
            // found it on disk, and Windows spells that with `\` (#4016).
            let state = base.join("state").join("okilum");
            let note = base.join("Notes").join("edited.md");
            write(&note, "saved text");
            let journal = state.join("editor-drafts").join("k1.json");
            let journal_text =
                serde_json::json!({"path": note, "base": "saved text", "text": "only copy"})
                    .to_string();
            write(&journal, &journal_text);
            write(&state.join("editor-drafts/k1.lock"), "");
            write(&state.join("editor-drafts/source-history/old.json"), "{}");
            write(&state.join("settings.json"), "{}");
            write(&state.join("reader/index.bin"), "index");
            Self {
                documents: base.join("Documents"),
                _dir: dir,
                base,
                state,
                note,
                journal,
                journal_text,
            }
        }
        fn export(&self) -> PathBuf {
            self.documents.join(DRAFT_EXPORT_FOLDER)
        }
        fn purge(&self) -> Report {
            purge(
                std::slice::from_ref(&self.state),
                Some(&self.state),
                &self.base.join("tmp"),
                &self.documents,
            )
        }
        /// The draft's journal survived intact, everything else of the state
        /// root went, and the report and notice say which draft and where.
        fn assert_kept(&self, report: &Report, reason: &str) {
            assert_eq!(
                std::fs::read_to_string(&self.journal).unwrap(),
                self.journal_text,
                "{report:?}"
            );
            assert!(!self.state.join("settings.json").exists(), "{report:?}");
            assert!(!self.state.join("reader").exists(), "{report:?}");
            assert!(!self.state.join("editor-drafts/k1.lock").exists());
            assert!(report.exported_drafts.is_empty(), "{report:?}");
            assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
            let kept = &report.kept_drafts[0];
            assert_eq!(kept.source, self.journal);
            assert_eq!(kept.note.as_deref(), Some(self.note.as_path()));
            assert!(kept.reason.contains(reason), "{kept:?}");
            assert_eq!(report.kept_for_drafts, vec![self.state.clone()]);
            assert!(!report.removed.contains(&self.state), "{report:?}");
            let notice = kept_drafts_notice(report, NOTICE_ALL).unwrap();
            assert!(
                notice.contains(&self.journal.display().to_string()),
                "{notice}"
            );
            assert!(
                notice.contains(&self.note.display().to_string()),
                "{notice}"
            );
        }
        /// Positive control: with a working export the same purge exports the
        /// draft durably and removes the whole state root.
        fn assert_exports_once_fixed(&self) {
            let report = self.purge();
            assert!(report.kept_drafts.is_empty(), "{report:?}");
            assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
            assert_eq!(
                std::fs::read_to_string(&report.exported_drafts[0]).unwrap(),
                "only copy"
            );
            assert!(report.exported_drafts[0].starts_with(self.export()));
            assert!(!self.state.exists(), "{report:?}");
            assert_eq!(kept_drafts_notice(&report, NOTICE_ALL), None);
        }
    }

    /// Whether this process ignores file permissions (root, CAP_DAC_OVERRIDE),
    /// seen by `still_works` succeeding on a locked path: permission cases
    /// cannot fail for it and are skipped, loudly.
    #[cfg(unix)]
    fn permissions_ignored(still_works: bool) -> bool {
        if still_works {
            diagnostic_error!("skipped: this process ignores file permissions");
        }
        still_works
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// #3307: `Documents/Okilum unsaved drafts` is a regular file.
    #[test]
    fn a_draft_whose_export_folder_is_a_file_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        fixture.assert_kept(&report, "cannot save it to");
        assert_eq!(
            std::fs::read_to_string(fixture.export()).unwrap(),
            "not a folder"
        );
        std::fs::remove_file(fixture.export()).unwrap();
        fixture.assert_exports_once_fixed();
    }

    /// #3307: the export folder exists but is not writable.
    #[cfg(unix)]
    #[test]
    fn a_draft_whose_export_folder_is_read_only_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        std::fs::create_dir_all(fixture.export()).unwrap();
        set_mode(&fixture.export(), 0o555);
        let probe = fixture.export().join(".probe");
        if permissions_ignored(std::fs::write(&probe, "").is_ok()) {
            return;
        }
        let report = fixture.purge();
        set_mode(&fixture.export(), 0o755);
        fixture.assert_kept(&report, "cannot save it to");
        fixture.assert_exports_once_fixed();
    }

    /// #3307: the volume is full while the export is written; the partial
    /// file is removed and the journal stays.
    #[test]
    fn a_draft_whose_export_hits_a_full_volume_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::Full)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        fixture.assert_kept(&report, "cannot save it to");
        assert_eq!(
            std::fs::read_dir(fixture.export()).unwrap().count(),
            0,
            "no partial export is left behind"
        );
        fixture.assert_exports_once_fixed();
    }

    /// #3307: an export that reads back different from the draft is not
    /// confirmed.
    #[test]
    fn a_draft_whose_export_does_not_verify_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::Short)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        fixture.assert_kept(&report, "does not match");
        assert_eq!(std::fs::read_dir(fixture.export()).unwrap().count(), 0);
        fixture.assert_exports_once_fixed();
    }

    /// #3307: a journal that cannot be read is kept.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_journal_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        set_mode(&fixture.journal, 0o000);
        if permissions_ignored(std::fs::read(&fixture.journal).is_ok()) {
            return;
        }
        let report = fixture.purge();
        set_mode(&fixture.journal, 0o644);
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, fixture.journal);
        assert!(report.kept_drafts[0].reason.contains("cannot read"));
        assert!(!fixture.state.join("settings.json").exists());
        fixture.assert_exports_once_fixed();
    }

    /// #3307: a drafts folder that cannot be listed might hold a linked
    /// journal whose target lies in any root: nothing is removed.
    #[cfg(unix)]
    #[test]
    fn an_unlistable_drafts_folder_is_kept_whole() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        set_mode(&drafts, 0o000);
        if permissions_ignored(std::fs::read_dir(&drafts).is_ok()) {
            set_mode(&drafts, 0o755);
            return;
        }
        let report = fixture.purge();
        set_mode(&drafts, 0o755);
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, drafts);
        assert!(report.kept_drafts[0].reason.contains("cannot list"));
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        assert!(drafts.join("source-history/old.json").exists());
        assert!(fixture.state.join("settings.json").exists(), "{report:?}");
        assert_eq!(report.kept_for_drafts, vec![fixture.state.clone()]);
        fixture.assert_exports_once_fixed();
    }

    /// #3307: one draft exports, another cannot: only the unconfirmed one
    /// stays.
    #[test]
    fn only_drafts_without_a_confirmed_export_are_kept() {
        let fixture = DraftFixture::new();
        // No volume takes a 300-byte file name, so this export fails while
        // the first draft's export works.
        let other_note = fixture
            .base
            .join("Notes")
            .join(format!("{}.md", "a".repeat(300)));
        let other = fixture.state.join("editor-drafts/k2.json");
        write(
            &other,
            &serde_json::json!({"path": other_note, "base": "", "text": "second"}).to_string(),
        );
        let report = fixture.purge();
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        assert_eq!(
            std::fs::read_to_string(&report.exported_drafts[0]).unwrap(),
            "only copy"
        );
        assert!(!fixture.journal.exists(), "{report:?}");
        assert!(other.exists(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, other);
        assert!(!fixture.state.join("settings.json").exists());
    }

    /// #3307: a symlinked state root holding a kept draft is left whole,
    /// neither unlinked nor followed.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_state_root_holding_a_kept_draft_stays() {
        let fixture = DraftFixture::new();
        let real = fixture.base.join("real-state");
        std::fs::rename(&fixture.state, &real).unwrap();
        std::os::unix::fs::symlink(&real, &fixture.state).unwrap();
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        assert!(
            std::fs::symlink_metadata(&fixture.state).is_ok(),
            "{report:?}"
        );
        assert!(real.join("settings.json").exists(), "never followed");
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        assert_eq!(report.kept_for_drafts, vec![fixture.state.clone()]);
        // Positive control: once exported, the link goes and its target stays.
        std::fs::remove_file(fixture.export()).unwrap();
        let report = fixture.purge();
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert!(std::fs::symlink_metadata(&fixture.state).is_err());
        assert!(real.join("settings.json").exists());
    }

    /// #3307: a journal the editor would refuse (garbled JSON, no text, no
    /// note, no `base`) is kept, not skipped and deleted, even when its text
    /// equals the note; a clean draft still goes.
    #[test]
    fn unparseable_journals_are_kept_not_purged() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        write(&drafts.join("garbled.json"), "{\"path\": \"/x.md\", \"te");
        write(
            &drafts.join("no-text.json"),
            &serde_json::json!({"path": fixture.note, "base": ""}).to_string(),
        );
        write(
            &drafts.join("no-note.json"),
            r#"{"base": "", "text": "orphan"}"#,
        );
        write(
            &drafts.join("no-base.json"),
            &serde_json::json!({"path": fixture.note, "text": "saved text"}).to_string(),
        );
        let clean = drafts.join("clean.json");
        write(
            &clean,
            &serde_json::json!({"path": fixture.note, "base": "", "text": "saved text"})
                .to_string(),
        );
        // The only valid unsaved draft is exported, so its journal may go.
        let report = fixture.purge();
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        assert!(!fixture.journal.exists(), "an exported journal goes");
        assert!(!clean.exists(), "a draft equal to its note goes");
        let names = [
            "garbled.json",
            "no-text.json",
            "no-note.json",
            "no-base.json",
        ];
        let sources: BTreeSet<PathBuf> = report
            .kept_drafts
            .iter()
            .map(|kept| kept.source.clone())
            .collect();
        assert_eq!(
            sources,
            names.iter().map(|name| drafts.join(name)).collect(),
            "{report:?}"
        );
        for kept in &report.kept_drafts {
            assert!(kept.reason.contains("cannot parse"), "{kept:?}");
        }
        let no_base = report
            .kept_drafts
            .iter()
            .find(|kept| kept.source.ends_with("no-base.json"))
            .unwrap();
        assert_eq!(no_base.note.as_deref(), Some(fixture.note.as_path()));
        for name in names {
            assert!(drafts.join(name).exists(), "{name} kept: {report:?}");
        }
        assert!(!fixture.state.join("settings.json").exists());
        assert_eq!(report.kept_for_drafts, vec![fixture.state.clone()]);
    }

    /// #3307: flushing the export to disk fails.
    #[test]
    fn a_draft_whose_export_cannot_be_flushed_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::Flush)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        fixture.assert_kept(&report, "injected flush failure");
        assert_eq!(std::fs::read_dir(fixture.export()).unwrap().count(), 0);
        fixture.assert_exports_once_fixed();
    }

    /// #3307: an editor still running publishes a newer revision after the
    /// purge judged the old one. The newer one is never removed unjudged: it
    /// is exported too.
    #[test]
    fn a_revision_published_during_the_purge_is_exported_not_lost() {
        let fixture = DraftFixture::new();
        let journal = fixture.journal.clone();
        let newer =
            serde_json::json!({"path": fixture.note, "base": "saved text", "text": "newer"})
                .to_string();
        let mut fired = false;
        PURGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |event, path: &Path| {
                if event == "claim" && !fired && path == journal {
                    fired = true;
                    std::fs::write(path, &newer).unwrap();
                }
            }))
        });
        let report = fixture.purge();
        PURGE_HOOK.with(|hook| *hook.borrow_mut() = None);
        let exported: BTreeSet<String> = report
            .exported_drafts
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(
            exported,
            BTreeSet::from(["only copy".to_owned(), "newer".to_owned()]),
            "{report:?}"
        );
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert!(!fixture.state.exists(), "{report:?}");
    }

    /// #3307: a drafts folder linked to another place stays linked when a
    /// draft is kept, so the notice's path still leads to the journal.
    #[cfg(unix)]
    #[test]
    fn a_linked_drafts_folder_keeps_its_link_and_target() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        let outside = fixture.base.join("elsewhere/drafts");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::rename(&drafts, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &drafts).unwrap();
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        fixture.assert_kept(&report, "cannot save it to");
        assert!(std::fs::symlink_metadata(&drafts)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(outside.join("k1.json").exists());
        // Positive control: once exported, the journal goes; the outside
        // folder is not Okilum's and stays.
        std::fs::remove_file(fixture.export()).unwrap();
        fixture.assert_exports_once_fixed();
        assert!(outside.exists() && !outside.join("k1.json").exists());
    }

    /// #3307: a journal that is a link into another removed root keeps the
    /// file it leads to.
    #[cfg(unix)]
    #[test]
    fn a_linked_journal_keeps_its_target_in_another_root() {
        let fixture = DraftFixture::new();
        let cache = fixture.base.join("cache/okilum");
        let target = cache.join("real.json");
        write(&target, &fixture.journal_text);
        write(&cache.join("index.bin"), "index");
        std::fs::remove_file(&fixture.journal).unwrap();
        std::os::unix::fs::symlink(&target, &fixture.journal).unwrap();
        let roots = vec![fixture.state.clone(), cache.clone()];
        let report = purge(
            &roots,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &fixture.documents,
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            fixture.journal_text,
            "{report:?}"
        );
        assert!(std::fs::symlink_metadata(&fixture.journal).is_ok());
        assert!(!cache.join("index.bin").exists(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert!(report.kept_drafts[0].reason.contains("not a plain file"));
    }

    /// #3307: a state folder inside a stale search session survives the
    /// session sweep while it holds a kept draft.
    #[test]
    fn the_session_sweep_keeps_a_state_folder_holding_a_kept_draft() {
        let fixture = DraftFixture::new();
        let temp = fixture.base.join("tmp");
        let state = temp.join(format!("{SEARCH_SESSION_PREFIX}x/state"));
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::rename(&fixture.state, &state).unwrap();
        let journal = state.join("editor-drafts/k1.json");
        write(&fixture.export(), "not a folder");
        let report = purge(&[], Some(&state), &temp, &fixture.documents);
        assert_eq!(
            std::fs::read_to_string(&journal).unwrap(),
            fixture.journal_text,
            "{report:?}"
        );
        assert!(!state.join("settings.json").exists(), "{report:?}");
        assert_eq!(
            report.kept_for_drafts,
            vec![temp.join(format!("{SEARCH_SESSION_PREFIX}x"))]
        );
    }

    /// #3307: Documents redirected into a root the purge removes: the export
    /// would go with it, so the draft is kept and nothing is written there.
    #[test]
    fn an_export_folder_inside_a_removed_root_keeps_the_draft() {
        let fixture = DraftFixture::new();
        let cache = fixture.base.join("cache/okilum");
        write(&cache.join("index.bin"), "index");
        let note = fixture.base.join("Notes/plain.txt");
        write(&note, "saved");
        let journal = fixture.state.join("editor-drafts/k2.json");
        write(
            &journal,
            &serde_json::json!({"path": note, "base": "saved", "text": "unsaved"}).to_string(),
        );
        let documents = cache.join("Documents");
        let roots = vec![fixture.state.clone(), cache.clone()];
        let report = purge(
            &roots,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &documents,
        );
        assert!(report.exported_drafts.is_empty(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 2, "{report:?}");
        assert!(report
            .kept_drafts
            .iter()
            .all(|kept| kept.reason.contains("uninstall removes")));
        assert!(journal.exists() && fixture.journal.exists());
        assert!(!documents.exists(), "{report:?}");
    }

    /// #3307, macOS: the app runs its editors until quit, so the purge leaves
    /// the emptied drafts folder for their next journal write; the post-quit
    /// cleanup removes it when it is still empty.
    #[test]
    fn a_purge_for_a_running_app_leaves_the_empty_drafts_folder() {
        let fixture = DraftFixture::new();
        let plan = Plan::remove_all(std::slice::from_ref(&fixture.state)).leaving_drafts_folder();
        let report = purge_planned(
            &plan,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &fixture.documents,
        );
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        let drafts = fixture.state.join("editor-drafts");
        assert!(drafts.is_dir(), "{report:?}");
        assert_eq!(std::fs::read_dir(&drafts).unwrap().count(), 0);
        assert!(!fixture.state.join("settings.json").exists());
        assert_eq!(
            std::fs::read_dir(&fixture.state).unwrap().count(),
            1,
            "only the drafts folder stays"
        );
    }

    /// #3307: an editor that starts its first draft after the guard looked
    /// (no drafts folder yet) creates it in a root that is emptied around it,
    /// so the new journal is judged, not removed with the root.
    #[test]
    fn a_first_draft_written_during_the_purge_is_judged() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        std::fs::remove_dir_all(&drafts).unwrap();
        let journal = fixture.journal.clone();
        let text = fixture.journal_text.clone();
        PURGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |event, _: &Path| {
                if event == "guarded" {
                    write(&journal, &text);
                }
            }))
        });
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        PURGE_HOOK.with(|hook| *hook.borrow_mut() = None);
        fixture.assert_kept(&report, "cannot save it to");
        // Positive control: without any draft the whole root goes.
        std::fs::remove_file(fixture.export()).unwrap();
        fixture.assert_exports_once_fixed();
        let fresh = DraftFixture::new();
        std::fs::remove_dir_all(fresh.state.join("editor-drafts")).unwrap();
        let report = fresh.purge();
        assert!(!fresh.state.exists(), "{report:?}");
        assert_eq!(report.removed, vec![fresh.state.clone()]);
    }

    /// #3307: a journal spelled `.JSON` is still a journal; a folder in the
    /// drafts folder that holds a linked journal's target, or is not the
    /// editor's bookkeeping, is left alone.
    #[cfg(unix)]
    #[test]
    fn only_the_editors_bookkeeping_is_removed_beside_journals() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        let upper = drafts.join("K2.JSON");
        write(
            &upper,
            &serde_json::json!({"path": fixture.base.join("Notes/u.md"), "base": "", "text": "u"})
                .to_string(),
        );
        let archived = drafts.join("archive/k3.json");
        write(&archived, &fixture.journal_text);
        std::os::unix::fs::symlink(&archived, drafts.join("k3.json")).unwrap();
        write(&drafts.join("notes-by-hand/idea.txt"), "mine");
        // A journal write in flight: partial (kept) and flushed (judged).
        write(&drafts.join(".tmpAbC1"), "{\"path\": \"/x.md\", \"te");
        write(
            &drafts.join(".tmpDeF2"),
            &serde_json::json!({"path": fixture.note, "base": "", "text": "saved text"})
                .to_string(),
        );
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        assert!(upper.exists(), "{report:?}");
        assert!(report.kept_drafts.iter().any(|kept| kept.source == upper));
        assert_eq!(
            std::fs::read_to_string(&archived).unwrap(),
            fixture.journal_text
        );
        assert!(drafts.join("notes-by-hand/idea.txt").exists());
        assert!(drafts.join(".tmpAbC1").exists(), "{report:?}");
        assert!(report
            .kept_drafts
            .iter()
            .any(|kept| kept.source == drafts.join(".tmpAbC1")));
        assert!(!drafts.join(".tmpDeF2").exists(), "{report:?}");
        assert!(!drafts.join("source-history").exists(), "{report:?}");
        assert!(!drafts.join("k1.lock").exists(), "{report:?}");
    }

    /// #3307: the state folder reached through a link inside a stale search
    /// session: the session goes with its link, the drafts are settled where
    /// the link led, and the notice names that place.
    #[cfg(unix)]
    #[test]
    fn drafts_behind_a_removed_link_are_still_settled_and_named() {
        let fixture = DraftFixture::new();
        let temp = fixture.base.join("tmp");
        let session = temp.join(format!("{SEARCH_SESSION_PREFIX}old"));
        std::fs::create_dir_all(&session).unwrap();
        let link = session.join("profile-link");
        std::os::unix::fs::symlink(&fixture.state, &link).unwrap();
        write(&fixture.export(), "not a folder");
        let report = purge(&[], Some(&link), &temp, &fixture.documents);
        assert!(!session.exists(), "{report:?}");
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        let real = std::fs::canonicalize(&fixture.journal).unwrap();
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, real);
        assert!(kept_drafts_notice(&report, NOTICE_ALL)
            .unwrap()
            .contains(&real.display().to_string()));
    }

    /// #3307: pending input whose text equals the note (an Undo back to the
    /// saved text while an older save is in flight) is a newer intent than
    /// the file: it is exported, or kept, never dropped as saved.
    #[test]
    fn pending_input_equal_to_the_note_is_exported_not_dropped() {
        let fixture = DraftFixture::new();
        let pending = fixture.state.join("editor-drafts/k2.json");
        let text = serde_json::json!({
            "path": fixture.note, "base": "older", "text": "saved text", "pending_input": true
        })
        .to_string();
        write(&pending, &text);
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        assert_eq!(std::fs::read_to_string(&pending).unwrap(), text);
        assert!(report.kept_drafts.iter().any(|kept| kept.source == pending));
        std::fs::remove_file(fixture.export()).unwrap();
        let report = fixture.purge();
        let exported: BTreeSet<String> = report
            .exported_drafts
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(
            exported,
            BTreeSet::from(["only copy".to_owned(), "saved text".to_owned()]),
            "{report:?}"
        );
        assert!(!fixture.state.exists(), "{report:?}");
    }

    /// #3307: what an interrupted Windows journal write leaves beside the
    /// journal holds journal bytes: it is settled like a journal, so a
    /// normal uninstall still removes everything.
    #[test]
    fn interrupted_windows_journal_writes_are_settled_like_journals() {
        let fixture = DraftFixture::new();
        let prepared = fixture
            .state
            .join("editor-drafts/.okilum-save-0f1e.prepared");
        write(
            &prepared,
            &serde_json::json!({"path": fixture.note, "base": "saved text", "text": "prepared"})
                .to_string(),
        );
        let report = fixture.purge();
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert_eq!(report.exported_drafts.len(), 2, "{report:?}");
        assert!(!fixture.state.exists(), "{report:?}");
    }

    /// #3307: a newly created export folder whose entry cannot be flushed
    /// into its parent keeps every draft, not only the first: the failure
    /// is remembered although a second flush would work.
    #[test]
    fn a_new_export_folder_that_cannot_be_flushed_keeps_every_draft() {
        let fixture = DraftFixture::new();
        write(
            &fixture.state.join("editor-drafts/k2.json"),
            &serde_json::json!({"path": fixture.base.join("Notes/two.md"), "base": "", "text": "2"})
                .to_string(),
        );
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::FolderFlush)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        assert!(report.exported_drafts.is_empty(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 2, "{report:?}");
        assert!(report
            .kept_drafts
            .iter()
            .all(|kept| kept.reason.contains("injected folder flush failure")));
        assert!(fixture.journal.exists());
    }

    /// #3307: what is removed after the purge (macOS post-quit cleanup,
    /// Velopack's install folder) is no place for an export.
    #[test]
    fn exports_never_go_where_cleanup_removes_later() {
        let fixture = tempfile::tempdir().unwrap();
        let caches = fixture.path().join("Library/Caches/com.befeast.okilum");
        std::fs::create_dir_all(&caches).unwrap();
        let plan = Plan::remove_all(&[]);
        let export = caches.join("Documents").join(DRAFT_EXPORT_FOLDER);
        let refused = export_refused(&export, &plan, &[], std::slice::from_ref(&caches));
        assert!(refused.unwrap().contains("uninstall removes"));
        let elsewhere = fixture.path().join("Documents").join(DRAFT_EXPORT_FOLDER);
        assert_eq!(
            export_refused(&elsewhere, &plan, &[], std::slice::from_ref(&caches)),
            None
        );
    }

    /// #3307 / #3861: a later-removal target (e.g. a macOS Library/Caches
    /// folder) that appears during the vault/guard scans must be seen at the
    /// export refusal check, so the journal stays rather than exporting into a
    /// folder that post-quit cleanup will delete.
    #[test]
    fn exports_never_go_into_a_later_removal_target_created_during_guard_scan() {
        let fixture = DraftFixture::new();
        let caches_dir = fixture.base.join("Library/Caches");
        std::fs::create_dir_all(&caches_dir).unwrap();
        let later_target = caches_dir.join("com.befeast.okilum");
        let documents = later_target.join("Documents");
        let target_for_hook = later_target.clone();
        set_purge_hook(Some(Box::new(move |event, _| {
            if event == "guarded" {
                std::fs::create_dir_all(&target_for_hook).unwrap();
            }
        })));
        let plan = Plan::remove_all(std::slice::from_ref(&fixture.state));
        let report = purge_planned_with_after_purge(
            &plan,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &documents,
            || {
                std::fs::read_dir(&caches_dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.file_name().is_some_and(|name| {
                            name.to_string_lossy().starts_with("com.befeast.okilum")
                        })
                    })
                    .collect()
            },
        );
        set_purge_hook(None);
        fixture.assert_kept(&report, "uninstall removes");
    }

    #[test]
    fn the_kept_drafts_notice_names_its_folder_and_fits_its_bound() {
        let mut report = Report::default();
        for n in 0..30 {
            report.kept_drafts.push(KeptDraft {
                source: PathBuf::from(format!("/state/editor-drafts/{n}.json")),
                note: None,
                reason: "cannot parse the draft".into(),
            });
        }
        let all = kept_drafts_notice(&report, NOTICE_ALL).unwrap();
        assert!(all.starts_with("30 unsaved draft(s)"), "{all}");
        assert!(all.contains("kept in /state/editor-drafts:"), "{all}");
        assert!(
            all.contains("/29.json") && !all.contains("more in"),
            "{all}"
        );
        let bounded = kept_drafts_notice(&report, 300).unwrap();
        assert!(bounded.contains("kept in /state/editor-drafts:"));
        assert!(bounded.contains("/0.json") && !bounded.contains("/29.json"));
        assert!(bounded.contains("more in the same folder"), "{bounded}");
        let listed = bounded.matches(".json\n").count();
        assert!(bounded.contains(&format!("…and {} more", 30 - listed)));
        assert_eq!(kept_drafts_notice(&Report::default(), NOTICE_ALL), None);
        // An entry too long for the budget is counted, later ones still listed.
        report.kept_drafts.insert(
            0,
            KeptDraft {
                source: PathBuf::from(format!("/state/editor-drafts/{}.json", "x".repeat(400))),
                note: None,
                reason: "cannot parse the draft".into(),
            },
        );
        let bounded = kept_drafts_notice(&report, 300).unwrap();
        assert!(
            !bounded.contains("xxxx") && bounded.contains("/0.json"),
            "{bounded}"
        );
    }

    /// `mklink /J`: junctions need no privilege, unlike directory symlinks.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J {}", link.display());
        assert!(std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[cfg(windows)]
    fn is_link(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    }

    /// #3109 FIX FIRST: `%LOCALAPPDATA%` reached through a junction. The root
    /// and Sync's kept folders name the same NTFS folder through different
    /// spellings; the purge empties it around Sync either way.
    #[cfg(windows)]
    #[test]
    fn windows_junctioned_local_app_data_keeps_sync_identity() {
        let fixture = tempfile::tempdir().unwrap();
        let real = fixture.path().join("Local");
        let alias = fixture.path().join("LocalLink");
        let state = real.join("okilum");
        write(&state.join("Sync/config/cert.pem"), "certificate");
        write(&state.join("SyncDirect/direct.json"), "{}");
        junction(&alias, &real);
        let documents = fixture.path().join("Documents");
        for (root_base, keep_base) in [(&alias, &real), (&real, &alias)] {
            write(&state.join("settings.json"), "{}");
            write(&state.join("reader/index.bin"), "index");
            let root = root_base.join("okilum");
            let keep = vec![
                keep_base.join("Okilum").join("Sync"),
                keep_base.join("Okilum").join("SyncDirect"),
            ];
            let plan = Plan::keeping(std::slice::from_ref(&root), &keep).unwrap();
            let report = purge_planned(&plan, None, &documents, &documents);
            assert!(report.failed.is_empty(), "{report:?}");
            assert_eq!(report.kept_for_sync, vec![root.clone()], "{report:?}");
            assert!(!state.join("settings.json").exists(), "{report:?}");
            assert!(!state.join("reader").exists(), "{report:?}");
            assert_eq!(
                std::fs::read_to_string(state.join("Sync/config/cert.pem")).unwrap(),
                "certificate"
            );
            assert!(state.join("SyncDirect/direct.json").exists());
            assert!(is_link(&alias), "the junction itself stays");
        }
    }

    /// #3109 FIX FIRST: a state root that is itself a junction is never
    /// followed or emptied; an unrelated junctioned root loses only its link,
    /// and a junction inside an emptied root is removed as a link.
    #[cfg(windows)]
    #[test]
    fn windows_junctioned_roots_are_never_followed() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = fixture.path().join("Elsewhere");
        write(&outside.join("sentinel.pdf"), "not notes");
        let local = fixture.path().join("Local");
        std::fs::create_dir_all(&local).unwrap();
        let documents = fixture.path().join("Documents");
        let state = local.join("okilum");
        junction(&state, &outside);
        let keep = vec![
            local.join("Okilum").join("Sync"),
            local.join("Okilum").join("SyncDirect"),
        ];
        let plan = Plan::keeping(std::slice::from_ref(&state), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.kept_for_sync, vec![state.clone()]);
        assert!(report.removed.is_empty(), "{report:?}");
        assert!(outside.join("sentinel.pdf").exists(), "target untouched");
        assert!(is_link(&state));

        // Positive control: an unrelated junctioned root loses only its link.
        let cache = local.join("cache-okilum");
        junction(&cache, &outside);
        let plan = Plan::keeping(std::slice::from_ref(&cache), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.removed, vec![cache.clone()], "{report:?}");
        assert!(std::fs::symlink_metadata(&cache).is_err());
        assert!(
            outside.join("sentinel.pdf").exists(),
            "link removed, target kept"
        );

        // A junction inside a root emptied around Sync goes as a link.
        let real = fixture.path().join("Local2").join("okilum");
        write(&real.join("Sync/journal.json"), "{}");
        junction(&real.join("link"), &outside);
        let keep = vec![real.join("Sync")];
        let plan = Plan::keeping(std::slice::from_ref(&real), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(std::fs::symlink_metadata(real.join("link")).is_err());
        assert!(outside.join("sentinel.pdf").exists(), "target untouched");
        assert!(real.join("Sync/journal.json").exists());
    }

    /// #3109 FIX FIRST: a dangling junction on a root's way or on a kept path
    /// cannot be resolved, so the plan refuses and nothing is removed.
    #[cfg(windows)]
    #[test]
    fn windows_dangling_junction_refuses_the_plan() {
        let fixture = tempfile::tempdir().unwrap();
        let local = fixture.path().join("Local");
        let state = local.join("okilum");
        write(&state.join("settings.json"), "{}");
        let gone = fixture.path().join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        let broken = fixture.path().join("Broken");
        junction(&broken, &gone);
        std::fs::remove_dir(&gone).unwrap();
        let keep = vec![local.join("Okilum").join("Sync")];
        let roots = vec![state.clone(), broken.join("okilum")];
        assert!(Plan::keeping(&roots, &keep).is_err());
        std::fs::create_dir_all(&gone).unwrap();
        junction(&local.join("Okilum").join("Sync"), &gone);
        std::fs::remove_dir(&gone).unwrap();
        assert!(Plan::keeping(std::slice::from_ref(&state), &keep).is_err());
        assert!(
            state.join("settings.json").exists(),
            "planning changes nothing"
        );
    }

    #[test]
    fn purge_keeps_sync_identity_inside_a_config_root_that_shares_its_folder() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().join("Application Support");
        // The config root as `roots()` names it on macOS.
        let config = base.join("okilum");
        write(&config.join("reader-layout.json"), "{}");
        write(&config.join("profiles/brain.json"), "{}");
        write(&config.join("Sync/journal.json"), "{}");
        write(&config.join("Sync/config/cert.pem"), "certificate");
        write(&config.join("SyncDirect/journal.json"), "{}");
        let documents = fixture.path().join("Documents");
        // Sync's own spelling; on a case-insensitive volume the same folder.
        let spelled = if IGNORE_CASE { "Okilum" } else { "okilum" };
        let keep = vec![
            base.join(spelled).join("Sync"),
            base.join(spelled).join("SyncDirect"),
        ];
        let plan = Plan::keeping(std::slice::from_ref(&config), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(!config.join("reader-layout.json").exists());
        assert!(!config.join("profiles").exists());
        assert_eq!(
            std::fs::read_to_string(config.join("Sync/config/cert.pem")).unwrap(),
            "certificate"
        );
        assert!(config.join("Sync/journal.json").exists());
        assert!(config.join("SyncDirect/journal.json").exists());
        assert_eq!(report.kept_for_sync, vec![config.clone()]);
        assert!(report.failed.is_empty(), "{report:?}");
        // Positive control: without a kept path the root goes as before.
        let report = purge(std::slice::from_ref(&config), None, &documents, &documents);
        assert_eq!(report.removed, vec![config.clone()]);
        assert!(!config.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_root_is_never_followed_or_emptied() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = fixture.path().join("Elsewhere");
        write(&outside.join("sentinel.pdf"), "not notes");
        let base = fixture.path().join("Application Support");
        std::fs::create_dir_all(&base).unwrap();
        let config = base.join("okilum");
        std::os::unix::fs::symlink(&outside, &config).unwrap();
        // Sync never set up: the kept paths do not exist.
        let keep = vec![config.join("Sync"), config.join("SyncDirect")];
        let documents = fixture.path().join("Documents");
        let plan = Plan::keeping(std::slice::from_ref(&config), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.kept_for_sync, vec![config.clone()]);
        assert!(report.removed.is_empty(), "{report:?}");
        assert!(outside.join("sentinel.pdf").exists(), "target untouched");
        assert!(std::fs::symlink_metadata(&config)
            .unwrap()
            .file_type()
            .is_symlink());
        // Positive control: an unrelated symlinked root loses only its link.
        let cache = base.join("cache-okilum");
        std::os::unix::fs::symlink(&outside, &cache).unwrap();
        let plan = Plan::keeping(std::slice::from_ref(&cache), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.removed, vec![cache.clone()]);
        assert!(std::fs::symlink_metadata(&cache).is_err());
        assert!(
            outside.join("sentinel.pdf").exists(),
            "link removed, target kept"
        );
    }

    #[cfg(unix)]
    #[test]
    fn kept_paths_match_a_config_root_reached_through_a_symlinked_home() {
        let fixture = tempfile::tempdir().unwrap();
        let real = fixture.path().join("real-home");
        let alias = fixture.path().join("alias-home");
        let config = real.join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        write(&config.join("Sync/config/key.pem"), "key");
        write(&config.join("SyncDirect/journal.json"), "{}");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let documents = fixture.path().join("Documents");
        // Root through the alias, kept paths through the real home, and back.
        for (root_home, keep_home) in [(&alias, &real), (&real, &alias)] {
            let root = root_home.join("Application Support/okilum");
            write(&root.join("reader-layout.json"), "{}");
            let keep = vec![
                keep_home.join("Application Support/okilum/Sync"),
                keep_home.join("Application Support/okilum/SyncDirect"),
            ];
            let plan = Plan::keeping(std::slice::from_ref(&root), &keep).unwrap();
            let report = purge_planned(&plan, None, &documents, &documents);
            assert!(report.failed.is_empty(), "{report:?}");
            assert!(!config.join("reader-layout.json").exists());
            assert_eq!(
                std::fs::read_to_string(config.join("Sync/config/key.pem")).unwrap(),
                "key"
            );
            assert!(config.join("SyncDirect/journal.json").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_kept_symlink_into_another_root_keeps_that_root() {
        let fixture = tempfile::tempdir().unwrap();
        let config = fixture.path().join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        // XDG_CONFIG_HOME's okilum is another root; Sync links into it.
        let xdg = fixture.path().join("xdg/okilum");
        write(&xdg.join("config/key.pem"), "key");
        std::os::unix::fs::symlink(&xdg, config.join("Sync")).unwrap();
        let keep = vec![config.join("Sync"), config.join("SyncDirect")];
        let roots = vec![config.clone(), xdg.clone()];
        let documents = fixture.path().join("Documents");
        let plan = Plan::keeping(&roots, &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(!config.join("reader-layout.json").exists());
        assert!(std::fs::symlink_metadata(config.join("Sync"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(xdg.join("config/key.pem")).unwrap(),
            "key"
        );
        assert!(report.kept_for_sync.contains(&xdg), "{report:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_on_a_root_or_kept_path_refuses_the_plan() {
        let fixture = tempfile::tempdir().unwrap();
        let config = fixture.path().join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        let keep = vec![config.join("Sync")];
        // XDG_CONFIG_HOME is a dangling symlink: its okilum root is missing
        // but cannot be resolved either.
        let xdg = fixture.path().join("xdg");
        std::os::unix::fs::symlink(fixture.path().join("gone"), &xdg).unwrap();
        let roots = vec![config.clone(), xdg.join("okilum")];
        assert!(Plan::keeping(&roots, &keep).is_err());
        // A kept path that is a dangling symlink cannot be resolved either.
        std::os::unix::fs::symlink(fixture.path().join("gone"), config.join("Sync")).unwrap();
        assert!(Plan::keeping(std::slice::from_ref(&config), &keep).is_err());
        // Control: an ordinary missing root is fine.
        std::fs::remove_file(config.join("Sync")).unwrap();
        let missing = vec![config.clone(), fixture.path().join("absent/okilum")];
        assert!(Plan::keeping(&missing, &keep).is_ok());
        assert!(
            config.join("reader-layout.json").exists(),
            "planning changes nothing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_config_root_is_reported_not_silently_kept() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let config = fixture.path().join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        write(&config.join("Sync/journal.json"), "{}");
        let keep = vec![config.join("Sync")];
        let documents = fixture.path().join("Documents");
        let plan = Plan::keeping(std::slice::from_ref(&config), &keep).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&config).is_err();
        let report = purge_planned(&plan, None, &documents, &documents);
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A privileged runner can read anything; the report needs a real denial.
        if unreadable {
            assert!(
                report
                    .failed
                    .iter()
                    .any(|(path, _)| path.ends_with("okilum")),
                "{report:?}"
            );
            assert!(config.join("reader-layout.json").exists(), "fails safe");
        }
        assert!(config.join("Sync/journal.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_unresolvable_kept_path_refuses_the_plan() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let locked = fixture.path().join("locked");
        std::fs::create_dir_all(locked.join("inner")).unwrap();
        let config = fixture.path().join("okilum");
        write(&config.join("reader-layout.json"), "{}");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(locked.join("inner")).is_err();
        let planned = Plan::keeping(
            std::slice::from_ref(&config),
            &[locked.join("inner/Okilum/Sync")],
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A privileged runner can read anything; the refusal needs a real denial.
        if unreadable {
            assert!(planned.is_err(), "{planned:?}");
        }
        assert!(Plan::keeping(
            std::slice::from_ref(&config),
            &[PathBuf::from("relative/Sync")]
        )
        .is_err());
        assert!(
            config.join("reader-layout.json").exists(),
            "planning changes nothing"
        );
    }

    #[test]
    fn vault_containment_ignores_case_where_the_file_system_does() {
        let root = Path::new("/Users/u/AppData/Local/okilum");
        let vault = Path::new("/users/U/appdata/local/OKILUM/notes");
        assert!(inside(vault, root, true), "NTFS-style comparison");
        assert!(
            !inside(vault, root, false),
            "positive control: exact comparison differs"
        );
        assert!(!inside(
            Path::new("/Users/u/AppData/Local/okilum2/x"),
            root,
            true
        ));
        assert!(inside(root, root, true));
    }

    #[test]
    fn windows_verbatim_vault_roots_are_recognised() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path();
        write(
            &state.join("update-session.json"),
            r#"{"recent_roots":["\\\\?\\C:\\Users\\u\\Notes","\\\\?\\UNC\\nas\\share\\vault"]}"#,
        );
        write(
            &state.join("reader-ui.json"),
            r#"{"vaults":{"reader:/home/u/notes":{}}}"#,
        );
        assert_eq!(
            recorded_vaults(state),
            vec![
                PathBuf::from(r"C:\Users\u\Notes"),
                PathBuf::from(r"\\nas\share\vault"),
                PathBuf::from("/home/u/notes"),
            ]
        );
    }
}
