//! Descriptor-bound Unix directory pinning, exclusive creation, and atomic
//! replacement with displaced `.okilum-save-*` backup (#354, #1915, #3202, #3372).

use crate::check_replacement_cancel;
use crate::unix_publish::{self, flagged_rename as renameat_with};
pub use crate::StagingChanged;
use anyhow::{bail, ensure, Context, Result};
use rustix::fs::{
    linkat, mkdirat, openat, statat, unlinkat, AtFlags, Mode, OFlags, RenameFlags, CWD,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replacement {
    Saved { preimage: PathBuf },
    Conflict,
    ConflictWithBackup { preimage: PathBuf },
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

    /// Identity of `name` as a regular single-link file, never following a
    /// symlink. Refusals carry the shared "symlinks or hard links" text.
    pub fn regular_file_identity(&self, name: &OsStr) -> Result<(u64, u64)> {
        let metadata = open_regular_at(&self.file, name)?.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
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
        if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            let _ = clean_owned_temp(&self.file, OsStr::new(&temporary), &file);
            return Err(error.into());
        }
        Ok(PreparedCreation {
            directory: self,
            parent: parent.to_path_buf(),
            temporary: temporary.clone().into(),
            staged_path: parent.join(&temporary),
            file,
            bytes: bytes.to_vec(),
        })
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
        let staged_path = parent.join(&temp_name);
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
            staged_path,
            expected_identity,
            expected: expected.to_vec(),
            proposed: proposed.to_vec(),
        }))
    }
}

#[cfg(test)]
thread_local! {
    /// Substitutes or mutates the exposed staging entry at the commit boundary.
    static BEFORE_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
thread_local! {
    static AFTER_EXCHANGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    static BEFORE_PUBLICATION_SYNC: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

fn after_exchange() {
    #[cfg(test)]
    if let Some(hook) = AFTER_EXCHANGE.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
}

fn sync_publication(directory: &File) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(hook) = BEFORE_PUBLICATION_SYNC.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
    directory.sync_all()
}

fn before_rename() {
    #[cfg(test)]
    if let Some(hook) = BEFORE_RENAME.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
}

/// Read the open inode from its start, without resolving its name again.
fn read_from_start(file: &File) -> Result<Vec<u8>> {
    let mut reader = file;
    reader.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `name` still names the inode behind `file`, which has no other link and
/// still holds exactly `expected` (#3372).
fn staged_intact(directory: &File, name: &OsStr, file: &File, expected: &[u8]) -> Result<bool> {
    let stat = match statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    Ok(unix_publish::same_identity(&stat, &metadata)
        && metadata.is_file()
        && metadata.nlink() == 1
        && read_from_start(file)? == expected)
}

/// A separate file and pinned directory for publication. The verifier's
/// staging name lives in the destination folder, where a sync client can
/// replace it or keep writing through a previously opened descriptor. We
/// publish a private copy of the verified bytes, never that mutable entry.
struct Publication<'a> {
    parent: &'a File,
    directory: File,
    name: String,
    file: File,
    keep: bool,
}

impl<'a> Publication<'a> {
    const ENTRY: &'static str = "file";

    fn new(parent: &'a File, prefix: &str, bytes: &[u8]) -> Result<Self> {
        let name = format!("{prefix}{}", uuid::Uuid::new_v4());
        mkdirat(parent, name.as_str(), Mode::RWXU)?;
        let directory = File::from(openat(
            parent,
            name.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let file = match openat(
            &directory,
            Self::ENTRY,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(file) => File::from(file),
            Err(error) => {
                let _ = unlinkat(parent, name.as_str(), AtFlags::REMOVEDIR);
                return Err(error.into());
            }
        };
        let mut publication = Self {
            parent,
            directory,
            name,
            file,
            keep: false,
        };
        publication.file.write_all(bytes)?;
        Ok(publication)
    }

    fn entry(&self) -> &OsStr {
        OsStr::new(Self::ENTRY)
    }

    fn verify_and_sync(&self, permissions: fs::Permissions, bytes: &[u8]) -> Result<()> {
        self.file.set_permissions(permissions)?;
        self.file.sync_all()?;
        ensure!(
            staged_intact(&self.directory, self.entry(), &self.file, bytes)?,
            StagingChanged("The private publication changed before commit".into())
        );
        Ok(())
    }

    fn sync(&self) -> std::io::Result<()> {
        self.directory.sync_all()?;
        sync_publication(self.parent)
    }
}

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        // The entry might now hold the displaced original. Only remove it if
        // it still belongs to the proposed file, and never recurse.
        let _ = clean_owned_temp(&self.directory, self.entry(), &self.file);
        let same_directory = statat(self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .ok()
            .zip(self.directory.metadata().ok())
            .is_some_and(|(stat, meta)| unix_publish::same_identity(&stat, &meta));
        if same_directory {
            let _ = unlinkat(self.parent, self.name.as_str(), AtFlags::REMOVEDIR);
        }
    }
}

pub struct PreparedCreation<'a> {
    directory: &'a Directory,
    parent: PathBuf,
    temporary: OsString,
    staged_path: PathBuf,
    file: File,
    bytes: Vec<u8>,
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
        read_from_start(&self.file)
    }

    /// Publish a private read-back copy of the verified bytes, exclusively.
    pub fn publish_no_replace(
        self,
        target_name: &OsStr,
    ) -> std::result::Result<(), PublishCreateError<'a>> {
        self.publish_no_replace_with(target_name, || Ok(()))
    }

    /// Run the last fallible check after preparing the private copy.
    pub fn publish_no_replace_with(
        mut self,
        target_name: &OsStr,
        before_publish: impl FnOnce() -> Result<()>,
    ) -> std::result::Result<(), PublishCreateError<'a>> {
        let directory = &self.directory.file;
        let publication = Publication::new(directory, ".okilum-create-", &self.bytes)
            .map_err(PublishCreateError::Other)?;
        before_rename();
        self.directory
            .validate(&self.parent)
            .map_err(PublishCreateError::Other)?;
        if !staged_intact(directory, &self.temporary, &self.file, &self.bytes)
            .map_err(PublishCreateError::Other)?
        {
            self.temporary.clear();
            return Err(PublishCreateError::Other(
                StagingChanged(
                    "The prepared file changed after verification; nothing was published".into(),
                )
                .into(),
            ));
        }
        publication
            .verify_and_sync(
                self.file
                    .metadata()
                    .map_err(|error| PublishCreateError::Other(error.into()))?
                    .permissions(),
                &self.bytes,
            )
            .map_err(PublishCreateError::Other)?;
        before_publish().map_err(PublishCreateError::Other)?;
        match unix_publish::no_replace(
            &publication.directory,
            publication.entry(),
            directory,
            target_name,
        ) {
            Ok(()) => {
                if !staged_intact(directory, target_name, &publication.file, &self.bytes)
                    .unwrap_or(false)
                {
                    return Err(PublishCreateError::Other(withdraw(
                        directory,
                        target_name,
                        &publication.file,
                    )));
                }
                publication
                    .sync()
                    .context("The verified file exists, but its folder could not be synced")
                    .map_err(PublishCreateError::Other)
            }
            Err(rustix::io::Errno::EXIST) => Err(PublishCreateError::AlreadyExists(self)),
            Err(error) => Err(PublishCreateError::Other(error.into())),
        }
    }
}

fn withdraw(directory: &File, target_name: &OsStr, published: &File) -> anyhow::Error {
    let retained = format!(".okilum-create-{}", uuid::Uuid::new_v4());
    let moved = (|| -> Result<()> {
        let stat = statat(directory, target_name, AtFlags::SYMLINK_NOFOLLOW)?;
        ensure!(
            unix_publish::same_identity(&stat, &published.metadata()?),
            "the public name now holds another file"
        );
        unix_publish::no_replace(directory, target_name, directory, OsStr::new(&retained))?;
        directory.sync_all()?;
        Ok(())
    })();
    StagingChanged(match moved {
        Ok(()) => format!(
            "The new file changed after verification; it was withdrawn and kept as {retained}"
        ),
        Err(error) => {
            format!("The new file changed after verification and could not be withdrawn: {error:#}")
        }
    })
    .into()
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
    staged_path: PathBuf,
    expected_identity: (u64, u64),
    expected: Vec<u8>,
    proposed: Vec<u8>,
}

impl PreparedReplacement<'_> {
    pub fn prepared_path(&self) -> &Path {
        &self.staged_path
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
        read_from_start(&self.temp)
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
        self.commit_before_with_cancel(before_exchange, None)
    }

    /// Honor cancellation at the last checkpoint before the exchange.
    /// Check both sides afterwards and reverse a displaced-source conflict
    /// only while our proposal is intact.
    pub fn commit_before_with_cancel(
        self,
        before_exchange: impl FnOnce(),
        cancel: Option<&AtomicBool>,
    ) -> Result<Replacement> {
        self.directory.validate(&self.parent)?;
        before_exchange();
        let directory = &self.directory.file;
        let staged_name = OsStr::new(&self.temp_name);
        let mut publication = Publication::new(directory, ".okilum-save-", &self.proposed)?;
        before_rename();
        if !staged_intact(directory, staged_name, &self.temp, &self.proposed)? {
            return Err(StagingChanged(format!(
                "The prepared file changed after verification; the original was not replaced and the staging file {} was kept",
                self.temp_name
            ))
            .into());
        }

        let mut source = open_regular_at(directory, &self.target_name)?;
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes)?;
        let metadata = source.metadata()?;
        if bytes != self.expected || (metadata.dev(), metadata.ino()) != self.expected_identity {
            self.discard()?;
            return Ok(Replacement::Conflict);
        }
        let permissions = metadata.permissions();
        publication.verify_and_sync(permissions.clone(), &self.proposed)?;
        // Make the private recovery location durable before the exchange.
        source.sync_all()?;
        publication.directory.sync_all()?;
        clean_owned_temp(directory, staged_name, &self.temp)?;
        self.directory.validate(&self.parent)?;
        if source.metadata()?.permissions() != permissions {
            return Ok(Replacement::Conflict);
        }

        let backup = self
            .parent
            .join(&publication.name)
            .join(publication.entry());
        let exchange = || {
            renameat_with(
                &publication.directory,
                publication.entry(),
                directory,
                &self.target_name,
                RenameFlags::EXCHANGE,
            )
        };
        check_replacement_cancel(cancel)?;
        match exchange() {
            Ok(()) => {}
            Err(error) if unix_publish::unsupported(error) => {
                bail!(anyhow::Error::from(error).context(
                    "This drive cannot replace a file atomically; the original was not changed. Save a new copy instead",
                ));
            }
            Err(error) => {
                publication.keep = true;
                return Err(anyhow::Error::from(error).context(format!(
                    "The drive did not confirm the replacement; inspect the original name and the retained file at {}",
                    backup.display()
                )));
            }
        }

        after_exchange();
        let displaced_matches = open_regular_at(&publication.directory, publication.entry())
            .and_then(|mut file| {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                let metadata = file.metadata()?;
                Ok(bytes == self.expected
                    && (metadata.dev(), metadata.ino()) == self.expected_identity
                    && metadata.permissions() == permissions)
            })
            .unwrap_or(false);
        let published_matches = staged_intact(
            directory,
            &self.target_name,
            &publication.file,
            &self.proposed,
        )
        .unwrap_or(false);
        if !published_matches {
            // The public name may already reflect a subsequent write or
            // rename. Leave that revision in place with the preimage retained.
            publication.keep = true;
            publication.sync().with_context(|| {
                format!(
                    "The public file changed and folder sync failed; inspect the preimage at {}",
                    backup.display()
                )
            })?;
            return Ok(Replacement::ConflictWithBackup { preimage: backup });
        }
        if !displaced_matches {
            let reversal = exchange();
            publication.keep = reversal.is_err();
            reversal.with_context(|| format!(
                "The PDF replacement raced and could not be reversed; inspect the original and the backup at {}",
                backup.display()
            ))?;
            publication
                .sync()
                .context("The original was put back but its folder could not be synced")?;
            return Ok(Replacement::Conflict);
        }
        publication.keep = true;
        publication.sync().with_context(|| {
            format!(
            "The verified replacement is visible but could not be synced; the original is at {}",
            backup.display()
        )
        })?;
        self.directory.validate(&self.parent).with_context(|| {
            format!(
                "The replacement completed in the pinned folder; the original was retained in {}",
                publication.name
            )
        })?;
        Ok(Replacement::Saved { preimage: backup })
    }
}

/// Whether `error` comes from refusing to follow a symbolic link.
pub fn is_symlink_refusal(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::LOOP)
            || cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn service_files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(prefix)
            })
            .collect()
    }

    fn change_staged_before_rename(path: PathBuf) {
        BEFORE_RENAME.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || fs::write(path, b"changed").unwrap()));
        });
    }

    #[test]
    fn create_rejects_a_substituted_staging_entry_at_publication() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let directory = Directory::open(&parent).unwrap();
        let plan = directory.prepare_create(&parent, b"verified").unwrap();
        assert_eq!(plan.read_staged().unwrap(), b"verified");
        let staged = plan.staged_path().to_owned();
        let renamed = parent.join("verified-stage");
        BEFORE_RENAME.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                fs::rename(&staged, renamed).unwrap();
                fs::write(staged, b"substituted").unwrap();
            }));
        });
        let Err(PublishCreateError::Other(error)) = plan.publish_no_replace(OsStr::new("out"))
        else {
            panic!("a substituted staging entry must fail");
        };
        assert!(error.is::<StagingChanged>(), "{error:#}");
        assert!(!parent.join("out").exists());
    }

    #[test]
    fn replace_has_the_current_source_mode_at_first_visibility() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let note = parent.join("note");
        fs::write(&note, b"original").unwrap();
        fs::set_permissions(&note, fs::Permissions::from_mode(0o644)).unwrap();
        let directory = Directory::open(&parent).unwrap();
        let identity = directory.regular_file_identity(OsStr::new("note")).unwrap();
        let plan = directory
            .prepare_replace(
                &parent,
                OsStr::new("note"),
                identity,
                b"original",
                b"verified",
            )
            .unwrap()
            .unwrap();
        assert_eq!(plan.read_staged().unwrap(), b"verified");
        let visible = note.clone();
        AFTER_EXCHANGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(fs::read(&visible).unwrap(), b"verified");
                assert_eq!(fs::metadata(&visible).unwrap().mode() & 0o777, 0o600);
            }));
        });
        assert!(matches!(
            plan.commit_before(|| {
                fs::set_permissions(&note, fs::Permissions::from_mode(0o600)).unwrap();
            })
            .unwrap(),
            Replacement::Saved { .. }
        ));
        assert!(AFTER_EXCHANGE.with(|hook| hook.borrow().is_none()));
    }

    #[test]
    fn replacement_cancellation_stops_at_the_exchange() {
        use std::sync::{atomic::Ordering, Arc};

        for after_exchange in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let parent = dir.path().canonicalize().unwrap();
            let name = OsStr::new("note");
            let note = parent.join(name);
            fs::write(&note, b"original").unwrap();
            let directory = Directory::open(&parent).unwrap();
            let identity = directory.regular_file_identity(name).unwrap();
            let plan = directory
                .prepare_replace(&parent, name, identity, b"original", b"verified")
                .unwrap()
                .unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            let hook_flag = Arc::clone(&cancel);
            let hook = Box::new(move || hook_flag.store(true, Ordering::Release));
            if after_exchange {
                AFTER_EXCHANGE.with(|slot| *slot.borrow_mut() = Some(hook));
            } else {
                BEFORE_RENAME.with(|slot| *slot.borrow_mut() = Some(hook));
            }

            let result = plan.commit_before_with_cancel(|| {}, Some(&cancel));
            assert!(cancel.load(Ordering::Acquire), "the boundary hook ran");
            if after_exchange {
                let Replacement::Saved { preimage } = result.unwrap() else {
                    panic!("expected a saved replacement");
                };
                assert_eq!(fs::read(&note).unwrap(), b"verified");
                assert_eq!(fs::read(preimage).unwrap(), b"original");
            } else {
                assert!(result.unwrap_err().is::<crate::ReplacementCancelled>());
                assert_eq!(fs::read(&note).unwrap(), b"original");
                assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
            }
        }
    }

    #[test]
    fn replace_reverses_a_failed_exchange_before_directory_sync() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let note = parent.join("note");
        fs::write(&note, b"original").unwrap();
        let directory = Directory::open(&parent).unwrap();
        let identity = directory.regular_file_identity(OsStr::new("note")).unwrap();
        let plan = directory
            .prepare_replace(
                &parent,
                OsStr::new("note"),
                identity,
                b"original",
                b"verified",
            )
            .unwrap()
            .unwrap();
        let staged = plan.prepared_path().to_owned();
        change_staged_before_rename(staged);
        let visible = note.clone();
        BEFORE_PUBLICATION_SYNC.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(
                    fs::read(visible).unwrap(),
                    b"original",
                    "interruption at directory sync must leave the original at its name"
                );
            }));
        });
        let error = plan.commit().unwrap_err();
        assert!(error.is::<StagingChanged>(), "{error:#}");
        // A pre-publication refusal has no directory sync to interrupt.
        BEFORE_PUBLICATION_SYNC.with(|hook| hook.borrow_mut().take());
        assert_eq!(fs::read(note).unwrap(), b"original");
    }

    #[test]
    fn replace_only_syncs_after_reversing_a_displaced_revision_conflict() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let note = parent.join("note");
        fs::write(&note, b"original").unwrap();
        fs::set_permissions(&note, fs::Permissions::from_mode(0o644)).unwrap();
        let original = File::open(&note).unwrap();
        let directory = Directory::open(&parent).unwrap();
        let identity = directory.regular_file_identity(OsStr::new("note")).unwrap();
        let plan = directory
            .prepare_replace(
                &parent,
                OsStr::new("note"),
                identity,
                b"original",
                b"verified",
            )
            .unwrap()
            .unwrap();
        AFTER_EXCHANGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                original
                    .set_permissions(fs::Permissions::from_mode(0o600))
                    .unwrap();
            }));
        });
        let visible = note.clone();
        BEFORE_PUBLICATION_SYNC.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(fs::read(visible).unwrap(), b"original");
            }));
        });
        assert_eq!(plan.commit().unwrap(), Replacement::Conflict);
        assert!(BEFORE_PUBLICATION_SYNC.with(|hook| hook.borrow().is_none()));
        assert_eq!(fs::metadata(note).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn replace_keeps_external_edits_after_exchange() {
        for rename_over in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let parent = dir.path().canonicalize().unwrap();
            let note = parent.join("note");
            fs::write(&note, b"original").unwrap();
            let directory = Directory::open(&parent).unwrap();
            let name = OsStr::new("note");
            let identity = directory.regular_file_identity(name).unwrap();
            let plan = directory
                .prepare_replace(&parent, name, identity, b"original", b"verified")
                .unwrap()
                .unwrap();
            let edited = note.clone();
            AFTER_EXCHANGE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    if rename_over {
                        let incoming = edited.with_extension("edit");
                        fs::write(&incoming, b"late edit").unwrap();
                        fs::rename(incoming, edited).unwrap();
                    } else {
                        fs::write(edited, b"late edit").unwrap();
                    }
                }));
            });
            let outcome = plan.commit();
            assert_eq!(fs::read(&note).unwrap(), b"late edit");
            let Replacement::ConflictWithBackup { preimage } = outcome.unwrap() else {
                panic!("expected a conflict with the preimage path");
            };
            let backups = service_files(&parent, ".okilum-save-");
            assert_eq!(backups.len(), 1);
            assert_eq!(preimage, backups[0].join("file"));
            assert_eq!(fs::read(preimage).unwrap(), b"original");
        }
    }

    #[test]
    fn create_refuses_a_write_to_staging_at_publication() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let directory = Directory::open(&parent).unwrap();
        let prepared = directory.prepare_create(&parent, b"verified").unwrap();
        assert_eq!(prepared.read_staged().unwrap(), b"verified");
        change_staged_before_rename(prepared.staged_path().to_path_buf());
        let Err(PublishCreateError::Other(error)) = prepared.publish_no_replace(OsStr::new("out"))
        else {
            panic!("a changed publication must fail");
        };
        assert!(error.is::<StagingChanged>(), "{error:#}");
        assert!(
            !parent.join("out").exists(),
            "the changed stage was never published"
        );
        let retained = service_files(&parent, ".okilum-create-");
        assert_eq!(retained.len(), 1, "{error:#}");
        assert_eq!(fs::read(&retained[0]).unwrap(), b"changed");
    }

    #[test]
    fn replace_refuses_a_write_to_staging_at_publication() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        fs::write(parent.join("note"), b"original").unwrap();
        let directory = Directory::open(&parent).unwrap();
        let identity = directory.regular_file_identity(OsStr::new("note")).unwrap();
        let plan = directory
            .prepare_replace(
                &parent,
                OsStr::new("note"),
                identity,
                b"original",
                b"verified",
            )
            .unwrap()
            .unwrap();
        assert_eq!(plan.read_staged().unwrap(), b"verified");
        change_staged_before_rename(plan.prepared_path().to_path_buf());
        let staged = plan.prepared_path().to_path_buf();
        let error = plan.commit().unwrap_err();
        assert!(error.is::<StagingChanged>(), "{error:#}");
        assert_eq!(fs::read(parent.join("note")).unwrap(), b"original");
        let meta = fs::metadata(parent.join("note")).unwrap();
        assert_eq!((meta.dev(), meta.ino()), identity, "original inode is back");
        assert_eq!(fs::read(staged).unwrap(), b"changed");
    }
}
