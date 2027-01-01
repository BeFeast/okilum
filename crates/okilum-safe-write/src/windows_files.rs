//! Native NTFS/ReFS mutation primitives for desktop source editing and PDF output.
//!
//! Callers must persist their revision-aware draft (or verify staged output) before
//! replacement. Prepared/displaced files survive an error unless explicitly
//! discarded before commit through a checked handle; cleanup never runs on Drop.
pub use crate::StagingChanged;
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        LocalFree, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_INVALID_OWNER,
        ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
        GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    },
    Security::{
        Authorization::{GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT},
        GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
        InitializeSecurityDescriptor, SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
        ACE_HEADER, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SE_DACL_AUTO_INHERITED, SE_DACL_AUTO_INHERIT_REQ,
        SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
    Storage::FileSystem::*,
    System::{
        SystemServices::{IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK},
        WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE},
    },
};

/// A vault location Okilum does not save to on Windows. The text is shown to
/// the reader as is (ui-rules №7), so it names what still works. #516 keeps
/// network vaults read-only until SMB safe save exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsupportedLocation {
    Network,
    UnsupportedFilesystem,
}

impl std::fmt::Display for UnsupportedLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Network => {
                "This vault is on a network drive, so Okilum opens it read-only. \
                 To edit a note, use ⋯ → Open with default app, or copy the vault \
                 to a folder on this computer."
            }
            Self::UnsupportedFilesystem => {
                "This vault opens read-only in Okilum. Editing and pasting notes \
                 require a local NTFS or ReFS drive. \
                 Reading and search still work. To edit in Okilum, copy the vault \
                 to a local NTFS or ReFS folder, or use ⋯ → Open with default app."
            }
        })
    }
}

impl std::error::Error for UnsupportedLocation {}

#[doc(hidden)]
pub fn wide(path: &Path) -> Result<Vec<u16>> {
    let mut text: Vec<_> = path.as_os_str().encode_wide().collect();
    ensure!(!text.contains(&0), "A file path contains a NUL");
    text.push(0);
    Ok(text)
}

#[doc(hidden)]
pub fn retry<T>(mut operation: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for delay in [20, 40, 80, 160] {
        match operation() {
            Err(error) if matches!(error.raw_os_error(), Some(code) if code == ERROR_SHARING_VIOLATION as i32 || code == ERROR_LOCK_VIOLATION as i32) =>
            {
                std::thread::sleep(Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    operation()
}

pub use okilum_write_authority::filesystem_identity::{file_identity, FileIdentity as Identity};

/// Legacy metadata is used only for attributes/size/time/link count, never identity.
pub struct Information {
    metadata: BY_HANDLE_FILE_INFORMATION,
    identity: Identity,
}
impl std::ops::Deref for Information {
    type Target = BY_HANDLE_FILE_INFORMATION;
    fn deref(&self) -> &Self::Target {
        &self.metadata
    }
}
fn metadata(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // File owns the handle for the complete call; info has the required layout.
    ensure!(
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0,
        "Read native file identity: {}",
        std::io::Error::last_os_error()
    );
    Ok(info)
}
fn creation_time(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime)
}
pub fn information(file: &File) -> Result<Information> {
    Ok(Information {
        metadata: metadata(file)?,
        identity: file_identity(file)?,
    })
}
fn attribute_tag(file: &File) -> Result<FILE_ATTRIBUTE_TAG_INFO> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // File owns the handle for the complete call; tag has the required layout.
    ensure!(
        unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        } != 0,
        "Read reparse identity: {}",
        std::io::Error::last_os_error()
    );
    Ok(tag)
}
#[doc(hidden)]
pub fn plain(info: &BY_HANDLE_FILE_INFORMATION, directory: bool, file: &File) -> Result<()> {
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        let tag = attribute_tag(file)?;
        // Hydrated FileProvider files are reparse points too, but CLOUD tags
        // never redirect a name. Reject symlinks, junctions and unknown tags;
        // permit only resident cloud files, without initiating a download.
        ensure!(
            resident_cloud(tag.ReparseTag, info.dwFileAttributes, directory),
            "Redirecting reparse points or undownloaded cloud notes are not editable"
        );
    }
    ensure!(
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) == directory,
        "Unexpected file type"
    );
    if !directory {
        ensure!(
            info.nNumberOfLinks == 1,
            "Hard-linked notes are not editable"
        );
    }
    Ok(())
}
#[doc(hidden)]
pub fn resident_cloud(tag: u32, attributes: u32, directory: bool) -> bool {
    tag & !IO_REPARSE_TAG_CLOUD_MASK == IO_REPARSE_TAG_CLOUD
        && (directory
            || attributes
                & (FILE_ATTRIBUTE_OFFLINE
                    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                    | FILE_ATTRIBUTE_RECALL_ON_OPEN)
                == 0)
}
/// Reparse rule for folders in structural vault changes (move, create,
/// trash): the same as saves. A resident OneDrive/iCloud folder carries a
/// CLOUD tag that never redirects a name, so it stays a real folder; symlinks,
/// junctions and unknown tags do not.
pub fn real_directory(attributes: u32, tag: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 || resident_cloud(tag, attributes, true)
}
/// Apply [`real_directory`] to `path` itself, without following it.
pub fn is_real_directory(path: &Path) -> Result<bool> {
    let file = retry(|| {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    })?;
    let tag = attribute_tag(&file)?;
    Ok(tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
        && real_directory(tag.FileAttributes, tag.ReparseTag))
}
pub fn open_regular(path: &Path) -> Result<(File, Information)> {
    open_regular_with_access(path, false)
}

fn open_regular_with_access(path: &Path, write: bool) -> Result<(File, Information)> {
    let file = retry(|| {
        OpenOptions::new()
            .read(true)
            .write(write)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    })?;
    let info = information(&file)?;
    plain(&info, false, &file)?;
    Ok((file, info))
}
pub fn read_file(path: &Path) -> Result<(File, Vec<u8>, Information)> {
    let (mut file, info) = open_regular(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((file, bytes, info))
}

/// One representable Windows name, with no ADS, device or trimming alias.
pub fn validate_file_name(name: &OsStr) -> Result<()> {
    let mut components = Path::new(name).components();
    ensure!(
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
        "Expected one filename"
    );
    // Refuse ADS, aliases produced by Win32 trimming, and device names.
    let text = name.to_str().context("A filename is not Unicode")?;
    ensure!(
        !text
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
            && !text.ends_with([' ', '.']),
        "Invalid Windows filename"
    );
    let stem = text
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    ensure!(
        !["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
            && !(stem.starts_with("COM") || stem.starts_with("LPT"))
                .then(|| &stem[3..])
                .is_some_and(
                    |n| ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&n)
                ),
        "Reserved Windows filename"
    );
    Ok(())
}

pub enum PublishCreateError<'a> {
    AlreadyExists(PreparedCreation<'a>),
    Other(anyhow::Error),
}

pub struct PreparedCreation<'a> {
    directory: &'a Directory,
    prepared: PathBuf,
    /// Opened right after staging, before verification, sharing only reads:
    /// no other handle can write, rename or delete the staged file until it
    /// is published by renaming this same handle (#3372).
    guard: File,
    published: bool,
}

impl<'a> PreparedCreation<'a> {
    pub fn staged_path(&self) -> &Path {
        &self.prepared
    }

    pub fn read_staged(&self) -> Result<Vec<u8>> {
        read_from_start(&self.guard)
    }

    pub fn publish_no_replace(
        self,
        target_name: &OsStr,
    ) -> std::result::Result<(), PublishCreateError<'a>> {
        self.publish_no_replace_with(target_name, || Ok(()))
    }

    /// Run the last fallible check before renaming the staged file handle.
    pub fn publish_no_replace_with(
        mut self,
        target_name: &OsStr,
        before_publish: impl FnOnce() -> Result<()>,
    ) -> std::result::Result<(), PublishCreateError<'a>> {
        let destination = match self.directory.child(target_name) {
            Ok(destination) => destination,
            Err(error) => return Err(PublishCreateError::Other(error)),
        };
        before_publish().map_err(PublishCreateError::Other)?;
        match rename_handle_no_replace(&self.guard, &destination) {
            Ok(()) => {
                self.published = true;
                self.guard.sync_all().map_err(|error| {
                    PublishCreateError::Other(
                        anyhow::Error::from(error).context(
                            "The new file exists, but its durability could not be confirmed",
                        ),
                    )
                })
            }
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(code) if code == ERROR_ALREADY_EXISTS as i32 || code == ERROR_FILE_EXISTS as i32
                ) =>
            {
                Err(PublishCreateError::AlreadyExists(self))
            }
            Err(error) => Err(PublishCreateError::Other(error.into())),
        }
    }
}

impl Drop for PreparedCreation<'_> {
    fn drop(&mut self) {
        if !self.published {
            // The guard itself is the staged file: no path can redirect this.
            let _ = mark_deleted(&self.guard);
        }
    }
}

/// Read a held handle from its start.
fn read_from_start(file: &File) -> Result<Vec<u8>> {
    let mut reader = file;
    reader.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Open our staging file and check it is the file we created. Without
/// FILE_SHARE_WRITE the open fails while any writer exists and excludes
/// every later writer while it stays open.
fn staging_guard(path: &Path, expected: Identity, access: u32, share: u32) -> Result<File> {
    let guard = retry(|| {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(share)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    })
    .context("Lock the prepared file before verification")?;
    let info = information(&guard)?;
    plain(&info, false, &guard)?;
    ensure!(
        identity(&info) == expected,
        StagingChanged("The prepared file was replaced before verification".into())
    );
    Ok(guard)
}

/// Create-only rename of the open file itself (no path lookup of the
/// source), so the published file is exactly the verified one.
fn rename_handle_no_replace(file: &File, destination: &Path) -> std::io::Result<()> {
    let text = destination.as_os_str().to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "A filename is not Unicode",
        )
    })?;
    // Like std::fs::rename on Windows, pass a verbatim path; Directory paths
    // are absolute and normalized component by component.
    let verbatim = if text.starts_with(r"\\?\") {
        text.to_owned()
    } else {
        format!(r"\\?\{text}")
    };
    let name: Vec<u16> = verbatim.encode_utf16().collect();
    if name.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "A file path contains a NUL",
        ));
    }
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = (offset + (name.len() + 1) * 2).max(std::mem::size_of::<FILE_RENAME_INFO>());
    // Zeroed u64 storage: aligned, Flags/ReplaceIfExists = 0 (create-only),
    // RootDirectory = null and a NUL terminator after the name.
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // The buffer holds the header plus the name and outlives the call.
    unsafe {
        std::ptr::addr_of_mut!((*info).FileNameLength).write((name.len() * 2) as u32);
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            name.len(),
        );
    }
    retry(|| {
        // file owns the handle for the call; info describes size bytes.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileRenameInfo,
                info.cast_const().cast(),
                size as u32,
            )
        } != 0
        {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

/// Keeps every ancestor open without DELETE sharing: neither a parent nor the
/// directory itself can be renamed/replaced during an operation. Files remain
/// visible to ordinary child-file readers/writers. Directory WRITE sharing is
/// required for our own child-file publication operations too.
pub struct Directory {
    path: PathBuf,
    #[doc(hidden)]
    pub refs: bool,
    _ancestors: Vec<File>,
}
impl Directory {
    pub fn identities(&self) -> Result<Vec<Identity>> {
        self._ancestors
            .iter()
            .map(|file| information(file).map(|info| identity(&info)))
            .collect()
    }
    pub fn information(&self) -> Result<Information> {
        information(self._ancestors.last().unwrap())
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Read from the retained ordinary-directory handle, never reopen its path.
    pub fn metadata(&self) -> Result<std::fs::Metadata> {
        Ok(self
            ._ancestors
            .last()
            .context("Missing pinned directory")?
            .metadata()?)
    }
    pub fn filesystem_identity(
        &self,
    ) -> Result<okilum_write_authority::filesystem_identity::Identity> {
        okilum_write_authority::filesystem_identity::from_file(
            self._ancestors.last().context("Missing pinned directory")?,
        )
    }
    /// Read the registration identity from the pinned directory handle.
    pub fn folder_identity(&self) -> Result<okilum_write_authority::FolderIdentity> {
        okilum_write_authority::FolderIdentity::from_file(
            self._ancestors.last().context("Missing pinned directory")?,
        )
    }
    pub fn read(&self, name: &OsStr) -> Result<(File, Vec<u8>, Information)> {
        read_file(&self.child(name)?)
    }
    pub fn open_file(&self, name: &OsStr) -> Result<File> {
        Ok(open_regular(&self.child(name)?)?.0)
    }
    /// Open a checked ordinary file with the write access required by FlushFileBuffers.
    pub fn open_file_for_flush(&self, name: &OsStr) -> Result<File> {
        Ok(open_regular_with_access(&self.child(name)?, true)?.0)
    }
    pub fn entry_exists(&self, name: &OsStr) -> Result<bool> {
        let child = self.child(name)?;
        match std::fs::symlink_metadata(&child) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    pub fn create_directory(&self, name: &OsStr) -> Result<()> {
        self.create_directory_identified(name).map(drop)
    }
    /// Like [`Self::create_directory`], and return the identity of the folder
    /// this call made, read from a handle of the prepared folder before its
    /// no-replace publication (a rename keeps the file ID and creation time).
    /// `None` when that identity cannot be read; the folder is still created.
    pub fn create_directory_identified(
        &self,
        name: &OsStr,
    ) -> Result<Option<okilum_write_authority::FolderIdentity>> {
        let destination = self.child(name)?;
        let prepared = self
            .path
            .join(format!(".okilum-create-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&prepared)?;
        let identity = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&prepared)
            .map_err(anyhow::Error::from)
            .and_then(|folder| okilum_write_authority::FolderIdentity::from_file(&folder))
            .ok();
        // WRITE_THROUGH publication and NOREPLACE apply to folders as well.
        move_no_replace(&prepared, &destination)?;
        Ok(identity)
    }
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "Expected an absolute directory");
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            bail!("Missing local drive");
        };
        match prefix.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => bail!(UnsupportedLocation::Network),
            _ => bail!(UnsupportedLocation::UnsupportedFilesystem),
        }
        ensure!(
            matches!(components.next(), Some(Component::RootDir)),
            "Expected a drive root"
        );
        let mut current = PathBuf::from(prefix.as_os_str());
        current.push(std::path::MAIN_SEPARATOR.to_string());
        let drive = wide(&current)?;
        // Reject mapped network drives too: SMB may report an NTFS volume name.
        match unsafe { GetDriveTypeW(drive.as_ptr()) } {
            DRIVE_FIXED => {}
            DRIVE_REMOTE => bail!(UnsupportedLocation::Network),
            _ => bail!(UnsupportedLocation::UnsupportedFilesystem),
        }
        let mut ancestors = vec![Self::pin(&current)?];
        let mut filesystem = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                ancestors[0].as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        };
        ensure!(
            ok != 0,
            "Read filesystem type: {}",
            std::io::Error::last_os_error()
        );
        let end = filesystem
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(filesystem.len());
        let filesystem = String::from_utf16_lossy(&filesystem[..end]);
        if !filesystem.eq_ignore_ascii_case("NTFS") && !filesystem.eq_ignore_ascii_case("ReFS") {
            bail!(UnsupportedLocation::UnsupportedFilesystem);
        }
        for component in components {
            let Component::Normal(name) = component else {
                bail!("Invalid directory component");
            };
            current.push(name);
            ancestors.push(Self::pin(&current)?);
        }
        Ok(Self {
            path: current,
            refs: filesystem.eq_ignore_ascii_case("ReFS"),
            _ancestors: ancestors,
        })
    }
    fn pin(path: &Path) -> Result<File> {
        let file = retry(|| {
            OpenOptions::new()
                .read(true)
                // Metadata-only handles do not participate in sharing checks.
                // Directory read access makes the omitted DELETE share exclude
                // ancestor rename. Keep WRITE sharing: publication itself may
                // open a parent for FILE_ADD_FILE, even in this process.
                .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
        })?;
        // Filesystem admission must precede FileIdInfo (exFAT may reject it).
        plain(&metadata(&file)?, true, &file)?;
        Ok(file)
    }
    pub fn child(&self, name: &OsStr) -> Result<PathBuf> {
        validate_file_name(name)?;
        Ok(self.path.join(name))
    }
    /// Raw staging without a plan, for the owner/DACL regression suite.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prepared(&self, bytes: &[u8], security_source: Option<&File>) -> Result<PathBuf> {
        self.prepared_untracked(bytes, security_source)
    }
    fn prepared_untracked(&self, bytes: &[u8], security_source: Option<&File>) -> Result<PathBuf> {
        self.prepared_tracked(bytes, security_source, |_, _| Ok(()))
    }
    pub fn prepared_tracked(
        &self,
        bytes: &[u8],
        security_source: Option<&File>,
        mut created: impl FnMut(&Path, Identity) -> Result<()>,
    ) -> Result<PathBuf> {
        let path = self
            .path
            .join(format!(".okilum-save-{}.prepared", uuid::Uuid::new_v4()));
        let descriptor = security_source.map(Descriptor::from_file).transpose()?;
        let mut attrs = descriptor.as_ref().map(|descriptor| SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.as_ptr(),
            bInheritHandle: 0,
        });
        let encrypted = security_source
            .map(information)
            .transpose()?
            .map_or(0, |info| info.dwFileAttributes & FILE_ATTRIBUTE_ENCRYPTED);
        let text = wide(&path)?;
        // Apply the source DACL and encryption at creation, before exposing any draft bytes.
        let create = |attrs: &Option<SECURITY_ATTRIBUTES>| unsafe {
            CreateFileW(
                text.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ,
                attrs.as_ref().map_or(std::ptr::null(), |a| a as *const _),
                CREATE_NEW,
                FILE_FLAG_WRITE_THROUGH
                    | if encrypted == 0 {
                        FILE_ATTRIBUTE_NORMAL
                    } else {
                        encrypted
                    },
                std::ptr::null_mut(),
            )
        };
        let mut raw = create(&attrs);
        // Source ownership is not an access grant. A non-elevated token
        // cannot assign Administrators as the replacement file owner.
        // Retry creation with exactly the same ACL/protection but token-default
        // owner/group. No draft bytes have been exposed, and other errors retain
        // their normal failure behavior (never fall back to inherited access).
        let mut dacl_only;
        let mut owner_fallback = false;
        if raw == INVALID_HANDLE_VALUE
            && std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_OWNER as i32)
        {
            dacl_only = descriptor
                .as_ref()
                .context("Missing source DACL")?
                .dacl_only()?;
            attrs.as_mut().unwrap().lpSecurityDescriptor =
                (&mut dacl_only as *mut SECURITY_DESCRIPTOR).cast();
            raw = create(&attrs);
            owner_fallback = true;
        }
        if raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("Prepare save file");
        }
        let mut file = unsafe { File::from_raw_handle(raw) };
        created(&path, identity(&information(&file)?))?;
        if owner_fallback {
            // Creation can grant the creator a handle even when OWNER RIGHTS
            // ACEs deny a later open under the new owner. Exercise effective
            // access before writing bytes or publishing a canonical replacement.
            let created = identity(&information(&file)?);
            drop(file);
            file = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH)
                .open(&path)
                .context(
                    "The replacement owner cannot retain read/write access; source was not changed",
                )?;
            let reopened = information(&file)?;
            plain(&reopened, false, &file)?;
            ensure!(
                identity(&reopened) == created,
                "Prepared file changed before permission validation"
            );
        }
        ensure!(
            encrypted == 0 || information(&file)?.dwFileAttributes & FILE_ATTRIBUTE_ENCRYPTED != 0,
            "The encrypted source needs an encrypted recovery file; no proposed bytes were written"
        );
        if self.refs {
            if let Some(source) = security_source {
                copy_integrity(source, &file)?;
            }
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        // No path destructor: the complete proposed bytes remain recoverable
        // if publication or a later durability check fails.
        Ok(path)
    }
    pub fn prepare_create(&self, bytes: &[u8]) -> Result<PreparedCreation<'_>> {
        let mut recorded_identity = None;
        let prepared = self.prepared_tracked(bytes, None, |_, id| {
            recorded_identity = Some(id);
            Ok(())
        })?;
        let prepared_identity = recorded_identity.context("Missing prepared file identity")?;
        let guard = match staging_guard(
            &prepared,
            prepared_identity,
            GENERIC_READ | GENERIC_WRITE | DELETE,
            FILE_SHARE_READ,
        ) {
            Ok(guard) => guard,
            Err(error) => {
                return Err(with_retained(
                    error,
                    delete_checked_file(&prepared, prepared_identity),
                ))
            }
        };
        Ok(PreparedCreation {
            directory: self,
            prepared,
            guard,
            published: false,
        })
    }
    /// Publishes a complete new file without replacing a concurrent creator.
    pub fn create(&self, name: &OsStr, bytes: &[u8]) -> Result<()> {
        self.child(name)?;
        match self.prepare_create(bytes)?.publish_no_replace(name) {
            Ok(()) => Ok(()),
            Err(PublishCreateError::AlreadyExists(_)) => {
                Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
                    .context("Publish new file without overwrite")
            }
            Err(PublishCreateError::Other(error)) => {
                Err(error).context("Publish new file without overwrite")
            }
        }
    }
    /// First Sync can retain a displaced inode under an ignored recovery name
    /// and publish into the now-absent canonical name with that original DACL
    /// and encryption. A racing creator is never replaced.
    pub fn create_preserving(
        &self,
        name: &OsStr,
        bytes: &[u8],
        original: Option<&OsStr>,
    ) -> Result<()> {
        let destination = self.child(name)?;
        let source = original.map(|name| self.open_file(name)).transpose()?;
        let prepared = self.prepared_untracked(bytes, source.as_ref())?;
        move_no_replace(&prepared, &destination).context("Publish new file without overwrite")?;
        Ok(())
    }
    /// Move the verified file itself inside this pinned directory. The guard
    /// blocks writes and deletion, and the handle rename never resolves the old name.
    pub fn rename_identified(
        &self,
        name: &OsStr,
        new_name: &OsStr,
        expected: Identity,
    ) -> Result<()> {
        let source = self.child(name)?;
        let destination = self.child(new_name)?;
        let guard = staging_guard(&source, expected, GENERIC_READ | DELETE, FILE_SHARE_READ)?;
        rename_handle_no_replace(&guard, &destination)?;
        Ok(())
    }

    /// Performs a same-volume, no-replace rename. The expected bytes are checked
    /// while a read handle excludes in-place writers. A competing replacement
    /// is detected after the move; both paths/versions are retained for recovery.
    pub fn rename(
        &self,
        name: &OsStr,
        destination: &Directory,
        new_name: &OsStr,
        expected: &[u8],
    ) -> Result<()> {
        let source = self.child(name)?;
        let target = destination.child(new_name)?;
        ensure!(!target.try_exists()?, "The destination already exists");
        let (guard, bytes, info) = read_file(&source)?;
        ensure!(
            bytes == expected,
            "The note changed; refresh the rename preview"
        );
        // The pinned directory already passed the resident-cloud tag policy.
        // Do not apply the stricter authority-root reparse policy to a volume
        // comparison; compare the complete native volume serials directly.
        ensure!(
            matches!(
                (identity(&destination.information()?), identity(&info)),
                (Identity::Full { volume: target, .. }, Identity::Full { volume: source, .. })
                    if target == source
            ),
            "Cross-volume moves are not supported"
        );
        move_no_replace(&source, &target)?;
        let (_, moved, after) = read_file(&target)?;
        ensure!(moved == expected && identity(&info) == identity(&after), "The moved source changed; inspect the destination. No automatic rollback was attempted");
        drop(guard);
        Ok(())
    }
    /// Prepare and flush proposed bytes, exposing the planned recovery names
    /// before canonical mutation. Persist draft/history with these identities
    /// before calling commit; dropping a plan preserves its prepared file.
    pub fn prepare_replace(
        &self,
        name: &OsStr,
        expected: &[u8],
        proposed: &[u8],
    ) -> Result<Option<PreparedReplacement<'_>>> {
        self.prepare_replace_tracked(name, expected, proposed, |_, _| Ok(()))
    }
    pub fn prepare_replace_tracked(
        &self,
        name: &OsStr,
        expected: &[u8],
        proposed: &[u8],
        mut created: impl FnMut(&Path, Identity) -> Result<()>,
    ) -> Result<Option<PreparedReplacement<'_>>> {
        let path = self.child(name)?;
        let (guard, bytes, info) = read_file(&path)?;
        if bytes != expected {
            return Ok(None);
        }
        ensure!(
            info.dwFileAttributes & FILE_ATTRIBUTE_READONLY == 0,
            "The note is not writable; your draft must remain protected"
        );
        let mut prepared_id = None;
        let prepared = self.prepared_tracked(proposed, Some(&guard), |p, id| {
            prepared_id = Some(id);
            created(p, id)
        })?;
        let prepared_identity = prepared_id.context("Missing prepared save identity")?;
        let backup = self
            .path
            .join(format!(".okilum-save-{}.previous", uuid::Uuid::new_v4()));
        // ReplaceFile preserves DACL, creation time and streams; never opt out
        // of merge errors. Carry the ordinary user-visible attribute bits too.
        let attributes = info.dwFileAttributes
            & (FILE_ATTRIBUTE_ARCHIVE
                | FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED);
        let text = wide(&prepared)?;
        ensure!(
            unsafe {
                SetFileAttributesW(
                    text.as_ptr(),
                    if attributes == 0 {
                        FILE_ATTRIBUTE_NORMAL
                    } else {
                        attributes
                    },
                )
            } != 0,
            "Prepare file attributes: {}",
            std::io::Error::last_os_error()
        );
        Ok(Some(PreparedReplacement {
            directory: self,
            path,
            guard,
            prepared,
            prepared_identity,
            staging: std::cell::OnceCell::new(),
            backup,
            expected: expected.to_vec(),
            proposed: proposed.to_vec(),
            info,
        }))
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn replace(&self, name: &OsStr, expected: &[u8], proposed: &[u8]) -> Result<Replacement> {
        self.replace_before(name, expected, proposed, || {})
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_before(
        &self,
        name: &OsStr,
        expected: &[u8],
        proposed: &[u8],
        before: impl FnOnce(),
    ) -> Result<Replacement> {
        match self.prepare_replace(name, expected, proposed)? {
            Some(plan) => plan.commit_before(before),
            None => Ok(Replacement::Conflict),
        }
    }
}

pub struct PreparedReplacement<'a> {
    directory: &'a Directory,
    path: PathBuf,
    guard: File,
    prepared: PathBuf,
    prepared_identity: Identity,
    /// Read handle on the recorded staging file without write sharing, taken
    /// for verification or at commit and held until just before ReplaceFileW
    /// (#3372).
    staging: std::cell::OnceCell<File>,
    backup: PathBuf,
    expected: Vec<u8>,
    proposed: Vec<u8>,
    info: Information,
}
impl PreparedReplacement<'_> {
    pub fn note_path(&self) -> &Path {
        &self.path
    }
    pub fn prepared_path(&self) -> &Path {
        &self.prepared
    }
    pub fn preimage_path(&self) -> &Path {
        &self.backup
    }
    pub fn preimage_identity(&self) -> Identity {
        identity(&self.info)
    }
    /// Verification reads the guarded staging handle that commit publishes.
    pub fn read_staged(&self) -> Result<Vec<u8>> {
        read_from_start(self.staging_guard()?)
    }
    fn staging_guard(&self) -> Result<&File> {
        if let Some(guard) = self.staging.get() {
            return Ok(guard);
        }
        // ReplaceFileW needs DELETE access to the replacement: share it, but
        // never writes.
        let guard = staging_guard(
            &self.prepared,
            self.prepared_identity,
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
        )?;
        Ok(self.staging.get_or_init(|| guard))
    }
    pub fn discard(self) -> Result<()> {
        drop(self.staging);
        delete_checked_file(&self.prepared, self.prepared_identity)
    }
    /// The caller must have completed durable draft/history persistence first.
    pub fn commit(self) -> Result<Replacement> {
        self.commit_before(|| {})
    }
    pub fn commit_before(self, before: impl FnOnce()) -> Result<Replacement> {
        self.commit_before_with_cancel(before, None)
    }

    /// Honor cancellation before each ReplaceFileW attempt, including after
    /// waiting for a sharing or lock violation to clear.
    pub fn commit_before_with_cancel(
        self,
        before: impl FnOnce(),
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Replacement> {
        self.commit_using(before, |path, prepared, backup| {
            replace_files_with_cancel(path, prepared, backup, cancel)
        })
    }

    fn commit_using(
        self,
        before: impl FnOnce(),
        publish: impl FnOnce(&Path, &Path, &Path) -> Result<()>,
    ) -> Result<Replacement> {
        self.staging_guard()?;
        let Self {
            directory,
            path,
            guard,
            prepared,
            prepared_identity,
            staging,
            backup,
            expected,
            proposed,
            info,
        } = self;
        let staging = staging.into_inner().context("Missing prepared file lock")?;
        ensure!(
            !backup.try_exists()?,
            "A recovery destination already exists"
        );
        before();
        // Publish only the recorded staging file, checked through a handle
        // that has excluded writers since verification (or since now, for
        // callers without a verification step). The published permission
        // repair below must also never target a concurrent replacement.
        ensure!(
            read_from_start(&staging)? == proposed
                && identity(&open_regular(&prepared)?.1) == prepared_identity,
            StagingChanged(format!(
                "The prepared file changed after verification; the original was not replaced and {} was kept",
                prepared.display()
            ))
        );
        // ReplaceFileW opens the replacement without sharing reads (CI,
        // 2026-12-01: ERROR_SHARING_VIOLATION while this lock was held), so
        // the lock ends here. Check the result before acknowledging the save.
        let staging_created = creation_time(&metadata(&staging)?);
        drop(staging);
        if let Err(error) = publish(&path, &prepared, &backup) {
            if error.is::<crate::ReplacementCancelled>() {
                delete_checked_file(&prepared, prepared_identity)?;
                return Err(error);
            }
            return Err(recover_partial_replace(
                error,
                &backup,
                &path,
                identity(&info),
                &prepared,
            ));
        }
        #[cfg(any(test, feature = "test-support"))]
        run_after_replace_hook(&path);
        let (displaced_guard, displaced, displaced_info) =
            read_file(&backup).with_context(|| {
                format!(
                    "Could not verify the displaced original at {}",
                    backup.display()
                )
            })?;
        let displaced_identity = identity(&displaced_info);
        let displaced_matches = displaced == expected && displaced_identity == identity(&info);
        drop(guard);
        // REPLACEFILE_WRITE_THROUGH is unsupported by Windows. Flush the file
        // before and after replacement instead of claiming that flag works.
        let checked = (|| -> Result<_> {
            let committed = retry(|| {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(FILE_SHARE_READ)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(&path)
            })?;
            let committed_info = information(&committed)?;
            Ok((committed, committed_info))
        })();
        let (committed, committed_info) = match checked {
            Ok(checked) => checked,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(Replacement::ConflictWithBackup { preimage: backup });
            }
            Err(error) => {
                return Err(error.context(format!(
                    "The published file could not be verified; inspect the original at {}",
                    backup.display()
                )));
            }
        };
        let committed_identity = identity(&committed_info);
        let substituted = committed_identity != prepared_identity;
        // A later writer can remove our publication or move it aside. A
        // surviving stage still has its own creation time. If ReplaceFileW
        // published it, it would have inherited the displaced creation time.
        if substituted
            && (staging_created == creation_time(&displaced_info)
                || !directory.staging_survives(prepared_identity, staging_created))
        {
            return Ok(Replacement::ConflictWithBackup { preimage: backup });
        }
        let verify = || -> Result<_> {
            plain(&committed_info, false, &committed)?;
            read_from_start(&committed)
        };
        let actual = verify().with_context(|| {
            format!(
                "The published file could not be verified; inspect the original at {}",
                backup.display()
            )
        })?;
        if !substituted && actual != proposed {
            // This can be a later in-place edit. Its identity alone cannot
            // establish when the bytes changed, so leave it at the note name.
            return Ok(Replacement::ConflictWithBackup { preimage: backup });
        }
        if substituted || !displaced_matches {
            drop(displaced_guard);
            return reverse_replacement(
                &path,
                backup,
                displaced_identity,
                committed,
                committed_identity,
                &actual,
                prepared_identity,
            );
        }
        let source_security = Descriptor::from_file(&displaced_guard)?;
        // ReplaceFileW can add an explicit grant for the displaced owner when
        // fallback ownership differs. Restore only the DACL, through a handle
        // checked against this publication; never change owner or group here.
        let permissions = source_security.restore_dacl_checked(&path, &committed);
        // The bytes are published either way, so flush them before reporting
        // a permission failure as a completed publication.
        committed.sync_all().context("The replacement completed but durability could not be confirmed; retain draft and recovery files")?;
        permissions.context(crate::PublishedPermissionsUnconfirmed)?;
        Ok(Replacement::Saved { preimage: backup })
    }
}

impl Directory {
    fn staging_survives(&self, identity: Identity, created: u64) -> bool {
        let Identity::Full { file, .. } = identity else {
            return false;
        };
        let mut descriptor = FILE_ID_DESCRIPTOR {
            dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
            ..Default::default()
        };
        if self.refs {
            descriptor.Type = ExtendedFileIdType;
            descriptor.Anonymous.ExtendedFileId = FILE_ID_128 { Identifier: file };
        } else {
            let (low, high) = file.split_at(8);
            if high != [0; 8] {
                return false;
            }
            descriptor.Type = FileIdType;
            descriptor.Anonymous.FileId = i64::from_le_bytes(low.try_into().unwrap());
        }
        let directory = self._ancestors.last().unwrap();
        // The retained directory identifies the volume. The descriptor lives
        // through the call and a successful handle is transferred to File.
        let handle = unsafe {
            OpenFileById(
                directory.as_raw_handle(),
                &descriptor,
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                FILE_FLAG_OPEN_REPARSE_POINT,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let file = unsafe { File::from_raw_handle(handle) };
        let mut standard = FILE_STANDARD_INFO::default();
        // A delete-pending file can still have an open handle held by an
        // outside reader after its name was replaced.
        let read_standard = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                (&mut standard as *mut FILE_STANDARD_INFO).cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        };
        read_standard != 0
            && !standard.DeletePending
            && standard.NumberOfLinks > 0
            && file_identity(&file).is_ok_and(|actual| actual == identity)
            && metadata(&file).is_ok_and(|info| creation_time(&info) == created)
    }
}

#[cfg(any(test, feature = "test-support"))]
type AfterReplaceHook = (OsString, Box<dyn FnOnce(&Path)>);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static AFTER_REPLACE: std::cell::RefCell<Option<AfterReplaceHook>> =
        std::cell::RefCell::new(None);
}

#[cfg(any(test, feature = "test-support"))]
pub fn after_replace_for_test(name: &OsStr, hook: impl FnOnce(&Path) + 'static) {
    AFTER_REPLACE.with(|slot| *slot.borrow_mut() = Some((name.to_owned(), Box::new(hook))));
}

#[cfg(any(test, feature = "test-support"))]
fn run_after_replace_hook(path: &Path) {
    let hook = AFTER_REPLACE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|(name, _)| path.file_name() == Some(name))
        {
            slot.take().map(|(_, hook)| hook)
        } else {
            None
        }
    });
    if let Some(hook) = hook {
        hook(path);
    }
}

/// Restore a known backup to a vacant public name, using the checked handle
/// itself. A concurrent file at the public name wins this create-only move.
fn restore_backup_no_replace(backup: &Path, path: &Path, expected: Identity) -> Result<bool> {
    let original = staging_guard(
        backup,
        expected,
        GENERIC_READ | DELETE,
        FILE_SHARE_READ | FILE_SHARE_DELETE,
    )?;
    match rename_handle_no_replace(&original, path) {
        Ok(()) => Ok(true),
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                || std::fs::symlink_metadata(path).is_ok() =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

fn is_partial_replace(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error)
        == Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 as i32)
}

fn recover_partial_replace(
    error: anyhow::Error,
    backup: &Path,
    path: &Path,
    expected: Identity,
    prepared: &Path,
) -> anyhow::Error {
    if !is_partial_replace(&error) {
        return error;
    }
    // With a backup, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 means Windows moved
    // the old file aside and failed to install the proposal.
    match restore_backup_no_replace(backup, path, expected) {
        Ok(true) => error.context(format!(
            "The original was put back; the prepared file was retained at {}", prepared.display()
        )),
        Ok(false) => error.context(format!(
            "A concurrent file occupies the original name; the original is at {} and the prepared file at {}",
            backup.display(), prepared.display()
        )),
        Err(recovery) => error.context(format!(
            "Could not put back the original at {}: {recovery:#}. Inspect the original, backup at {}, and prepared file at {}",
            path.display(), backup.display(), prepared.display()
        )),
    }
}

fn reverse_replacement(
    path: &Path,
    backup: PathBuf,
    original: Identity,
    committed: File,
    committed_identity: Identity,
    committed_bytes: &[u8],
    proposed: Identity,
) -> Result<Replacement> {
    let recovery = backup.with_file_name(format!(".okilum-save-{}.raced", uuid::Uuid::new_v4()));
    ensure!(
        !recovery.try_exists()?,
        "A recovery destination already exists; inspect the original at {}",
        backup.display()
    );
    drop(committed);

    // The path is occupied by the checked publication. A create-only restore
    // is relevant only if ReplaceFileW subsequently reports a partial move.
    let note_text = wide(path)?;
    let backup_text = wide(&backup)?;
    let recovery_text = wide(&recovery)?;
    match retry(|| {
        // Recheck after releasing the exclusive guard. A read handle with
        // DELETE sharing still excludes in-place edits during ReplaceFileW.
        let Ok((guard, info)) = open_regular(path) else {
            return Ok(false);
        };
        if identity(&info) != committed_identity
            || !read_from_start(&guard).is_ok_and(|bytes| bytes == committed_bytes)
        {
            return Ok(false);
        }
        replace_files_raw(&note_text, &backup_text, &recovery_text)?;
        Ok(true)
    }) {
        Ok(false) => return Ok(Replacement::ConflictWithBackup { preimage: backup }),
        Ok(true) => {}
        Err(error) => {
            let error = anyhow::Error::from(error);
            let restored = is_partial_replace(&error)
                && matches!(restore_backup_no_replace(&backup, path, original), Ok(true));
            if !restored {
                return Err(error.context(format!(
                "The replacement could not be reversed; inspect {}, the preimage at {}, and the recovery path {}",
                path.display(), backup.display(), recovery.display()
                )));
            }
        }
    }
    if committed_identity == proposed
        && open_regular(&recovery).is_ok_and(|(_, info)| identity(&info) == proposed)
    {
        Ok(Replacement::ConflictAfterRestore { recovery })
    } else {
        Ok(Replacement::ForeignFileRecovered { recovery })
    }
}

fn with_retained(error: anyhow::Error, cleanup: Result<()>) -> anyhow::Error {
    match cleanup {
        Ok(()) => error,
        Err(cleanup) => error.context(format!("Staging cleanup needs attention: {cleanup:#}")),
    }
}

fn delete_checked_file(path: &Path, expected: Identity) -> Result<()> {
    let guard = retry(|| {
        OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    })?;
    let info = information(&guard)?;
    plain(&info, false, &guard)?;
    ensure!(
        identity(&info) == expected,
        "Staging file was replaced; retained for inspection"
    );
    mark_deleted(&guard)
}

/// Delete the file behind a handle opened with DELETE access.
fn mark_deleted(guard: &File) -> Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    if unsafe {
        SetFileInformationByHandle(
            guard.as_raw_handle(),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[doc(hidden)]
pub fn integrity(
    file: &File,
) -> Result<windows_sys::Win32::System::Ioctl::FSCTL_GET_INTEGRITY_INFORMATION_BUFFER> {
    use windows_sys::Win32::System::{Ioctl::*, IO::DeviceIoControl};
    let mut result = FSCTL_GET_INTEGRITY_INFORMATION_BUFFER::default();
    let mut returned = 0;
    ensure!(
        unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_GET_INTEGRITY_INFORMATION,
                std::ptr::null(),
                0,
                (&mut result as *mut FSCTL_GET_INTEGRITY_INFORMATION_BUFFER).cast(),
                std::mem::size_of_val(&result) as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        } != 0,
        "Read ReFS integrity policy: {}",
        std::io::Error::last_os_error()
    );
    Ok(result)
}
#[doc(hidden)]
pub fn set_integrity(file: &File, algorithm: u16, flags: u32) -> Result<()> {
    use windows_sys::Win32::System::{Ioctl::*, IO::DeviceIoControl};
    let policy = FSCTL_SET_INTEGRITY_INFORMATION_BUFFER {
        ChecksumAlgorithm: algorithm,
        Reserved: 0,
        Flags: flags,
    };
    let mut returned = 0;
    ensure!(
        unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                FSCTL_SET_INTEGRITY_INFORMATION,
                (&policy as *const FSCTL_SET_INTEGRITY_INFORMATION_BUFFER).cast(),
                std::mem::size_of_val(&policy) as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        } != 0,
        "Preserve ReFS integrity policy: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}
fn copy_integrity(source: &File, prepared: &File) -> Result<()> {
    let policy = integrity(source)?;
    set_integrity(prepared, policy.ChecksumAlgorithm, policy.Flags)
}

/// An owned security descriptor allocated by the system (`LocalFree` on drop).
/// The pointer stays private: safe code can only obtain one from
/// [`Descriptor::from_file`] or the explicitly unsafe test constructor.
///
/// ```compile_fail
/// // The raw pointer is not constructible from safe code (#3372 r1).
/// let _ = okilum_safe_write::windows_files::Descriptor(std::ptr::null_mut());
/// ```
pub struct Descriptor(PSECURITY_DESCRIPTOR);
#[derive(PartialEq, Eq)]
#[doc(hidden)]
pub struct Dacl {
    present: bool,
    protected: bool,
    aces: Option<Vec<Vec<u8>>>,
}
impl Descriptor {
    #[doc(hidden)]
    pub fn dacl(&self) -> Result<Dacl> {
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl = std::ptr::null_mut();
        let mut control = 0;
        let mut revision = 0;
        ensure!(
            unsafe {
                GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted) != 0
                    && GetSecurityDescriptorControl(self.0, &mut control, &mut revision) != 0
            },
            "Read source DACL: {}",
            std::io::Error::last_os_error()
        );
        let aces = if acl.is_null() {
            None
        } else {
            let mut aces = Vec::new();
            for index in 0..u32::from(unsafe { (*acl).AceCount }) {
                let mut ace = std::ptr::null_mut();
                ensure!(
                    unsafe { GetAce(acl, index, &mut ace) } != 0,
                    "Read source ACE: {}",
                    std::io::Error::last_os_error()
                );
                let size = usize::from(unsafe { (*ace.cast::<ACE_HEADER>()).AceSize });
                ensure!(
                    size >= std::mem::size_of::<ACE_HEADER>(),
                    "Invalid source ACE"
                );
                aces.push(unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), size) }.to_vec());
            }
            Some(aces)
        };
        Ok(Dacl {
            present: present != 0,
            protected: control & SE_DACL_PROTECTED != 0,
            aces,
        })
    }
    /// Take ownership of a descriptor for test fixtures.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid security descriptor allocated with `LocalAlloc`
    /// (as returned by `ConvertStringSecurityDescriptorToSecurityDescriptorW`)
    /// that nothing else owns or frees.
    #[cfg(any(test, feature = "test-support"))]
    pub unsafe fn from_raw(raw: PSECURITY_DESCRIPTOR) -> Self {
        Self(raw)
    }
    /// Borrow the descriptor for a Win32 call; ownership stays here.
    pub fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
        self.0
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn restore_dacl(&self, path: &Path, committed: &File) -> Result<()> {
        self.restore_dacl_checked(path, committed)
    }
    fn restore_dacl_checked(&self, path: &Path, committed: &File) -> Result<()> {
        let expected = self.dacl()?;
        if Descriptor::from_file(committed)?.dacl()? == expected {
            return Ok(());
        }
        // committed excludes writers and DELETE sharing. The additional
        // security-only handle cannot redirect to another publication.
        let security = OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let info = information(&security)?;
        plain(&info, false, &security)?;
        ensure!(
            identity(&info) == identity(&information(committed)?),
            "Published file changed before permission repair"
        );
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl = std::ptr::null_mut();
        ensure!(
            unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut acl, &mut defaulted) }
                != 0,
            "Read source DACL for repair: {}",
            std::io::Error::last_os_error()
        );
        ensure!(
            present != 0,
            "An absent source DACL cannot be restored safely"
        );
        let protection = if expected.protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        let status = unsafe {
            SetSecurityInfo(
                security.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | protection,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null_mut(),
            )
        };
        ensure!(
            status == 0,
            "Restore source DACL: {}",
            std::io::Error::from_raw_os_error(status as i32)
        );
        ensure!(
            Descriptor::from_file(committed)?.dacl()? == expected,
            "Published DACL differs from the source; recovery is protected"
        );
        Ok(())
    }
    /// The ACL points into self's allocation, which must outlive CreateFileW.
    fn dacl_only(&self) -> Result<SECURITY_DESCRIPTOR> {
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let target = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl = std::ptr::null_mut();
        let mut control = 0;
        let mut revision = 0;
        // A fresh absolute descriptor has no owner or group. Copying a
        // self-relative descriptor and clearing pointers would be invalid.
        let inheritance = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ;
        let ok = unsafe {
            InitializeSecurityDescriptor(target, 1) != 0
                && GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) != 0
                && GetSecurityDescriptorControl(self.0, &mut control, &mut revision) != 0
                && SetSecurityDescriptorDacl(target, present, dacl, defaulted) != 0
                && SetSecurityDescriptorControl(target, inheritance, control & inheritance) != 0
        };
        ensure!(ok, "Copy source DACL: {}", std::io::Error::last_os_error());
        Ok(descriptor)
    }
    #[doc(hidden)]
    pub fn from_file(file: &File) -> Result<Self> {
        let mut raw = std::ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut raw,
            )
        };
        ensure!(
            status == 0,
            "Read source permissions: {}",
            std::io::Error::from_raw_os_error(status as i32)
        );
        ensure!(!raw.is_null(), "Missing source security descriptor");
        Ok(Self(raw))
    }
}
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
pub fn identity(info: &Information) -> Identity {
    info.identity
}

fn move_no_replace_raw(source: &Path, destination: &Path) -> std::io::Result<()> {
    let source = wide(source).map_err(std::io::Error::other)?;
    let destination = wide(destination).map_err(std::io::Error::other)?;
    retry(|| {
        // No COPY_ALLOWED or REPLACE_EXISTING: same-volume and create-only.
        if unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

pub fn move_no_replace(source: &Path, destination: &Path) -> Result<()> {
    let _ = wide(source)?;
    let _ = wide(destination)?;
    move_no_replace_raw(source, destination)?;
    Ok(())
}

/// Raw ReplaceFileW, for the owner/DACL regression suite's positive control.
#[cfg(any(test, feature = "test-support"))]
pub fn replace(note: &Path, proposed: &Path, backup: &Path) -> Result<()> {
    replace_files(note, proposed, backup)
}

#[cfg(any(test, feature = "test-support"))]
fn replace_files(note: &Path, proposed: &Path, backup: &Path) -> Result<()> {
    replace_files_with_cancel(note, proposed, backup, None)
}

fn replace_files_with_cancel(
    note: &Path,
    proposed: &Path,
    backup: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<()> {
    let note = wide(note)?;
    let proposed = wide(proposed)?;
    let backup = wide(backup)?;
    retry(|| {
        if let Err(cancelled) = crate::check_replacement_cancel(cancel) {
            return Ok(Err(cancelled));
        }
        replace_files_raw(&note, &proposed, &backup).map(Ok)
    })??;
    Ok(())
}

fn replace_files_raw(note: &[u16], proposed: &[u16], backup: &[u16]) -> std::io::Result<()> {
    if unsafe {
        ReplaceFileW(
            note.as_ptr(),
            proposed.as_ptr(),
            backup.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } != 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[derive(Debug)]
pub enum Replacement {
    Saved {
        preimage: PathBuf,
    },
    Conflict,
    ConflictWithBackup {
        preimage: PathBuf,
    },
    /// The conflicting revision is back at the note name and this path
    /// contains the verified proposal already recorded in Markdown history.
    ConflictAfterRestore {
        recovery: PathBuf,
    },
    /// The source was restored and the file displaced by the reversal may
    /// contain bytes outside the caller's draft history.
    ForeignFileRecovered {
        recovery: PathBuf,
    },
}

/// Whether the current user could replace `path` in place, decided by the
/// filesystem's own access check (DACL, read-only attribute, location gate)
/// without writing anything (#2817).
pub fn can_replace(path: &Path) -> Result<bool> {
    let parent = path.parent().context("Missing source folder")?;
    // The vault location gate: network and non-NTFS/ReFS locations refuse.
    Directory::open(parent)?;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let probes = [
        (parent, FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS),
        (
            path,
            FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | DELETE,
            FILE_FLAG_OPEN_REPARSE_POINT,
        ),
    ];
    for (target, access, flags) in probes {
        match OpenOptions::new()
            .access_mode(access)
            .share_mode(share)
            .custom_flags(flags)
            .open(target)
        {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return Ok(false),
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

pub fn checked_identity(path: &Path) -> Result<Identity> {
    let parent = Directory::open(path.parent().context("Missing parent")?)?;
    let name = path.file_name().context("Missing filename")?;
    let child = parent.child(name)?;
    let info = if std::fs::symlink_metadata(&child)?.is_dir() {
        Directory::open(&child)?.information()?
    } else {
        // Identity does not need the file's bytes (images may be large).
        open_regular(&child)?.1
    };
    Ok(identity(&info))
}

#[allow(dead_code)]
type _UnusedOsString = OsString;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::fs::FileTimesExt;

    #[test]
    fn windows_restores_original_after_staging_substitution_at_replace() {
        for (late_edit, keep_published) in [(false, false), (true, false), (true, true)] {
            let temp = tempfile::tempdir().unwrap();
            let directory = Directory::open(temp.path()).unwrap();
            let name = OsStr::new("note.md");
            let note = directory.child(name).unwrap();
            fs::write(&note, b"original").unwrap();
            File::options()
                .write(true)
                .open(&note)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(std::time::SystemTime::UNIX_EPOCH))
                .unwrap();
            let plan = directory
                .prepare_replace(name, b"original", b"verified")
                .unwrap()
                .unwrap();
            let preimage = plan.preimage_path().to_owned();
            assert_eq!(plan.read_staged().unwrap(), b"verified");
            let boundary_bytes = if late_edit {
                b"late edit"
            } else {
                b"wrong one"
            };
            let outcome = plan
                .commit_using(
                    || {},
                    |note, stage, backup| {
                        if late_edit {
                            replace_files(note, stage, backup)?;
                            if keep_published {
                                fs::rename(note, note.with_extension("published"))?;
                            }
                            let edit = note.with_extension("edit");
                            fs::write(&edit, boundary_bytes)?;
                            fs::rename(edit, note)?;
                        } else {
                            fs::rename(stage, stage.with_extension("verified"))?;
                            fs::write(stage, boundary_bytes)?;
                            replace_files(note, stage, backup)?;
                        }
                        Ok(())
                    },
                )
                .unwrap();
            if late_edit {
                assert_eq!(fs::read(&note).unwrap(), boundary_bytes);
                let Replacement::ConflictWithBackup { preimage: backup } = outcome else {
                    panic!("expected a conflict with the retained original");
                };
                assert_eq!(backup, preimage);
                assert_eq!(fs::read(backup).unwrap(), b"original");
            } else {
                assert_eq!(fs::read(&note).unwrap(), b"original");
                let Replacement::ForeignFileRecovered { recovery } = outcome else {
                    panic!("expected the path of the displaced substitution");
                };
                assert_eq!(fs::read(recovery).unwrap(), boundary_bytes);
            }
        }
    }

    #[test]
    fn windows_preserves_an_in_place_edit_after_replace() {
        let temp = tempfile::tempdir().unwrap();
        let directory = Directory::open(temp.path()).unwrap();
        let name = OsStr::new("note.md");
        let note = directory.child(name).unwrap();
        fs::write(&note, b"original").unwrap();
        let plan = directory
            .prepare_replace(name, b"original", b"verified")
            .unwrap()
            .unwrap();
        let backup = plan.preimage_path().to_owned();
        after_replace_for_test(name, |note| fs::write(note, b"late edit").unwrap());
        let outcome = plan.commit();
        assert_eq!(fs::read(&note).unwrap(), b"late edit");
        assert_eq!(fs::read(backup).unwrap(), b"original");
        assert!(matches!(
            outcome.unwrap(),
            Replacement::ConflictWithBackup { .. }
        ));
    }

    #[test]
    fn windows_recovers_partial_replace_without_overwriting_a_concurrent_file() {
        for occupied in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let directory = Directory::open(temp.path()).unwrap();
            let name = OsStr::new("note.md");
            let note = directory.child(name).unwrap();
            fs::write(&note, b"original").unwrap();
            let plan = directory
                .prepare_replace(name, b"original", b"verified")
                .unwrap()
                .unwrap();
            let staged = plan.prepared_path().to_owned();
            let preimage = plan.preimage_path().to_owned();
            let error = plan
                .commit_using(
                    || {},
                    |note, _, backup| {
                        move_no_replace(note, backup)?;
                        if occupied {
                            fs::write(note, b"concurrent")?;
                        }
                        Err(std::io::Error::from_raw_os_error(
                            ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 as i32,
                        )
                        .into())
                    },
                )
                .unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .and_then(std::io::Error::raw_os_error),
                Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 as i32),
            );
            assert_eq!(fs::read(&staged).unwrap(), b"verified");
            if occupied {
                assert_eq!(fs::read(&note).unwrap(), b"concurrent");
                assert_eq!(fs::read(&preimage).unwrap(), b"original");
                assert!(format!("{error:#}").contains(&preimage.display().to_string()));
            } else {
                assert_eq!(fs::read(&note).unwrap(), b"original");
                assert!(!preimage.exists());
            }
        }
    }
}
