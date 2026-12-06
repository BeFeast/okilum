//! The saved shortcut preference and the lock its writers share.
//!
//! Two processes write the preference: the app (Settings, Turn off,
//! uninstall) and the agent (an Apply sent by the app). The agent's write is
//! a compare-and-write, so it must not straddle an app write: a timed-out
//! Apply that resumed after Turn off would otherwise commit `enabled` over
//! the disabled intent, and the next launch would register the agent again.
//! Every write therefore holds an exclusive file lock in the agent's private
//! directory beside the preference.

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

use crate::control::private_directory;

const LOCK_RETRY: Duration = Duration::from_millis(10);
/// Long enough for any writer's load, comparison and atomic rename. A holder
/// that keeps it longer is stuck, and the waiter reports an error instead of
/// blocking the app's main thread.
const LOCK_WAIT: Duration = Duration::from_secs(2);

pub(crate) fn read<V: DeserializeOwned + Default>(path: &Path) -> Result<V> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(V::default()),
        Err(error) => Err(error.into()),
    }
}

/// Replaces the file atomically. Callers hold [`locked`].
fn replace<V: Serialize>(path: &Path, value: &V) -> Result<()> {
    let parent = path
        .parent()
        .context("Shortcut settings folder is unavailable")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn locked_for<T>(path: &Path, wait: Duration, run: impl FnOnce() -> Result<T>) -> Result<T> {
    fs::create_dir_all(
        path.parent()
            .context("Shortcut settings folder is unavailable")?,
    )?;
    let directory = private_directory(path)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("preference.lock"))?;
    let started = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if started.elapsed() < wait => {
                std::thread::sleep(LOCK_RETRY)
            }
            Err(fs::TryLockError::WouldBlock) => {
                anyhow::bail!("Shortcut settings are busy; try again")
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    // Closing the file releases the lock, also when `run` fails.
    run()
}

/// Runs `run` while no other process writes the preference.
pub(crate) fn locked<T>(path: &Path, run: impl FnOnce() -> Result<T>) -> Result<T> {
    locked_for(path, LOCK_WAIT, run)
}

pub(crate) fn write<V: Serialize>(path: &Path, value: &V) -> Result<()> {
    locked(path, || replace(path, value))
}

/// Saves `next` only if the file still holds `expected`. `apply` runs between
/// the comparison and the write and returns the undo for a failed write.
pub(crate) fn compare_and_write<V, U>(
    path: &Path,
    expected: &V,
    next: &V,
    apply: impl FnOnce() -> Result<U>,
) -> Result<()>
where
    V: Serialize + DeserializeOwned + Default + PartialEq,
    U: FnOnce() -> Result<()>,
{
    locked(path, || {
        let saved: V = read(path)?;
        anyhow::ensure!(
            saved == *expected,
            "Shortcut preference changed while applying"
        );
        let undo = apply()?;
        if saved != *next {
            if let Err(error) = replace(path, next) {
                undo()?;
                return Err(error);
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::sync::mpsc;

    #[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
    struct Pref {
        enabled: bool,
        combination: String,
    }

    fn pref(enabled: bool, combination: &str) -> Pref {
        Pref {
            enabled,
            combination: combination.into(),
        }
    }

    fn scratch() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("okd-pref-")
            .tempdir()
            .unwrap()
    }

    /// The agent holds the shortcut and an Apply from A to B is paused after
    /// its check. The app times out, the user turns the shortcut off, and the
    /// paused Apply resumes. Turn off must be what stays on disk, so a later
    /// launch, which registers only an enabled preference, never registers.
    #[test]
    fn paused_apply_cannot_undo_turn_off() {
        let dir = scratch();
        let path = dir.path().join("draft-shortcut.json");
        let a = pref(true, "Ctrl+Alt+Cmd+N");
        let b = pref(true, "Ctrl+Alt+Cmd+M");
        write(&path, &a).unwrap();

        let (checked, wait_checked) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel::<()>();
        let (turned_off, wait_turned_off) = mpsc::channel();
        let (path, a, b) = (&path, &a, &b);
        std::thread::scope(|scope| {
            let agent = scope.spawn(move || {
                compare_and_write(path, a, b, || {
                    checked.send(()).unwrap();
                    wait_resume.recv().unwrap();
                    Ok(|| Ok(()))
                })
            });
            wait_checked.recv().unwrap();
            // The app reloaded A after its timeout; Turn off saves disabled.
            let app = scope.spawn(move || {
                let mut disabled: Pref = read(path).unwrap();
                disabled.enabled = false;
                let saved = write(path, &disabled);
                turned_off.send(()).unwrap();
                saved.map(|()| disabled)
            });
            // Without the lock the disabled write lands at once, before the
            // paused Apply commits.
            let _ = wait_turned_off.recv_timeout(Duration::from_millis(300));
            resume.send(()).unwrap();
            agent.join().unwrap().expect("the Apply it checked commits");
            let disabled = app.join().unwrap().expect("Turn off is saved");
            // Turn off's own queued Apply then matches what is on disk.
            compare_and_write(path, &disabled, &disabled, || Ok(|| Ok(()))).unwrap();
        });
        let saved: Pref = read(path).unwrap();
        assert!(!saved.enabled, "Turn off wins: {saved:?}");
        // The next launch reconciles the service with the saved intent (and
        // the agent itself exits at once on a disabled preference).
        let (status, registrations) = crate::service::tests::launch_with(saved.enabled);
        assert_eq!(status, crate::service::ServiceStatus::Unregistered);
        assert_eq!(registrations, 0, "a later launch never registers");
    }

    #[test]
    fn apply_fails_when_turn_off_commits_first() {
        let dir = scratch();
        let path = dir.path().join("draft-shortcut.json");
        let a = pref(true, "Ctrl+Alt+Cmd+N");
        write(&path, &a).unwrap();
        write(&path, &pref(false, "Ctrl+Alt+Cmd+N")).unwrap();
        let applied = std::cell::Cell::new(false);
        let result = compare_and_write(&path, &a, &pref(true, "Ctrl+Alt+Cmd+M"), || {
            applied.set(true);
            Ok(|| Ok(()))
        });
        assert!(result.is_err());
        assert!(!applied.get(), "no key change after a failed comparison");
        assert!(!read::<Pref>(&path).unwrap().enabled);
    }

    #[test]
    fn stuck_holder_times_out_instead_of_blocking() {
        let dir = scratch();
        let path = dir.path().join("draft-shortcut.json");
        let (held, wait_held) = mpsc::channel();
        let (release, wait_release) = mpsc::channel::<()>();
        let path = &path;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                locked(path, || {
                    held.send(()).unwrap();
                    wait_release.recv().unwrap();
                    Ok(())
                })
                .unwrap()
            });
            wait_held.recv().unwrap();
            let started = Instant::now();
            let result = locked_for(path, Duration::from_millis(100), || Ok(()));
            let waited = started.elapsed();
            release.send(()).unwrap();
            assert!(result.is_err());
            assert!(waited >= Duration::from_millis(100));
        });
        locked(path, || Ok(())).expect("released after the holder finishes");
    }
}
