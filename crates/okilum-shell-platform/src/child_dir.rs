//! Working directory for programs Okilum starts that can outlive it (#3756).
//!
//! On Windows Okilum runs in `<install>\current` (GPUI compiles its packaged
//! shaders relative to it). A child that inherits that working directory keeps
//! the folder open for as long as it runs; PowerShell's `Set-Location` does not
//! release it. Velopack then cannot rename the folder to install an update and
//! starts the old version again. Such children start in the user's profile
//! folder instead. Other platforms keep the inherited directory.
use std::path::{Path, PathBuf};

/// The directory a long-lived child starts in, when it must not inherit ours.
pub fn outside_install() -> Option<PathBuf> {
    #[cfg(windows)]
    return dirs::home_dir().filter(|home| home.is_dir());
    #[cfg(not(windows))]
    None
}

/// Starts `command` outside the install folder on Windows; no-op elsewhere.
pub fn apply(command: &mut std::process::Command) -> &mut std::process::Command {
    if let Some(directory) = outside_install() {
        command.current_dir(directory);
    }
    command
}

/// Opens `target` with its default handler through the Windows shell, the
/// handler starting in `outside_install()`. Returns ShellExecuteW's code;
/// above 32 is success.
#[cfg(windows)]
pub fn shell_open(target: &Path) -> isize {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let (verb, target) = (wide("open".as_ref()), wide(target.as_os_str()));
    let directory = outside_install().map(|directory| wide(directory.as_os_str()));
    // SAFETY: every NUL-terminated buffer outlives the synchronous call.
    (unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            directory
                .as_ref()
                .map_or(std::ptr::null(), |directory| directory.as_ptr()),
            SW_SHOWNORMAL,
        )
    }) as isize
}

/// «Open with default app» for a local file. On Windows the shell call gets an
/// explicit working directory; GPUI's own `open_url` passes none (#3756).
pub fn open_with_default_app(path: &Path, cx: &gpui::App) {
    // A Windows shortcut can name a program; Okilum never launches one (#4164).
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        log::warn!("Refused to open a Windows shortcut with the default app");
        return;
    }
    #[cfg(windows)]
    if shell_open(path) > 32 {
        return;
    }
    if let Ok(url) = url::Url::from_file_path(path) {
        cx.open_url(url.as_str());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn other_platforms_keep_the_inherited_directory() {
        let mut command = std::process::Command::new("true");
        assert_eq!(apply(&mut command).get_current_dir(), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_children_never_start_in_the_executable_folder() {
        let mut command = std::process::Command::new("cmd.exe");
        let directory = apply(&mut command).get_current_dir().unwrap().to_owned();
        assert!(directory.is_dir());
        let exe = std::env::current_exe().unwrap();
        assert_ne!(Some(directory.as_path()), exe.parent());
    }
}
