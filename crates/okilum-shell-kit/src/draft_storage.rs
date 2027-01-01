//! Identify app-owned scratch storage independently of draft metadata or
//! document existence. A stale session can outlive either of those files.
use crate::draft_title::is_document_name;
use std::path::{Component, Path, PathBuf};

pub const ACTIVE: &str = "untitled";
pub const ARCHIVE: &str = "drafts-archive";
pub const METADATA: &str = "draft.json";

pub fn drafts_directory(session: &Path) -> PathBuf {
    session.join(ACTIVE)
}

/// The draft folder `root` is, when it is one: a direct child of this
/// session's drafts directory. Both sides are compared canonically.
pub fn draft_folder(session: &Path, root: &Path) -> Option<PathBuf> {
    let parent = drafts_directory(session).canonicalize().ok()?;
    let root = root.canonicalize().ok()?;
    (root.parent() == Some(parent.as_path())).then_some(root)
}

/// Find the active draft whose authoritative document is selected.
pub fn current_draft_folder(
    session: &Path,
    root: &Path,
    selected_file: &str,
    authoritative_document_name: impl FnOnce(&Path) -> Option<String>,
) -> Option<PathBuf> {
    if !is_document_name(selected_file) {
        return None;
    }
    let folder = draft_folder(session, root)?;
    (authoritative_document_name(&folder).as_deref() == Some(selected_file)).then_some(folder)
}

/// Use the selected file's parent, or the vault root if no file is selected.
pub fn document_folder(root: &Path, selected_file: &str) -> Option<PathBuf> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let folder = if selected_file.is_empty() {
        root.to_path_buf()
    } else {
        root.join(selected_file).parent()?.to_path_buf()
    };
    folder.is_dir().then_some(folder)
}

/// The starting directory for Save As. Read the home directory only if the
/// draft's origin is unavailable.
pub fn save_directory(origin: Option<PathBuf>, home: impl FnOnce() -> Option<PathBuf>) -> PathBuf {
    origin
        .or_else(|| {
            home().map(|home| {
                let documents = home.join("Documents");
                if documents.is_dir() {
                    documents
                } else {
                    home
                }
            })
        })
        .unwrap_or_else(std::env::temp_dir)
}

/// Reserve before creating the draft so a removed or trashed draft's number
/// cannot be reused, even if it is later restored. A failed create can leave
/// a gap. The separate lock serializes reservations across windows/processes.
pub fn reserve_number(session: &Path) -> anyhow::Result<u64> {
    use std::io::Write as _;

    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(session.join("untitled-number.lock"))?;
    lock.lock()?;
    let counter = session.join("untitled-number");
    let previous: u64 = match std::fs::read_to_string(&counter) {
        Ok(value) => value.trim().parse()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    let number = previous
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("Scratch draft numbers exhausted"))?;
    let mut next = tempfile::NamedTempFile::new_in(session)?;
    writeln!(next, "{number}")?;
    next.as_file().sync_all()?;
    next.persist(counter)?;
    #[cfg(unix)]
    std::fs::File::open(session)?.sync_all()?;
    Ok(number)
}

pub struct Storage<'a> {
    session: &'a Path,
    canonical_session: Option<PathBuf>,
}

impl<'a> Storage<'a> {
    pub fn new(session: &'a Path) -> Self {
        Self {
            session,
            canonical_session: session.canonicalize().ok().filter(|path| path != session),
        }
    }

    /// Match the stored path and the canonical session prefix used by opened
    /// Readers (for example, macOS's /private prefix). Never resolve the saved
    /// candidate itself: even a vanished path must be filtered.
    pub fn contains(&self, path: &Path) -> bool {
        let matches = |session: &Path| {
            let Ok(relative) = path.strip_prefix(session) else {
                return false;
            };
            let mut parts = relative.components();
            parts.next().is_some_and(|part| {
                part == Component::Normal(ACTIVE.as_ref())
                    || part == Component::Normal(ARCHIVE.as_ref())
            }) && parts.all(|part| matches!(part, Component::Normal(_)))
        };
        matches(self.session) || self.canonical_session.as_deref().is_some_and(matches)
    }
}

/// One unsaved draft, as Recent lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub file: PathBuf,
    pub label: String,
    pub default_label: String,
    pub modified: u64,
}
