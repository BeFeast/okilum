//! Undo of an item this process just created (#3400).
//!
//! Every item carries a creation receipt: the identity read from a handle of
//! the object the create call itself made, before its name was published
//! (`create_folders_receipted`, `create_with_source_receipted`). A folder
//! another writer made, or anything put at the name afterwards, has no receipt
//! and is never removed. Where the filesystem reports a creation time it is
//! part of that identity, so a recycled inode number does not match; where it
//! does not (Unix), the item is kept.
//!
//! Unix removes by name, so the object at the name could change between a
//! check and the unlink. Undo therefore first moves whatever is at the name to
//! a private name, checks the moved object through its own handle, and only
//! then deletes it. Anything that fails the check is moved back. Windows
//! deletes through the checked handle itself.
use anyhow::{ensure, Context, Result};
use okilum_write_authority::FolderIdentity;
use std::path::{Component, Path};

/// One file or folder created inside the vault, remembered for Undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedItem {
    /// Vault-relative, `/`-separated.
    pub relative: String,
    /// The exact bytes written; `None` for a folder.
    pub source: Option<Vec<u8>>,
    /// The receipt; `None` when the created object's identity could not be
    /// read, and then Undo keeps it.
    identity: Option<FolderIdentity>,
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
    pub(super) fn made(
        relative: String,
        source: Option<Vec<u8>>,
        identity: Option<FolderIdentity>,
    ) -> Self {
        Self {
            relative,
            source,
            identity,
        }
    }

    pub(super) fn identity(&self) -> Option<&FolderIdentity> {
        self.identity.as_ref()
    }

    /// Remove the item if it is still the object that was created, with the
    /// same bytes, or an empty folder. Otherwise it stays and the error says
    /// why (and where, if it could not go back to its own name).
    pub fn undo(&self, root: &Path) -> Result<()> {
        let parts = parts(&self.relative)?;
        let identity = self.identity.as_ref().with_context(|| {
            format!(
                "{} was kept: Okilum could not record which item it created",
                self.relative
            )
        })?;
        #[cfg(windows)]
        {
            // `undo_created_receipt` admits itself through the writer authority.
            let _ = parts;
            return crate::windows_files::undo_created_receipt(
                &root.join(&self.relative),
                identity,
                self.source.as_deref(),
            );
        }
        #[cfg(unix)]
        unix::undo(
            root,
            &self.relative,
            &parts,
            identity,
            self.source.as_deref(),
        )
    }
}

#[cfg(all(test, unix))]
thread_local! {
    /// Runs after Undo checked the item at its name and before it moves
    /// that name aside: another writer acting at the deletion boundary.
    static BEFORE_REMOVE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fs::{fsync, open, openat, renameat, unlinkat, AtFlags, Mode, OFlags};
    use rustix::io::Errno;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{Read as _, Seek as _, Write as _};

    fn directory_flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    fn private_name() -> String {
        format!(".okilum-undo-{}", uuid::Uuid::new_v4())
    }

    fn read_up_to(file: &mut File, limit: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.rewind()?;
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Open what is at `name` without following links and prove it is the
    /// created object, unchanged. Returns its handle.
    fn check(
        folder: &rustix::fd::OwnedFd,
        name: &OsStr,
        relative: &str,
        identity: &FolderIdentity,
        source: Option<&[u8]>,
    ) -> Result<File> {
        let flags = match source {
            Some(_) => OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            None => directory_flags(),
        };
        let mut file =
            File::from(openat(folder, name, flags, Mode::empty()).map_err(
                |error| match error {
                    Errno::NOENT => anyhow::anyhow!("{relative} is already gone"),
                    _ => anyhow::anyhow!("{relative} was replaced; it was kept"),
                },
            )?);
        let metadata = file.metadata()?;
        ensure!(
            if source.is_some() {
                metadata.is_file()
            } else {
                metadata.is_dir()
            } && FolderIdentity::from_file(&file).ok().as_ref() == Some(identity),
            "{relative} was replaced; it was kept"
        );
        // Without a creation time the identity is an inode number, which the
        // filesystem may have given to a new item since.
        ensure!(
            metadata.created().is_ok(),
            "{relative} was kept: this drive cannot prove it is the item Okilum created"
        );
        match source {
            Some(source) => ensure!(
                read_up_to(&mut file, source.len())? == source,
                "{relative} changed after it was created; it was kept"
            ),
            // The final removal refuses a nonempty folder by itself; this
            // only avoids moving one aside for nothing.
            None => {
                let mut entries = rustix::fs::Dir::read_from(&file)?;
                let empty = entries.all(|entry| {
                    entry.is_ok_and(|entry| matches!(entry.file_name().to_bytes(), b"." | b".."))
                });
                ensure!(empty, "{relative} is no longer empty; it was kept");
            }
        }
        Ok(file)
    }

    /// Move the object at the private name back to `name` without replacing
    /// anything there. Returns the error to report, naming where it is kept.
    fn put_back(
        folder: &rustix::fd::OwnedFd,
        aside: &str,
        name: &OsStr,
        relative: &str,
        error: anyhow::Error,
    ) -> anyhow::Error {
        match crate::unix_publish::no_replace(folder, OsStr::new(aside), folder, name) {
            Ok(()) => error,
            Err(_) => {
                let parent = Path::new(relative)
                    .parent()
                    .map(crate::vault::note_path)
                    .filter(|parent| !parent.is_empty())
                    .map_or_else(String::new, |parent| format!("{parent}/"));
                anyhow::anyhow!("{error:#}; it is kept as {parent}{aside}")
            }
        }
    }

    /// Write `bytes` back under `name` (or keep them under a private name when
    /// something is there by now), never replacing anything.
    fn write_back(folder: &rustix::fd::OwnedFd, name: &OsStr, bytes: &[u8]) -> Result<String> {
        let temporary = private_name();
        let mut file = File::from(openat(
            folder,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )?);
        file.write_all(bytes)?;
        file.sync_all()?;
        match crate::unix_publish::no_replace(folder, OsStr::new(&temporary), folder, name) {
            Ok(()) => Ok(name.to_string_lossy().into_owned()),
            Err(_) => Ok(temporary),
        }
    }

    pub(super) fn undo(
        root: &Path,
        relative: &str,
        parts: &[Component<'_>],
        identity: &FolderIdentity,
        source: Option<&[u8]>,
    ) -> Result<()> {
        let _scope = okilum_write_authority::operation(root)?;
        let parent = Path::new(relative)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let _admission = okilum_write_authority::operation_for_directory(&root.join(parent))?;
        let mut folder = open(root, directory_flags(), Mode::empty())?;
        for part in &parts[..parts.len() - 1] {
            folder = openat(&folder, part.as_os_str(), directory_flags(), Mode::empty())
                .with_context(|| {
                    format!("A folder on the way was replaced; {relative} was kept")
                })?;
        }
        let name = parts[parts.len() - 1].as_os_str();
        // Leave anything that is plainly not the created item where it is.
        check(&folder, name, relative, identity, source)?;
        #[cfg(test)]
        super::BEFORE_REMOVE.with(|hook| {
            if let Some(hook) = hook.take() {
                hook();
            }
        });
        // An editor or sync client can replace the name at any moment. Take
        // whatever is there now off the name, then decide on that object.
        let aside = private_name();
        renameat(&folder, name, &folder, aside.as_str())
            .with_context(|| format!("{relative} could not be moved aside; it was kept"))?;
        let mut moved = match check(&folder, OsStr::new(&aside), relative, identity, source) {
            Ok(file) => file,
            Err(error) => return Err(put_back(&folder, &aside, name, relative, error)),
        };
        match source {
            None => match unlinkat(&folder, aside.as_str(), AtFlags::REMOVEDIR) {
                Ok(()) => {}
                Err(Errno::NOTEMPTY | Errno::EXIST) => {
                    let error = anyhow::anyhow!("{relative} is no longer empty; it was kept");
                    return Err(put_back(&folder, &aside, name, relative, error));
                }
                Err(error) => return Err(put_back(&folder, &aside, name, relative, error.into())),
            },
            Some(source) => {
                if let Err(error) = unlinkat(&folder, aside.as_str(), AtFlags::empty()) {
                    return Err(put_back(&folder, &aside, name, relative, error.into()));
                }
                // A writer that already held the file open could still write
                // between the check and the unlink. Our handle still reaches
                // the removed file: changed bytes are written back.
                let now = read_up_to(&mut moved, usize::MAX - 1)?;
                if now != source {
                    let kept = write_back(&folder, name, &now)?;
                    fsync(&folder)?;
                    anyhow::bail!(
                        "{relative} changed while it was removed; its new content was kept as {kept}"
                    );
                }
            }
        }
        fsync(&folder)?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{create_folders_receipted, create_with_source_receipted};
    use super::*;

    fn before_remove(hook: impl FnOnce() + 'static) {
        BEFORE_REMOVE.with(|slot| slot.set(Some(Box::new(hook))));
    }

    fn leftovers(folder: &Path) -> Vec<String> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".okilum-"))
            .collect()
    }

    /// `state/dev/new` with receipts, plus its notes.
    fn made(root: &Path, notes: &[(&str, &[u8])]) -> (CreatedItem, Vec<CreatedItem>) {
        let folders = create_folders_receipted(root, Path::new("state/dev/new"), true).unwrap();
        let folder = folders.last().unwrap().clone();
        assert_eq!(folder.relative, "state/dev/new");
        let notes = notes
            .iter()
            .map(|(name, source)| {
                let relative = format!("state/dev/new/{name}");
                create_with_source_receipted(root, Path::new(&relative), source, &folder).unwrap()
            })
            .collect();
        (folder, notes)
    }

    #[test]
    fn unchanged_items_go_and_changed_or_replaced_items_stay() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        let (folder, notes) = made(root, &[("a.md", b"# A\n"), ("b.md", b"# B\n")]);
        let (a, b) = (&notes[0], &notes[1]);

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
        assert!(leftovers(&root.join("state/dev")).is_empty());
    }

    #[test]
    fn a_symlinked_folder_on_the_way_is_not_followed() {
        let vault = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = vault.path();
        let (_, notes) = made(root, &[("a.md", b"a")]);
        std::fs::rename(root.join("state"), outside.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("moved"), root.join("state")).unwrap();
        assert!(notes[0].undo(root).is_err());
        assert!(outside.path().join("moved/dev/new/a.md").exists());
    }

    /// Finding 2 of the #3402 review: an editor or sync client replaces the
    /// item after Undo checked it and before it is removed. The replacement
    /// stays, under its own name, with its own content.
    #[test]
    fn a_substitution_at_the_deletion_boundary_is_kept() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().to_path_buf();
        let (folder, notes) = made(&root, &[("@index.md", b"# Index\n"), ("b.md", b"# B\n")]);
        let new = root.join("state/dev/new");

        // Atomic save: the edited copy is renamed over the checked file.
        let at = new.clone();
        before_remove(move || {
            std::fs::write(at.join(".edit.tmp"), "# Index edited\n").unwrap();
            std::fs::rename(at.join(".edit.tmp"), at.join("@index.md")).unwrap();
        });
        let kept = notes[0].undo(&root).unwrap_err().to_string();
        assert!(kept.contains("replaced"), "{kept}");
        assert_eq!(
            std::fs::read_to_string(new.join("@index.md")).unwrap(),
            "# Index edited\n"
        );

        // In-place save on the checked file itself.
        let at = new.clone();
        before_remove(move || std::fs::write(at.join("b.md"), "# B edited\n").unwrap());
        let kept = notes[1].undo(&root).unwrap_err().to_string();
        assert!(kept.contains("changed"), "{kept}");
        assert_eq!(
            std::fs::read_to_string(new.join("b.md")).unwrap(),
            "# B edited\n"
        );
        assert!(leftovers(&new).is_empty(), "{:?}", leftovers(&new));

        // An empty folder put in place of the checked empty folder.
        std::fs::remove_file(new.join("@index.md")).unwrap();
        std::fs::remove_file(new.join("b.md")).unwrap();
        let dev = root.join("state/dev");
        let at = dev.clone();
        before_remove(move || {
            std::fs::rename(at.join("new"), at.join("ours")).unwrap();
            std::fs::create_dir(at.join("new")).unwrap();
        });
        let kept = folder.undo(&root).unwrap_err().to_string();
        assert!(kept.contains("replaced"), "{kept}");
        assert!(dev.join("new").is_dir(), "the other writer's folder stays");
        assert!(leftovers(&dev).is_empty(), "{:?}", leftovers(&dev));
    }

    #[test]
    fn only_folders_this_call_made_get_receipts_and_notes_need_the_leaf() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir_all(root.join("state/dev")).unwrap();
        let folders = create_folders_receipted(root, Path::new("state/dev/new"), true).unwrap();
        let made: Vec<_> = folders.iter().map(|item| item.relative.as_str()).collect();
        assert_eq!(made, ["state/dev/new"]);

        // The leaf replaced after its exclusive create: no note goes into it.
        std::fs::rename(root.join("state/dev/new"), root.join("state/dev/ours")).unwrap();
        std::fs::create_dir(root.join("state/dev/new")).unwrap();
        let refused = create_with_source_receipted(
            root,
            Path::new("state/dev/new/@index.md"),
            b"# Index\n",
            &folders[0],
        )
        .unwrap_err()
        .to_string();
        assert!(refused.contains("replaced"), "{refused}");
        assert_eq!(
            std::fs::read_dir(root.join("state/dev/new"))
                .unwrap()
                .count(),
            0
        );
        // A receipt for another path never admits a note either.
        assert!(create_with_source_receipted(
            root,
            Path::new("state/dev/other/@index.md"),
            b"x",
            &folders[0],
        )
        .is_err());
    }
}
