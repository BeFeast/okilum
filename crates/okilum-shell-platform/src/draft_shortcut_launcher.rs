//! The command a Linux New draft binding starts (#3473, moved from the app
//! crate's `draft_shortcut::linux`, #3241).
use anyhow::Context as _;
use std::path::{Path, PathBuf};

pub fn executable() -> anyhow::Result<String> {
    let path = std::env::var_os("APPIMAGE")
        .map(|image| {
            appimage_executable(
                image.into(),
                std::env::var_os("HOME").as_deref().map(Path::new),
            )
        })
        .map_or_else(std::env::current_exe, Ok)?;
    let path = path
        .to_str()
        .context("Okilum executable path must be UTF-8")?;
    anyhow::ensure!(
        !path.chars().any(char::is_control),
        "Okilum executable path contains controls"
    );
    Ok(path.into())
}

fn appimage_executable(image: PathBuf, home: Option<&Path>) -> PathBuf {
    home.and_then(|home| okilum_appimage::desktop::launcher(home).ok())
        .filter(|launcher| launcher.is_file())
        .unwrap_or(image)
}

pub fn launch_command() -> anyhow::Result<String> {
    Ok(format!(
        "{} --new-draft",
        shell_words::quote(&executable()?)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_shortcut_prefers_installed_appimage_launcher() {
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Downloads/Okilum.AppImage");
        let launcher = okilum_appimage::desktop::launcher(home.path()).unwrap();
        assert_eq!(appimage_executable(image.clone(), Some(home.path())), image);
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, "#!/bin/sh\n").unwrap();
        assert_eq!(appimage_executable(image, Some(home.path())), launcher);
    }
}
