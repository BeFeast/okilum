//! Root-specific last-document history for document-first opening (#338).
//! App-owned state, separate from notes and disposable indexes.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
};

/// An absolute `OKILUM_STATE_DIR` gives a QA instance its own state, instance
/// lock, drafts, diagnostics and presentation config, so it neither forwards to
/// nor shares files with the user's running Reader. Windows has no XDG override.
pub fn isolated_state_directory() -> Option<PathBuf> {
    isolated_from(std::env::var_os("OKILUM_STATE_DIR"))
}

fn isolated_from(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// App-owned Reader state location, outside any vault or index directory.
/// Tests use `TestSessionDirectory` instead.
#[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
pub fn state_directory() -> Result<PathBuf> {
    if let Some(directory) = isolated_state_directory() {
        return Ok(directory);
    }
    #[cfg(target_os = "macos")]
    let directory = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support/com.befeast.okilum"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let directory = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|base| base.join("okilum"))
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state/okilum"))
        });
    #[cfg(windows)]
    let directory = dirs::data_local_dir().map(|base| base.join("okilum"));
    directory
        .filter(|p| p.is_absolute())
        .context("No absolute Reader state directory is available")
}

/// How an opened vault or file goes into the history (#3208).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recording {
    /// `--no-history` / `OKILUM_NO_HISTORY=1`: not at all.
    Off,
    /// Remembered for its last note, never listed: nobody chose it as a vault.
    Unlisted,
    Listed,
}

/// `--no-history` switched recording off for this process (#3208).
static NO_HISTORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--no-history`: this process records no recent vaults or files (#3208).
pub fn disable_recording() {
    NO_HISTORY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Recording is off: `--no-history`, or `OKILUM_NO_HISTORY=1` (#3208). QA
/// scripts, fixtures and one-off opens leave the recent list as it was.
pub fn recording_disabled() -> bool {
    static FROM_ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_HISTORY.load(std::sync::atomic::Ordering::Relaxed)
        || *FROM_ENV.get_or_init(|| no_history_from(std::env::var_os("OKILUM_NO_HISTORY")))
}

fn no_history_from(value: Option<std::ffi::OsString>) -> bool {
    value.is_some_and(|value| {
        let value = value.to_string_lossy();
        let value = value.trim();
        !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
    })
}

/// Tests point Readers at a temporary state directory instead of the user's.
#[cfg(any(test, feature = "test-support"))]
pub struct TestSessionDirectory(pub PathBuf);
#[cfg(any(test, feature = "test-support"))]
impl gpui::Global for TestSessionDirectory {}

const SCHEMA: u32 = 1;
const MAX_BYTES: u64 = 1024 * 1024;
// File name kept from earlier builds so existing history survives an update.
const FILE: &str = "update-session.json";

#[derive(Debug)]
struct InvalidHistory;

/// Another writer of this process holds the history lock for a moment;
/// the caller retries rather than reporting it (#1325).
#[derive(Debug)]
pub struct Busy;
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reader state is busy; retry without losing the existing history")
    }
}
impl std::error::Error for Busy {}
impl std::fmt::Display for InvalidHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reading history is corrupt or unsupported")
    }
}
impl std::error::Error for InvalidHistory {}

fn validate_document(root: &Path, document: &str) -> Result<()> {
    if !root.is_absolute() {
        bail!("Reader root must be absolute");
    }
    if !Path::new(document)
        .components()
        .all(|p| matches!(p, Component::Normal(_)))
    {
        bail!("Reader document must be a relative path without traversal");
    }
    Ok(())
}

/// A file recently opened in any vault or on its own (#3434).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentDocument {
    pub root: PathBuf,
    pub path: String,
    pub at: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub single_file: bool,
}

/// Older builds stored extra restart fields in the same file; serde ignores them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReadingHistory {
    schema: u32,
    #[serde(default)]
    last_documents: BTreeMap<PathBuf, String>,
    #[serde(default)]
    quick_roots: std::collections::BTreeSet<PathBuf>,
    #[serde(default)]
    recent_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    hidden_roots: std::collections::BTreeSet<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    last_opened: BTreeMap<PathBuf, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_root: Option<PathBuf>,
    /// Files opened on their own, newest first, with when (#1528): Recent of
    /// a single-file window lists them across folders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quick_files: Vec<(PathBuf, u64)>,
    /// Files opened across all vaults and on their own, newest first (#3434).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_documents: Vec<RecentDocument>,
    /// Vaults that were on a network volume when last opened (#3208), so an
    /// unmounted share is named a network volume on the start screen.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    network_roots: std::collections::BTreeSet<PathBuf>,
}

/// The history keeps at most this many vaults (#3208); the next one drops
/// the oldest that is not the default vault.
const STORED_VAULTS: usize = 30;

/// Recent of single-file windows lists at most this many files.
const QUICK_FILES: usize = 40;

/// Cross-vault recent list keeps at most this many documents (#3434).
const RECENT_DOCUMENTS: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownVault {
    pub root: PathBuf,
    pub last_opened: Option<u64>,
    pub is_default: bool,
}

// Closing a descriptor alone does not release a Unix flock if a concurrent
// fork inherited its open file description. End the writer's critical section
// explicitly so a child waiting to exec cannot keep later history writes busy.
struct HistoryLock(fs::File);
impl Drop for HistoryLock {
    fn drop(&mut self) {
        if let Err(error) = self.0.unlock() {
            diagnostic_error!("Cannot release Reader history lock: {error}");
        }
    }
}

impl ReadingHistory {
    fn lock<'a>(directory: &Path, roots: impl Iterator<Item = &'a Path>) -> Result<HistoryLock> {
        let mut roots = roots.map(Path::to_path_buf).collect::<Vec<_>>();
        match Self::load(directory) {
            Ok(Some(previous)) => roots.extend(previous.last_documents.into_keys()),
            Ok(None) => {}
            Err(error) if error.is::<InvalidHistory>() => {}
            Err(error) => return Err(error),
        }
        Self::outside_notes(directory, roots.iter().map(PathBuf::as_path))?;
        fs::create_dir_all(directory)?;
        let path = directory.join("reader-session.lock");
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if !metadata.is_file() {
                bail!("Invalid Reader state lock");
            }
        }
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(path)?;
        lock.try_lock().map_err(|_| Busy)?;
        Ok(HistoryLock(lock))
    }
    fn outside_notes<'a>(directory: &Path, roots: impl Iterator<Item = &'a Path>) -> Result<()> {
        let ancestor = directory
            .ancestors()
            .find(|p| p.exists())
            .context("State path has no existing ancestor")?;
        let resolved = ancestor
            .canonicalize()?
            .join(directory.strip_prefix(ancestor)?);
        for root in roots {
            let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            if directory.starts_with(root) || resolved.starts_with(canonical) {
                bail!("Reader state must be outside canonical notes");
            }
        }
        Ok(())
    }
    fn persist(&self, directory: &Path) -> Result<()> {
        Self::outside_notes(directory, self.last_documents.keys().map(PathBuf::as_path))?;
        fs::create_dir_all(directory)?;
        let destination = directory.join(FILE);
        let temp = directory.join(format!(".reader-history-{}", uuid::Uuid::new_v4()));
        let result = (|| -> Result<()> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&temp)?;
            let bytes = serde_json::to_vec(self)?;
            if bytes.len() as u64 > MAX_BYTES {
                bail!("Reading history is too large");
            }
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temp, &destination)?;
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.context("Cannot save reading history")
    }
    fn load(directory: &Path) -> Result<Option<Self>> {
        let path = directory.join(FILE);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !metadata.is_file() {
            bail!("Invalid reading history file type");
        }
        if metadata.len() > MAX_BYTES {
            return Err(InvalidHistory.into());
        }
        let mut history: Self =
            serde_json::from_slice(&fs::read(path)?).map_err(|_| InvalidHistory)?;
        if history.schema != SCHEMA {
            return Err(InvalidHistory.into());
        }
        let scratch = crate::draft_storage::Storage::new(directory);
        history
            .last_documents
            .retain(|root, _| !scratch.contains(root));
        history.quick_roots.retain(|root| !scratch.contains(root));
        for (root, document) in &history.last_documents {
            validate_document(root, document).map_err(|_| InvalidHistory)?;
        }
        // Recency is a hint. A stray row must not invalidate otherwise usable
        // per-root documents or prevent opening a folder through the picker.
        history
            .recent_roots
            .retain(|root| history.last_documents.contains_key(root));
        history
            .hidden_roots
            .retain(|root| history.last_documents.contains_key(root));
        history
            .last_opened
            .retain(|root, _| history.last_documents.contains_key(root));
        history
            .quick_files
            .retain(|(file, _)| file.is_absolute() && !scratch.contains(file));
        history.recent_documents.retain(|doc| {
            !doc.path.is_empty()
                && validate_document(&doc.root, &doc.path).is_ok()
                && !scratch.contains(&doc.root.join(&doc.path))
        });
        history
            .network_roots
            .retain(|root| history.last_documents.contains_key(root));
        if history.default_root.as_ref().is_some_and(|root| {
            !history.last_documents.contains_key(root)
                || history.hidden_roots.contains(root)
                || history.quick_roots.contains(root)
        }) {
            history.default_root = None;
        }
        Ok(Some(history))
    }
    /// #338 supplies a validated, already published usable document, not a pending
    /// request or full-index completion. Callers surface I/O failures explicitly.
    #[cfg(any(test, feature = "test-support"))]
    pub fn record_usable_document(directory: &Path, root: &Path, document: &str) -> Result<()> {
        validate_document(root, document)?;
        if document.is_empty() {
            return Ok(());
        }
        Self::record_document_mode(directory, root, document, false)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn record_document_mode(
        directory: &Path,
        root: &Path,
        document: &str,
        single_file: bool,
    ) -> Result<()> {
        Self::record_document_opened(directory, root, document, single_file, None)
    }

    /// The session worker supplies a timestamp only on a usable vault opening,
    /// not on each note change or a candidate that never published.
    pub fn record_document_opened(
        directory: &Path,
        root: &Path,
        document: &str,
        single_file: bool,
        opened_at: Option<u64>,
    ) -> Result<()> {
        if crate::draft_storage::Storage::new(directory).contains(root) {
            return Ok(());
        }
        // #3208: a folder nobody chooses as a vault (a test fixture, a temp
        // or app-support folder) keeps its last note but is never listed or
        // reopened at startup from the user's own history.
        let recording = if recording_disabled() {
            Recording::Off
        } else if crate::reader_recent_vaults::users_history(directory)
            && crate::reader_recent_vaults::Places::current().unchosen(root)
        {
            Recording::Unlisted
        } else {
            Recording::Listed
        };
        Self::record_as(directory, root, document, single_file, opened_at, recording)
    }

    fn record_as(
        directory: &Path,
        root: &Path,
        document: &str,
        single_file: bool,
        opened_at: Option<u64>,
        recording: Recording,
    ) -> Result<()> {
        validate_document(root, document)?;
        match recording {
            Recording::Off => Ok(()),
            Recording::Unlisted => {
                Self::record_opened(directory, root, document, single_file, opened_at, true)
            }
            Recording::Listed => {
                Self::record_opened(directory, root, document, single_file, opened_at, false)
            }
        }
    }

    fn record_opened(
        directory: &Path,
        root: &Path,
        document: &str,
        single_file: bool,
        opened_at: Option<u64>,
        unchosen: bool,
    ) -> Result<()> {
        validate_document(root, document)?;
        let _lock = Self::lock(directory, std::iter::once(root))?;
        let mut state = Self::load(directory)?.unwrap_or(Self {
            schema: SCHEMA,
            last_documents: BTreeMap::new(),
            quick_roots: Default::default(),
            recent_roots: Vec::new(),
            hidden_roots: Default::default(),
            last_opened: Default::default(),
            default_root: None,
            quick_files: Vec::new(),
            recent_documents: Vec::new(),
            network_roots: Default::default(),
        });
        if unchosen {
            state.hidden_roots.insert(root.to_owned());
        } else {
            state.hidden_roots.remove(root);
        }
        // #3123: a root already recorded as a full vault stays one when a
        // file inside it is opened on its own; only folders never opened as
        // a vault become quick-viewer roots.
        let full_vault =
            state.last_documents.contains_key(root) && !state.quick_roots.contains(root);
        if single_file {
            if !document.is_empty() {
                let file = root.join(document);
                state
                    .quick_files
                    .retain(|(old, _)| old != &file && old.is_file());
                state.quick_files.insert(0, (file, crate::clock::now()));
                state.quick_files.truncate(QUICK_FILES);
            }
            if !full_vault {
                state.quick_roots.insert(root.to_owned());
            }
        } else {
            state.quick_roots.remove(root);
        }
        state
            .last_documents
            .insert(root.to_path_buf(), document.into());
        if !document.is_empty() {
            let at = opened_at.unwrap_or_else(crate::clock::now);
            state
                .recent_documents
                .retain(|old| !(old.root == root && old.path == document));
            state.recent_documents.insert(
                0,
                RecentDocument {
                    root: root.to_path_buf(),
                    path: document.into(),
                    at,
                    single_file,
                },
            );
            state.recent_documents.truncate(RECENT_DOCUMENTS);
        }
        state.recent_roots.retain(|old| old != root);
        state.recent_roots.insert(0, root.to_path_buf());
        if !single_file {
            if let Some(opened_at) = opened_at {
                let previous = state.last_opened.entry(root.to_path_buf()).or_default();
                *previous = (*previous).max(opened_at);
            }
            if crate::reader_recent_vaults::on_network_volume(root) {
                state.network_roots.insert(root.to_owned());
            } else {
                state.network_roots.remove(root);
            }
            state.drop_oldest_vaults(STORED_VAULTS);
        }
        state.persist(directory)
    }
    /// Files opened on their own, newest first, with when they were opened.
    pub fn quick_files(directory: &Path) -> Result<Vec<(PathBuf, u64)>> {
        Ok(Self::load(directory)?.map_or_else(Vec::new, |state| state.quick_files))
    }

    /// Files opened across all vaults and on their own, newest first (#3434).
    /// Falls back to legacy `quick_files` + per-vault `last_documents` when
    /// reading history written by an older build.
    pub fn recent_documents(directory: &Path) -> Result<Vec<RecentDocument>> {
        let Some(state) = Self::load(directory)? else {
            return Ok(Vec::new());
        };
        if !state.recent_documents.is_empty() {
            return Ok(state.recent_documents);
        }
        let mut docs = Vec::new();
        for (file, at) in &state.quick_files {
            if let (Some(parent), Some(name)) = (file.parent(), file.file_name()) {
                docs.push(RecentDocument {
                    root: parent.to_path_buf(),
                    path: name.to_string_lossy().into_owned(),
                    at: *at,
                    single_file: true,
                });
            }
        }
        for root in &state.recent_roots {
            if let Some(path) = state.last_documents.get(root) {
                if !path.is_empty() {
                    let at = state.last_opened.get(root).copied().unwrap_or(0);
                    docs.push(RecentDocument {
                        root: root.clone(),
                        path: path.clone(),
                        at,
                        single_file: state.quick_roots.contains(root),
                    });
                }
            }
        }
        docs.sort_by_key(|doc| std::cmp::Reverse(doc.at));
        docs.truncate(RECENT_DOCUMENTS);
        Ok(docs)
    }

    /// Older history has no ordering: only a single root can be restored without guessing.
    pub fn quick_document(directory: &Path, root: &Path) -> Result<Option<String>> {
        Ok(Self::load(directory)?.and_then(|state| {
            if state.quick_roots.contains(root) {
                state.last_documents.get(root).cloned()
            } else {
                None
            }
        }))
    }

    /// Keep at most `keep` vaults, newest first; the default vault is never
    /// dropped. Quick-viewer folders are not vaults and are not counted.
    fn drop_oldest_vaults(&mut self, keep: usize) {
        let vaults: Vec<PathBuf> = self
            .recent_roots
            .iter()
            .chain(self.last_documents.keys())
            .filter(|root| !self.quick_roots.contains(*root))
            .fold(Vec::new(), |mut seen, root| {
                if !seen.contains(root) {
                    seen.push(root.clone());
                }
                seen
            });
        let dropped: Vec<PathBuf> = vaults
            .into_iter()
            .filter(|root| self.default_root.as_ref() != Some(root))
            .skip(keep.saturating_sub(usize::from(self.default_root.is_some())))
            .collect();
        for root in dropped {
            self.forget(&root);
        }
    }

    fn forget(&mut self, root: &Path) {
        self.last_documents.remove(root);
        self.quick_roots.remove(root);
        self.hidden_roots.remove(root);
        self.last_opened.remove(root);
        self.network_roots.remove(root);
        if self.default_root.as_deref() == Some(root) {
            self.default_root = None;
        }
        self.recent_roots.retain(|old| old != root);
        self.recent_documents.retain(|doc| doc.root != root);
    }

    /// Vaults last seen on a network volume (#3208).
    pub fn network_roots(directory: &Path) -> Result<std::collections::BTreeSet<PathBuf>> {
        Ok(Self::load(directory)?.map_or_else(Default::default, |state| state.network_roots))
    }

    pub fn startup_roots(directory: &Path) -> Result<(Option<PathBuf>, Vec<PathBuf>)> {
        let Some(state) = Self::load(directory)? else {
            return Ok((None, Vec::new()));
        };
        let roots = state.listed_roots();
        let last = state
            .recent_roots
            .iter()
            .find(|root| !state.hidden_roots.contains(*root))
            .cloned()
            .or_else(|| (roots.len() == 1).then(|| roots[0].clone()));
        Ok((last, roots))
    }

    fn listed_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        for root in self.recent_roots.iter().chain(self.last_documents.keys()) {
            if !self.hidden_roots.contains(root) && !roots.contains(root) {
                roots.push(root.clone());
            }
        }
        roots
    }

    /// Known vaults, including paths that are temporarily absent/unmounted.
    /// Quick-viewer folders do not become vaults merely by opening one file.
    pub fn known_vault_roots(directory: &Path) -> Result<Vec<PathBuf>> {
        Ok(Self::known_vaults(directory)?
            .into_iter()
            .map(|vault| vault.root)
            .collect())
    }

    /// The user took this folder off the vault list.
    pub fn is_hidden(directory: &Path, root: &Path) -> bool {
        matches!(Self::load(directory), Ok(Some(state)) if state.hidden_roots.contains(root))
    }

    /// The current full vault leads the switcher even before a note records
    /// it in history. Keep an explicit removal from the list effective.
    pub(crate) fn switcher_roots(
        directory: &Path,
        current: Option<&Path>,
    ) -> Result<Vec<(PathBuf, bool)>> {
        let state = Self::load(directory)?;
        let mut roots = state.as_ref().map_or_else(Vec::new, Self::known_roots);
        if let Some(current) = current.filter(|root| {
            !state
                .as_ref()
                .is_some_and(|state| state.hidden_roots.contains(*root))
        }) {
            roots.retain(|root| root != current);
            roots.insert(0, current.to_path_buf());
        }
        Ok(roots
            .into_iter()
            .map(|root| {
                let network = state
                    .as_ref()
                    .is_some_and(|state| state.network_roots.contains(&root));
                (root, network)
            })
            .collect())
    }

    fn known_roots(&self) -> Vec<PathBuf> {
        self.listed_roots()
            .into_iter()
            .filter(|root| !self.quick_roots.contains(root))
            .collect()
    }

    pub fn known_vaults(directory: &Path) -> Result<Vec<KnownVault>> {
        let Some(state) = Self::load(directory)? else {
            return Ok(Vec::new());
        };
        Ok(state
            .known_roots()
            .into_iter()
            .map(|root| KnownVault {
                last_opened: state.last_opened.get(&root).copied(),
                is_default: state.default_root.as_ref() == Some(&root),
                root,
            })
            .collect())
    }

    pub fn default_vault(directory: &Path) -> Result<Option<PathBuf>> {
        Ok(Self::load(directory)?.and_then(|state| state.default_root))
    }

    pub fn set_default_vault(directory: &Path, root: Option<&Path>) -> Result<()> {
        let _lock = Self::lock(directory, std::iter::empty())?;
        let Some(mut state) = Self::load(directory)? else {
            if root.is_none() {
                return Ok(());
            }
            bail!("Open this vault successfully before making it the default");
        };
        if let Some(root) = root {
            if !state.listed_roots().iter().any(|known| known == root)
                || state.quick_roots.contains(root)
            {
                bail!("Choose a known full vault as the default");
            }
        }
        state.default_root = root.map(Path::to_path_buf);
        state.persist(directory)
    }

    /// Hide only the list entry; retain the folder and its last reading place.
    /// Publishing a usable document there again makes it recent/visible again.
    pub fn remove_from_list(directory: &Path, root: &Path) -> Result<()> {
        let _lock = Self::lock(directory, std::iter::empty())?;
        let Some(mut state) = Self::load(directory)? else {
            return Ok(());
        };
        if state.last_documents.contains_key(root) {
            state.hidden_roots.insert(root.to_owned());
            if state.default_root.as_deref() == Some(root) {
                state.default_root = None;
            }
            state.persist(directory)?;
        }
        Ok(())
    }

    /// Hide several entries at once (#3208): Clear list, and folders nobody
    /// chose as a vault. Like [`Self::remove_from_list`], each keeps its last
    /// reading place, and opening it again as a vault lists it again.
    pub fn hide_roots(directory: &Path, roots: &[PathBuf]) -> Result<()> {
        let _lock = Self::lock(directory, std::iter::empty())?;
        let Some(mut state) = Self::load(directory)? else {
            return Ok(());
        };
        let mut changed = false;
        for root in roots {
            if state.last_documents.contains_key(root) {
                changed |= state.hidden_roots.insert(root.clone());
            }
            if state.default_root.as_ref() == Some(root) {
                state.default_root = None;
                changed = true;
            }
        }
        if changed {
            state.persist(directory)?;
        }
        Ok(())
    }

    /// Undo of Remove on the start screen (#3208): list hidden entries again.
    pub fn unhide_roots(directory: &Path, roots: &[PathBuf]) -> Result<()> {
        let _lock = Self::lock(directory, std::iter::empty())?;
        let Some(mut state) = Self::load(directory)? else {
            return Ok(());
        };
        let mut changed = false;
        for root in roots {
            changed |= state.hidden_roots.remove(root);
        }
        if changed {
            state.persist(directory)?;
        }
        Ok(())
    }

    /// Remove a vault from the start screen's list and from restore (#1368).
    /// Its folder is not touched; opening it again adds it back.
    pub fn forget_root(directory: &Path, root: &Path) -> Result<()> {
        let _lock = Self::lock(directory, std::iter::empty())?;
        let Some(mut state) = Self::load(directory)? else {
            return Ok(());
        };
        state.forget(root);
        state.persist(directory)
    }

    /// Recover only invalid content, never permission/I/O errors or symlinks.
    /// The same lock as writers prevents archiving a concurrently repaired file.
    pub fn last_document_or_recover(
        directory: &Path,
        root: &Path,
    ) -> Result<(Option<String>, Option<String>)> {
        match Self::last_document(directory, root) {
            Ok(document) => return Ok((document, None)),
            Err(error) if error.is::<InvalidHistory>() => {}
            Err(error) => return Err(error),
        }
        // A disk that refuses the lock or the rename leaves the invalid file as
        // it is; the vault still opens, without its last document (#4232).
        let unsaved = |error: anyhow::Error| {
            if crate::storage_failure::report_once(&error) {
                diagnostic_error!("Invalid reading history stays in place: {error:#}");
                return Ok((None, None));
            }
            Err(error)
        };
        let _lock = match Self::lock(directory, std::iter::once(root)) {
            Ok(lock) => lock,
            Err(error) => return unsaved(error),
        };
        match Self::last_document(directory, root) {
            Ok(document) => Ok((document, None)),
            Err(error) if error.is::<InvalidHistory>() => {
                let name = format!("update-session.invalid-{}.json", uuid::Uuid::new_v4());
                if let Err(error) = fs::rename(directory.join(FILE), directory.join(&name))
                    .context("Cannot set aside invalid reading history")
                {
                    return unsaved(error);
                }
                // The rename has already preserved the file. A directory-sync
                // failure must not turn successful recovery into a failed open.
                #[cfg(unix)]
                if let Err(error) = fs::File::open(directory).and_then(|file| file.sync_all()) {
                    diagnostic_error!("Cannot sync recovered reading history directory: {error}");
                }
                Ok((
                    None,
                    Some(format!(
                        "Reading history could not be used and was saved as {name}."
                    )),
                ))
            }
            Err(error) => Err(error),
        }
    }

    /// A history hint, never a validated OpenIntent. #338 validates existence and
    /// eligibility in the existing Reader opener before choosing it.
    pub fn last_document(directory: &Path, root: &Path) -> Result<Option<String>> {
        Ok(Self::load(directory)?.and_then(|state| state.last_documents.get(root).cloned()))
    }
}

/// Resolve historical vault roots and canonicalize off the UI thread.
pub fn resolve_known_vault_roots(
    mut roots: Vec<PathBuf>,
    directory: Option<&Path>,
) -> Vec<PathBuf> {
    let state_dir = directory
        .map(Path::to_path_buf)
        .or_else(|| state_directory().ok());
    if let Some(directory) = state_dir.as_deref() {
        if let Ok(history) = ReadingHistory::known_vault_roots(directory) {
            for root in history {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
    }
    roots
        .into_iter()
        .map(|root| root.canonicalize().unwrap_or(root))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn stale_draft_entries_cannot_override_history_or_touch_draft_files() {
        use crate::draft_storage::{ACTIVE, METADATA};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("orchard");
        let missing = state.join(ACTIVE).join("missing");
        let live = state.join(ACTIVE).join("live");
        fs::create_dir_all(&missing).unwrap();
        fs::create_dir_all(&live).unwrap();
        fs::write(missing.join(METADATA), "{}").unwrap();
        fs::write(missing.join("attachment.txt"), "Keep attachment").unwrap();
        fs::write(live.join("Untitled.md"), "Keep draft").unwrap();
        ReadingHistory::record_opened(&state, &vault, "Harvest.md", false, None, false).unwrap();
        ReadingHistory::record_opened(&state, &missing, "Untitled.md", false, None, false).unwrap();
        // Last vault in a legacy snapshot, including a default set in error.
        let mut legacy: ReadingHistory =
            serde_json::from_slice(&fs::read(state.join(FILE)).unwrap()).unwrap();
        legacy.default_root = Some(missing.clone());
        legacy.persist(&state).unwrap();
        let previous = fs::read(state.join(FILE)).unwrap();

        ReadingHistory::record_document_mode(&state, &live, "Untitled.md", true).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(vault.clone()), vec![vault.clone()])
        );
        assert_eq!(ReadingHistory::default_vault(&state).unwrap(), None);
        let recent = ReadingHistory::recent_documents(&state).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].root, vault);
        assert!(ReadingHistory::quick_files(&state).unwrap().is_empty());
        assert_eq!(fs::read(state.join(FILE)).unwrap(), previous);
        assert_eq!(
            fs::read_to_string(missing.join("attachment.txt")).unwrap(),
            "Keep attachment"
        );
        assert!(missing.join(METADATA).is_file());
        assert!(!missing.join("Untitled.md").exists());
        assert_eq!(
            fs::read_to_string(live.join("Untitled.md")).unwrap(),
            "Keep draft"
        );
    }
    #[test]
    fn issue3208_no_history_environment_values() {
        for on in ["1", "true", "yes", " 1 "] {
            assert!(no_history_from(Some(on.into())), "{on:?}");
        }
        for off in ["", "0", "false", "FALSE", "  "] {
            assert!(!no_history_from(Some(off.into())), "{off:?}");
        }
        assert!(!no_history_from(None));
    }

    /// #3208: the history keeps the newest 30 vaults; the default vault stays
    /// even when it is the oldest, and quick-viewer folders do not count.
    #[test]
    fn issue3208_history_keeps_thirty_vaults_and_the_default() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let quick = fixture.path().join("quick");
        fs::create_dir(&quick).unwrap();
        ReadingHistory::record_document_mode(&state, &quick, "a.md", true).unwrap();
        let mut vaults = Vec::new();
        for index in 0..STORED_VAULTS + 3 {
            let root = fixture.path().join(format!("v{index:02}"));
            fs::create_dir(&root).unwrap();
            ReadingHistory::record_usable_document(&state, &root, "a.md").unwrap();
            if index == 0 {
                ReadingHistory::set_default_vault(&state, Some(root.as_path())).unwrap();
            }
            vaults.push(root);
        }
        let known = ReadingHistory::known_vault_roots(&state).unwrap();
        assert_eq!(known.len(), STORED_VAULTS);
        assert!(known.contains(&vaults[0]), "the default vault is kept");
        assert!(!known.contains(&vaults[1]) && !known.contains(&vaults[3]));
        assert!(
            known.contains(&vaults[4]),
            "the 29 newest besides the default"
        );
        assert_eq!(known[0], vaults[STORED_VAULTS + 2], "newest first");
        assert_eq!(
            ReadingHistory::quick_document(&state, &quick)
                .unwrap()
                .as_deref(),
            Some("a.md")
        );
    }

    /// #3208: with recording off nothing is written; control: the same call
    /// recording normally lists the vault.
    #[test]
    fn issue3208_no_history_records_nothing() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("Notes");
        fs::create_dir(&vault).unwrap();
        ReadingHistory::record_as(&state, &vault, "a.md", false, Some(1), Recording::Off).unwrap();
        ReadingHistory::record_as(&state, &vault, "", true, None, Recording::Off).unwrap();
        assert!(!state.join(FILE).exists(), "no history file at all");
        assert!(
            ReadingHistory::record_as(&state, &vault, "../x.md", false, None, Recording::Off)
                .is_err(),
            "invalid input is still refused"
        );
        ReadingHistory::record_as(&state, &vault, "a.md", false, Some(1), Recording::Listed)
            .unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap().1,
            std::slice::from_ref(&vault)
        );
    }

    #[test]
    fn isolated_state_directory_requires_an_absolute_path() {
        let absolute = std::env::temp_dir().join("okilum-qa-state");
        assert_eq!(
            isolated_from(Some(absolute.clone().into_os_string())),
            Some(absolute)
        );
        assert_eq!(isolated_from(Some("relative/state".into())), None);
        assert_eq!(isolated_from(Some("".into())), None);
        assert_eq!(isolated_from(None), None);
    }

    /// #3123: opening one file inside a known vault on its own does not
    /// demote the vault to a quick-viewer folder.
    #[test]
    fn a_single_file_open_inside_a_known_vault_keeps_it_a_vault() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("Cline");
        let quick = fixture.path().join("quick");
        for (folder, file) in [(&vault, "notes.md"), (&quick, "file.md")] {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join(file), "# Note").unwrap();
        }
        ReadingHistory::record_document_opened(&state, &vault, "start.md", false, Some(100))
            .unwrap();
        ReadingHistory::record_document_mode(&state, &vault, "notes.md", true).unwrap();
        ReadingHistory::record_document_mode(&state, &quick, "file.md", true).unwrap();
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            std::slice::from_ref(&vault)
        );
        assert_eq!(
            ReadingHistory::known_vaults(&state).unwrap()[0].last_opened,
            Some(100)
        );
        assert_eq!(
            ReadingHistory::quick_document(&state, &vault).unwrap(),
            None
        );
        assert_eq!(
            ReadingHistory::quick_files(&state)
                .unwrap()
                .iter()
                .map(|(file, _)| file.clone())
                .collect::<Vec<_>>(),
            [quick.join("file.md"), vault.join("notes.md")],
            "the file is still in the quick-file history"
        );
        // Control: a quick-viewer folder later opened as a vault is promoted.
        ReadingHistory::record_document_mode(&state, &quick, "file.md", false).unwrap();
        ReadingHistory::record_document_mode(&state, &quick, "file.md", true).unwrap();
        assert!(ReadingHistory::known_vault_roots(&state)
            .unwrap()
            .contains(&quick));
    }

    #[test]
    fn known_vaults_keep_unmounted_paths_but_not_quick_viewer_folders() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let available = fixture.path().join("vault");
        let missing = fixture.path().join("unmounted");
        let quick = fixture.path().join("quick");
        fs::create_dir(&available).unwrap();
        ReadingHistory::record_document_mode(&state, &available, "note.md", false).unwrap();
        ReadingHistory::record_document_mode(&state, &missing, "offline.md", false).unwrap();
        ReadingHistory::record_document_mode(&state, &quick, "file.md", true).unwrap();
        let before = fs::read(state.join(FILE)).unwrap();
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            [missing.clone(), available]
        );
        assert!(!missing.exists(), "the absent mount is not created");
        assert_eq!(
            fs::read(state.join(FILE)).unwrap(),
            before,
            "listing is read-only"
        );
        assert!(
            !serde_json::from_slice::<serde_json::Value>(&before)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("hidden_roots"),
            "ordinary history serialization is unchanged"
        );
    }

    #[test]
    fn removing_a_known_vault_preserves_bytes_and_reading_place_and_reopen_readds_it() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("vault");
        let other = fixture.path().join("other");
        fs::create_dir(&vault).unwrap();
        let bytes = b"# Synthetic note\r\n\xff\0";
        fs::write(vault.join("note.md"), bytes).unwrap();
        ReadingHistory::record_usable_document(&state, &other, "other.md").unwrap();
        ReadingHistory::record_usable_document(&state, &vault, "note.md").unwrap();
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            [vault.clone(), other.clone()]
        );
        ReadingHistory::remove_from_list(&state, &vault).unwrap();
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            std::slice::from_ref(&other)
        );
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(other.clone()), vec![other])
        );
        assert_eq!(
            ReadingHistory::last_document(&state, &vault)
                .unwrap()
                .as_deref(),
            Some("note.md")
        );
        assert_eq!(fs::read(vault.join("note.md")).unwrap(), bytes);
        assert_eq!(
            fs::read_dir(&vault).unwrap().count(),
            1,
            "no sidecars or directory operations"
        );
        // The durable suppression survives a load; using the vault again re-adds it.
        ReadingHistory::remove_from_list(&state, &vault).unwrap();
        ReadingHistory::record_usable_document(&state, &vault, "note.md").unwrap();
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap().first(),
            Some(&vault)
        );
        assert_eq!(fs::read(vault.join("note.md")).unwrap(), bytes);
    }

    #[test]
    fn changing_invalid_or_busy_history_preserves_the_list_and_default() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("vault");
        ReadingHistory::record_usable_document(&state, &vault, "note.md").unwrap();
        let before = fs::read(state.join(FILE)).unwrap();
        let lock = ReadingHistory::lock(&state, std::iter::empty()).unwrap();
        assert!(ReadingHistory::remove_from_list(&state, &vault)
            .unwrap_err()
            .is::<Busy>());
        assert!(ReadingHistory::set_default_vault(&state, Some(&vault))
            .unwrap_err()
            .is::<Busy>());
        assert_eq!(fs::read(state.join(FILE)).unwrap(), before);
        drop(lock);
        fs::write(state.join(FILE), b"invalid JSON").unwrap();
        assert!(ReadingHistory::remove_from_list(&state, &vault).is_err());
        assert!(ReadingHistory::set_default_vault(&state, Some(&vault)).is_err());
        assert_eq!(fs::read(state.join(FILE)).unwrap(), b"invalid JSON");
    }

    /// #1528: Recent of a single-file window lists every file opened on its
    /// own, across folders, newest first, once each; vault notes are not
    /// listed and a file gone from disk drops out at the next recording.
    #[test]
    fn single_files_are_listed_across_folders_newest_first() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let (a, b, vault) = (
            fixture.path().join("a"),
            fixture.path().join("b"),
            fixture.path().join("vault"),
        );
        for (folder, file) in [(&a, "one.md"), (&a, "two.md"), (&b, "three.md")] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join(file), "# x\n").unwrap();
        }
        ReadingHistory::record_document_mode(&state, &a, "one.md", true).unwrap();
        ReadingHistory::record_document_mode(&state, &b, "three.md", true).unwrap();
        ReadingHistory::record_document_mode(&state, &vault, "note.md", false).unwrap();
        ReadingHistory::record_document_mode(&state, &a, "two.md", true).unwrap();
        ReadingHistory::record_document_mode(&state, &a, "one.md", true).unwrap();
        let files = |state: &Path| -> Vec<PathBuf> {
            ReadingHistory::quick_files(state)
                .unwrap()
                .into_iter()
                .map(|(file, _)| file)
                .collect()
        };
        assert_eq!(
            files(&state),
            [a.join("one.md"), a.join("two.md"), b.join("three.md")],
            "two files of one folder both stay listed"
        );
        fs::remove_file(b.join("three.md")).unwrap();
        ReadingHistory::record_document_mode(&state, &a, "two.md", true).unwrap();
        assert_eq!(files(&state), [a.join("two.md"), a.join("one.md")]);
        assert_eq!(
            ReadingHistory::quick_document(&state, &a)
                .unwrap()
                .as_deref(),
            Some("two.md"),
            "per-folder restore is unchanged"
        );
    }

    #[test]
    fn vault_settings_preserve_legacy_dates_and_only_record_successful_openings() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let legacy = fixture.path().join("legacy");
        let opened = fixture.path().join("opened");
        ReadingHistory::record_document_mode(&state, &legacy, "old.md", false).unwrap();
        ReadingHistory::record_document_opened(&state, &opened, "first.md", false, Some(100))
            .unwrap();
        ReadingHistory::record_document_mode(&state, &opened, "second.md", false).unwrap();
        let rows = ReadingHistory::known_vaults(&state).unwrap();
        assert_eq!(
            rows[0].last_opened,
            Some(100),
            "note navigation is not another opening"
        );
        assert_eq!(
            rows[1].last_opened, None,
            "legacy records have no invented timestamp"
        );
        ReadingHistory::record_document_opened(&state, &opened, "second.md", false, Some(200))
            .unwrap();
        assert_eq!(
            ReadingHistory::known_vaults(&state).unwrap()[0].last_opened,
            Some(200)
        );
        assert!(!opened.exists(), "history recording never creates a vault");
    }

    #[test]
    fn default_vault_roundtrips_and_removal_clears_only_the_preference_and_list_entry() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let offline = fixture.path().join("unmounted");
        let quick = fixture.path().join("quick");
        ReadingHistory::record_document_mode(&state, &offline, "note.md", false).unwrap();
        ReadingHistory::record_document_mode(&state, &quick, "file.md", true).unwrap();
        ReadingHistory::set_default_vault(&state, Some(&offline)).unwrap();
        assert_eq!(
            ReadingHistory::default_vault(&state).unwrap(),
            Some(offline.clone())
        );
        assert!(ReadingHistory::known_vaults(&state).unwrap()[0].is_default);
        let before = fs::read(state.join(FILE)).unwrap();
        for invalid in [&quick, &fixture.path().join("unknown")] {
            assert!(ReadingHistory::set_default_vault(&state, Some(invalid)).is_err());
            assert_eq!(fs::read(state.join(FILE)).unwrap(), before);
        }
        ReadingHistory::remove_from_list(&state, &offline).unwrap();
        assert_eq!(ReadingHistory::default_vault(&state).unwrap(), None);
        assert!(ReadingHistory::known_vaults(&state).unwrap().is_empty());
        assert_eq!(
            ReadingHistory::last_document(&state, &offline)
                .unwrap()
                .as_deref(),
            Some("note.md")
        );
        assert!(
            !offline.exists(),
            "an unmounted default is retained until explicit removal, never created"
        );
        ReadingHistory::record_document_mode(&state, &offline, "note.md", false).unwrap();
        assert!(
            !ReadingHistory::known_vaults(&state).unwrap()[0].is_default,
            "reopening does not silently restore a removed preference"
        );
    }

    #[test]
    fn forgetting_a_vault_keeps_the_others_and_its_folder() {
        // #1368: the start screen removes a vault from the list.
        let f =
            Fixture(std::env::temp_dir().join(format!("okilum-forget-{}", uuid::Uuid::new_v4())));
        let state = f.0.join("state");
        let one = f.0.join("one");
        let two = f.0.join("two");
        for root in [&one, &two] {
            fs::create_dir_all(root).unwrap();
        }
        ReadingHistory::record_usable_document(&state, &one, "a.md").unwrap();
        ReadingHistory::record_document_mode(&state, &two, "b.md", true).unwrap();
        ReadingHistory::forget_root(&state, &two).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(one.clone()), vec![one.clone()])
        );
        assert_eq!(ReadingHistory::last_document(&state, &two).unwrap(), None);
        assert_eq!(ReadingHistory::quick_document(&state, &two).unwrap(), None);
        assert!(two.is_dir(), "the folder itself is left alone");
        // A vault that is not listed, or no history at all, is not an error.
        ReadingHistory::forget_root(&state, &two).unwrap();
        ReadingHistory::forget_root(&f.0.join("empty-state"), &one).unwrap();
    }

    #[test]
    fn history_roundtrip_refuses_notes_and_reads_older_files() {
        let f =
            Fixture(std::env::temp_dir().join(format!("okilum-history-{}", uuid::Uuid::new_v4())));
        let vault = f.0.join("vault");
        let state = f.0.join("state");
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::write(vault.join("Заметка.md"), b"# Exact bytes\r\n").unwrap();
        // A file written by an earlier build with restart fields still loads.
        let legacy = serde_json::json!({
            "schema": 1,
            "readers": [],
            "pending_restart": false,
            "last_documents": { vault.to_str().unwrap(): "Заметка.md" },
        });
        fs::write(state.join(FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(
            ReadingHistory::last_document(&state, &vault)
                .unwrap()
                .as_deref(),
            Some("Заметка.md")
        );
        ReadingHistory::record_usable_document(&state, &vault, "next.md").unwrap();
        assert_eq!(
            ReadingHistory::last_document(&state, &vault)
                .unwrap()
                .as_deref(),
            Some("next.md")
        );
        assert!(ReadingHistory::record_usable_document(&state, &vault, "../out.md").is_err());
        assert!(ReadingHistory::record_usable_document(&vault, &vault, "a.md").is_err());
        assert_eq!(
            fs::read(vault.join("Заметка.md")).unwrap(),
            b"# Exact bytes\r\n"
        );
        fs::write(state.join(FILE), b"{\"schema\":2}").unwrap();
        assert!(ReadingHistory::last_document(&state, &vault).is_err());
    }
    #[test]
    fn startup_tracks_last_published_root_without_guessing_legacy_order() {
        let f = Fixture(
            std::env::temp_dir().join(format!("okilum-startup-history-{}", uuid::Uuid::new_v4())),
        );
        let state = f.0.join("state");
        let a = f.0.join("a");
        let b = f.0.join("b");
        fs::create_dir_all(&state).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (None, vec![])
        );
        let legacy =
            serde_json::json!({"schema": 1, "last_documents": {a.to_str().unwrap(): "a.md"}});
        fs::write(state.join(FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(a.clone()), vec![a.clone()])
        );
        let mut legacy = legacy;
        legacy["last_documents"][b.to_str().unwrap()] = "b.md".into();
        fs::write(state.join(FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (None, vec![a.clone(), b.clone()])
        );
        ReadingHistory::record_usable_document(&state, &b, "latest.md").unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(b.clone()), vec![b.clone(), a.clone()])
        );
        ReadingHistory::record_usable_document(&state, &a, "next.md").unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(a.clone()), vec![a, b.clone()])
        );
        assert_eq!(
            ReadingHistory::last_document(&state, &b)
                .unwrap()
                .as_deref(),
            Some("latest.md")
        );
    }

    #[test]
    fn stray_recency_row_does_not_block_valid_document_history() {
        let f = Fixture(
            std::env::temp_dir().join(format!("okilum-history-stray-{}", uuid::Uuid::new_v4())),
        );
        let state = f.0.join("state");
        let root = f.0.join("vault");
        fs::create_dir_all(&state).unwrap();
        let data = serde_json::json!({
            "schema": 1,
            "last_documents": { root.to_str().unwrap(): "last.md" },
            "recent_roots": [f.0.join("stray"), root.clone()]
        });
        fs::write(state.join(FILE), serde_json::to_vec(&data).unwrap()).unwrap();
        assert_eq!(
            ReadingHistory::last_document(&state, &root)
                .unwrap()
                .as_deref(),
            Some("last.md")
        );
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (Some(root.clone()), vec![root])
        );
    }

    #[test]
    fn invalid_history_is_preserved_once_and_can_be_replaced() {
        for bytes in [
            b"not json".as_slice(),
            b"{\"schema\":999}",
            b"{\"schema\":1,\"last_documents\":{\"relative\":\"../escape.md\"}}",
        ] {
            let f = Fixture(
                std::env::temp_dir().join(format!("okilum-recover-{}", uuid::Uuid::new_v4())),
            );
            let state = f.0.join("state");
            let root = f.0.join("vault");
            fs::create_dir_all(&state).unwrap();
            fs::create_dir_all(&root).unwrap();
            fs::write(state.join(FILE), bytes).unwrap();
            // A writer that arrives before recovery must refuse, not overwrite.
            assert!(ReadingHistory::record_usable_document(&state, &root, "new.md").is_err());
            assert_eq!(fs::read(state.join(FILE)).unwrap(), bytes);
            let (document, notice) =
                ReadingHistory::last_document_or_recover(&state, &root).unwrap();
            assert!(document.is_none());
            assert!(notice.unwrap().contains("saved as update-session.invalid-"));
            assert!(!state.join(FILE).exists());
            let backups = || {
                fs::read_dir(&state)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| {
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("update-session.invalid-")
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(backups().len(), 1);
            assert_eq!(fs::read(&backups()[0]).unwrap(), bytes);
            assert_eq!(
                ReadingHistory::last_document_or_recover(&state, &root).unwrap(),
                (None, None)
            );
            ReadingHistory::record_usable_document(&state, &root, "first.md").unwrap();
            assert_eq!(
                ReadingHistory::last_document(&state, &root)
                    .unwrap()
                    .as_deref(),
                Some("first.md")
            );
            assert_eq!(backups().len(), 1);
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        }
    }

    #[test]
    fn recovery_respects_writer_lock_and_vault_boundary() {
        let f = Fixture(
            std::env::temp_dir().join(format!("okilum-recovery-lock-{}", uuid::Uuid::new_v4())),
        );
        let state = f.0.join("state");
        let root = f.0.join("vault");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(state.join(FILE), b"broken").unwrap();
        let lock = ReadingHistory::lock(&state, std::iter::once(root.as_path())).unwrap();
        assert!(ReadingHistory::last_document_or_recover(&state, &root).is_err());
        assert_eq!(fs::read(state.join(FILE)).unwrap(), b"broken");
        drop(lock);
        fs::write(root.join(FILE), b"broken").unwrap();
        assert!(ReadingHistory::last_document_or_recover(&root, &root).is_err());
        assert_eq!(fs::read(root.join(FILE)).unwrap(), b"broken");
    }

    #[cfg(unix)]
    #[test]
    fn completed_writer_releases_lock_even_with_an_inherited_descriptor() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("vault");
        fs::create_dir_all(&vault).unwrap();
        ReadingHistory::record_usable_document(&state, &vault, "first.md").unwrap();
        let before = fs::read(state.join(FILE)).unwrap();
        let writer = ReadingHistory::lock(&state, std::iter::once(vault.as_path())).unwrap();
        // dup and fork share the same open file description on Unix. Holding
        // this descriptor models a child paused between fork and exec.
        let inherited = writer.0.try_clone().unwrap();
        let busy = ReadingHistory::record_usable_document(&state, &vault, "second.md").unwrap_err();
        assert!(
            busy.is::<Busy>(),
            "positive control: the writer excludes another writer"
        );
        assert_eq!(fs::read(state.join(FILE)).unwrap(), before);
        drop(writer);
        ReadingHistory::record_usable_document(&state, &vault, "second.md").unwrap();
        assert_eq!(
            ReadingHistory::last_document(&state, &vault)
                .unwrap()
                .as_deref(),
            Some("second.md")
        );
        drop(inherited);
    }

    #[test]
    fn busy_lock_preserves_last_document() {
        let f =
            Fixture(std::env::temp_dir().join(format!("okilum-history-{}", uuid::Uuid::new_v4())));
        let vault = f.0.join("vault");
        let state = f.0.join("state");
        fs::create_dir_all(&vault).unwrap();
        ReadingHistory::record_usable_document(&state, &vault, "first.md").unwrap();
        let before = fs::read(state.join(FILE)).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(state.join("reader-session.lock"))
            .unwrap();
        lock.lock().unwrap();
        assert!(ReadingHistory::record_usable_document(&state, &vault, "second.md").is_err());
        assert_eq!(fs::read(state.join(FILE)).unwrap(), before);
        lock.unlock().unwrap();
        ReadingHistory::record_usable_document(&state, &vault, "second.md").unwrap();
        assert_eq!(
            ReadingHistory::last_document(&state, &vault)
                .unwrap()
                .as_deref(),
            Some("second.md")
        );
    }

    /// #3208: a folder nobody chose as a vault is recorded for its last note
    /// but never listed and never reopened at startup; opening it again does
    /// not bring it back. Clear list hides every entry the same way.
    #[test]
    fn issue3208_unchosen_folders_stay_off_the_list_and_clear_hides_all() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("Notes");
        let qa = fixture.path().join("fixture-a");
        for folder in [&vault, &qa] {
            fs::create_dir(folder).unwrap();
        }
        ReadingHistory::record_opened(&state, &vault, "a.md", false, Some(1), false).unwrap();
        ReadingHistory::record_opened(&state, &qa, "a.md", false, Some(2), true).unwrap();
        ReadingHistory::record_opened(&state, &qa, "b.md", false, Some(3), true).unwrap();
        let (last, listed) = ReadingHistory::startup_roots(&state).unwrap();
        assert_eq!(listed, std::slice::from_ref(&vault));
        assert_eq!(
            last.as_ref(),
            Some(&vault),
            "the fixture never reopens at startup"
        );
        assert_eq!(
            ReadingHistory::last_document(&state, &qa)
                .unwrap()
                .as_deref(),
            Some("b.md"),
            "its last note is kept"
        );
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            std::slice::from_ref(&vault)
        );
        // Control: the same folder recorded as chosen is listed again.
        ReadingHistory::record_opened(&state, &qa, "b.md", false, Some(4), false).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap().1,
            [qa.clone(), vault.clone()]
        );

        // Clear list: nothing is listed or restored, the default goes too,
        // and the reading places stay.
        ReadingHistory::set_default_vault(&state, Some(vault.as_path())).unwrap();
        ReadingHistory::hide_roots(&state, &[qa.clone(), vault.clone()]).unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap(),
            (None, Vec::new())
        );
        assert_eq!(ReadingHistory::default_vault(&state).unwrap(), None);
        assert_eq!(
            ReadingHistory::last_document(&state, &vault)
                .unwrap()
                .as_deref(),
            Some("a.md")
        );
        // Opening a vault again after Clear list lists it again.
        ReadingHistory::record_usable_document(&state, &vault, "a.md").unwrap();
        assert_eq!(
            ReadingHistory::startup_roots(&state).unwrap().1,
            std::slice::from_ref(&vault)
        );
    }
}
