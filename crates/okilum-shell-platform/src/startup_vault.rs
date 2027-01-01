//! The first window's vault, read while the platform starts (#4107, #3797).
//!
//! A large vault's startup snapshot and file tree take about 100 ms to load.
//! AppKit starts for longer than that before any window can exist, so the work
//! runs then instead of after the window opened. It holds no note: whatever
//! asks for the first window (the saved session, `--vault`, or a link that
//! arrives from the system) picks its own note from the prepared vault.
use crate::diagnostic_trace::Trace;
use crate::reader_cache::{self, validate_external_cache};
use okilum_core::vault::{
    warm::{StartupSnapshot, SNAPSHOT_FILE},
    Note, Vault,
};
use okilum_shell_kit::reader_tree;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// A vault nobody took is dropped after this: the launch did not want it, and
/// newer derived data may exist.
const FRESH: Duration = Duration::from_secs(10);

/// A read still running may hang on a dead volume. Past this the window reads
/// the vault itself, which can be cancelled.
const PATIENCE: Duration = Duration::from_millis(500);

pub struct Warm {
    pub snapshot: StartupSnapshot,
    pub vault: Vault,
    pub tree: Box<reader_tree::Listing>,
    pub quick_open_inventory: Vec<Note>,
    pub lease: Option<Arc<reader_cache::Lease>>,
    root: PathBuf,
    base: PathBuf,
}

pub fn read_snapshot(base: &Path, root: &Path, trace: Option<&Trace>) -> Option<StartupSnapshot> {
    validate_external_cache(base, root).ok()?;
    let _phase = trace.map(|trace| trace.phase("startup_snapshot_load"));
    let result = StartupSnapshot::load(base, root);
    if let Some(trace) = trace {
        trace.event(
            "warm_cache",
            serde_json::json!({
                "found": result.is_ok(),
                "reason": result.as_ref().err().map(|error| format!("{error:#}")),
                "startup_bytes": std::fs::metadata(base.join("reader-startup.json")).ok().map(|metadata| metadata.len()),
                "source_bank_bytes": std::fs::metadata(base.join(SNAPSHOT_FILE)).ok().map(|metadata| metadata.len()),
            }),
        );
    }
    result.ok()
}

pub fn prepare_inventory(
    root: &Path,
    selection: Option<&str>,
    snapshot: Option<&StartupSnapshot>,
    preloaded: Option<(Vault, Vec<Note>)>,
    trace: Option<&Trace>,
) -> (Vault, Option<Vec<Note>>) {
    let phase = trace.map(|trace| trace.phase("cached_inventory_construct"));
    let (mut vault, inventory) = match preloaded {
        Some((vault, inventory)) => (vault, Some(inventory)),
        None => (
            snapshot.map(StartupSnapshot::vault).unwrap_or_else(|| {
                Vault::before_inventory(
                    root,
                    selection.filter(|note| !note.is_empty()).map(str::to_owned),
                )
            }),
            None,
        ),
    };
    vault.root = root.to_owned();
    drop(phase);
    let inventory = vault.inventory_scanned.then(|| {
        inventory.unwrap_or_else(|| {
            let _phase = trace.map(|trace| trace.phase("cached_quick_open_inventory"));
            quick_open_inventory(&vault)
        })
    });
    (vault, inventory)
}

fn quick_open_inventory(vault: &Vault) -> Vec<Note> {
    okilum_core::quick_open::inventory(vault.notes.iter().cloned(), &vault.entries)
}

struct Slot {
    id: u64,
    root: PathBuf,
    started: Instant,
    ready: Arc<AtomicBool>,
    receive: mpsc::Receiver<Warm>,
}

/// Filled at most once per launch; the first vault window empties it.
static SLOT: Mutex<Option<Slot>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Read the vault at `root` on its own thread. Touches no disk itself.
pub fn start<C: Clone + Send + 'static>(
    root: &Path,
    opts: &C,
    load: fn(&Path, &C) -> Option<Warm>,
) {
    let Ok(mut current) = SLOT.lock() else {
        return;
    };
    *current = spawn(root, opts, load);
}

fn spawn<C: Clone + Send + 'static>(
    root: &Path,
    opts: &C,
    load: fn(&Path, &C) -> Option<Warm>,
) -> Option<Slot> {
    let (send, receive) = mpsc::sync_channel(1);
    let ready = Arc::new(AtomicBool::new(false));
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (work_root, work_opts, done) = (root.to_owned(), opts.clone(), ready.clone());
    std::thread::Builder::new()
        .name("startup-vault".into())
        .spawn(move || {
            if let Some(warm) = load(&work_root, &work_opts) {
                if send.send(warm).is_ok() {
                    done.store(true, Ordering::Release);
                }
            }
            drop((send, work_opts));
            std::thread::sleep(FRESH);
            if let Ok(mut current) = SLOT.lock() {
                if current.as_ref().is_some_and(|slot| slot.id == id) {
                    *current = None;
                }
            }
        })
        .ok()?;
    Some(Slot {
        id,
        root: root.to_owned(),
        started: Instant::now(),
        ready,
        receive,
    })
}

impl Warm {
    pub fn load(
        root: &Path,
        cache_path: impl FnOnce(&Path) -> anyhow::Result<PathBuf>,
        acquire_lease: impl FnOnce(&Path) -> Option<Arc<reader_cache::Lease>>,
    ) -> Option<Self> {
        let root = okilum_core::vault::canonical_root(root).ok()?;
        let base = cache_path(&root).ok()?;
        validate_external_cache(&base, &root).ok()?;
        let lease = acquire_lease(&root);
        let snapshot = StartupSnapshot::load(&base, &root).ok()?;
        let vault = snapshot.vault();
        let tree = Box::new(reader_tree::Listing::new(&vault.entries));
        let quick_open_inventory = quick_open_inventory(&vault);
        Some(Self {
            snapshot,
            vault,
            tree,
            quick_open_inventory,
            lease,
            root,
            base,
        })
    }
}

impl Slot {
    fn finish(self, root: &Path, base: &Path) -> Option<Warm> {
        if self.started.elapsed() >= FRESH {
            return None;
        }
        self.receive
            .recv_timeout(PATIENCE)
            .ok()
            .filter(|warm| self.started.elapsed() < FRESH && warm.root == root && warm.base == base)
    }
}

/// Whether the vault a window opens is already in memory.
pub fn ready(root: &Path) -> bool {
    SLOT.lock().is_ok_and(|slot| {
        slot.as_ref().is_some_and(|slot| {
            slot.root == root
                && slot.started.elapsed() < FRESH
                && slot.ready.load(Ordering::Acquire)
        })
    })
}

/// The prepared vault for `root` and its cache at `base`; one for anything
/// else is dropped.
pub fn take(root: &Path, base: &Path) -> Option<Warm> {
    let slot = SLOT.lock().ok()?.take()?;
    // Another vault: do not wait for it. A saved root is canonical unless its
    // folder moved behind a link since; that window loads as before.
    (slot.root == root)
        .then(|| slot.finish(root, base))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prepared_vault_serves_only_its_own_root_and_cache() {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().canonicalize().unwrap().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        std::fs::write(vault.join("attachment.txt"), "Attachment").unwrap();
        let base = fixture.path().join("cache");
        let spawn = |root: &Path| {
            super::spawn(root, &base, |root, base| {
                Warm::load(
                    root,
                    |_| Ok(base.clone()),
                    |root| {
                        reader_cache::Lease::acquire(base.clone(), root)
                            .ok()
                            .map(Arc::new)
                    },
                )
            })
        };
        // No saved snapshot yet: the window prepares the vault itself.
        assert!(spawn(&vault).unwrap().finish(&vault, &base).is_none());

        let (scanned, snapshot, _) =
            okilum_core::vault::warm::reconcile(&vault, None, false, &mut |_, _| Ok(())).unwrap();
        okilum_core::vault::warm::save_provisional(&snapshot, &scanned, &base, Some("a.md"))
            .unwrap();
        let warm = spawn(&vault)
            .unwrap()
            .finish(&vault, &base)
            .expect("a saved vault is ready for its first window");
        assert!(warm.vault.entries.iter().any(|entry| entry.path == "a.md"));
        let quick_open_paths: Vec<_> = warm
            .quick_open_inventory
            .iter()
            .map(|note| note.path.as_str())
            .collect();
        assert_eq!(quick_open_paths, ["a.md", "attachment.txt"]);
        // Another vault, or this one with another cache, reads for itself.
        let other = fixture.path().join("other");
        assert!(spawn(&vault).unwrap().finish(&other, &base).is_none());
        assert!(spawn(&vault).unwrap().finish(&vault, &other).is_none());

        // The same prepared vault, too old: before the wait, and by its end.
        let mut old = spawn(&vault).unwrap();
        old.started = Instant::now().checked_sub(FRESH).unwrap();
        assert!(old.finish(&vault, &base).is_none());
        let late = |age: Duration| {
            let warm = spawn(&vault).unwrap().receive.recv().unwrap();
            let (send, receive) = mpsc::sync_channel(1);
            let slot = Slot {
                id: u64::MAX,
                root: vault.clone(),
                started: Instant::now().checked_sub(age).unwrap(),
                ready: Default::default(),
                receive,
            };
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let _ = send.send(warm);
            });
            slot.finish(&vault, &base)
        };
        assert!(late(Duration::ZERO).is_some());
        assert!(late(FRESH - Duration::from_millis(100)).is_none());
    }
}
