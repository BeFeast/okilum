//! Identify app-owned scratch storage independently of draft metadata or
//! document existence. A stale session can outlive either of those files.
use std::path::{Component, Path, PathBuf};

pub const ACTIVE: &str = "untitled";
pub const ARCHIVE: &str = "drafts-archive";
pub const METADATA: &str = "draft.json";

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
