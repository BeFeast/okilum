//! The agent's control endpoint and the bundle identity it reports.

use anyhow::Result;
use std::{
    fs,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    time::Duration,
};

const LOCK_RETRY: Duration = Duration::from_millis(250);

pub(crate) fn socket(path: &Path) -> PathBuf {
    path.with_file_name("draft-agent").join("control")
}

/// The agent's private directory beside the preference, created on demand.
/// It holds the control socket and the locks.
pub(crate) fn private_directory(path: &Path) -> Result<PathBuf> {
    let directory = path.with_file_name("draft-agent");
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(&directory)?;
    anyhow::ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "Shortcut agent socket directory must be private"
    );
    Ok(directory)
}

/// Holds the service's endpoint until process exit. The file lock serializes
/// agents and makes it safe to replace a socket left behind by a crash.
///
/// An agent that finds the lock held (launchd started the agent of a moved
/// bundle while the old one still runs) waits for it instead of failing:
/// a failure would be respawned forever under `KeepAlive.SuccessfulExit =
/// false`. It gives up with `None` once `keep_waiting` is false, and the
/// caller then exits successfully.
pub fn listen(
    path: &Path,
    keep_waiting: impl Fn() -> bool,
) -> Result<Option<(fs::File, UnixListener)>> {
    let socket = socket(path);
    let directory = private_directory(path)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("lock"))?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if keep_waiting() => std::thread::sleep(LOCK_RETRY),
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Some((lock, UnixListener::bind(socket)?)))
}

/// The `.app` bundle containing an executable in its `Contents/MacOS`.
pub fn bundle_of(executable: &Path) -> Option<PathBuf> {
    executable
        .ancestors()
        .nth(3)
        .filter(|path| path.extension().is_some_and(|extension| extension == "app"))
        .map(Path::to_path_buf)
}

/// A bundle that no longer exists is never the same as this one.
pub(crate) fn same_bundle(reported: &Path, own: &Path) -> bool {
    match (fs::canonicalize(reported), fs::canonicalize(own)) {
        (Ok(reported), Ok(own)) => reported == own,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Instant,
    };

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            // macOS's per-user TMPDIR is long enough to push the socket
            // past the 104-byte sun_path limit.
            let base = if cfg!(target_os = "macos") {
                PathBuf::from("/tmp")
            } else {
                std::env::temp_dir()
            };
            let root = base.join(format!(
                "okd-{name}-{}-{}",
                std::process::id(),
                nanos % 1_000_000_000
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn second_agent_waits_for_the_lock_instead_of_failing() {
        let scratch = Scratch::new("wait");
        let path = scratch.0.join("draft-shortcut.json");
        let first = listen(&path, || false)
            .unwrap()
            .expect("first agent owns the lock");
        let started = Instant::now();
        let second = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| listen(&path, || true));
            std::thread::sleep(Duration::from_millis(600));
            assert!(!waiting.is_finished(), "second agent must wait");
            drop(first);
            waiting.join().unwrap()
        });
        assert!(started.elapsed() >= Duration::from_millis(600));
        assert!(second.unwrap().is_some(), "second agent takes over");
    }

    #[test]
    fn agent_that_should_stop_waiting_exits_cleanly() {
        let scratch = Scratch::new("stop");
        let path = scratch.0.join("draft-shortcut.json");
        let _first = listen(&path, || false).unwrap().unwrap();
        let asked = AtomicBool::new(false);
        let second = listen(&path, || !asked.swap(true, Ordering::SeqCst));
        assert!(asked.load(Ordering::SeqCst));
        assert!(
            matches!(second, Ok(None)),
            "clean exit, not a launchd respawn"
        );
    }

    #[test]
    fn moved_bundle_is_not_the_running_bundle() {
        let scratch = Scratch::new("bundle");
        let old = scratch.0.join("Downloads/Okilum.app");
        let new = scratch.0.join("Applications/Okilum.app");
        fs::create_dir_all(old.join("Contents/MacOS")).unwrap();
        let agent = bundle_of(&old.join("Contents/MacOS/okilum-draft-shortcut")).unwrap();
        assert_eq!(agent, old);
        assert!(same_bundle(&agent, &old));
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::rename(&old, &new).unwrap();
        assert!(!same_bundle(&agent, &new));
        assert!(bundle_of(Path::new("/usr/local/bin/okilum")).is_none());
    }
}
