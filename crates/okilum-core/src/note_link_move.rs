//! Moves the directory entry of a file symlink. All payloads come from readlink.
use crate::vault_mutation::{validate_directories, MoveScope};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    payload: PathBuf,
    identity: [u64; 4],
}

impl Entry {
    fn revision(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for part in self.identity {
            hash.update(part.to_le_bytes());
        }
        hash.update(self.payload.as_os_str().as_encoded_bytes());
        hash.finalize().into()
    }
}

/// Inbox binds the entry it opened, even if another link points to the same file.
pub fn link_move_revision(root: &Path, relative: &Path) -> Result<[u8; 32]> {
    let (dir, name) = parent(root, relative)?;
    let entry = dir.entry(&name)?.context("Missing linked note")?;
    link_target(root, relative, &entry.payload)?;
    Ok(entry.revision())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkMove {
    before: Entry,
    after_payload: PathBuf,
    referent: PathBuf,
}

impl LinkMove {
    pub(crate) fn prepare(root: &Path, from: &Path, to: &Path) -> Result<Self> {
        ensure!(from != to, "Choose a different name or folder");
        ensure!(
            !crate::vault::service_path(from) && !crate::vault::service_path(to),
            "Service files are not note move targets"
        );
        MoveScope::prepare(root, from, to)?;
        let (source, source_name) = parent(root, from)?;
        let (target, target_name) = parent(root, to)?;
        let before = source.entry(&source_name)?.context("Missing linked note")?;
        source.check_destination(&source_name, &target, &target_name)?;
        let (immediate, referent) = link_target(root, from, &before.payload)?;
        let after_payload = if before.payload.is_absolute() || from.parent() == to.parent() {
            before.payload.clone()
        } else {
            let target_parent = to.parent().context("Missing destination folder")?;
            relative_to(target_parent, &immediate)
        };
        Ok(Self {
            before,
            after_payload,
            referent,
        })
    }

    pub(crate) fn check_revision(&self, expected: [u8; 32]) -> bool {
        self.before.revision() == expected
    }

    pub(crate) fn transfer(&self) -> LinkTransfer {
        LinkTransfer::new(self.before.clone(), self.after_payload.clone())
    }
}

fn relative_to(parent: &Path, target: &Path) -> PathBuf {
    let common = parent
        .components()
        .zip(target.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative: PathBuf = parent.components().skip(common).map(|_| "..").collect();
    relative.extend(target.components().skip(common));
    relative
}

/// Inspect one hop at a time, excluding directory redirects and checking bounds
/// before inspecting any target. Return the immediate target, preserving chains.
fn link_target(root: &Path, from: &Path, payload: &Path) -> Result<(PathBuf, PathBuf)> {
    let canonical = crate::vault::canonical_root(root)?;
    let plain_root = crate::vault::plain_path(&canonical);
    let one_hop = |at: &Path, payload: &Path| -> Result<PathBuf> {
        let (mut path, payload) = if payload.is_absolute() {
            (
                PathBuf::new(),
                payload
                    .strip_prefix(root)
                    .or_else(|_| payload.strip_prefix(&canonical))
                    .or_else(|_| payload.strip_prefix(&plain_root))
                    .context(crate::note_symlink::OUTSIDE_UNAVAILABLE)?,
            )
        } else {
            (
                at.parent()
                    .context("Missing linked note folder")?
                    .to_owned(),
                payload,
            )
        };
        let mut parts = payload.components().peekable();
        while let Some(part) = parts.next() {
            match part {
                Component::Normal(name) => path.push(name),
                Component::CurDir => {}
                Component::ParentDir => {
                    ensure!(path.pop(), crate::note_symlink::OUTSIDE_UNAVAILABLE)
                }
                _ => bail!(crate::note_symlink::OUTSIDE_UNAVAILABLE),
            }
            if parts.peek().is_some() {
                validate_directories(root, &path, false)?;
            }
        }
        ensure!(
            !path.as_os_str().is_empty(),
            "The link does not point to a file"
        );
        Ok(path)
    };
    let immediate = one_hop(from, payload)?;
    let mut target = immediate.clone();
    for _ in 0..40 {
        let (dir, name) = parent_any(root, &target)?;
        match dir.target(&name)? {
            Some(payload) => target = one_hop(&target, &payload)?,
            None => return Ok((immediate, target)),
        }
    }
    bail!("The linked note has too many symbolic link hops")
}

/// The staged and retired names are on the same volumes as their respective
/// final names. Their identities are journaled before any visible entry changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LinkTransfer {
    id: Uuid,
    before: Entry,
    payload: PathBuf,
    staged: Option<Entry>,
}

impl LinkTransfer {
    fn new(before: Entry, payload: PathBuf) -> Self {
        Self {
            id: Uuid::new_v4(),
            before,
            payload,
            staged: None,
        }
    }

    fn stage_name(&self) -> OsString {
        format!(".okilum-save-{}.link-stage", self.id).into()
    }

    fn retired_name(&self) -> OsString {
        format!(".okilum-save-{}.link-retired", self.id).into()
    }

    pub(crate) fn reverse(&self) -> Self {
        Self::new(
            self.destination_entry().clone(),
            self.before.payload.clone(),
        )
    }

    fn destination_entry(&self) -> &Entry {
        self.staged.as_ref().unwrap_or(&self.before)
    }

    pub(crate) fn commit(
        &mut self,
        root: &Path,
        from: &Path,
        to: &Path,
        mut journal_staging: impl FnMut(&Self) -> Result<()>,
    ) -> Result<()> {
        let scope = MoveScope::prepare(root, from, to)?;
        let _admission = scope.admit()?;
        let (source, old) = parent(root, from)?;
        let (target, new) = parent(root, to)?;
        #[cfg(unix)]
        scope.check_pinned_parents(&source.0, &target.0)?;
        require_entry(source.entry(&old)?.as_ref(), &self.before)?;
        let referent = link_target(root, from, &self.before.payload)?;
        ensure!(
            link_target(root, to, &self.payload)? == referent,
            "The destination link would point at a different file"
        );
        source.check_destination(&old, &target, &new)?;
        if self.before.payload == self.payload {
            source
                .move_checked(&old, &target, &new, &self.before)
                .context("Publish the renamed link")?;
            return sync_parents(&source, &target);
        }

        let stage = self.stage_name();
        let retired = self.retired_name();
        target.create(&stage, &self.payload)?;
        let staged = target
            .entry(&stage)?
            .context("The staged link disappeared")?;
        ensure!(staged.payload == self.payload, "The staged link changed");
        self.staged = Some(staged);
        if let Err(error) = target.sync().and_then(|()| journal_staging(self)) {
            target.remove_checked(&stage, self.destination_entry())?;
            return Err(error);
        }
        target
            .move_checked(&stage, &target, &new, self.destination_entry())
            .context("Publish the staged link")?;
        target.sync()?;

        // Reserve the old entry under a private name before deleting it. If a
        // concurrent writer exchanged it, preserve that entry and report it.
        source
            .move_checked(&old, &source, &retired, &self.before)
            .context("Retire the original link")?;
        source.sync()?;
        source.remove_checked(&retired, &self.before)?;
        source.sync()
    }

    /// A crash can leave a staged copy, two visible links, or a retired original.
    /// Validate all entries before any recovery writes. Favor the original if
    /// it still exists; otherwise the fully published move needs a reverse move.
    pub(crate) fn published(
        &self,
        root: &Path,
        from: &Path,
        to: &Path,
        lookup_moved: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        let (source, old) = parent(root, from)?;
        let (target, new) = parent(root, to)?;
        if self.before.payload == self.payload {
            let moved = lookup_moved()?;
            let observed = if moved {
                target.entry(&new)?
            } else {
                source.entry(&old)?
            };
            require_entry(observed.as_ref(), &self.before)?;
            return Ok(moved);
        }
        let original = source.entry(&old)?;
        let retired = source.entry(&self.retired_name())?;
        let published = target.entry(&new)?;
        let staged = target.entry(&self.stage_name())?;
        for entry in original.iter().chain(retired.iter()) {
            require_entry(Some(entry), &self.before)?;
        }
        for entry in published.iter().chain(staged.iter()) {
            require_entry(
                Some(entry),
                self.staged.as_ref().context("Unacknowledged staged link")?,
            )?;
        }
        ensure!(
            !(original.is_some() && retired.is_some())
                && !(published.is_some() && staged.is_some()),
            "Ambiguous linked note state; recovery is retained"
        );
        if original.is_none() && retired.is_none() {
            ensure!(
                published.is_some(),
                "The moved link is missing; recovery is retained"
            );
            return Ok(true);
        }
        Ok(false)
    }

    /// Restore an interrupted move that still has its original entry.
    pub(crate) fn cancel(&self, root: &Path, from: &Path, to: &Path) -> Result<()> {
        if self.before.payload == self.payload || self.staged.is_none() {
            return Ok(());
        }
        let parent_guard = |item: &Path| -> Result<_> {
            let folder = item.parent().context("Missing linked note folder")?;
            validate_directories(root, folder, false)?;
            okilum_write_authority::operation_for_directory(&root.join(folder))
        };
        let _source = parent_guard(from)?;
        let _target = parent_guard(to)?;
        let (source, old) = parent(root, from)?;
        let (target, new) = parent(root, to)?;
        let retired = self.retired_name();
        let stage = self.stage_name();
        if source.entry(&retired)?.is_some() {
            source.move_checked(&retired, &source, &old, &self.before)?;
            source.sync()?;
        }
        require_entry(source.entry(&old)?.as_ref(), &self.before)?;
        if target.entry(&new)?.is_some() {
            target.move_checked(&new, &target, &stage, self.destination_entry())?;
            target.sync()?;
        }
        if target.entry(&stage)?.is_some() {
            target.remove_checked(&stage, self.destination_entry())?;
            target.sync()?;
        }
        Ok(())
    }
}

fn require_entry(observed: Option<&Entry>, expected: &Entry) -> Result<()> {
    ensure!(
        observed == Some(expected),
        "The linked note changed; the recovery record is retained"
    );
    Ok(())
}

fn sync_parents(source: &Directory, target: &Directory) -> Result<()> {
    target.sync()?;
    source.sync()
}

impl Directory {
    fn move_checked(
        &self,
        name: &OsStr,
        target: &Self,
        new: &OsStr,
        expected: &Entry,
    ) -> Result<()> {
        require_entry(self.entry(name)?.as_ref(), expected)?;
        self.rename(name, target, new)?;
        if let Err(error) = target
            .entry(new)
            .and_then(|entry| require_entry(entry.as_ref(), expected))
        {
            target.rename(new, self, name).with_context(|| {
                format!(
                    "Could not restore an external replacement at {}",
                    new.to_string_lossy()
                )
            })?;
            return Err(
                error.context("An external writer replaced the link; its entry was restored")
            );
        }
        Ok(())
    }
}

fn parent(root: &Path, item: &Path) -> Result<(Directory, OsString)> {
    ensure!(
        item.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md")),
        "Use a Markdown (.md) filename"
    );
    parent_any(root, item)
}

use platform::Directory;

fn parent_any(root: &Path, item: &Path) -> Result<(Directory, OsString)> {
    platform::open(root, item)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::fs::{readlinkat, statat, symlinkat, unlinkat, AtFlags, FileType, RenameFlags};
    use std::os::unix::ffi::OsStringExt;
    pub(super) struct Directory(pub(super) fs::File);

    pub(super) fn open(root: &Path, item: &Path) -> Result<(Directory, OsString)> {
        let (dir, name) = super::super::parent_any(root, item)?;
        Ok((Directory(dir), name))
    }

    impl Directory {
        pub(super) fn entry(&self, name: &OsStr) -> Result<Option<Entry>> {
            let stat = match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            ensure!(
                FileType::from_raw_mode(stat.st_mode) == FileType::Symlink,
                "Expected a file symlink"
            );
            let payload = PathBuf::from(OsString::from_vec(
                readlinkat(&self.0, name, Vec::new())?.into_bytes(),
            ));
            ensure!(
                payload.to_str().is_some(),
                "Use a Unicode symbolic link target"
            );
            let after = statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
            ensure!(
                (stat.st_dev, stat.st_ino, stat.st_ctime, stat.st_ctime_nsec)
                    == (
                        after.st_dev,
                        after.st_ino,
                        after.st_ctime,
                        after.st_ctime_nsec
                    ),
                "The symlink changed while reading its payload"
            );
            #[allow(clippy::unnecessary_cast)]
            let identity = [
                stat.st_dev as u64,
                stat.st_ino as u64,
                stat.st_mtime as u64,
                stat.st_mtime_nsec as u64,
            ];
            Ok(Some(Entry { payload, identity }))
        }

        pub(super) fn target(&self, name: &OsStr) -> Result<Option<PathBuf>> {
            let stat = statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::RegularFile => Ok(None),
                FileType::Symlink => Ok(Some(
                    self.entry(name)?
                        .context("The link target disappeared")?
                        .payload,
                )),
                _ => bail!("The linked note must point to a file"),
            }
        }

        pub(super) fn check_destination(
            &self,
            name: &OsStr,
            target: &Self,
            new: &OsStr,
        ) -> Result<()> {
            super::super::check_destination(&self.0, &name.to_owned(), &target.0, &new.to_owned())
        }

        pub(super) fn rename(&self, name: &OsStr, target: &Self, new: &OsStr) -> Result<()> {
            crate::unix_publish::flagged_rename(
                &self.0,
                name,
                &target.0,
                new,
                RenameFlags::NOREPLACE,
            )
            .context("The file symlink could not be moved with an exclusive rename")
        }

        pub(super) fn create(&self, name: &OsStr, payload: &Path) -> Result<()> {
            symlinkat(payload, &self.0, name)?;
            Ok(())
        }

        pub(super) fn remove_checked(&self, name: &OsStr, expected: &Entry) -> Result<()> {
            require_entry(self.entry(name)?.as_ref(), expected)?;
            unlinkat(&self.0, name, AtFlags::empty())?;
            Ok(())
        }

        pub(super) fn sync(&self) -> Result<()> {
            self.0.sync_all()?;
            Ok(())
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use crate::windows_files::{file_identity, move_no_replace, Directory as Pinned, Identity};
    use std::io;
    use std::os::windows::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    };

    pub(super) struct Directory(Pinned);

    pub(super) fn open(root: &Path, item: &Path) -> Result<(Directory, OsString)> {
        let (dir, name) = super::super::parent(root, item, false)?;
        Ok((Directory(dir), name))
    }

    impl Directory {
        pub(super) fn entry(&self, name: &OsStr) -> Result<Option<Entry>> {
            let path = self.0.child(name)?;
            let file = match fs::File::options()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            Ok(Some(Self::entry_on_handle(&file, &path)?))
        }

        fn entry_on_handle(file: &fs::File, path: &Path) -> Result<Entry> {
            let metadata = file.metadata()?;
            ensure!(
                metadata.file_type().is_symlink_file(),
                "Expected a file symlink"
            );
            // NTFS may restore the destination's previous creation time when
            // Undo republishes a name. The native ID survives that rename.
            let Identity::Full { volume, file: id } = file_identity(file)? else {
                bail!("Cannot identify this file symlink");
            };
            ensure!(id != [0; 16], "Cannot identify this file symlink");
            let payload = fs::read_link(path)?;
            ensure!(
                payload.to_str().is_some(),
                "Use a Unicode symbolic link target"
            );
            Ok(Entry {
                payload,
                identity: [
                    volume,
                    u64::from_le_bytes(id[..8].try_into().unwrap()),
                    u64::from_le_bytes(id[8..].try_into().unwrap()),
                    metadata.last_write_time(),
                ],
            })
        }

        pub(super) fn target(&self, name: &OsStr) -> Result<Option<PathBuf>> {
            let metadata = fs::symlink_metadata(self.0.child(name)?)?;
            if metadata.file_type().is_symlink_file() {
                return Ok(Some(
                    self.entry(name)?
                        .context("The link target disappeared")?
                        .payload,
                ));
            }
            ensure!(
                metadata.is_file()
                    && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "The linked note must point to a regular file"
            );
            Ok(None)
        }

        pub(super) fn check_destination(
            &self,
            _: &OsStr,
            target: &Self,
            new: &OsStr,
        ) -> Result<()> {
            super::super::vacant(&target.0, &new.to_owned())
        }

        pub(super) fn rename(&self, name: &OsStr, target: &Self, new: &OsStr) -> Result<()> {
            move_no_replace(&self.0.child(name)?, &target.0.child(new)?)
        }

        pub(super) fn create(&self, name: &OsStr, payload: &Path) -> Result<()> {
            std::os::windows::fs::symlink_file(payload, self.0.child(name)?)?;
            Ok(())
        }

        pub(super) fn remove_checked(&self, name: &OsStr, expected: &Entry) -> Result<()> {
            let path = self.0.child(name)?;
            let file = fs::File::options()
                .access_mode(FILE_READ_ATTRIBUTES | DELETE)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)?;
            require_entry(Some(&Self::entry_on_handle(&file, &path)?), expected)?;
            let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
            // The handle pins this file symlink. Deletion never follows it.
            let result = unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfo,
                    (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                    std::mem::size_of_val(&disposition) as u32,
                )
            };
            if result == 0 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(())
        }

        pub(super) fn sync(&self) -> Result<()> {
            // MoveFileExW is called with MOVEFILE_WRITE_THROUGH.
            Ok(())
        }
    }
}
