//! Confirmation inventory of a Trash target: identity, size and mtime of
//! every file under the path. The Reader compares two snapshots around the
//! move; this walk does not need the window.
use crate::reader_trash_fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub type Inventory = Vec<(PathBuf, u64, u64, u64, i64, i64)>;
#[cfg(windows)]
pub type Inventory = Vec<(PathBuf, okilum_core::windows_files::Identity, u64, i64, i64)>;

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
