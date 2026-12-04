//! Filesystem binding for a type change. The document and its metadata live in
//! the same pinned directory through verification and publication.
use super::*;
use anyhow::Context as _;
use std::{ffi::OsStr, fs, io::Write};

#[cfg(unix)]
use okilum_safe_write::unix_files::Directory;
#[cfg(windows)]
use okilum_safe_write::windows_files::Directory;

#[cfg(unix)]
type Identity = (u64, u64, Option<std::time::SystemTime>);
#[cfg(windows)]
type Identity = okilum_safe_write::windows_files::Identity;

/// A write-ahead record in draft.json. The destination can only take over
/// after the source name disappears and the destination has the moved ID.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(in crate::reader_untitled) struct PendingMove {
    destination: String,
    identity: Identity,
}

impl PendingMove {
    pub(in crate::reader_untitled) fn resolve(&self, source: &Path) -> Option<String> {
        let from = source.file_name()?.to_str()?;
        let folder = Directory::open(source.parent()?).ok()?;
        self.resolve_bound(&folder, from).ok().flatten()
    }

    fn resolve_bound(&self, folder: &Directory, from: &str) -> anyhow::Result<Option<String>> {
        ensure!(
            is_document_name(from)
                && is_document_name(&self.destination)
                && self.destination != from,
            "Invalid draft type change record"
        );
        let source_exists = folder.entry_exists(OsStr::new(from))?;
        let destination_exists = folder.entry_exists(OsStr::new(&self.destination))?;
        match (source_exists, destination_exists) {
            (true, false) => {
                identity(folder, from)?;
                Ok(Some(from.into()))
            }
            (false, true) if identity(folder, &self.destination)? == self.identity => {
                Ok(Some(self.destination.clone()))
            }
            _ => Ok(None),
        }
    }
}

fn identity(folder: &Directory, name: &str) -> anyhow::Result<Identity> {
    file_identity(&open_source(folder, name)?)
}

/// Keep the original source open across validation so that its file ID cannot
/// be reused. A legitimate editor save can publish a new source inode.
pub(super) struct BoundDraft {
    folder: Directory,
    source: fs::File,
    meta: Meta,
}

impl BoundDraft {
    pub(super) fn open(session: &Path, file: &Path) -> anyhow::Result<(discard::Target, Self)> {
        let (session, file) = discard::Target::paths(session, file, DIRECTORY)?;
        let folder = Directory::open(file.parent().context("Missing draft folder")?)?;
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid draft document name")?;
        let meta = read_bound_meta(&folder)?;
        let source = open_source(&folder, name)?;
        let bound = Self {
            folder,
            source,
            meta: meta.clone(),
        };
        let target = discard::Target {
            session,
            file,
            meta,
        };
        let name = target
            .file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        bound.verify(&target, name)?;
        Ok((target, bound))
    }

    pub(super) fn verify_no_siblings(&self, from: &str) -> anyhow::Result<()> {
        for sibling in TYPES
            .iter()
            .map(DraftType::file_name)
            .filter(|name| name != from)
        {
            if self.folder.entry_exists(OsStr::new(&sibling))? {
                anyhow::bail!("The draft folder already holds «{sibling}»");
            }
        }
        Ok(())
    }

    pub(super) fn verify(&self, target: &discard::Target, name: &str) -> anyhow::Result<()> {
        self.verify_meta(target, name, &self.meta)
    }

    fn verify_meta(
        &self,
        target: &discard::Target,
        name: &str,
        expected: &Meta,
    ) -> anyhow::Result<()> {
        #[cfg(unix)]
        self.folder.validate(target.folder())?;
        #[cfg(windows)]
        ensure!(
            self.folder.identities()? == Directory::open(target.folder())?.identities()?,
            "The draft folder changed"
        );
        let meta = read_bound_meta(&self.folder)?;
        ensure!(&meta == expected, "The draft metadata changed");
        let from = meta.document.as_deref().unwrap_or(FILE);
        let active = match meta.retype {
            Some(pending) => pending.resolve_bound(&self.folder, from)?,
            None => Some(from.into()),
        };
        ensure!(
            active.as_deref() == Some(name),
            "The draft changed its type"
        );
        ensure!(
            identity(&self.folder, name)? == file_identity(&self.source)?,
            "The draft document was replaced"
        );
        Ok(())
    }

    pub(super) fn after_save(
        &mut self,
        target: &discard::Target,
        name: &str,
        editor: &FileEditor,
    ) -> anyhow::Result<()> {
        self.source = open_source(&self.folder, name)?;
        editor.verify_saved_file(&self.source)?;
        self.verify(target, name)
    }

    pub(super) fn rename(
        self,
        target: &discard::Target,
        from: &str,
        to: &str,
    ) -> anyhow::Result<()> {
        self.verify(target, from)?;
        self.verify_no_siblings(from)?;
        let id = file_identity(&self.source)?;
        let mut pending = self.meta.clone();
        pending.document = Some(from.into());
        pending.retype = Some(PendingMove {
            destination: to.into(),
            identity: id,
        });
        self.write_meta(target.folder(), &pending)?;

        let moved = self.verify_meta(target, from, &pending).and_then(|()| {
            #[cfg(unix)]
            {
                rustix::fs::renameat_with(
                    &self.folder.file,
                    from,
                    &self.folder.file,
                    to,
                    rustix::fs::RenameFlags::NOREPLACE,
                )?;
                Ok(())
            }
            #[cfg(windows)]
            {
                self.folder
                    .rename_identified(OsStr::new(from), OsStr::new(to), id)
            }
        });
        if let Err(error) = moved {
            if matches!(read_bound_meta(&self.folder), Ok(current) if current == pending)
                && matches!(identity(&self.folder, from), Ok(current) if current == id)
            {
                let _ = self.write_meta(target.folder(), &self.meta);
            }
            return Err(error);
        }

        ensure!(
            identity(&self.folder, to)? == id && !self.folder.entry_exists(OsStr::new(from))?,
            "The draft changed during the move; both paths have been preserved"
        );

        // Keep the intent if the move's directory flush fails. A subsequent
        // discovery can still recognize the moved file by its ID.
        #[cfg(unix)]
        if let Err(error) = sync_after_rename(&self.folder.file) {
            diagnostic_error!("Cannot flush draft type change: {error}");
            return Ok(());
        }
        let mut committed = pending;
        committed.document = Some(to.into());
        committed.retype = None;
        if let Err(error) = self.write_meta(target.folder(), &committed) {
            diagnostic_error!("Cannot finalize draft type metadata: {error:#}");
        }
        Ok(())
    }

    #[cfg(unix)]
    fn write_meta(&self, _path: &Path, meta: &Meta) -> anyhow::Result<()> {
        use okilum_safe_write::unix_files::clean_owned_temp;
        let bytes = serde_json::to_vec(meta)?;
        let (mut staged, name) = self.folder.temporary()?;
        let dir = &self.folder.file;
        let result = (|| -> anyhow::Result<()> {
            staged.write_all(&bytes)?;
            staged.sync_all()?;
            rustix::fs::renameat(dir, name.as_str(), dir, META)?;
            dir.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = clean_owned_temp(dir, OsStr::new(&name), &staged);
        }
        result
    }

    #[cfg(windows)]
    fn write_meta(&self, path: &Path, meta: &Meta) -> anyhow::Result<()> {
        use okilum_safe_write::windows_files::wide;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let mut staged = tempfile::Builder::new()
            .prefix(".okilum-retype-")
            .tempfile_in(path)?;
        staged.write_all(&serde_json::to_vec(meta)?)?;
        staged.as_file().sync_all()?;
        let staged = staged.into_temp_path();
        let source = wide(&staged)?;
        let destination = wide(&path.join(META))?;
        // Directory keeps all ancestors pinned. Stage and destination are
        // on the same volume and the stage lives through the API call.
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
}

/// Before reopening an interrupted move, settle its metadata while both
/// names are idle. A subsequent editor save can then replace the inode.
pub(crate) fn recover_before_open(session: &Path, file: &Path) -> anyhow::Result<()> {
    let Some(folder) = file.parent() else {
        return Ok(());
    };
    if !read_meta(folder).is_some_and(|meta| meta.retype.is_some()) {
        return Ok(());
    }
    let (target, bound) = BoundDraft::open(session, file)?;
    let Some(pending) = &target.meta.retype else {
        return Ok(());
    };
    let name = target
        .file
        .file_name()
        .and_then(|name| name.to_str())
        .context("Invalid draft document name")?;
    let from = target.meta.document.as_deref().unwrap_or(FILE);
    let state = recovery_directory(&target.session);
    let recovery = open_recovery(&state)?;
    let Some(_source) = FileEditor::claim_idle(&target.folder().join(from), &state)? else {
        anyhow::bail!("The draft’s type is still changing");
    };
    let Some(_destination) =
        FileEditor::claim_idle(&target.folder().join(&pending.destination), &state)?
    else {
        anyhow::bail!("The draft’s type is still changing");
    };
    verify_recovery(&recovery, &state)?;
    bound.verify(&target, name)?;
    #[cfg(unix)]
    bound.folder.file.sync_all()?;
    let mut resolved = target.meta.clone();
    resolved.document = Some(name.into());
    resolved.retype = None;
    bound.write_meta(target.folder(), &resolved)
}

fn read_bound_meta(folder: &Directory) -> anyhow::Result<Meta> {
    #[cfg(unix)]
    let (bytes, _) = folder.read_bytes(OsStr::new(META))?;
    #[cfg(windows)]
    let (_, bytes, _) = folder.read(OsStr::new(META))?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn open_recovery(path: &Path) -> anyhow::Result<Directory> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure!(
        discard::real_directory(path)?,
        "Invalid editor recovery folder"
    );
    Directory::open(path)
}

pub(super) fn verify_recovery(directory: &Directory, path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    directory.validate(path)?;
    #[cfg(windows)]
    ensure!(
        directory.identities()? == Directory::open(path)?.identities()?,
        "The editor recovery folder changed"
    );
    Ok(())
}

#[cfg(unix)]
fn open_source(folder: &Directory, name: &str) -> anyhow::Result<fs::File> {
    okilum_safe_write::unix_files::open_regular_at(&folder.file, OsStr::new(name))
}

#[cfg(windows)]
fn open_source(folder: &Directory, name: &str) -> anyhow::Result<fs::File> {
    folder.open_file(OsStr::new(name))
}

#[cfg(unix)]
fn file_identity(file: &fs::File) -> anyhow::Result<Identity> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino(), metadata.created().ok()))
}

#[cfg(windows)]
use okilum_safe_write::windows_files::file_identity;

#[cfg(unix)]
fn sync_after_rename(folder: &fs::File) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_DIR_SYNC.with(|fail| fail.replace(false)) {
        return Err(std::io::Error::other("injected dir sync failure"));
    }
    folder.sync_all()
}
