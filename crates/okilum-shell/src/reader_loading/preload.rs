//! The first window's vault, read while the platform starts (#4107, #3797).
//!
//! A large vault's startup snapshot and file tree take about 100 ms to load.
//! AppKit starts for longer than that before any window can exist, so the work
//! runs then instead of after the window opened. It holds no note: whatever
//! asks for the first window (the saved session, `--vault`, or a link that
//! arrives from the system) picks its own note from the prepared vault.
use super::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A vault read this long ago is dropped: the window that wants it was not
/// part of the launch, and newer derived data may exist.
const FRESH: Duration = Duration::from_secs(10);

pub(super) struct Warm {
    pub(super) snapshot: okilum_core::vault::warm::StartupSnapshot,
    pub(super) vault: Vault,
    pub(super) tree: Box<reader_tree::Listing>,
    pub(super) lease: Option<Arc<reader_cache::Lease>>,
}

struct Slot {
    root: PathBuf,
    base: PathBuf,
    started: Instant,
    worker: std::thread::JoinHandle<Option<Warm>>,
}

/// Filled at most once per launch; the first vault window empties it.
static SLOT: Mutex<Option<Slot>> = Mutex::new(None);

/// Read the vault at `root` on its own thread.
pub(crate) fn start(root: &Path, opts: &Opts) {
    if let Some(slot) = spawn(root, opts) {
        if let Ok(mut current) = SLOT.lock() {
            *current = Some(slot);
        }
    }
}

fn spawn(root: &Path, opts: &Opts) -> Option<Slot> {
    let root = okilum_core::vault::canonical_root(root).ok()?;
    let base = reader_open::cache_path_for(&root, opts).ok()?;
    let (work_root, work_base, opts) = (root.clone(), base.clone(), opts.clone());
    let worker = std::thread::Builder::new()
        .name("startup-vault".into())
        .spawn(move || {
            let _phase = opts
                .diagnostics
                .as_ref()
                .map(|trace| trace.phase("startup_vault_preload"));
            validate_external_cache(&work_base, &work_root).ok()?;
            let lease = opts
                .index_dir
                .is_none()
                .then(|| acquire_cache_lease(&work_root, &opts))
                .flatten();
            let snapshot =
                okilum_core::vault::warm::StartupSnapshot::load(&work_base, &work_root).ok()?;
            let vault = snapshot.vault();
            let tree = Box::new(reader_tree::Listing::new(&vault.entries));
            Some(Warm {
                snapshot,
                vault,
                tree,
                lease,
            })
        })
        .ok()?;
    Some(Slot {
        root,
        base,
        started: Instant::now(),
        worker,
    })
}

impl Slot {
    fn serves(&self, root: &Path, base: &Path) -> bool {
        self.root == root && self.base == base && self.started.elapsed() < FRESH
    }

    /// Waits for a read still running: it started earlier than a new one.
    fn finish(self, root: &Path, base: &Path) -> Option<Warm> {
        self.serves(root, base)
            .then(|| self.worker.join().ok().flatten())
            .flatten()
    }
}

/// Whether the vault a window opens is already in memory.
pub(super) fn ready(opts: &Opts) -> bool {
    let Some(root) = opts.vault.as_deref().filter(|_| !opts.single_file) else {
        return false;
    };
    SLOT.lock().is_ok_and(|slot| {
        slot.as_ref().is_some_and(|slot| {
            slot.root == root && slot.started.elapsed() < FRESH && slot.worker.is_finished()
        })
    })
}

/// The prepared vault for `root` and its cache at `base`; one for anything
/// else is dropped.
pub(super) fn take(root: &Path, base: &Path) -> Option<Warm> {
    let slot = SLOT.lock().ok()?.take()?;
    slot.finish(root, base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_prepared_vault_serves_only_its_own_root_and_cache() {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().canonicalize().unwrap().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        let opts = Opts {
            cache_base_override: Some(fixture.path().join("cache")),
            ..Default::default()
        };
        let base = reader_open::cache_path_for(&vault, &opts).unwrap();
        let slot = spawn(&vault, &opts).unwrap();
        assert!(slot.serves(&vault, &base));
        assert!(!slot.serves(fixture.path(), &base));
        assert!(!slot.serves(&vault, fixture.path()));
        // No saved snapshot yet: the window prepares the vault itself.
        assert!(slot.finish(&vault, &base).is_none());
    }
}
