//! The per-user command for the macOS app installed in `/Applications` (DMG) or
//! `~/Applications` (Sprint, and accounts without admin rights).
use rustix::fs::{self as unix_fs, Mode, OFlags};
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The app executable inside an installed bundle's parent folder.
const EXECUTABLE: &str = "Okilum.app/Contents/MacOS/okilum";
const LAUNCHER: &[u8] = include_bytes!("okilum.sh");
// Keep this header stable so any revision of the v1 launcher is recognized.
const OWNED_HEADER: &[u8] = b"#!/bin/sh\n# okilum-launcher v1\n";

fn command_path() -> Option<PathBuf> {
    if std::env::var_os("OKILUM_SYNC_QA_ROOT").is_some() {
        return None;
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    (home.is_absolute() && installed(&std::env::current_exe().ok()?, &home))
        .then(|| home.join(".local/bin/okilum"))
}

/// The running executable is the app in `/Applications` or `~/Applications`.
fn installed(executable: &Path, home: &Path) -> bool {
    [Path::new("/Applications"), &home.join("Applications")]
        .iter()
        .any(|folder| executable == folder.join(EXECUTABLE))
}

pub fn install() -> io::Result<()> {
    if let Some(path) = command_path() {
        install_at(&path)?;
    }
    Ok(())
}

fn install_at(path: &Path) -> io::Result<()> {
    let replace = match path.symlink_metadata() {
        // An older revision of this launcher is refreshed (it may know only
        // `/Applications`); any other command stays the user's.
        Ok(_) if is_owned(path) => {
            if fs::read(path)? == LAUNCHER {
                return Ok(());
            }
            true
        }
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let directory = path.parent().expect("terminal command has a parent");
    fs::create_dir_all(directory)?;
    let mut launcher = tempfile::NamedTempFile::new_in(directory)?;
    launcher.write_all(LAUNCHER)?;
    launcher
        .as_file()
        .set_permissions(Permissions::from_mode(0o755))?;
    if replace {
        // Atomic rename over our own regular file; never through a symlink.
        return launcher
            .persist(path)
            .map(|_| ())
            .map_err(|error| error.error);
    }
    // Publish the complete launcher while preserving an existing user command,
    // including a symlink whose destination may be temporarily unavailable.
    match launcher.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error),
    }
}

pub fn owned_command() -> Option<PathBuf> {
    command_path().filter(|path| is_owned(path))
}

fn is_owned(path: &Path) -> bool {
    let Ok(fd) = unix_fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let mut file = File::from(fd);
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut header = [0; OWNED_HEADER.len()];
    file.read_exact(&mut header).is_ok() && header == OWNED_HEADER
}

/// Remove the launcher discovered before moving the installed app to Trash.
pub fn remove(path: &Path) -> io::Result<()> {
    if is_owned(path) {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_an_executable_launcher_without_replacing_existing_commands() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".local/bin/okilum");
        install_at(&path).unwrap();
        assert!(is_owned(&path));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o755
        );

        // An older revision of the owned launcher is refreshed in place.
        fs::write(
            &path,
            [OWNED_HEADER, b"app=/Applications/Okilum.app\n"].concat(),
        )
        .unwrap();
        assert!(is_owned(&path));
        install_at(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), LAUNCHER);

        fs::write(&path, b"user launcher").unwrap();
        install_at(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"user launcher");
        assert!(!is_owned(&path));

        fs::remove_file(&path).unwrap();
        let missing_target = home.path().join("temporarily-missing");
        std::os::unix::fs::symlink(&missing_target, &path).unwrap();
        install_at(&path).unwrap();
        assert_eq!(fs::read_link(&path).unwrap(), missing_target);
        assert!(!is_owned(&path));
    }

    #[test]
    fn the_command_is_offered_for_the_system_and_the_per_user_install() {
        let home = Path::new("/Users/someone");
        for app in [
            "/Applications/Okilum.app/Contents/MacOS/okilum",
            "/Users/someone/Applications/Okilum.app/Contents/MacOS/okilum",
        ] {
            assert!(installed(Path::new(app), home), "{app}");
        }
        for other in [
            "/Users/someone/Downloads/Okilum.app/Contents/MacOS/okilum",
            "/Users/other/Applications/Okilum.app/Contents/MacOS/okilum",
            "/Volumes/Okilum/Okilum.app/Contents/MacOS/okilum",
            "/Applications/Okilum.app/Contents/MacOS/okilum-sync-supervisor",
        ] {
            assert!(!installed(Path::new(other), home), "{other}");
        }
    }

    #[test]
    fn the_launcher_runs_the_per_user_app_and_falls_back_to_the_system_one() {
        let home = tempfile::tempdir().unwrap();
        let launcher = home.path().join("okilum");
        fs::write(&launcher, LAUNCHER).unwrap();
        let run = || {
            std::process::Command::new("/bin/sh")
                .arg(&launcher)
                .args(["open", "note.md"])
                .env("HOME", home.path())
                .output()
                .unwrap()
        };
        // Without a per-user app the system one is used. Not executed here: a
        // developer Mac may have a real /Applications/Okilum.app.
        let text = std::str::from_utf8(LAUNCHER).unwrap();
        assert!(
            text.contains("[ -x \"$app/Contents/MacOS/okilum\" ] || app=/Applications/Okilum.app")
        );
        let executable = home
            .path()
            .join("Applications/Okilum.app/Contents/MacOS/okilum");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, "#!/bin/sh\necho per-user \"$@\"\n").unwrap();
        fs::set_permissions(&executable, Permissions::from_mode(0o755)).unwrap();
        let user = run();
        assert!(user.status.success(), "{user:?}");
        assert_eq!(user.stdout, b"per-user open note.md\n");
    }
}
