//! Pure helpers over watcher batches for the Reader's vault poll (#3241).
//!
//! The Reader holds batches back while a load, an incremental update or a
//! shared session runs, and reloads nested tree folders a batch can change.
//! Neither step needs GPUI or the Reader, so both live here.

use std::path::Path;

use okilum_core::Changes;

/// Fold `changes` into the batch held back for later. The language-policy
/// flag is not carried over: the poll acts on it before deferring.
pub fn defer(deferred: &mut Changes, changes: Changes) {
    deferred.metadata.extend(changes.metadata);
    deferred.rescan |= changes.rescan;
    deferred.directories.extend(changes.directories);
    deferred.changed.extend(changes.changed);
    deferred.removed.extend(changes.removed);
}

/// The nested tree folders whose listing `changes` can change: every folder
/// on a rescan, folders inside a directory hint, and parents of changed or
/// removed notes.
pub fn touched_folders<'a>(
    folders: impl IntoIterator<Item = &'a str>,
    changes: &Changes,
) -> Vec<String> {
    folders
        .into_iter()
        .filter(|folder| {
            changes.rescan
                || changes
                    .directories
                    .iter()
                    .any(|hint| Path::new(folder).starts_with(hint))
                || changes
                    .changed
                    .iter()
                    .chain(&changes.removed)
                    .any(|path| Path::new(path).parent() == Some(Path::new(folder)))
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> std::collections::BTreeSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn defer_merges_every_field_but_language_policy() {
        let mut deferred = Changes {
            changed: set(&["a.md"]),
            ..Default::default()
        };
        defer(
            &mut deferred,
            Changes {
                metadata: set(&["ctx"]),
                changed: set(&["b.md"]),
                removed: set(&["c.md"]),
                directories: set(&["d"]),
                rescan: true,
                language_policy: true,
            },
        );
        assert_eq!(
            deferred,
            Changes {
                metadata: set(&["ctx"]),
                changed: set(&["a.md", "b.md"]),
                removed: set(&["c.md"]),
                directories: set(&["d"]),
                rescan: true,
                language_policy: false,
            }
        );
        defer(&mut deferred, Changes::default());
        assert!(deferred.rescan, "a later batch never clears a rescan");
    }

    #[test]
    fn touched_folders_follow_hints_and_note_parents() {
        let folders = ["a", "a/b", "c", "d/e"];
        let changes = Changes {
            directories: set(&["a"]),
            changed: set(&["c/note.md"]),
            removed: set(&["d/e/f/deep.md"]),
            ..Default::default()
        };
        assert_eq!(touched_folders(folders, &changes), ["a", "a/b", "c"]);
        assert!(touched_folders(folders, &Changes::default()).is_empty());
        let rescan = Changes {
            rescan: true,
            ..Default::default()
        };
        assert_eq!(touched_folders(folders, &rescan), folders);
    }
}
