//! Create-only project folder publication (#3400).
//!
//! Fill a staging folder ignored by Sync, then publish it with an exclusive
//! rename so the final path first appears with its notes. A failed operation
//! leaves staging entries in place: another writer can replace any entry
//! before a path-based cleanup, even if we still hold the parent descriptor.
use anyhow::{bail, ensure, Context, Result};
use okilum_write_authority::FolderIdentity;
use std::ffi::OsStr;
use std::path::{Component, Path};

/// Create `relative` (missing parents too) holding `notes` (`name`, bytes).
/// Publication requires an exclusive directory rename. After staging starts,
/// an error reports the staging path, where any unpublished files are kept.
pub fn create_folder_with_notes(
    root: &Path,
    relative: &Path,
    notes: &[(&str, &[u8])],
) -> Result<()> {
    ensure!(
        relative.components().next().is_some()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "Choose a folder inside the vault"
    );
    let name = relative
        .file_name()
        .context("Choose a folder inside the vault")?;
    for (note, _) in notes {
        let mut parts = Path::new(note).components();
        ensure!(
            matches!(parts.next(), Some(Component::Normal(_)))
                && parts.next().is_none()
                && !note.starts_with(".okilum-"),
            "Invalid note name {note}"
        );
    }
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    if !parent.as_os_str().is_empty() {
        super::create_folders(root, parent, false)?;
    }
    crate::vault_mutation::validate_directories(root, relative, true)?;
    let _scope = okilum_write_authority::operation(root)?;
    let _admission = okilum_write_authority::operation_for_directory(&root.join(relative))?;
    okilum_write_authority::create_folders_in_operation(|made| {
        if let Some(identity) = platform::create(root, parent, name, notes)? {
            made.record(&root.join(relative), identity);
        }
        Ok(())
    })
}
#[cfg(all(test, unix))]
pub(crate) mod hooks {
    use std::cell::Cell;
    pub type Hook = Cell<Option<Box<dyn FnOnce()>>>;
    thread_local! {
        /// After the private folder was made, before Okilum opened it.
        pub static STAGED: Hook = const { Cell::new(None) };
        /// Right after the filled folder was published at its name.
        pub static AFTER_PUBLISH: Hook = const { Cell::new(None) };
    }
    pub fn set(slot: &'static std::thread::LocalKey<Hook>, hook: impl FnOnce() + 'static) {
        slot.with(|cell| cell.set(Some(Box::new(hook))));
    }
    pub fn run(slot: &'static std::thread::LocalKey<Hook>) {
        if let Some(hook) = slot.with(Cell::take) {
            hook();
        }
    }
}

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fd::OwnedFd;
    use rustix::fs::{fsync, mkdirat, open, openat, statat, AtFlags, Mode, OFlags};
    use rustix::io::Errno;
    use std::fs::File;
    use std::io::Write as _;

    fn directory_flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    fn walk(root: &Path, relative: &Path) -> Result<OwnedFd> {
        let mut folder = open(root, directory_flags(), Mode::empty())?;
        for part in relative.components() {
            folder = openat(&folder, part.as_os_str(), directory_flags(), Mode::empty())
                .context("A folder on the way was replaced or is a symbolic link")?;
        }
        Ok(folder)
    }

    fn is_empty(folder: &File) -> Result<bool> {
        for entry in rustix::fs::Dir::read_from(folder)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b"..") {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn create(
        root: &Path,
        parent: &Path,
        name: &OsStr,
        notes: &[(&str, &[u8])],
    ) -> Result<Option<FolderIdentity>> {
        let directory = walk(root, parent)?;
        match statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => bail!("The destination already exists"),
            Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        let staging = format!(".okilum-create-{}", uuid::Uuid::new_v4());
        mkdirat(
            &directory,
            staging.as_str(),
            Mode::from_bits_truncate(0o755),
        )?;
        #[cfg(test)]
        hooks::run(&hooks::STAGED);
        let identity = fill_and_publish(&directory, &staging, name, notes).with_context(|| {
            format!(
                "Staging entries were left at {}",
                parent.join(&staging).display()
            )
        })?;
        #[cfg(test)]
        hooks::run(&hooks::AFTER_PUBLISH);
        fsync(&directory).context("The folder was published but its parent could not be synced")?;
        Ok(identity)
    }

    fn fill_and_publish(
        parent: &OwnedFd,
        staging: &str,
        name: &OsStr,
        notes: &[(&str, &[u8])],
    ) -> Result<Option<FolderIdentity>> {
        let folder = File::from(openat(parent, staging, directory_flags(), Mode::empty())?);
        ensure!(
            is_empty(&folder)?,
            "The new folder changed before anything was written into it"
        );
        let identity = FolderIdentity::from_file(&folder).ok();
        for (note, source) in notes {
            let mut file = File::from(openat(
                &folder,
                *note,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o644),
            )?);
            file.write_all(source)?;
            file.sync_all()?;
        }
        fsync(&folder)?;
        match crate::unix_publish::flagged_rename(
            parent,
            OsStr::new(staging),
            parent,
            name,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => Ok(identity),
            Err(error) if crate::unix_publish::unsupported(error) => {
                bail!("This filesystem does not support publishing a project folder without replacement")
            }
            Err(Errno::EXIST | Errno::NOTEMPTY) => bail!("The destination already exists"),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::windows_files::Directory;

    pub(super) fn create(
        root: &Path,
        parent: &Path,
        name: &OsStr,
        notes: &[(&str, &[u8])],
    ) -> Result<Option<FolderIdentity>> {
        let parent = Directory::open(&root.join(parent))?;
        let destination = parent.child(name)?;
        match std::fs::symlink_metadata(&destination) {
            Ok(_) => bail!("The destination already exists"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let staging = parent.child(OsStr::new(&format!(
            ".okilum-create-{}",
            uuid::Uuid::new_v4()
        )))?;
        std::fs::create_dir(&staging)?;
        let result: Result<_> = (|| {
            let identity = {
                let folder = Directory::open(&staging)?;
                ensure!(
                    std::fs::read_dir(folder.path())?
                        .next()
                        .transpose()?
                        .is_none(),
                    "The new folder changed before anything was written into it"
                );
                for (note, source) in notes {
                    folder.create(OsStr::new(note), source)?;
                }
                folder.folder_identity().ok()
            };
            crate::windows_files::move_no_replace(&staging, &destination)
                .context("Could not publish the project folder without replacement")?;
            Ok(identity)
        })();
        result.with_context(|| format!("Staging entries were left at {}", staging.display()))
    }
}

#[cfg(test)]
mod tests;
