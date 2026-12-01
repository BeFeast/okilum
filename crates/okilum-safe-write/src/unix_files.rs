//! Descriptor-bound Unix directory pinning, exclusive creation, and atomic
//! replacement with displaced `.okilum-save-*` backup (#354, #1915, #3202, #3372).

use crate::unix_publish::{self, flagged_rename as renameat_with};
use anyhow::{bail, ensure, Context, Result};
use rustix::fs::{
    linkat, openat, renameat, statat, unlinkat, AtFlags, Mode, OFlags, RenameFlags, CWD,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replacement {
    Saved { preimage: PathBuf },
    Conflict,
}

pub enum PublishCreateError<'a> {
    AlreadyExists(PreparedCreation<'a>),
    Other(anyhow::Error),
}

pub struct Directory {
    pub file: File,
    ancestors: Vec<(u64, u64)>,
}

impl Directory {
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "Expected an absolute source folder");
        let mut file = File::from(openat(
            CWD,
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let mut ancestors = Vec::new();
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    file = File::from(openat(
                        &file,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )?);
                    let meta = file.metadata()?;
                    ancestors.push((meta.dev(), meta.ino()));
                }
                _ => bail!("Invalid source folder"),
            }
        }
        Ok(Self { file, ancestors })
    }

    pub fn ancestor_identities(&self) -> &[(u64, u64)] {
        &self.ancestors
    }

    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            file: self.file.try_clone()?,
            ancestors: self.ancestors.clone(),
        })
    }

    pub fn validate(&self, path: &Path) -> Result<()> {
        let current = Self::open(path).context(
            "The note's folder changed. Your draft is preserved; restore the folder or copy your edits before reopening",
        )?;
        ensure!(
            current.ancestors == self.ancestors,
            "The note's folder changed. Your draft is preserved; restore the folder or copy your edits before reopening"
        );
        Ok(())
    }

    pub fn read_bytes(&self, name: &OsStr) -> Result<(Vec<u8>, fs::Metadata)> {
        let mut file = open_regular_at(&self.file, name)?;
        let metadata = file.metadata()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok((bytes, metadata))
    }

    pub fn entry_exists(&self, name: &OsStr) -> Result<bool> {
        match statat(&self.file, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub fn temporary(&self) -> Result<(File, String)> {
        let name = format!(".okilum-save-{}", uuid::Uuid::new_v4());
        let file = File::from(openat(
            &self.file,
            name.as_str(),
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        // Deliberately no path-based destructor: after an exchange this name
        // belongs to the displaced inode and must survive every failure.
        Ok((file, name))
    }

    pub fn prepare_create(&self, parent: &Path, bytes: &[u8]) -> Result<PreparedCreation<'_>> {
        self.validate(parent)?;
        let temporary = format!(".okilum-create-{}", uuid::Uuid::new_v4());
        let mut file = File::from(openat(
            &self.file,
            temporary.as_str(),
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o644),
        )?);
        let prepared = PreparedCreation {
            directory: self,
            parent: parent.to_path_buf(),
            temporary: temporary.clone().into(),
            staged_path: parent.join(&temporary),
            file: {
                if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                    let _ = clean_owned_temp(&self.file, OsStr::new(&temporary), &file);
                    return Err(error.into());
                }
                file
            },
        };
        Ok(prepared)
    }

    pub fn prepare_replace(
        &self,
        parent: &Path,
        name: &OsStr,
        expected_identity: (u64, u64),
        expected: &[u8],
        proposed: &[u8],
    ) -> Result<Option<PreparedReplacement<'_>>> {
        self.validate(parent)?;
        let (current, metadata) = self.read_bytes(name)?;
        ensure!(
            (metadata.dev(), metadata.ino()) == expected_identity,
            "The source file changed while opening"
        );
        if current != expected {
            return Ok(None);
        }
        let (mut temp, temp_name) = self.temporary()?;
        let backup_path = parent.join(&temp_name);
        let prep: Result<()> = (|| {
            temp.set_permissions(metadata.permissions())?;
            temp.write_all(proposed)?;
            temp.sync_all()?;
            self.file.sync_all()?;
            self.validate(parent)?;
            Ok(())
        })();
        if let Err(error) = prep {
            return Err(with_cleanup(
                error,
                clean_owned_temp(&self.file, OsStr::new(&temp_name), &temp),
            ));
        }
        Ok(Some(PreparedReplacement {
            directory: self,
            parent: parent.to_path_buf(),
            target_name: name.to_owned(),
            temp,
            temp_name,
            backup_path,
            expected: expected.to_vec(),
            proposed: proposed.to_vec(),
        }))
    }
}

pub struct PreparedCreation<'a> {
    directory: &'a Directory,
    parent: PathBuf,
    temporary: OsString,
    staged_path: PathBuf,
    file: File,
}

impl<'a> PreparedCreation<'a> {
    pub fn staged_path(&self) -> &Path {
        &self.staged_path
    }

    pub fn read_staged(&self) -> Result<Vec<u8>> {
        self.directory.validate(&self.parent)?;
        let stat = statat(
            &self.directory.file,
            &self.temporary,
            AtFlags::SYMLINK_NOFOLLOW,
        )?;
        ensure!(
            unix_publish::same_identity(&stat, &self.file.metadata()?),
            "Prepared file changed before verification"
        );
        let (bytes, _) = self.directory.read_bytes(&self.temporary)?;
        Ok(bytes)
    }

    pub fn publish_no_replace(
        mut self,
        target_name: &OsStr,
    ) -> std::result::Result<(), PublishCreateError<'a>> {
        if let Err(error) = self.directory.validate(&self.parent) {
            return Err(PublishCreateError::Other(error));
        }
        let stat = match statat(
            &self.directory.file,
            &self.temporary,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(stat) => stat,
            Err(error) => return Err(PublishCreateError::Other(error.into())),
        };
        let metadata = match self.file.metadata() {
            Ok(meta) => meta,
            Err(error) => return Err(PublishCreateError::Other(error.into())),
        };
        if !unix_publish::same_identity(&stat, &metadata) {
            return Err(PublishCreateError::Other(anyhow::anyhow!(
                "Prepared file changed before publication"
            )));
        }
        match unix_publish::no_replace(
            &self.directory.file,
            &self.temporary,
            &self.directory.file,
            target_name,
        ) {
            Ok(()) => {
                self.temporary.clear();
                self.directory
                    .file
                    .sync_all()
                    .context("The new file exists, but its folder could not be synced")
                    .map_err(PublishCreateError::Other)
            }
            Err(rustix::io::Errno::EXIST) => Err(PublishCreateError::AlreadyExists(self)),
            Err(error) => Err(PublishCreateError::Other(error.into())),
        }
    }
}

impl Drop for PreparedCreation<'_> {
    fn drop(&mut self) {
        if !self.temporary.is_empty() {
            let _ = clean_owned_temp(&self.directory.file, &self.temporary, &self.file);
        }
    }
}

pub struct PreparedReplacement<'a> {
    directory: &'a Directory,
    parent: PathBuf,
    target_name: OsString,
    temp: File,
    temp_name: String,
    backup_path: PathBuf,
    expected: Vec<u8>,
    proposed: Vec<u8>,
}

impl PreparedReplacement<'_> {
    pub fn prepared_path(&self) -> &Path {
        &self.backup_path
    }

    pub fn read_staged(&self) -> Result<Vec<u8>> {
        self.directory.validate(&self.parent)?;
        let stat = statat(
            &self.directory.file,
            OsStr::new(&self.temp_name),
            AtFlags::SYMLINK_NOFOLLOW,
        )?;
        ensure!(
            unix_publish::same_identity(&stat, &self.temp.metadata()?),
            "Prepared save file changed before verification"
        );
        let (bytes, _) = self.directory.read_bytes(OsStr::new(&self.temp_name))?;
        Ok(bytes)
    }

    pub fn discard(self) -> Result<()> {
        clean_owned_temp(
            &self.directory.file,
            OsStr::new(&self.temp_name),
            &self.temp,
        )
    }

    pub fn commit(self) -> Result<Replacement> {
        self.commit_before(|| {})
    }

    pub fn commit_before(self, before_exchange: impl FnOnce()) -> Result<Replacement> {
        self.directory.validate(&self.parent)?;
        before_exchange();
        let directory = &self.directory.file;
        let old_name = OsStr::new(&self.temp_name);
        match renameat_with(
            directory,
            old_name,
            directory,
            &self.target_name,
            RenameFlags::EXCHANGE,
        ) {
            Ok(()) => {
                directory.sync_all()?;
                let displaced = open_regular_at(directory, old_name).and_then(|mut file| {
                    file.sync_all()?;
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes)?;
                    Ok(bytes)
                });
                if !displaced.is_ok_and(|bytes| bytes == self.expected) {
                    renameat_with(
                        directory,
                        old_name,
                        directory,
                        &self.target_name,
                        RenameFlags::EXCHANGE,
                    )?;
                    directory.sync_all()?;
                    return Ok(Replacement::Conflict);
                }
                self.directory.validate(&self.parent)?;
                let _ = self.temp.metadata()?;
                Ok(Replacement::Saved {
                    preimage: self.backup_path,
                })
            }
            Err(error) if unix_publish::unsupported(error) => {
                if !self.compatible_replace()? {
                    return Ok(Replacement::Conflict);
                }
                directory.sync_all()?;
                let (displaced, _) = self.directory.read_bytes(old_name)?;
                ensure!(
                    displaced == self.expected,
                    "The replacement was published, but its displaced backup changed during verification"
                );
                self.directory.validate(&self.parent)?;
                Ok(Replacement::Saved {
                    preimage: self.backup_path,
                })
            }
            Err(error)
                if matches!(
                    error,
                    rustix::io::Errno::IO | rustix::io::Errno::TIMEDOUT | rustix::io::Errno::STALE
                ) =>
            {
                Err(anyhow::Error::from(error)
                    .context("The drive did not confirm whether the replacement was published; staging retained"))
            }
            Err(error) => Err(with_cleanup(
                error.into(),
                clean_owned_temp(directory, old_name, &self.temp),
            )),
        }
    }

    fn compatible_replace(&self) -> Result<bool> {
        let directory = &self.directory.file;
        let note = self.target_name.as_os_str();
        let old_name = OsStr::new(&self.temp_name);
        let prepared = format!(".okilum-save-{}", uuid::Uuid::new_v4());
        let current = match self.directory.read_bytes(note) {
            Ok((bytes, _)) => Some(bytes),
            Err(error) if missing(&error) => None,
            Err(error) => {
                return Err(with_cleanup(
                    error,
                    clean_recovery_file(directory, old_name, &self.proposed),
                ))
            }
        };
        if current.as_deref() != Some(self.expected.as_slice()) {
            clean_recovery_file(directory, old_name, &self.proposed)?;
            return Ok(false);
        }
        if let Err(error) = renameat(directory, old_name, directory, prepared.as_str()) {
            return Err(with_cleanup(
                error.into(),
                clean_recovery_file(directory, old_name, &self.proposed),
            ));
        }
        let mut linked = false;
        let mut publication_attempted = false;
        let mut captured = false;
        let result = (|| -> Result<bool> {
            match linkat(directory, note, directory, old_name, AtFlags::empty()) {
                Ok(()) => {}
                Err(rustix::io::Errno::NOENT) => {
                    clean_recovery_file(directory, OsStr::new(&prepared), &self.proposed)?;
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
            linked = true;
            let original = openat(
                directory,
                note,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            );
            let mut original = match original {
                Ok(fd) => File::from(fd),
                Err(rustix::io::Errno::NOENT) => {
                    clean_recovery_file(directory, old_name, &self.expected)?;
                    clean_recovery_file(directory, OsStr::new(&prepared), &self.proposed)?;
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            };
            let mut bytes = Vec::new();
            original.read_to_end(&mut bytes)?;
            // Close before unlinking any alias so NFS clients do not create a `.nfs*` link (#3202).
            drop(original);
            if bytes != self.expected {
                clean_recovery_file(directory, old_name, &self.expected)?;
                clean_recovery_file(directory, OsStr::new(&prepared), &self.proposed)?;
                return Ok(false);
            }
            directory.sync_all()?;
            self.directory.validate(&self.parent)?;
            publication_attempted = true;
            unlinkat(directory, old_name, AtFlags::empty())?;
            linked = false;
            captured = true;
            renameat(directory, note, directory, old_name)?;
            open_regular_at(directory, old_name)?.sync_all()?;
            linked = true;
            directory.sync_all()?;
            let (displaced, _) = self.directory.read_bytes(old_name)?;
            if displaced != self.expected {
                linkat(directory, old_name, directory, note, AtFlags::empty())?;
                directory.sync_all()?;
                unlinkat(directory, old_name, AtFlags::empty())?;
                linked = false;
                captured = false;
                return Ok(false);
            }
            match linkat(
                directory,
                prepared.as_str(),
                directory,
                note,
                AtFlags::empty(),
            ) {
                Ok(()) => {}
                Err(rustix::io::Errno::EXIST) => {
                    let proposed_stat =
                        statat(directory, prepared.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
                    let occupant = statat(directory, note, AtFlags::SYMLINK_NOFOLLOW)?;
                    if proposed_stat.st_dev == occupant.st_dev
                        && proposed_stat.st_ino == occupant.st_ino
                    {
                        return Err(rustix::io::Errno::EXIST.into());
                    }
                    clean_recovery_file(directory, old_name, &self.expected)?;
                    linked = false;
                    captured = false;
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
            directory.sync_all()?;
            unlinkat(directory, prepared.as_str(), AtFlags::empty())?;
            Ok(true)
        })();
        match result {
            Ok(true) => Ok(true),
            outcome => {
                if captured {
                    match restore_captured_note(directory, old_name, note) {
                        Ok(true) => linked = false,
                        Ok(false) => {
                            return outcome.map_err(|error| {
                                error.context("The drive did not confirm whether the replacement was published; backup retained")
                            })
                        }
                        Err(restore) => {
                            return outcome.map_err(|error| {
                                error.context(format!(
                                    "Cannot put the original file back: {restore:#}"
                                ))
                            })
                        }
                    }
                }
                if publication_attempted {
                    match statat(directory, prepared.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
                        Err(rustix::io::Errno::NOENT) => {
                            return outcome.map_err(|error| {
                                error.context("The drive did not confirm whether the replacement was published; backup retained")
                            })
                        }
                        Err(error) => {
                            return outcome.map_err(|original| {
                                original.context(format!(
                                    "Cannot verify unpublished replacement: {error}"
                                ))
                            })
                        }
                        Ok(_) => {}
                    }
                }
                let draft_cleanup =
                    clean_recovery_file(directory, OsStr::new(&prepared), &self.proposed);
                let preimage_cleanup = if linked {
                    clean_recovery_file(directory, old_name, &self.expected)
                } else {
                    Ok(())
                };
                match outcome {
                    Err(error) => Err(with_cleanup(
                        with_cleanup(error, draft_cleanup),
                        preimage_cleanup,
                    )),
                    Ok(false) => {
                        draft_cleanup?;
                        preimage_cleanup?;
                        Ok(false)
                    }
                    Ok(true) => unreachable!(),
                }
            }
        }
    }
}

fn missing(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT)
            || e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

pub fn open_regular_at(directory: &File, name: &OsStr) -> Result<File> {
    let file = File::from(openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.nlink() == 1,
        "Editing requires a regular file without symlinks or hard links"
    );
    Ok(file)
}

pub fn with_cleanup(error: anyhow::Error, cleanup: Result<()>) -> anyhow::Error {
    match cleanup {
        Ok(()) => error,
        Err(cleanup) => error.context(format!("Save cleanup needs attention: {cleanup:#}")),
    }
}

pub fn clean_owned_temp(directory: &File, name: &OsStr, temp: &File) -> Result<()> {
    let metadata = temp.metadata()?;
    let current = match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(current) => current,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        unix_publish::same_identity(&current, &metadata),
        "Temporary save replaced; retained for inspection"
    );
    unlinkat(directory, name, AtFlags::empty())?;
    directory.sync_all()?;
    Ok(())
}

/// After a failed compatible save, link the captured original back to an empty
/// public name. `false`: the name is occupied (perhaps by our own unconfirmed
/// publication), so nothing is touched. Create-only; never clobbers.
pub fn restore_captured_note(directory: &File, captured: &OsStr, note: &OsStr) -> Result<bool> {
    match statat(directory, note, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => return Ok(false),
        Err(rustix::io::Errno::NOENT) => {}
        Err(error) => return Err(error.into()),
    }
    match linkat(directory, captured, directory, note, AtFlags::empty()) {
        Ok(()) => {}
        Err(rustix::io::Errno::EXIST) => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    directory.sync_all()?;
    // The public name now owns the captured inode; drop the private alias so
    // the note keeps a single link.
    unlinkat(directory, captured, AtFlags::empty())
        .context("The original note is back, but its private copy could not be removed")?;
    directory.sync_all()?;
    Ok(true)
}

pub fn clean_recovery_file(directory: &File, name: &OsStr, expected: &[u8]) -> Result<()> {
    let fd = match openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut file = File::from(fd);
    let metadata = file.metadata()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    ensure!(
        metadata.is_file() && bytes == expected,
        "Recovery file changed; retained for inspection"
    );
    let current = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
    ensure!(
        unix_publish::same_identity(&current, &metadata),
        "Recovery file replaced; retained for inspection"
    );
    unlinkat(directory, name, AtFlags::empty())?;
    directory.sync_all()?;
    Ok(())
}
