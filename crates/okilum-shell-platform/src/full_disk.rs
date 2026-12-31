//! Test support for a disk without free space (#4232). The kernel refuses the
//! writes, so every writer meets them and nothing is mocked; no host disk is
//! filled. A file size limit of zero lets files be created, renamed and
//! removed but refuses every byte (EFBIG). `OKILUM_FULL_DISK_VOLUME`, a small
//! private filesystem, makes the same tests fill it for a real ENOSPC.
pub use crate::own_process::in_child;
use crate::own_process::CHILD;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const VOLUME: &str = "OKILUM_FULL_DISK_VOLUME";

/// Where the fixture's state, cache and notes live.
pub fn directory() -> tempfile::TempDir {
    match std::env::var_os(VOLUME) {
        Some(volume) => tempfile::tempdir_in(volume),
        None => tempfile::tempdir(),
    }
    .unwrap()
}

pub struct FullDisk {
    filler: Option<PathBuf>,
    limit: rustix::process::Rlimit,
}

impl FullDisk {
    /// Refuse every new byte until [`Self::free`].
    pub fn fill() -> Self {
        use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
        assert!(std::env::var_os(CHILD).is_some(), "only in its own process");
        let limit = getrlimit(Resource::Fsize);
        let filler = std::env::var_os(VOLUME).map(|volume| {
            let path = PathBuf::from(volume).join("filler");
            let mut file = std::fs::File::create_new(&path).unwrap();
            let error = loop {
                if let Err(error) = file.write_all(&[0; 4096]) {
                    break error;
                }
            };
            assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
            path
        });
        if filler.is_none() {
            // SAFETY: ignoring the signal makes write(2) return EFBIG instead.
            unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
            let none = Rlimit {
                current: Some(0),
                maximum: limit.maximum,
            };
            setrlimit(Resource::Fsize, none).unwrap();
        }
        let disk = Self { filler, limit };
        disk.assert_full(&directory().path().join("probe"));
        disk
    }

    /// Positive control: the writes under test really are refused.
    fn assert_full(&self, probe: &Path) {
        assert!(std::fs::write(probe, [0; 8192]).is_err(), "disk not full");
    }

    pub fn free(self) {
        match self.filler {
            Some(path) => std::fs::remove_file(path).unwrap(),
            None => {
                rustix::process::setrlimit(rustix::process::Resource::Fsize, self.limit).unwrap()
            }
        }
    }
}

/// Every file below `directory` with its bytes, except the bounded diagnostic
/// log and lock files, which hold no user state.
pub fn snapshot(directory: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut folders = vec![directory.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let extension = path.extension().and_then(|e| e.to_str());
            if path.is_dir() {
                folders.push(path);
            } else if !matches!(extension, Some("log" | "lock" | "active")) {
                files.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
    }
    files
}
