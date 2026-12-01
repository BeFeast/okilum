//! Only remove per-user registrations whose command names this installation.

use std::path::Path;

use okilum_core::{folder_registration, link_registration, markdown_registration};

const CLASSES: &str = "HKCU\\Software\\Classes\\";
const OPEN_WITH: &str = r".md\OpenWithProgids";

/// The install and startup repair paths always quote the executable. Leave
/// missing, ambiguous, and unrecognized values alone.
fn command_executable(command: &str) -> Option<&Path> {
    let (exe, rest) = command.strip_prefix('"')?.split_once('"')?;
    rest.starts_with(char::is_whitespace)
        .then(|| Path::new(exe))
}

fn remove_matching(
    executable: &Path,
    mut read_command: impl FnMut(&str) -> Option<String>,
    mut delete: impl FnMut(&str, Option<&str>),
) {
    let Ok(installed) = executable.canonicalize() else {
        return;
    };
    let markdown = markdown_registration::PROG_ID;
    let shell_open = r"shell\open\command";
    let verbs = folder_registration::VAULT_VERB_KEYS
        .into_iter()
        .chain([folder_registration::SINGLE_FILE_KEY])
        .filter_map(|key| key.strip_prefix(CLASSES))
        .map(|key| (key, "command"));
    let protocol = link_registration::KEY.strip_prefix(CLASSES).unwrap();
    for (key, command_suffix) in verbs.chain([(protocol, shell_open), (markdown, shell_open)]) {
        let command = read_command(&format!("{key}\\{command_suffix}"));
        if command
            .as_deref()
            .and_then(command_executable)
            .filter(|target| target.is_absolute())
            .and_then(|target| target.canonicalize().ok())
            .is_some_and(|target| target == installed)
        {
            delete(key, None);
            if key == markdown {
                delete(OPEN_WITH, Some(markdown));
            }
        }
    }
}

#[cfg(windows)]
pub fn remove_owned_registrations(executable: &Path) {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ,
    };

    let wide = |value: &str| value.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let class_key = |key: &str| wide(&format!(r"Software\Classes\{key}"));
    remove_matching(
        executable,
        |key| {
            let key = class_key(key);
            // Windows command lines are limited to 32,767 UTF-16 units.
            let mut command = vec![0u16; 32_768];
            let mut size = std::mem::size_of_val(command.as_slice()) as u32;
            // SAFETY: the registry key is NUL-terminated and size is the buffer's byte length.
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    null(),
                    RRF_RT_REG_SZ,
                    null_mut(),
                    command.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if status != 0 {
                return None;
            }
            let end = command.iter().position(|&c| c == 0)?;
            String::from_utf16(&command[..end]).ok()
        },
        |key, value| {
            let key = class_key(key);
            // SAFETY: key and value names are NUL-terminated and live across the call.
            unsafe {
                match value {
                    Some(value) => {
                        RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), wide(value).as_ptr())
                    }
                    None => RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()),
                }
            };
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_only_removes_registrations_pointing_to_this_copy() {
        let temp = tempfile::tempdir().unwrap();
        let exe = |copy: &str| {
            let path = temp.path().join(copy).join("current").join("okilum.exe");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, []).unwrap();
            path
        };
        let ours = exe("Old Okilum");
        let other = exe("Surviving Okilum");
        let first_verb = folder_registration::VAULT_VERB_KEYS[0]
            .strip_prefix(CLASSES)
            .unwrap();
        let second_verb = folder_registration::VAULT_VERB_KEYS[1]
            .strip_prefix(CLASSES)
            .unwrap();
        let protocol = link_registration::KEY.strip_prefix(CLASSES).unwrap();
        let progid = markdown_registration::PROG_ID;
        let mut removals = Vec::new();
        remove_matching(
            &ours,
            |key| {
                let target = match key {
                    key if key == format!(r"{first_verb}\command") => &ours,
                    key if key == format!(r"{second_verb}\command") => &other,
                    key if key == format!(r"{protocol}\shell\open\command") => &other,
                    key if key == format!(r"{progid}\shell\open\command") => &ours,
                    _ => return None,
                };
                Some(format!("\"{}\" \"%1\"", target.display()))
            },
            |key, value| removals.push((key.to_owned(), value.map(str::to_owned))),
        );
        assert_eq!(
            removals,
            [
                (first_verb.to_owned(), None),
                (progid.to_owned(), None),
                (OPEN_WITH.to_owned(), Some(progid.to_owned())),
            ]
        );
    }
}
