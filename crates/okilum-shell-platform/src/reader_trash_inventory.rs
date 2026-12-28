//! Confirmation inventory of a Trash target: identity, size and mtime of
//! every file under the path. The Reader compares two snapshots around the
//! move; this walk does not need the window.
use crate::reader_trash_fs;
use okilum_core::file_editor::FileEditor;
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
};

#[cfg(unix)]
pub type Inventory = Vec<(PathBuf, u64, u64, u64, i64, i64)>;
#[cfg(windows)]
pub type Inventory = Vec<(PathBuf, okilum_core::windows_files::Identity, u64, i64, i64)>;

/// Vault-relative paths (forward slashes) of every item captured in `entries`.
pub fn relative_paths(root: &Path, entries: &Inventory) -> HashSet<String> {
    entries
        .iter()
        .filter_map(|entry| entry.0.strip_prefix(root).ok())
        .map(okilum_core::vault::note_path)
        .collect()
}

pub fn inventory(path: &Path) -> anyhow::Result<Inventory> {
    let mut pending = vec![path.to_owned()];
    let mut entries = Vec::new();
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
        #[cfg(unix)]
        let (volume, index, len, seconds, nanos) = reader_trash_fs::stamp(&path, &meta);
        #[cfg(unix)]
        entries.push((path, volume, index, len, seconds, nanos));
        #[cfg(windows)]
        {
            let (identity, len, seconds, nanos) = reader_trash_fs::stamp(&path, &meta)?;
            entries.push((path, identity, len, seconds, nanos));
        }
    }
    entries.sort();
    Ok(entries)
}

/// Counts the files under `path` and reserves every note there, except the
/// `own` ones, whose editors the Reader holds itself.
pub fn reserve_notes(
    path: &Path,
    own: &BTreeSet<PathBuf>,
    drafts: &Path,
) -> anyhow::Result<(usize, Vec<okilum_core::file_editor::EditorLock>)> {
    let mut pending = vec![path.to_owned()];
    let mut count = 0usize;
    let mut locks = Vec::new();
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        } else {
            count += 1;
            if !own.contains(&path)
                && meta.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            {
                locks.push(FileEditor::reserve_destination(&path, drafts)?);
            }
        }
    }
    Ok((count, locks))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn inventory_changes_when_a_file_is_added() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("item");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.md"), "a").unwrap();
        let before = inventory(&root).unwrap();
        std::fs::write(root.join("b.md"), "b").unwrap();
        let after = inventory(&root).unwrap();
        assert_ne!(before, after);
        assert_eq!(inventory(&root).unwrap(), after);
    }
}
