//! Working directory for programs Okilum starts that can outlive it (#3756).
//!
//! On Windows Okilum runs in `<install>\current` (GPUI compiles its packaged
//! shaders relative to it). A child that inherits that working directory keeps
//! the folder open for as long as it runs; PowerShell's `Set-Location` does not
//! release it. Velopack then cannot rename the folder to install an update and
//! starts the old version again. Such children start in the user's profile
//! folder instead. Other platforms keep the inherited directory.
use std::path::PathBuf;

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
