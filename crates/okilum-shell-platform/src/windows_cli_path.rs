//! Per-user registration for the Velopack-installed console launcher.

use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr::null_mut;

use windows_sys::core::w;
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR,
};
use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ,
    RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

const ENVIRONMENT: *const u16 = w!("Environment");
const SEPARATOR: u16 = b';' as u16;

pub fn install() -> io::Result<()> {
    change_path(true)
}

pub fn uninstall() -> io::Result<()> {
    change_path(false)
}

fn change_path(install: bool) -> io::Result<()> {
    let executable = std::env::current_exe()?;
    let launcher = executable.with_file_name("cli").join("okilum.exe");
    // Hooks run from the installed main executable in Velopack's stable
    // current directory. A portable copy has no launcher or hook.
    if install && !launcher.is_file() {
        return Ok(());
    }
    let directory = launcher.parent().expect("the launcher has a directory");
    let entry: Vec<_> = directory.as_os_str().encode_wide().collect();
    // An expanded PATH cannot represent an arbitrary literal percent pair,
    // and executable search treats semicolons as directory separators.
    if entry.contains(&SEPARATOR) || entry.contains(&(b'%' as u16)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Okilum's install path cannot be used in the Windows PATH",
        ));
    }

    // Keep ownership outside current and the install root. Setup can replace
    // the root on reinstall, while ordinary Velopack updates swap current.
    if edit_registration(
        ENVIRONMENT,
        w!("Software\\BeFeast.Okilum.CliPath"),
        &entry,
        install,
    )? {
        broadcast_change();
    }
    Ok(())
}

fn edit_registration(
    environment: *const u16,
    owner_key: *const u16,
    entry: &[u16],
    install: bool,
) -> io::Result<bool> {
    let owner_name = w!("Entry");
    let mut path = read_value(environment, w!("Path"))?
        .map(|(_, value)| value)
        .unwrap_or_default();
    let owner = read_value(owner_key, owner_name)?.map(|(_, value)| value);
    if install {
        // An existing record also preserves the user's choice to remove the
        // entry. This means an interrupted first registration between the
        // two registry writes has the same effect as opting out.
        if owner.is_some() || !add_entry(&mut path, entry) {
            return Ok(false);
        }
        // Record ownership first so a hook interrupted after writing PATH
        // can still remove its entry on uninstall.
        write_value(owner_key, owner_name, REG_SZ, entry)?;
        if let Err(error) = write_value(environment, w!("Path"), REG_EXPAND_SZ, &path) {
            clear_owner(owner_key)?;
            return Err(error);
        }
        return Ok(true);
    }

    let Some(owner) = owner.filter(|owner| same_directory(owner, entry)) else {
        return Ok(false);
    };
    let changed = remove_entry(&mut path, &owner);
    if changed {
        write_value(environment, w!("Path"), REG_EXPAND_SZ, &path)?;
    }
    clear_owner(owner_key)?;
    Ok(changed)
}

fn clear_owner(key: *const u16) -> io::Result<()> {
    // SAFETY: key is a terminated string naming our dedicated key.
    let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key) };
    if status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        registry_result(status)
    }
}

fn path_entries(path: &[u16]) -> impl Iterator<Item = &[u16]> {
    let mut quoted = false;
    path.split(move |unit| {
        if *unit == b'"' as u16 {
            quoted = !quoted;
        }
        *unit == SEPARATOR && !quoted
    })
}

fn add_entry(path: &mut Vec<u16>, entry: &[u16]) -> bool {
    if path_entries(path).any(|existing| same_directory(existing, entry)) {
        return false;
    }
    if !path.is_empty() {
        path.push(SEPARATOR);
    }
    path.extend_from_slice(entry);
    true
}

fn remove_entry(path: &mut Vec<u16>, entry: &[u16]) -> bool {
    // Remove just one exact entry. Case variants, quoted entries and
    // environment-variable aliases may belong to the user.
    let mut entries: Vec<_> = path_entries(path).collect();
    let Some(index) = entries.iter().rposition(|candidate| *candidate == entry) else {
        return false;
    };
    entries.remove(index);
    *path = entries.join(&SEPARATOR);
    true
}

fn same_directory(existing: &[u16], entry: &[u16]) -> bool {
    let existing = existing
        .strip_prefix(&[b'"' as u16])
        .and_then(|value| value.strip_suffix(&[b'"' as u16]))
        .unwrap_or(existing);
    let expanded = expand(existing);
    let existing = expanded.as_deref().unwrap_or(existing);
    let existing = std::ffi::OsString::from_wide(existing);
    let entry = std::ffi::OsString::from_wide(entry);
    // Components handle trailing separators, slash direction and internal
    // "." components. Windows ordinal comparison handles case without locale.
    let mut existing = std::path::Path::new(&existing).components();
    let mut entry = std::path::Path::new(&entry).components();
    loop {
        match (existing.next(), entry.next()) {
            (Some(left), Some(right)) => {
                let left: Vec<_> = left.as_os_str().encode_wide().collect();
                let right: Vec<_> = right.as_os_str().encode_wide().collect();
                // SAFETY: both buffers contain the explicit length passed to Win32.
                let comparison = unsafe {
                    CompareStringOrdinal(
                        left.as_ptr(),
                        left.len() as i32,
                        right.as_ptr(),
                        right.len() as i32,
                        1,
                    )
                };
                if comparison != CSTR_EQUAL {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn expand(value: &[u16]) -> Option<Vec<u16>> {
    if !value.contains(&(b'%' as u16)) {
        return None;
    }
    let input: Vec<_> = value.iter().copied().chain([0]).collect();
    // SAFETY: input is terminated; a null buffer with size zero queries the size.
    let size = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), null_mut(), 0) };
    if size == 0 {
        return None;
    }
    let mut output = vec![0; size as usize];
    // SAFETY: the destination has size UTF-16 units.
    let written = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), output.as_mut_ptr(), size) };
    if written == 0 || written > size {
        return None;
    }
    output.truncate((written - 1) as usize);
    Some(output)
}

fn read_value(key: *const u16, name: *const u16) -> io::Result<Option<(u32, Vec<u16>)>> {
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let mut bytes = 0;
    // SAFETY: all callers pass terminated registry key and value names.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            flags,
            null_mut(),
            null_mut(),
            &mut bytes,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    registry_result(status)?;
    loop {
        let mut kind = 0;
        // Leave room for RegGetValueW to terminate an unterminated value.
        let mut value = vec![0u16; (bytes as usize).div_ceil(2) + 1];
        bytes = (value.len() * 2) as u32;
        // SAFETY: the output buffer is writable for bytes bytes and properly aligned.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                flags,
                &mut kind,
                value.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == ERROR_MORE_DATA {
            continue;
        }
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        registry_result(status)?;
        value.truncate(bytes as usize / 2);
        if value.pop() != Some(0) || value.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Malformed registry string",
            ));
        }
        return Ok(Some((kind, value)));
    }
}

fn write_value(key: *const u16, name: *const u16, kind: u32, data: &[u16]) -> io::Result<()> {
    let terminated: Vec<_> = data.iter().copied().chain([0]).collect();
    // SAFETY: names and payload are terminated, and the byte count includes the terminator.
    registry_result(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            kind,
            terminated.as_ptr().cast(),
            (terminated.len() * 2) as u32,
        )
    })
}

fn registry_result(status: WIN32_ERROR) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn broadcast_change() {
    // SAFETY: the message uses the static, terminated "Environment" string.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            ENVIRONMENT as isize,
            SMTO_ABORTIFHUNG,
            100,
            null_mut(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().collect()
    }

    struct TestKey(Vec<u16>);

    impl TestKey {
        fn new() -> Self {
            Self(wide(&format!(
                "Software\\Okilum-CliPath-Test-{}\0",
                uuid::Uuid::new_v4()
            )))
        }

        fn as_ptr(&self) -> *const u16 {
            self.0.as_ptr()
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            clear_owner(self.as_ptr()).unwrap();
        }
    }

    #[test]
    fn preserves_path_entries_and_adds_only_once() {
        let original = wide(r#"%LOCALAPPDATA%\bin;;"C:\Tools;With spaces";C:\Other\"#);
        let entry = wide(r"C:\Apps\Okilum\current\cli");
        let mut path = original.clone();
        assert!(add_entry(&mut path, &entry));
        assert_eq!(
            path,
            [original.clone(), vec![SEPARATOR], entry.clone()].concat()
        );
        let installed = path.clone();
        assert!(!add_entry(&mut path, &entry));
        assert_eq!(path, installed);
        assert!(remove_entry(&mut path, &entry));
        assert_eq!(path, original);
        assert!(!remove_entry(&mut path, &entry));
    }

    #[test]
    fn recognises_equivalent_paths_without_rewriting_or_removing_them() {
        let entry = wide(r"C:\Apps\Okilum\current\cli");
        let external = wide(r#""c:/APPS/Okilum/current/cli/";C:\Other"#);
        let mut path = external.clone();
        assert!(!add_entry(&mut path, &entry));
        assert!(!remove_entry(&mut path, &entry));
        assert_eq!(path, external);
        let local = std::env::var_os("LOCALAPPDATA").unwrap();
        let absolute: Vec<_> = std::path::Path::new(&local)
            .join("Okilum")
            .as_os_str()
            .encode_wide()
            .collect();
        assert!(same_directory(&wide(r"%LOCALAPPDATA%\Okilum"), &absolute));
    }

    #[test]
    fn registry_round_trip_preserves_unexpanded_path_and_ownership() {
        let environment = TestKey::new();
        let owner = TestKey::new();
        let environment = environment.as_ptr();
        let owner = owner.as_ptr();
        let entry = wide(r"C:\Apps\Okilum\current\cli");
        let original = wide(r#""C:\Other Tools";%LOCALAPPDATA%\Tools;;"#);
        let expected = [original.clone(), vec![SEPARATOR], entry.clone()].concat();
        let path = || read_value(environment, w!("Path")).unwrap().unwrap();

        write_value(environment, w!("Path"), REG_SZ, &original).unwrap();
        assert!(edit_registration(environment, owner, &entry, true).unwrap());
        assert!(!edit_registration(environment, owner, &entry, true).unwrap());
        assert_eq!(path(), (REG_EXPAND_SZ, expected.clone()));
        assert!(edit_registration(environment, owner, &entry, false).unwrap());
        assert_eq!(path(), (REG_EXPAND_SZ, original));
        assert!(read_value(owner, w!("Entry")).unwrap().is_none());

        // Setup must never claim a PATH entry already provided by the user.
        write_value(environment, w!("Path"), REG_EXPAND_SZ, &expected).unwrap();
        assert!(!edit_registration(environment, owner, &entry, true).unwrap());
        assert!(!edit_registration(environment, owner, &entry, false).unwrap());
        assert_eq!(path(), (REG_EXPAND_SZ, expected));
    }

    #[test]
    fn registry_update_preserves_user_removal() {
        let environment = TestKey::new();
        let owner = TestKey::new();
        let environment = environment.as_ptr();
        let owner = owner.as_ptr();
        let entry = wide(r"C:\Apps\Okilum\current\cli");
        let original = wide(r"%LOCALAPPDATA%\Tools;;");
        write_value(environment, w!("Path"), REG_EXPAND_SZ, &original).unwrap();
        assert!(edit_registration(environment, owner, &entry, true).unwrap());

        write_value(environment, w!("Path"), REG_EXPAND_SZ, &original).unwrap();
        assert!(!edit_registration(environment, owner, &entry, true).unwrap());
        assert_eq!(
            read_value(environment, w!("Path")).unwrap(),
            Some((REG_EXPAND_SZ, original))
        );
        assert_eq!(
            read_value(owner, w!("Entry")).unwrap(),
            Some((REG_SZ, entry))
        );
    }

    #[test]
    fn registry_uninstall_matches_equivalent_install_path_and_removes_only_recorded_token() {
        let environment = TestKey::new();
        let owner = TestKey::new();
        let environment = environment.as_ptr();
        let owner = owner.as_ptr();
        let recorded = wide(r"%LOCALAPPDATA%/Okilum/current/cli/");
        let local = std::env::var_os("LOCALAPPDATA").unwrap();
        let entry: Vec<_> = std::path::Path::new(&local)
            .join(r"OKILUM\CURRENT\CLI")
            .as_os_str()
            .encode_wide()
            .collect();
        let original = wide(r#""%LOCALAPPDATA%\Okilum\current\cli";C:\Other"#);
        let path = [original.clone(), vec![SEPARATOR], recorded.clone()].concat();
        write_value(environment, w!("Path"), REG_EXPAND_SZ, &path).unwrap();
        write_value(owner, w!("Entry"), REG_SZ, &recorded).unwrap();

        assert!(edit_registration(environment, owner, &entry, false).unwrap());
        assert_eq!(
            read_value(environment, w!("Path")).unwrap(),
            Some((REG_EXPAND_SZ, original))
        );
        assert!(read_value(owner, w!("Entry")).unwrap().is_none());
    }
}
