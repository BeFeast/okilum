//! Retirement of idle writer scopes whose folders were deleted (#3272).
//!
//! Every new-folder registration reads every `<key>.json` record under
//! `registry.lock`, and before #3272 nothing removed one, so first opens grew
//! slower with every folder an account ever touched. A registration now also
//! retires a bounded batch of scopes whose folder is provably gone, so the
//! scanned set tracks the folders that still exist.
//!
//! What a retirement keeps, and why each fence survives:
//!
//! - **Path memory.** `<key>.json` is renamed to `<key>.retired`, the same
//!   binding, which no scan reads. Registering that path or a folder inside it
//!   looks the tombstone up by key: the same physical folder (moved back)
//!   registers fresh; any other folder fails with [`RootReplaced`], exactly as
//!   the live record would have, so drafts keyed by path still need the user's
//!   explicit re-attach ([`Authority::rebind_replaced_root`]).
//! - **Nested folders.** A retirement also lists its key under
//!   `under-<key of each ancestor>/`. Registering an enclosing folder checks the
//!   tombstones listed under it: a different folder now at a retired child's
//!   path fails with [`RootReplaced`], as the child's live record did.
//! - **Stale handles.** A handle's own record must still be the one it was
//!   minted from on every admission through another scope (`locked`, inherited
//!   leases, `admit_without_root`), so a retired scope's handle never writes
//!   through an enclosing scope or a fresh scope at the same path.
//! - **Holds, leases, aliases.** Only an `Open` scope whose `admission`,
//!   `writers` and `owner` locks can all be taken without waiting is retired.
//!   An unfinished hold also fences physical aliases; it is never retired.
//! - **Unmounted volumes.** A scope is retirable only when registration wrote
//!   the `retirable` marker: the root was on the same local filesystem as its
//!   parent and not itself a mount root. Retirement then requires the parent
//!   directory to be the very object recorded in the marker and the root name
//!   to be absent from it (looked up relative to that open directory on Unix).
//!   An unmounted volume leaves a missing or different parent: kept.
//! - **Durable references.** Sync keeps a [`DurableBinding`] for folders whose
//!   root may be absent (#2582). Issuing one removes the marker durably, and so
//!   does `admit_without_root`, so a referenced scope is never retired. Scopes
//!   registered before #3272 have no marker and are never retired.
//!
//! Crash order: index entries are made durable, then the rename, then the
//! scope directory is removed. A tombstone beside a scope directory and no
//! record is an interrupted retirement; `finish` completes it with the same
//! barriers. Nothing outside the account directory is ever removed.
use super::*;
use std::{
    collections::{BTreeSet, HashSet},
    ffi::{OsStr, OsString},
    time::{Duration, Instant},
};

/// In a scope directory: this scope may be retired once its root is gone from
/// the parent recorded here.
pub(super) const MARKER: &str = "retirable";
const TOMBSTONE: &str = "retired";
const UNDER: &str = "under-";
/// At most this many scopes are examined, and retired, per registration.
pub(super) const BATCH: usize = 64;
/// Examining candidates stops after this much time in one registration.
const BUDGET: Duration = Duration::from_millis(10);

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    parent: Identity,
}

/// Write the marker for `root` into its new scope `directory`, or remove a
/// stale one. The caller's next `persist` in that directory syncs the entry.
pub(super) fn write_marker(directory: &Path, root: &Path) -> Result<()> {
    let path = directory.join(MARKER);
    match marker(root) {
        Some(marker) => {
            let mut out = File::create(&path)?;
            out.write_all(&serde_json::to_vec(&marker)?)?;
            out.sync_all()?;
        }
        None => match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        },
    }
    Ok(())
}

pub(super) fn tombstone(account: &Path, root: &Path) -> PathBuf {
    account.join(format!("{}.{TOMBSTONE}", key(root)))
}

fn under(account: &Path, ancestor: &Path) -> PathBuf {
    account.join(format!("{UNDER}{}", key(ancestor)))
}

#[cfg(test)]
thread_local! {
    /// Tests: let this many directory syncs pass, then fail `FAIL_SYNC` of them.
    pub(super) static SKIP_SYNC: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static FAIL_SYNC: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: scopes retired by sweeps on this thread.
    pub(super) static RETIRED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Make renames and removals in `dir` durable.
pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(test)]
    if FAIL_SYNC.with(|fail| fail.get()) > 0
        && SKIP_SYNC.with(|skip| skip.replace(skip.get().saturating_sub(1))) == 0
    {
        FAIL_SYNC.with(|fail| fail.set(fail.get() - 1));
        anyhow::bail!("injected directory sync failure");
    }
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)?
            .sync_all()?;
    }
    Ok(())
}

/// The marker to write when registering `root`, or `None` when this root can
/// never be proven deleted rather than unmounted.
pub(super) fn marker(root: &Path) -> Option<Marker> {
    let parent = root.parent()?;
    let root_identity = identity(root).ok()?;
    let parent_identity = identity(parent).ok()?;
    same_local_volume(root, &root_identity, &parent_identity).then_some(Marker {
        parent: parent_identity,
    })
}

#[cfg(target_os = "linux")]
fn same_local_volume(root: &Path, root_identity: &Identity, parent: &Identity) -> bool {
    use rustix::fs::{statx, AtFlags, StatxAttributes, StatxFlags, CWD};
    // statfs f_type of local disk filesystems. Network and FUSE volumes can
    // vanish without leaving a recognizably different parent; never retire.
    const LOCAL: &[i64] = &[
        0xEF53,     // ext2/3/4
        0x58465342, // xfs
        0x01021994, // tmpfs
        0xF2F52010, // f2fs
        0x2FC12FC1, // zfs
        0xCA451A4E, // bcachefs
        0x794C7630, // overlayfs
        0x4D44,     // vfat
        0x2011BAB0, // exfat
        0x7366746E, // ntfs3
        0x3153464A, // jfs
        0x52654973, // reiserfs
        0x482B,     // hfsplus
    ];
    let Some(filesystem) = root_identity.3 else {
        return false;
    };
    let local = root_identity.4.is_some() // btrfs: UUID and subvolume
        || LOCAL.contains(&i64::from_le_bytes(filesystem[..8].try_into().unwrap()));
    let mount_root = statx(
        CWD,
        root,
        AtFlags::NO_AUTOMOUNT | AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::empty(),
    )
    .ok()
    .and_then(|stat| {
        stat.stx_attributes_mask
            .contains(StatxAttributes::MOUNT_ROOT)
            .then(|| stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT))
    });
    local
        && mount_root == Some(false)
        && (root_identity.0, root_identity.3, root_identity.4) == (parent.0, parent.3, parent.4)
}

#[cfg(target_os = "macos")]
fn same_local_volume(_root: &Path, root_identity: &Identity, parent: &Identity) -> bool {
    // A UUID-less identity names a network or FUSE export (#3202): never.
    root_identity.3.is_some()
        && !root_identity.is_mount_source()
        && !parent.is_mount_source()
        && (root_identity.0, root_identity.3) == (parent.0, parent.3)
}

#[cfg(windows)]
fn same_local_volume(root: &Path, root_identity: &Identity, parent: &Identity) -> bool {
    use std::path::{Component, Prefix};
    // Drive-letter paths only: UNC shares can disappear with their server.
    let disk = matches!(
        root.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    disk && root_identity.0 == parent.0
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn same_local_volume(_: &Path, _: &Identity, _: &Identity) -> bool {
    false
}

/// The root is absent from the very parent directory recorded in `marker`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn missing_from_parent(root: &Path, marker: &Marker) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else {
        return false;
    };
    let Ok(handle) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)
    else {
        return false;
    };
    // The open directory is the recorded object at its canonical path; the
    // name lookup below is relative to it, so a remount in between is moot.
    filesystem_identity::from_file(&handle).is_ok_and(|current| current == marker.parent)
        && parent.canonicalize().is_ok_and(|path| path == parent)
        && matches!(
            rustix::fs::statat(&handle, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        )
}

#[cfg(windows)]
fn missing_from_parent(root: &Path, marker: &Marker) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let Some(parent) = root.parent() else {
        return false;
    };
    // Without FILE_SHARE_DELETE the parent cannot be renamed or removed while
    // this handle is open, so the path lookup below stays inside it.
    let Ok(handle) = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(parent)
    else {
        return false;
    };
    filesystem_identity::from_file(&handle).is_ok_and(|current| current == marker.parent)
        && parent.canonicalize().is_ok_and(|path| path == parent)
        && matches!(fs::symlink_metadata(root), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn missing_from_parent(_: &Path, _: &Marker) -> bool {
    false
}

/// A durable reference to this scope is being issued: it is never retired.
/// Syncs even when the marker is already gone, so a retry after a failed
/// sync cannot return before the removal is durable.
pub(super) fn pin(directory: &Path) -> Result<()> {
    match fs::remove_file(directory.join(MARKER)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    sync_dir(directory).context("Cannot pin the writer scope for a durable binding")
}

/// Registration of `root` with no live record for it or any ancestor: the
/// outermost retired ancestor (or `root`) to register instead when the same
/// physical folder is back, or [`RootReplaced`] when another folder is there.
pub(super) fn revive(account: &Path, root: &Path) -> Result<Option<PathBuf>> {
    for ancestor in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let path = tombstone(account, ancestor);
        if !path.try_exists()? {
            continue;
        }
        let retired: Binding = read(&path)?;
        ensure!(
            retired.root == ancestor,
            "Retired writer scope binding mismatch"
        );
        if identity(ancestor)? == retired.root_identity {
            return Ok(Some(ancestor.to_owned()));
        }
        return Err(RootReplaced {
            root: ancestor.to_owned(),
        }
        .into());
    }
    Ok(None)
}

/// Before `root` becomes a scope: a retired folder inside it that now holds a
/// different folder fences the registration, as its live record did.
pub(super) fn check_children(account: &Path, root: &Path) -> Result<()> {
    let entries = match fs::read_dir(under(account, root)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let stem = entry?.file_name();
        let Some(stem) = stem.to_str() else { continue };
        let path = account.join(format!("{stem}.{TOMBSTONE}"));
        // Revived or re-attached since: the registry scan sees the record.
        if !path.try_exists()? || account.join(format!("{stem}.json")).try_exists()? {
            continue;
        }
        let retired: Binding = read(&path)?;
        ensure!(
            retired.root.starts_with(root) && retired.root != root,
            "Retired writer scope index mismatch"
        );
        match fs::symlink_metadata(&retired.root) {
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let same = retired
            .root
            .canonicalize()
            .is_ok_and(|path| path == retired.root)
            && identity(&retired.root).is_ok_and(|current| current == retired.root_identity);
        if !same {
            return Err(RootReplaced { root: retired.root }.into());
        }
    }
    Ok(())
}

/// Complete the retirement of the scopes `stems`: their tombstones are durable
/// before their directories go, and the removal is durable before this returns.
fn finish_all(account: &Path, stems: &[String]) -> Result<()> {
    for stem in stems {
        ensure!(
            !account.join(format!("{stem}.json")).try_exists()?,
            "A live writer record is not retired"
        );
    }
    sync_dir(account)?;
    for stem in stems {
        let directory = account.join(stem);
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&directory)?,
            Ok(_) => anyhow::bail!("Retired writer scope is not a directory"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    sync_dir(account)
}

pub(super) fn finish(account: &Path, stem: &str) -> Result<()> {
    finish_all(account, &[stem.to_owned()])
}

/// The retired `root` is registered again (same folder back, or re-attached
/// by the user): finish its retirement before minting a fresh scope.
pub(super) fn prepare_mint(account: &Path, root: &Path) -> Result<()> {
    if tombstone(account, root).try_exists()? {
        finish(account, &key(root))?;
    }
    Ok(())
}

/// The fresh record for `root` is published: its tombstone is obsolete.
pub(super) fn forget(account: &Path, root: &Path) {
    let path = tombstone(account, root);
    if fs::remove_file(&path).is_ok() {
        let _ = sync_dir(account);
    }
}

/// Explicit re-attach of a retired scope whose path holds another folder.
pub(super) fn reattach(account: &Path, root: &Path) -> Result<()> {
    finish(account, &key(root))?;
    fs::remove_file(tombstone(account, root))?;
    sync_dir(account)
}

struct Retiring {
    stem: String,
    root: PathBuf,
    _locks: [File; 3],
}

/// Examine one record for retirement; on success its locks are held.
fn candidate(account: &Path, name: &OsStr) -> Option<Retiring> {
    let stem = Path::new(name).file_stem()?.to_str()?.to_owned();
    let directory = account.join(&stem);
    // Cheap first: scopes from before #3272 and pinned ones have no marker.
    if !fs::symlink_metadata(directory.join(MARKER)).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let binding_path = account.join(name);
    let binding: Binding = read(&binding_path).ok()?;
    if binding.schema != BINDING_SCHEMA || key(&binding.root) != stem {
        return None;
    }
    // A root still at its path is never retired; skip it before any lock.
    // The deciding check below is relative to the recorded parent.
    if fs::symlink_metadata(&binding.root).is_ok() {
        return None;
    }
    let scope = Authority {
        requested: None,
        account: account.to_owned(),
        binding_path,
        directory,
        binding,
    };
    let admission = file(&scope.directory.join("admission.lock"), false).ok()?;
    admission.try_lock().ok()?;
    // Under admission: the record and locks are the registered ones, idle.
    scope.validate_binding().ok()?;
    if scope.state().ok()?.phase != Phase::Open {
        return None;
    }
    let writers = file(&scope.directory.join("writers.lock"), false).ok()?;
    writers.try_lock().ok()?;
    let owner = file(&scope.directory.join("owner.lock"), false).ok()?;
    owner.try_lock().ok()?;
    // Read after admission: a pin removes it under the same lock.
    let marker: Marker = read(&scope.directory.join(MARKER)).ok()?;
    missing_from_parent(&scope.binding.root, &marker).then(|| Retiring {
        stem,
        root: scope.binding.root,
        _locks: [admission, writers, owner],
    })
}

/// Under `registry.lock`, with the account's entry names from the registry
/// scan: finish interrupted retirements and retire a bounded batch of idle
/// scopes whose folder was deleted. Never fails a registration.
pub(super) fn sweep(account: &Path, names: &[OsString]) {
    let started = Instant::now();
    let all: HashSet<&OsStr> = names.iter().map(OsString::as_os_str).collect();
    let mut leftovers = Vec::new();
    for name in names {
        let Some(stem) = name
            .to_str()
            .and_then(|name| name.strip_suffix(&format!(".{TOMBSTONE}")))
        else {
            continue;
        };
        if leftovers.len() < BATCH
            && all.contains(OsStr::new(stem))
            && !all.contains(OsStr::new(&format!("{stem}.json")))
        {
            leftovers.push(stem.to_owned());
        }
    }
    let finished = leftovers.len();
    if finished > 0 && (finish_all(account, &leftovers).is_err() || finished >= BATCH) {
        return;
    }
    let records: Vec<&OsString> = names
        .iter()
        .filter(|name| Path::new(name).extension().is_some_and(|ext| ext == "json"))
        .collect();
    if records.is_empty() {
        return;
    }
    // A random start gives every record its turn without persisted state.
    let start = (uuid::Uuid::new_v4().as_u128() % records.len() as u128) as usize;
    let mut batch = Vec::new();
    for name in records
        .iter()
        .cycle()
        .skip(start)
        .take(records.len().min(BATCH - finished))
    {
        if started.elapsed() > BUDGET {
            break;
        }
        batch.extend(candidate(account, name));
    }
    if !batch.is_empty() {
        let _ = retire(account, batch);
    }
}

fn retire(account: &Path, batch: Vec<Retiring>) -> Result<()> {
    // 1. The ancestor index, durable before any tombstone can be.
    let mut touched = BTreeSet::new();
    for scope in &batch {
        for ancestor in scope.root.ancestors().skip(1) {
            let index = under(account, ancestor);
            if touched.insert(index.clone()) {
                private_dir(&index)?;
            }
            file(&index.join(&scope.stem), true)?;
        }
    }
    for index in &touched {
        sync_dir(index)?;
    }
    sync_dir(account)?;
    // 2. Tombstones. A failed rename leaves that scope live and untouched.
    let mut retired = Vec::new();
    for scope in &batch {
        let record = account.join(format!("{}.json", scope.stem));
        if fs::rename(&record, account.join(format!("{}.{TOMBSTONE}", scope.stem))).is_err() {
            break;
        }
        retired.push(scope.stem.clone());
    }
    #[cfg(test)]
    RETIRED.with(|count| count.set(count.get() + retired.len()));
    // Waiters on these locks find no record once they get them.
    drop(batch);
    // 3. Scope directories; an interrupted step is finished by a later sweep.
    finish_all(account, &retired)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(names: &[&str]) -> (tempfile::TempDir, PathBuf, Vec<Authority>) {
        let temp = tempfile::tempdir().unwrap();
        let account = temp.path().join("account");
        let scopes = names
            .iter()
            .map(|name| {
                let root = temp.path().join(name);
                fs::create_dir_all(&root).unwrap();
                Authority::open_in(&account, &root).unwrap()
            })
            .collect();
        let account = account.canonicalize().unwrap();
        (temp, account, scopes)
    }

    fn register(temp: &tempfile::TempDir, account: &Path, name: &str) -> Result<Authority> {
        let root = temp.path().join(name);
        fs::create_dir_all(&root)?;
        Authority::open_in(account, &root)
    }

    #[test]
    fn retire_index_sync_failure_retires_nothing() {
        let (temp, account, scopes) = setup(&["gone"]);
        fs::remove_dir(scopes[0].root()).unwrap();
        FAIL_SYNC.with(|fail| fail.set(1));
        register(&temp, &account, "fresh-1").unwrap();
        assert!(scopes[0].binding_path.exists() && scopes[0].directory.exists());
        assert!(!tombstone(&account, scopes[0].root()).exists());
        register(&temp, &account, "fresh-2").unwrap();
        assert!(!scopes[0].binding_path.exists() && !scopes[0].directory.exists());
    }

    #[test]
    fn retire_interrupted_after_the_rename_is_finished_later() {
        let (temp, account, scopes) = setup(&["gone", "back"]);
        // A completed hold: state.json is no longer an initial Open state.
        let hold = scopes[1].begin_drain("completed").unwrap();
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        for scope in &scopes {
            // The crash state: tombstone durable, scope directory still there.
            fs::rename(&scope.binding_path, tombstone(&account, scope.root())).unwrap();
        }
        fs::remove_dir(scopes[0].root()).unwrap();
        register(&temp, &account, "fresh").unwrap();
        assert!(!scopes[0].directory.exists(), "a later sweep finishes it");
        // The same folder at a retired path: finish, then a fresh scope, never
        // "interrupted initialization; recovery required".
        let again = register(&temp, &account, "back").unwrap();
        assert_ne!(again.binding.epoch, scopes[1].binding.epoch);
        again.operation().unwrap();
        assert!(!tombstone(&account, scopes[1].root()).exists());
    }

    #[test]
    fn retire_a_failed_scope_removal_sync_keeps_the_directory_for_later() {
        let (temp, account, scopes) = setup(&["gone"]);
        fs::remove_dir(scopes[0].root()).unwrap();
        // Index directories and the account pass; the barrier before the
        // scope directory is removed fails.
        let depth = scopes[0].root().ancestors().count() - 1;
        SKIP_SYNC.with(|skip| skip.set(depth + 1));
        FAIL_SYNC.with(|fail| fail.set(1));
        register(&temp, &account, "fresh-1").unwrap();
        assert!(!scopes[0].binding_path.exists(), "the tombstone landed");
        assert!(
            scopes[0].directory.exists(),
            "removal waits for a durable tombstone"
        );
        register(&temp, &account, "fresh-2").unwrap();
        assert!(!scopes[0].directory.exists());
    }

    #[test]
    fn retire_pin_is_durable_before_a_retry_returns() {
        let (_temp, _account, scopes) = setup(&["synced"]);
        FAIL_SYNC.with(|fail| fail.set(1));
        assert!(scopes[0].durable_binding().is_err());
        assert!(!scopes[0].directory.join(MARKER).exists());
        FAIL_SYNC.with(|fail| fail.set(1));
        assert!(
            scopes[0].durable_binding().is_err(),
            "the retry syncs again instead of returning early"
        );
        scopes[0].durable_binding().unwrap();
    }

    #[test]
    fn retire_is_bounded_per_registration() {
        let names: Vec<String> = (0..BATCH + 8).map(|i| format!("gone-{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let (temp, account, scopes) = setup(&refs);
        for scope in &scopes {
            fs::remove_dir(scope.root()).unwrap();
        }
        RETIRED.with(|count| count.set(0));
        register(&temp, &account, "fresh-1").unwrap();
        let first = RETIRED.with(|count| count.get());
        assert!(first > 0 && first <= BATCH, "{first}");
        for round in 2..20 {
            register(&temp, &account, &format!("fresh-{round}")).unwrap();
        }
        assert_eq!(RETIRED.with(|count| count.get()), BATCH + 8);
    }
}
