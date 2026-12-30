//! Durable launch markers, separate from draft journals and disposable indexes
//! (moved from the app crate's `reader_recovery`, #3241). Signal handling and
//! the quit hook that protects drafts stay in the app crate.
use anyhow::Result;
use gpui::{App, Global};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

#[cfg(windows)]
fn marker_options() -> fs::OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = fs::OpenOptions::new();
    // Deny other READ/WRITE opens, permit deletion of an acknowledged marker.
    options
        .read(true)
        .write(true)
        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH);
    options
}

/// Create the marker under its final name. If it cannot be made durable it is
/// removed again: left unlocked, it would read as a crash at the next launch.
/// `sync` is a parameter so that this Windows path is tested everywhere.
#[cfg(any(windows, test))]
fn create_direct(
    marker: &Path,
    create: impl FnOnce() -> std::io::Result<File>,
    sync: impl FnOnce(&File) -> std::io::Result<()>,
) -> std::io::Result<File> {
    let lock = create()?;
    if let Err(error) = sync(&lock) {
        // The handle shares deletion only; close it so removal is immediate.
        drop(lock);
        let _ = fs::remove_file(marker);
        return Err(error);
    }
    Ok(lock)
}

pub struct Run {
    marker: PathBuf,
    pub stale: Vec<PathBuf>,
    _lock: File,
}
impl Drop for Run {
    fn drop(&mut self) {
        // Explicitly release the open-file-description lock before close. A
        // concurrent subprocess fork may briefly retain a descriptor until exec.
        // Keep the marker itself: only clean() acknowledges a safe shutdown.
        #[cfg(unix)]
        let _ = rustix::fs::flock(&self._lock, rustix::fs::FlockOperation::Unlock);
    }
}
impl Run {
    pub fn begin(directory: &Path) -> Result<Self> {
        let directory = directory.join("reader-runs");
        fs::create_dir_all(&directory)?;
        let stale = Self::stale(&directory)?;
        let marker = directory.join(format!("{}.active", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        let lock = {
            let pending = marker.with_extension("pending");
            let lock = File::create_new(&pending)?;
            (|| -> Result<()> {
                rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
                lock.sync_all()?;
                fs::rename(&pending, &marker)?;
                File::open(&directory)?.sync_all()?;
                Ok(())
            })()
            .inspect_err(|_| {
                // An unlocked marker left here would read as a crash.
                let _ = fs::remove_file(&pending);
                let _ = fs::remove_file(&marker);
            })?;
            lock
        };
        #[cfg(windows)]
        // Creation and sharing exclusion happen in the same native open.
        let lock = create_direct(
            &marker,
            || marker_options().create_new(true).open(&marker),
            File::sync_all,
        )?;
        Ok(Self {
            marker,
            stale,
            _lock: lock,
        })
    }

    /// Markers of launches that ended without `clean`. Reads only.
    fn stale(directory: &Path) -> Result<Vec<PathBuf>> {
        let mut stale = Vec::new();
        let entries = match fs::read_dir(directory) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(stale),
            entries => entries?,
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "active") {
                continue;
            }
            #[cfg(unix)]
            {
                let file = File::open(&path)?;
                match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                {
                    Ok(()) => stale.push(path),
                    Err(rustix::io::Errno::WOULDBLOCK) => (),
                    Err(error) => return Err(error.into()),
                }
            }
            #[cfg(windows)]
            {
                match marker_options().open(&path) {
                    Ok(_) => stale.push(path),
                    Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => (),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(stale)
    }

    // Explicit only: dropping on panic must leave evidence of the failed launch.
    pub fn clean(&self) -> Result<()> {
        for path in self.stale.iter().chain(std::iter::once(&self.marker)) {
            match fs::remove_file(path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        #[cfg(unix)]
        File::open(self.marker.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}

pub struct RecoveryStartup(pub bool);
impl Global for RecoveryStartup {}

pub fn is_recovering(cx: &App) -> bool {
    cx.try_global::<RecoveryStartup>()
        .is_some_and(|state| state.0)
}

/// Durable launch markers prepared off the main thread before platform init
/// completes, so the fsyncs overlap with AppKit/Metal startup.
pub struct Prepared {
    pub runs: Vec<Run>,
    pub recovering: bool,
}

impl Prepared {
    pub fn begin(directory: &Path, config_directory: Option<&Path>) -> Self {
        // Track both historical locations: moving either one aside must not hide a
        // crash recorded in the other. Neither journals nor preferences are moved.
        let mut directories = vec![directory.to_path_buf()];
        if let Some(config) = config_directory {
            if config != directory {
                directories.push(config.to_path_buf());
            }
        }
        let mut runs = Vec::new();
        let mut recovering = false;
        for directory in directories {
            match Run::begin(&directory) {
                Ok(run) => {
                    recovering |= !run.stale.is_empty();
                    runs.push(run);
                }
                Err(error) => {
                    // A disk that refuses the new marker is no evidence of a
                    // crash: safe startup would reset the layout and save that
                    // once space is freed (#4232). Old markers still count.
                    let unwritable = okilum_shell_kit::storage_failure::report_once(&error);
                    recovering |= !unwritable
                        || Run::stale(&directory.join("reader-runs"))
                            .map_or(true, |stale| !stale.is_empty());
                    diagnostic_error!("Cannot record Reader launch: {error}");
                }
            }
        }
        Self { runs, recovering }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn a_refused_marker_is_not_a_crash_but_older_evidence_is() {
        let state = tempfile::tempdir().unwrap();
        let runs = state.path().join("reader-runs");
        fs::create_dir(&runs).unwrap();
        let begin_refused = || {
            fs::set_permissions(&runs, fs::Permissions::from_mode(0o555)).unwrap();
            let prepared = Prepared::begin(state.path(), None);
            fs::set_permissions(&runs, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(prepared.runs.is_empty(), "control: the marker is refused");
            prepared.recovering
        };
        assert!(!begin_refused());
        // Dropped without `clean`: the earlier launch crashed.
        drop(Run::begin(state.path()).unwrap());
        assert!(begin_refused());
    }

    #[test]
    fn a_marker_that_cannot_be_made_durable_is_removed() {
        let state = tempfile::tempdir().unwrap();
        let runs = state.path().join("reader-runs");
        fs::create_dir(&runs).unwrap();
        let marker = runs.join("injected.active");
        let create = || File::create_new(&marker);
        let full = |_: &File| Err(std::io::ErrorKind::StorageFull.into());
        assert!(create_direct(&marker, create, full).is_err());
        let next = Prepared::begin(state.path(), None);
        assert!(!next.recovering, "a failed launch marker read as a crash");
        // Control: a durable marker nobody cleaned is a crash.
        drop(create_direct(&marker, create, File::sync_all).unwrap());
        assert!(Prepared::begin(state.path(), None).recovering);
        // An existing marker of another launch is never removed.
        assert!(create_direct(&marker, create, File::sync_all).is_err());
        assert!(marker.exists());
    }
}

#[cfg(test)]
mod run_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn crash_marker_survives_drop_and_live_launches_are_not_crashes() {
        let directory =
            std::env::temp_dir().join(format!("okilum-run-test-{}", uuid::Uuid::new_v4()));
        let first = Run::begin(&directory).unwrap();
        assert!(first.stale.is_empty());
        let concurrent = Run::begin(&directory).unwrap();
        assert!(concurrent.stale.is_empty());
        concurrent.clean().unwrap();
        #[cfg(unix)]
        let inherited = first._lock.try_clone().unwrap();
        drop(first); // Release synchronously even while a duplicated descriptor exists.
        let recovered = Run::begin(&directory).unwrap();
        assert_eq!(recovered.stale.len(), 1);
        #[cfg(unix)]
        drop(inherited);
        recovered.clean().unwrap();
        let clean = Run::begin(&directory).unwrap();
        assert!(clean.stale.is_empty());
        clean.clean().unwrap();
        fs::remove_dir_all(directory).unwrap();
    }
}
