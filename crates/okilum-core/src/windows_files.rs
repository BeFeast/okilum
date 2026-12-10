//! Re-exports [`okilum_safe_write::windows_files`] and adds the writer-authority
//! creation-undo wrapper plus the Windows native regression suite.
use anyhow::{ensure, Context, Result};
use std::{
    fs::OpenOptions,
    io::Read,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};

pub use okilum_safe_write::windows_files::*;

#[cfg(test)]
#[allow(unused_imports)]
use std::{
    ffi::OsStr,
    fs::File,
    io::{Seek, SeekFrom, Write},
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    path::{Component, PathBuf, Prefix},
    time::Duration,
};
#[cfg(test)]
#[allow(unused_imports)]
use windows_sys::Win32::{
    Foundation::{
        LocalFree, ERROR_INVALID_OWNER, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
        GENERIC_WRITE, INVALID_HANDLE_VALUE,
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
    System::{
        SystemServices::{IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_CLOUD_MASK},
        WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE},
    },
};

#[cfg(test)]
#[path = "windows_files/tests.rs"]
mod tests;

/// Handle information available even on volumes without FileIdInfo support.
pub(crate) fn legacy_information(
    file: &std::fs::File,
) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // The file owns the live handle, and the output has the Win32 layout.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(information)
}

/// The normalized DOS path of the object referenced by the open handle.
pub(crate) fn final_path(file: &std::fs::File) -> std::io::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32768];
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    } as usize;
    if length == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if length >= buffer.len() {
        return Err(std::io::Error::other(
            "Opened path exceeds the Windows path limit",
        ));
    }
    Ok(std::ffi::OsString::from_wide(&buffer[..length]).into())
}

/// Undo only an untouched creation, through the checked DELETE handle itself.
/// No path-based unlink can delete a racing replacement. A nonempty folder is refused.
pub fn undo_created(path: &Path, expected: Identity, source: Option<&[u8]>) -> Result<()> {
    // Fence the primitive itself: both creation Undo and startup history cleanup
    // reach this native unlink. Nested save cleanup inherits its writer lease.
    let _admission = okilum_write_authority::operation_for_path(path)?;
    let parent = Directory::open(path.parent().context("Missing parent")?)?;
    let child = parent.child(path.file_name().context("Missing filename")?)?;
    let directory = source.is_none();
    let mut guard = retry(|| {
        OpenOptions::new()
            .read(true)
            .access_mode(if directory {
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | DELETE
            } else {
                GENERIC_READ | DELETE
            })
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(
                FILE_FLAG_OPEN_REPARSE_POINT
                    | if directory {
                        FILE_FLAG_BACKUP_SEMANTICS
                    } else {
                        0
                    },
            )
            .open(&child)
    })?;
    let info = information(&guard)?;
    plain(&info, directory, &guard)?;
    ensure!(
        identity(&info) == expected,
        "This item was replaced; it was kept"
    );
    if let Some(source) = source {
        let mut bytes = Vec::new();
        guard.read_to_end(&mut bytes)?;
        ensure!(
            bytes == source,
            "This note changed after creation; it was kept"
        );
    } else {
        ensure!(
            std::fs::read_dir(&child)?.next().is_none(),
            "This folder is no longer empty; it was kept"
        );
    }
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
