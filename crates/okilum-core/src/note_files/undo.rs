//! Undo of an item this process just created (#3400): it is removed only
//! while it is the same filesystem object with the same bytes, and a folder
//! only while it is empty. Anything replaced or edited since is kept.
use anyhow::{ensure, Context, Result};
use std::path::{Component, Path};

/// One file or folder created inside the vault, remembered for Undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedItem {
    /// Vault-relative, `/`-separated.
    pub relative: String,
    /// The exact bytes written; `None` for a folder.
    pub source: Option<Vec<u8>>,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(windows)]
    identity: crate::windows_files::Identity,
}

fn parts(relative: &str) -> Result<Vec<Component<'_>>> {
    let parts: Vec<_> = Path::new(relative).components().collect();
    ensure!(
        !parts.is_empty() && parts.iter().all(|p| matches!(p, Component::Normal(_))),
        "Choose a path inside the vault"
    );
    Ok(parts)
}

impl CreatedItem {
    /// Remember `relative` right after creating it. Fails when it is not the
    /// plain file with `source` (or the plain folder) that was just written.
    pub fn capture(root: &Path, relative: &str, source: Option<Vec<u8>>) -> Result<Self> {
        parts(relative)?;
        let path = root.join(relative);
        let metadata = std::fs::symlink_metadata(&path)?;
        ensure!(
            !metadata.file_type().is_symlink()
                && if source.is_some() {
                    metadata.is_file()
                } else {
                    metadata.is_dir()
                },
            "{relative} is not the item that was created"
        );
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(windows)]
        let identity = crate::windows_files::checked_identity(&path)?;
        if let Some(source) = &source {
            ensure!(
                &std::fs::read(&path)? == source,
                "{relative} changed while it was created"
            );
        }
        Ok(Self {
            relative: relative.into(),
            source,
            identity,
        })
    }

    /// Remove the item if it is unchanged: same object, same bytes, or an
    /// empty folder. Otherwise it stays and the error says why.
    pub fn undo(&self, root: &Path) -> Result<()> {
        let parts = parts(&self.relative)?;
        #[cfg(windows)]
        {
            // `undo_created` admits itself through the writer authority.
            let _ = parts;
            return crate::windows_files::undo_created(
                &root.join(&self.relative),
                self.identity,
                self.source.as_deref(),
            );
        }
        #[cfg(unix)]
        {
            use rustix::fs::{open, openat, statat, AtFlags, Mode, OFlags};
            use std::io::Read as _;
            let _scope = okilum_write_authority::operation(root)?;
            let parent = Path::new(&self.relative)
                .parent()
                .unwrap_or_else(|| Path::new(""));
            let _admission = okilum_write_authority::operation_for_directory(&root.join(parent))?;
            let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let mut folder = open(root, directory, Mode::empty())?;
            for part in &parts[..parts.len() - 1] {
                folder = openat(&folder, part.as_os_str(), directory, Mode::empty())
                    .context("A folder on the way was replaced; the item was kept")?;
            }
            let name = parts[parts.len() - 1].as_os_str();
            let stat = statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW)
                .with_context(|| format!("{} is already gone", self.relative))?;
            #[allow(clippy::unnecessary_cast)]
            let same = (stat.st_dev as u64, stat.st_ino as u64) == self.identity;
            ensure!(same, "{} was replaced; it was kept", self.relative);
            match &self.source {
                Some(source) => {
                    let file = openat(
                        &folder,
                        name,
                        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )?;
                    let opened = rustix::fs::fstat(&file)?;
                    #[allow(clippy::unnecessary_cast)]
                    let same = (opened.st_dev as u64, opened.st_ino as u64) == self.identity;
                    ensure!(same, "{} was replaced; it was kept", self.relative);
                    let mut bytes = Vec::new();
                    std::fs::File::from(file)
                        .take(source.len() as u64 + 1)
                        .read_to_end(&mut bytes)?;
                    ensure!(
                        &bytes == source,
                        "{} changed after it was created; it was kept",
                        self.relative
                    );
                    rustix::fs::unlinkat(&folder, name, AtFlags::empty())?;
                }
                None => match rustix::fs::unlinkat(&folder, name, AtFlags::REMOVEDIR) {
                    Ok(()) => {}
                    Err(rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST) => {
                        anyhow::bail!("{} is no longer empty; it was kept", self.relative)
                    }
                    Err(error) => return Err(error.into()),
                },
            }
            rustix::fs::fsync(&folder)?;
            Ok(())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn unchanged_items_go_and_changed_or_replaced_items_stay() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        super::super::create_folders(root, Path::new("state/dev/new"), true).unwrap();
        super::super::create_with_source(root, Path::new("state/dev/new/a.md"), b"# A\n").unwrap();
        super::super::create_with_source(root, Path::new("state/dev/new/b.md"), b"# B\n").unwrap();
        let a = CreatedItem::capture(root, "state/dev/new/a.md", Some(b"# A\n".to_vec())).unwrap();
        let b = CreatedItem::capture(root, "state/dev/new/b.md", Some(b"# B\n".to_vec())).unwrap();
        let folder = CreatedItem::capture(root, "state/dev/new", None).unwrap();
        assert!(CreatedItem::capture(root, "state/dev/new/a.md", Some(b"x".to_vec())).is_err());

        std::fs::write(root.join("state/dev/new/b.md"), "# B edited\n").unwrap();
        a.undo(root).unwrap();
        assert!(!root.join("state/dev/new/a.md").exists());
        let kept = b.undo(root).unwrap_err().to_string();
        assert!(kept.contains("changed"), "{kept}");
        assert_eq!(
            std::fs::read_to_string(root.join("state/dev/new/b.md")).unwrap(),
            "# B edited\n"
        );
        let kept = folder.undo(root).unwrap_err().to_string();
        assert!(kept.contains("no longer empty"), "{kept}");

        // Same bytes, different file: still kept. The replacement is renamed
        // over the original so both exist at once and cannot share an inode
        // (a remove then write can reuse the freed inode on ext4).
        std::fs::write(root.join("state/dev/new/b.tmp"), "# B\n").unwrap();
        std::fs::rename(
            root.join("state/dev/new/b.tmp"),
            root.join("state/dev/new/b.md"),
        )
        .unwrap();
        assert!(b.undo(root).unwrap_err().to_string().contains("replaced"));
        std::fs::remove_file(root.join("state/dev/new/b.md")).unwrap();
        folder.undo(root).unwrap();
        assert!(!root.join("state/dev/new").exists());
        assert!(root.join("state/dev").is_dir());
    }

    #[test]
    fn a_symlinked_folder_on_the_way_is_not_followed() {
        let vault = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir(root.join("state")).unwrap();
        super::super::create_with_source(root, Path::new("state/a.md"), b"a").unwrap();
        let item = CreatedItem::capture(root, "state/a.md", Some(b"a".to_vec())).unwrap();
        std::fs::rename(root.join("state"), outside.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("moved"), root.join("state")).unwrap();
        assert!(item.undo(root).is_err());
        assert!(outside.path().join("moved/a.md").exists());
    }
}
