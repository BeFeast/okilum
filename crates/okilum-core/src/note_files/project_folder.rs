//! A new folder with its notes, made by one action and offered for Undo
//! (#3400, «Create project folder»).
//!
//! Undo never deletes and never puts anything back. It first checks that the
//! folder is still exactly what was created: the same folder object, holding
//! only the created notes, each the same file object with the same bytes.
//! Then it hands the whole folder to `trash`, a recoverable move (the system
//! Trash in the app, which records the original path and then moves the
//! folder with one rename). Whatever another writer does between that check
//! and the move ends up in Trash under its original path, or stays where it
//! is. A crash leaves nothing under a hidden name, nothing is restored over
//! another writer's item, and a write through a handle that was open all
//! along lands in the file that is now in Trash.
//!
//! The folder is made under a private `.okilum-create-*` name (Sync ignores
//! it), the notes are created inside it through its own handle, and only
//! then is it published with one no-replace rename. It never exists at its
//! name without its notes, so no other writer can replace an empty project
//! folder before the notes are written into it.
//!
//! Receipts: a note's identity is read from the handle that created it
//! (`O_CREAT | O_EXCL`, Windows `CREATE_NEW`). No system call here creates a
//! folder and returns its handle, so the folder's identity is read from its
//! private name right after it was made, and only while it is still empty.
//! A receipt only decides whether Undo offers the recoverable move; it never
//! licenses a deletion.
use anyhow::{bail, ensure, Context, Result};
use okilum_write_authority::FolderIdentity;
use std::ffi::OsStr;
use std::path::{Component, Path};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CreatedNote {
    name: String,
    source: Vec<u8>,
    identity: Option<FolderIdentity>,
}

/// A folder and the notes one create call put into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedFolder {
    /// Vault-relative, `/`-separated.
    relative: String,
    /// `None` when the folder's identity could not be read before it was
    /// published (a drive without exclusive rename); Undo then keeps it.
    identity: Option<FolderIdentity>,
    notes: Vec<CreatedNote>,
}

/// The folder's receipt and one receipt per note, in order.
type Receipts = (Option<FolderIdentity>, Vec<Option<FolderIdentity>>);

/// Create `relative` (missing parents too) holding exactly `notes`
/// (`name`, bytes). Fails without touching anything at `relative` when
/// something is there already. Parents this call made stay even when Undo
/// later moves the folder to Trash: an empty folder holds no content, and
/// removing one by name could remove another writer's.
pub fn create_folder_with_notes(
    root: &Path,
    relative: &Path,
    notes: &[(&str, &[u8])],
) -> Result<CreatedFolder> {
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
        let (identity, receipts) = platform::create(root, parent, name, notes)?;
        if let Some(identity) = &identity {
            made.record(&root.join(relative), identity.clone());
        }
        Ok(CreatedFolder {
            relative: crate::vault::note_path(relative),
            identity,
            notes: notes
                .iter()
                .zip(receipts)
                .map(|((name, source), identity)| CreatedNote {
                    name: (*name).to_owned(),
                    source: source.to_vec(),
                    identity,
                })
                .collect(),
        })
    })
}

impl CreatedFolder {
    pub fn relative(&self) -> &str {
        &self.relative
    }

    /// Whether the folder is still exactly what was created. The error says
    /// what changed. Reads only.
    pub fn unchanged(&self, root: &Path) -> Result<()> {
        let identity = self.identity.as_ref().with_context(|| {
            format!(
                "{} was kept: this drive could not record which folder Okilum created",
                self.relative
            )
        })?;
        platform::unchanged(root, self, identity)
    }

    /// Undo: when the folder is unchanged, hand it whole to `trash`, a
    /// recoverable move (`root`, vault-relative path). Never deletes. When it
    /// changed, nothing is done and the error says why.
    pub fn discard(
        &self,
        root: &Path,
        trash: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<()> {
        self.unchanged(root)?;
        #[cfg(all(test, unix))]
        hooks::run(&hooks::AFTER_CHECK);
        trash(root, &self.native_relative())
            .with_context(|| format!("{} could not be moved to Trash; it was kept", self.relative))
    }

    /// The relative path with this platform's separators.
    fn native_relative(&self) -> std::path::PathBuf {
        self.relative.split('/').collect()
    }

    fn note_relative(&self, note: &CreatedNote) -> String {
        format!("{}/{}", self.relative, note.name)
    }

    fn sorted_names(&self) -> Vec<&OsStr> {
        let mut names: Vec<_> = self
            .notes
            .iter()
            .map(|note| OsStr::new(&note.name))
            .collect();
        names.sort();
        names
    }

    fn check_note(
        &self,
        note: &CreatedNote,
        identity: Option<FolderIdentity>,
        bytes: &[u8],
    ) -> Result<()> {
        let relative = self.note_relative(note);
        ensure!(
            note.identity.is_some() && identity == note.identity,
            "{relative} was replaced; nothing was undone"
        );
        ensure!(
            bytes == note.source,
            "{relative} changed after it was created; nothing was undone"
        );
        Ok(())
    }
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
        /// After Undo's check, before the move to Trash.
        pub static AFTER_CHECK: Hook = const { Cell::new(None) };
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
    use rustix::fs::{fsync, mkdirat, open, openat, statat, unlinkat, AtFlags, Mode, OFlags};
    use rustix::io::Errno;
    use std::fs::File;
    use std::io::{Read as _, Write as _};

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

    fn entries(folder: &File) -> Result<Vec<std::ffi::OsString>> {
        use std::os::unix::ffi::OsStrExt as _;
        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(folder)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b"..") {
                names.push(OsStr::from_bytes(name).to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    pub(super) fn create(
        root: &Path,
        parent: &Path,
        name: &OsStr,
        notes: &[(&str, &[u8])],
    ) -> Result<Receipts> {
        let parent = walk(root, parent)?;
        match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => bail!("The destination already exists"),
            Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
        let staging = format!(".okilum-create-{}", uuid::Uuid::new_v4());
        mkdirat(&parent, staging.as_str(), Mode::from_bits_truncate(0o755))?;
        #[cfg(test)]
        hooks::run(&hooks::STAGED);
        let folder = File::from(openat(
            &parent,
            staging.as_str(),
            directory_flags(),
            Mode::empty(),
        )?);
        // Only a folder that is still empty can be the one just made. Anything
        // else at the private name belongs to someone else and is left alone.
        ensure!(
            entries(&folder)?.is_empty(),
            "The new folder changed before anything was written into it"
        );
        let identity = FolderIdentity::from_file(&folder).ok();
        let mut made = Vec::new();
        let result = fill_and_publish(&parent, &staging, &folder, name, notes, &mut made);
        if result.is_err() {
            // Only Okilum's own notes in its private folder, through that
            // folder's handle; the folder itself only if empty.
            for note in made {
                let _ = unlinkat(&folder, note, AtFlags::empty());
            }
            let _ = unlinkat(&parent, staging.as_str(), AtFlags::REMOVEDIR);
        }
        let (published, receipts) = result?;
        Ok((identity.filter(|_| published), receipts))
    }

    /// Returns whether the folder was published by one exclusive rename
    /// (its receipt is then valid), and the notes' receipts.
    fn fill_and_publish<'a>(
        parent: &OwnedFd,
        staging: &str,
        folder: &File,
        name: &OsStr,
        notes: &[(&'a str, &[u8])],
        made: &mut Vec<&'a str>,
    ) -> Result<(bool, Vec<Option<FolderIdentity>>)> {
        let mut receipts = Vec::new();
        for (note, source) in notes {
            let mut file = File::from(openat(
                folder,
                *note,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o644),
            )?);
            made.push(note);
            file.write_all(source)?;
            file.sync_all()?;
            receipts.push(FolderIdentity::from_file(&file).ok());
        }
        fsync(folder)?;
        match crate::unix_publish::flagged_rename(
            parent,
            OsStr::new(staging),
            parent,
            name,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => {
                made.clear();
                #[cfg(test)]
                hooks::run(&hooks::AFTER_PUBLISH);
                fsync(parent)?;
                Ok((true, receipts))
            }
            Err(error) if crate::unix_publish::unsupported(error) => {
                // No exclusive folder rename on this drive: make the folder
                // with exclusive mkdir and move each note in with an
                // exclusive link. No folder receipt, so Undo keeps it.
                mkdirat(parent, name, Mode::from_bits_truncate(0o755))
                    .context("The destination already exists")?;
                let published = openat(parent, name, directory_flags(), Mode::empty())?;
                for (note, _) in notes {
                    crate::unix_publish::no_replace_compatible(
                        folder,
                        OsStr::new(note),
                        &published,
                        OsStr::new(note),
                    )?;
                }
                made.clear();
                unlinkat(parent, staging, AtFlags::REMOVEDIR)?;
                fsync(&published)?;
                fsync(parent)?;
                Ok((false, receipts))
            }
            Err(Errno::EXIST | Errno::NOTEMPTY) => bail!("The destination already exists"),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn unchanged(
        root: &Path,
        created: &CreatedFolder,
        identity: &FolderIdentity,
    ) -> Result<()> {
        let relative = &created.relative;
        let path = Path::new(relative);
        let parent = walk(root, path.parent().unwrap_or_else(|| Path::new("")))
            .with_context(|| format!("{relative} was moved; nothing was undone"))?;
        let name = path.file_name().context("Missing folder name")?;
        let folder = File::from(
            openat(&parent, name, directory_flags(), Mode::empty()).map_err(
                |error| match error {
                    Errno::NOENT => anyhow::anyhow!("{relative} is already gone"),
                    _ => anyhow::anyhow!("{relative} was replaced; nothing was undone"),
                },
            )?,
        );
        ensure!(
            FolderIdentity::from_file(&folder).ok().as_ref() == Some(identity),
            "{relative} was replaced; nothing was undone"
        );
        ensure!(
            entries(&folder)?
                .iter()
                .map(|name| name.as_os_str())
                .collect::<Vec<_>>()
                == created.sorted_names(),
            "{relative} has other files now; nothing was undone"
        );
        for note in &created.notes {
            let mut file = File::from(
                openat(
                    &folder,
                    note.name.as_str(),
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .with_context(|| {
                    format!(
                        "{} was replaced; nothing was undone",
                        created.note_relative(note)
                    )
                })?,
            );
            let identity = file
                .metadata()?
                .is_file()
                .then(|| FolderIdentity::from_file(&file).ok())
                .flatten();
            let mut bytes = Vec::new();
            (&mut file)
                .take(note.source.len() as u64 + 1)
                .read_to_end(&mut bytes)?;
            created.check_note(note, identity, &bytes)?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::windows_files::Directory;

    fn entries(path: &Path) -> Result<Vec<std::ffi::OsString>> {
        let mut names = std::fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    pub(super) fn create(
        root: &Path,
        parent: &Path,
        name: &OsStr,
        notes: &[(&str, &[u8])],
    ) -> Result<Receipts> {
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
        let mut made = Vec::new();
        let filled = (|| -> Result<Receipts> {
            // The pin on the private folder ends before it is renamed.
            let folder = Directory::open(&staging)?;
            // Only a folder that is still empty can be the one just made.
            ensure!(
                entries(folder.path())?.is_empty(),
                "The new folder changed before anything was written into it"
            );
            let identity = folder.folder_identity().ok();
            let mut receipts = Vec::new();
            for (note, source) in notes {
                receipts.push(folder.create_identified(OsStr::new(note), source)?);
                made.push(*note);
            }
            Ok((identity, receipts))
        })();
        let result = filled.and_then(|receipts| {
            crate::windows_files::move_no_replace(&staging, &destination)
                .context("The destination already exists")?;
            Ok(receipts)
        });
        if result.is_err() {
            for note in made {
                let _ = std::fs::remove_file(staging.join(note));
            }
            let _ = std::fs::remove_dir(&staging);
        }
        result
    }

    pub(super) fn unchanged(
        root: &Path,
        created: &CreatedFolder,
        identity: &FolderIdentity,
    ) -> Result<()> {
        let relative = &created.relative;
        let path = root.join(created.native_relative());
        if !path.exists() {
            bail!("{relative} is already gone");
        }
        let folder = Directory::open(&path)
            .with_context(|| format!("{relative} was replaced; nothing was undone"))?;
        ensure!(
            folder.folder_identity().ok().as_ref() == Some(identity),
            "{relative} was replaced; nothing was undone"
        );
        ensure!(
            entries(folder.path())?
                .iter()
                .map(|name| name.as_os_str())
                .collect::<Vec<_>>()
                == created.sorted_names(),
            "{relative} has other files now; nothing was undone"
        );
        for note in &created.notes {
            let (file, bytes, _) = folder.read(OsStr::new(&note.name)).with_context(|| {
                format!(
                    "{} was replaced; nothing was undone",
                    created.note_relative(note)
                )
            })?;
            created.check_note(note, FolderIdentity::from_file(&file).ok(), &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
