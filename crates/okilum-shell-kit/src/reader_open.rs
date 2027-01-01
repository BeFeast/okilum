//! Open targets and vault-window reuse policy, independent of live Readers.
use crate::reader_history::ReadingHistory;
use std::path::{Path, PathBuf};

/// Start with the open roots, then append vaults from the reading history.
/// Preserve the order and the original path when canonicalization fails.
pub fn known_roots(mut roots: Vec<PathBuf>, directory: Option<&Path>) -> Vec<PathBuf> {
    if let Some(directory) = directory {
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

/// Represent a standalone file in its parent folder, with a UTF-8 note name.
pub fn single_file_target(file: &Path) -> Option<(PathBuf, String)> {
    Some((
        file.parent()?.to_path_buf(),
        file.file_name()?.to_str()?.into(),
    ))
}

/// In ascending order. Registration order breaks ties between windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReuseRank {
    Other,
    LastFocused,
    Active,
    ShowingNote,
}

pub enum ReuseTarget<'a> {
    Vault {
        root: &'a Path,
        note: Option<&'a str>,
    },
    File(PathBuf),
}

impl<'a> ReuseTarget<'a> {
    pub fn new(
        vault: Option<&'a Path>,
        note: Option<&'a str>,
        single_file: bool,
        prefer_quick_viewer: bool,
    ) -> Option<Self> {
        let root = vault?;
        if single_file {
            if prefer_quick_viewer {
                return None;
            }
            Some(Self::File(root.join(note?)))
        } else {
            Some(Self::Vault { root, note })
        }
    }

    /// Match an open full-vault window and compute the note relative to it.
    pub fn match_window(
        &self,
        root: &Path,
        shown_note: &str,
        active: bool,
        last_focused: bool,
    ) -> Option<(ReuseRank, Option<String>)> {
        let note = match self {
            Self::Vault { root: target, note } if *target == root => note.map(str::to_owned),
            Self::Vault { .. } => return None,
            Self::File(file) => Some(okilum_core::vault::note_path(file.strip_prefix(root).ok()?)),
        };
        let rank = if note.as_deref() == Some(shown_note) {
            ReuseRank::ShowingNote
        } else if active {
            ReuseRank::Active
        } else if last_focused {
            ReuseRank::LastFocused
        } else {
            ReuseRank::Other
        };
        Some((rank, note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_note_then_active_then_last_focused() {
        let root = Path::new("vault");
        let target = ReuseTarget::new(Some(root), Some("target.md"), false, false).unwrap();
        assert!(target
            .match_window(Path::new("elsewhere"), "target.md", true, true)
            .is_none());
        let rank = |shown, active, last| target.match_window(root, shown, active, last).unwrap().0;
        assert!(rank("target.md", false, false) > rank("other.md", true, true));
        assert!(rank("other.md", true, false) > rank("other.md", false, true));
        assert!(rank("other.md", false, true) > rank("other.md", false, false));
    }

    #[test]
    fn file_reuse_requires_an_enclosing_vault_and_respects_quick_viewer() {
        let root = Path::new("vault/folder");
        let note = Some("target.md");
        assert!(ReuseTarget::new(Some(root), note, true, true).is_none());
        assert!(ReuseTarget::new(Some(root), None, true, false).is_none());
        let target = ReuseTarget::new(Some(root), note, true, false).unwrap();
        assert_eq!(
            target.match_window(Path::new("vault"), "folder/target.md", false, false),
            Some((ReuseRank::ShowingNote, Some("folder/target.md".into())))
        );
        assert!(target
            .match_window(Path::new("vault/fold"), "target.md", true, true)
            .is_none());
    }

    #[test]
    fn single_file_target_requires_a_filename() {
        assert_eq!(
            single_file_target(Path::new("folder/note.md")),
            Some((PathBuf::from("folder"), "note.md".into()))
        );
        assert_eq!(single_file_target(Path::new("")), None);
    }

    #[test]
    fn known_roots_keep_open_order_and_unavailable_paths() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("missing");
        let second = directory.path().join(".");
        assert_eq!(
            known_roots(vec![first.clone(), second], Some(directory.path())),
            [first, directory.path().canonicalize().unwrap()]
        );
    }
}
