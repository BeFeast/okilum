//! Cooperative local canonical-writer admission. This is NOT transport quiescence
//! or protection from external editors. Durable holds never release on Drop.
//! Short admission metadata locks serialize ordinary writers; drain polling is nonblocking.
//! First registration serializes account metadata on the vault-opening worker.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Identity(u64, u64, #[serde(default)] Option<u64>);
#[cfg(target_os = "macos")]
pub mod identity_macos;
#[cfg(target_os = "macos")]
pub use identity_macos as native_identity;
#[cfg(target_os = "macos")]
use identity_macos::Identity;
#[cfg(target_os = "linux")]
pub mod identity_linux;
#[cfg(target_os = "linux")]
pub use identity_linux as filesystem_identity;
#[cfg(target_os = "linux")]
use identity_linux::Identity;
#[cfg(target_os = "macos")]
pub use native_identity as filesystem_identity;
#[cfg(windows)]
#[path = "identity_windows.rs"]
pub mod filesystem_identity;
#[cfg(windows)]
use filesystem_identity::Identity;
#[cfg(test)]
mod account_scale_tests;
#[cfg(all(test, target_os = "linux"))]
mod identity_linux_tests;
#[cfg(all(test, target_os = "macos"))]
mod identity_macos_tests;
#[cfg(all(test, windows))]
mod identity_windows_tests;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod migration;
mod registry_reads;
#[cfg(test)]
mod registry_reads_tests;
#[cfg(any(test, feature = "test-isolation"))]
pub mod test_isolation;
pub mod vault_descriptor;

const BINDING_SCHEMA: u32 = if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
    2
} else {
    1
};

fn identity(path: &Path) -> Result<Identity> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        !meta.file_type().is_symlink(),
        "Writer authority path is a symlink"
    );
    #[cfg(target_os = "macos")]
    {
        identity_macos::read(path)
    }
    #[cfg(target_os = "linux")]
    {
        identity_linux::read(path)
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux", windows))))]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Identity(
            meta.dev(),
            meta.ino(),
            meta.created()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|time| u64::try_from(time.as_nanos()).ok()),
        ))
    }
    #[cfg(windows)]
    {
        filesystem_identity::read(path)
    }
}

/// One account-wide location, shared by Reader, core writers and Sync. QA's
/// OKILUM_STATE_DIR is intentionally ignored: a second window cannot bypass a hold
/// by selecting different drafts/index/profile directories.
pub fn account_directory() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-isolation"))]
    test_isolation::ensure_linked();
    #[cfg(all(windows, any(test, feature = "test-isolation")))]
    if let Some(state) = test_isolation::state_directory() {
        return Ok(state.join("okilum").join("local-writers-v1"));
    }
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|p| PathBuf::from(p).join("Library/Application Support/com.befeast.okilum"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("okilum"))
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state/okilum")));
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("okilum"));
    let base = base
        .filter(|p| p.is_absolute())
        .context("No absolute account state directory for local writer authority")?;
    Ok(base.join("local-writers-v1"))
}
fn private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        let mut b = fs::DirBuilder::new();
        b.recursive(true).mode(0o700);
        b.create(path)?;
        let m = fs::symlink_metadata(path)?;
        ensure!(
            m.is_dir()
                && m.uid() == rustix::process::getuid().as_raw()
                && m.permissions().mode() & 0o077 == 0,
            "Writer authority directory must be private to this account"
        );
    }
    #[cfg(windows)]
    {
        fs::create_dir_all(path)?;
    }
    identity(path)?;
    Ok(())
}
fn file(path: &Path, create: bool) -> Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create(create).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let f = o.open(path)?;
    ensure!(
        f.metadata()?.is_file(),
        "Writer authority lock is not a file"
    );
    Ok(f)
}
fn exclusive(f: &File) -> Result<()> {
    f.try_lock().map_err(|e| {
        anyhow::anyhow!(
            "Local writer authority is busy; retry on a worker without discarding drafts: {e}"
        )
    })
}
fn read<T: for<'a> Deserialize<'a>>(p: &Path) -> Result<T> {
    const MAX_RECORD: usize = 64 * 1024;
    let metadata = fs::symlink_metadata(p)?;
    ensure!(
        metadata.is_file(),
        "Writer authority record is not a regular file"
    );
    // Reserve for the usual full read and EOF check. Metadata only sizes
    // the buffer; the complete bounded contents still decide every read.
    let capacity = metadata.len().min(MAX_RECORD as u64) as usize + 1;
    #[cfg(test)]
    let capacity = if account_scale_tests::RESERVE_RECORD.with(|reserve| reserve.get()) {
        capacity
    } else {
        0
    };
    let mut bytes = Vec::with_capacity(capacity);
    File::open(p)?
        .take(MAX_RECORD as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_RECORD,
        "Writer authority record is oversized"
    );
    serde_json::from_slice(&bytes).context("Invalid writer authority; explicit recovery required")
}
fn persist(p: &Path, v: &impl Serialize, create: bool) -> Result<()> {
    let parent = p.parent().context("Authority parent missing")?;
    let mut t = tempfile::NamedTempFile::new_in(parent)?;
    t.write_all(&serde_json::to_vec(v)?)?;
    t.as_file().sync_all()?;
    if create {
        t.persist_noclobber(p).map_err(|e| e.error)?;
    } else {
        t.persist(p).map_err(|e| e.error)?;
    }
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}
/// The folder at a bound vault path is no longer the folder that was registered,
/// for example because Sync re-received it. Admission stays refused until the
/// user explicitly re-attaches it with [`Authority::rebind_replaced_root`].
#[derive(Debug)]
pub struct RootReplaced {
    root: PathBuf,
}
impl std::fmt::Display for RootReplaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Vault root replaced; local writer admission refused")
    }
}
impl std::error::Error for RootReplaced {}
/// The bound vault root of a [`RootReplaced`] failure anywhere in `error`'s chain.
pub fn replaced_root(error: &anyhow::Error) -> Option<PathBuf> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RootReplaced>())
        .map(|replaced| replaced.root.clone())
}
/// Only a plain folder at its own canonical path, owned by this account, can be
/// re-attached: never a symlink, a junction, or a path through a symlinked parent.
fn plain_folder(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && path.canonicalize()? == path,
        "Vault folder is a link or resolves elsewhere; re-attach refused"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == rustix::process::getuid().as_raw(),
            "Vault folder belongs to another account; re-attach refused"
        );
    }
    identity(path)?;
    Ok(())
}
fn key(root: &Path) -> String {
    // Native path encoding preserves non-UTF8 filenames; canonicalize folds aliases.
    format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()))
}
// Legacy Unix records have no filesystem ID. Treat a matching inode/birthtime as
// a candidate when looking for another scope: an unconverted or missing root
// must still fence a held physical alias, never authorize a second authority.
fn physical_candidate(current: &[Identity], stored: &Identity) -> bool {
    current.iter().any(|identity| {
        if identity == stored {
            return true;
        }
        #[cfg(windows)]
        if stored.legacy_candidate(identity) {
            return true;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if stored.3.is_none() && stored.legacy_matches(identity) {
            return true;
        }
        false
    })
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Binding {
    schema: u32,
    root: PathBuf,
    root_identity: Identity,
    epoch: String,
    directory: Identity,
    admission: Identity,
    writers: Identity,
    owner: Identity,
}
/// Outcome of the registry scan for a new root.
enum Scan {
    /// A physical alias of the root already has this authority.
    Existing(Box<Authority>),
    /// No alias: these nested scopes are locked idle for the promotion.
    Enclosed(Vec<Enclosed>),
}
struct Enclosed {
    #[cfg_attr(not(test), allow(dead_code))] // compared by the equivalence tests
    directory: PathBuf,
    _admission: File,
    _writers: File,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Phase {
    Open,
    Draining,
    Held,
    RecoveryPending,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub epoch: String,
    pub revision: u64,
    pub operation_id: Option<String>,
    pub phase: Phase,
}
/// Serialized fencing token; every transition consumes a revision. Replays,
/// another operation, and a replaced authority cannot complete/release a hold.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Token {
    pub epoch: String,
    pub revision: u64,
    pub operation_id: String,
}
#[derive(Clone, Debug)]
pub struct Authority {
    requested: Option<RequestedTarget>,
    account: PathBuf,
    binding_path: PathBuf,
    directory: PathBuf,
    binding: Binding,
}
#[derive(Clone, Debug)]
struct RequestedTarget {
    path: PathBuf,
    canonical: PathBuf,
    scopes: Vec<Authority>,
}

/// Durable operational reference for autonomous publishers. Reopening never
/// registers a root or repairs a missing/replaced authority. Keep outside the
/// vault and disposable indexes, alongside the consumer's own identity binding.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DurableBinding {
    account: PathBuf,
    binding: Binding,
}
impl DurableBinding {
    /// #2582: writer admission for a bound root that is currently absent
    /// (moved, deleted, unmounted). It takes the same admission lock, requires
    /// the same Open state and holds the same shared writers lock as
    /// `Authority::admit`, so a drain cannot complete while the lease lives. It
    /// verifies the binding and lock identities but never touches the root. It
    /// authorizes no canonical publication: there is no root to publish into.
    pub fn admit_without_root(&self) -> Result<WriterLease> {
        let start = Authority {
            requested: None,
            account: self.account.clone(),
            binding_path: self
                .account
                .join(format!("{}.json", key(&self.binding.root))),
            directory: self.account.join(key(&self.binding.root)),
            binding: self.binding.clone(),
        };
        let mut authority = start.enclosing()?.unwrap_or(start);
        loop {
            let admission = file(&authority.directory.join("admission.lock"), false)?;
            admission
                .lock()
                .context("Cannot serialize local writer admission")?;
            if let Some(parent) = authority.enclosing()? {
                drop(admission);
                authority = parent;
                continue;
            }
            authority.validate_binding()?;
            let s = authority.state()?;
            ensure!(
                s.phase == Phase::Open,
                "Missing root admission deferred by local writer hold {:?} (operation {:?})",
                s.phase,
                s.operation_id
            );
            let writers = file(&authority.directory.join("writers.lock"), false)?;
            writers
                .try_lock_shared()
                .context("Local writer drain is active; retry")?;
            return Ok(WriterLease(
                Arc::new(LeaseInner {
                    authority: authority.clone(),
                    _writers: writers,
                    revision: s.revision,
                }),
                None,
            ));
        }
    }
    pub fn open(&self) -> Result<Authority> {
        let authority = Authority {
            requested: None,
            account: self.account.clone(),
            binding_path: self
                .account
                .join(format!("{}.json", key(&self.binding.root))),
            directory: self.account.join(key(&self.binding.root)),
            binding: self.binding.clone(),
        };
        authority.validate()?;
        Ok(authority)
    }
}
impl Authority {
    pub fn durable_binding(&self) -> Result<DurableBinding> {
        let (authority, _lock) = self.locked()?;
        Ok(DurableBinding {
            account: authority.account,
            binding: authority.binding,
        })
    }
    /// Register/open an actual vault before opening editors. Nested publishers
    /// resolve to the existing enclosing authority rather than inventing one.
    pub fn for_root(root: &Path) -> Result<Self> {
        Self::open_in(&account_directory()?, root)
    }
    pub fn for_path(path: &Path) -> Result<Self> {
        Self::for_root(
            path.parent()
                .context("Canonical destination has no parent")?,
        )
    }
    fn open_in(account: &Path, root: &Path) -> Result<Self> {
        let canonical = root.canonicalize()?;
        let mut authority = Self::open_canonical(account, canonical.clone())?;
        authority.set_requested(std::path::absolute(root)?, &canonical)?;
        Ok(authority)
    }
    fn set_requested(&mut self, path: PathBuf, canonical: &Path) -> Result<()> {
        let mut scopes = Vec::new();
        // Promotion changes which scope controls admission. Any registered
        // child on the destination path still binds its physical folder.
        for ancestor in canonical
            .ancestors()
            .take_while(|path| *path != self.root())
        {
            if let Some(scope) = Self::binding_at(&self.account, ancestor)? {
                // A deleted child folder stays re-creatable through the
                // controlling scope, as before promotion fenced children.
                if !scope.root_absent()? {
                    scope.validate()?;
                }
                scopes.push(scope);
            }
        }
        self.requested = Some(RequestedTarget {
            path,
            canonical: canonical.to_owned(),
            scopes,
        });
        Ok(())
    }
    fn open_canonical(account: &Path, root: PathBuf) -> Result<Self> {
        ensure!(root.is_dir(), "Writer authority root is not a directory");
        ensure!(
            account.is_absolute()
                && !account
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir)),
            "Account authority needs an absolute path without parent traversal"
        );
        // Resolve the existing prefix before mkdir: an invalid account location
        // must not create operational files inside canonical data, even on error.
        let existing = account
            .ancestors()
            .find(|path| path.exists())
            .context("Account authority has no existing ancestor")?;
        let planned = existing
            .canonicalize()?
            .join(account.strip_prefix(existing)?);
        ensure!(
            !planned.starts_with(&root),
            "Writer authority must be outside the vault"
        );
        private_dir(account)?;
        let account = account.canonicalize()?;
        ensure!(
            !account.starts_with(&root),
            "Writer authority must be outside the vault"
        );
        // Records read in this registry.lock hold (#3272); see registry_reads.rs.
        let mut reads = registry_reads::HoldReads::default();
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        let held = Self::migrate_legacy_bindings(&account, &root, &mut reads)?;
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        let held: Option<File> = None;
        if let Some(a) = Self::existing(&account, &root)? {
            return Ok(a);
        }
        // Keep holding the lock the migration scan took: no record writer can
        // run in between, so the records that scan read stay as it read them.
        let _registry = match held {
            Some(registry) => registry,
            None => {
                let registry = file(&account.join("registry.lock"), true)?;
                registry
                    .lock()
                    .context("Cannot serialize vault authority registration")?;
                registry
            }
        };
        if let Some(a) = Self::existing(&account, &root)? {
            return Ok(a);
        }
        let _enclosed = match Self::scan_registry(&account, &root, &reads)? {
            Scan::Existing(a) => return Ok(*a),
            Scan::Enclosed(enclosed) => enclosed,
        };
        let directory = account.join(key(&root));
        // No binding was published, so no caller can have acquired this scope.
        // Resume interrupted initialization under registry.lock, preserving any
        // unfinished durable hold rather than resetting operational state.
        private_dir(&directory)?;
        let state_path = directory.join("state.json");
        if state_path.try_exists()? {
            let initial: Snapshot = read(&state_path)?;
            ensure!(
                initial.phase == Phase::Open
                    && initial.revision == 0
                    && initial.operation_id.is_none()
                    && !initial.epoch.is_empty(),
                "Unbound authority is not an interrupted initial Open state; recovery required"
            );
        }
        for name in ["admission.lock", "writers.lock", "owner.lock"] {
            file(&directory.join(name), true)?.sync_all()?;
        }
        let binding = Binding {
            schema: BINDING_SCHEMA,
            root: root.clone(),
            root_identity: identity(&root)?,
            epoch: uuid::Uuid::new_v4().to_string(),
            directory: identity(&directory)?,
            admission: identity(&directory.join("admission.lock"))?,
            writers: identity(&directory.join("writers.lock"))?,
            owner: identity(&directory.join("owner.lock"))?,
        };
        persist(
            &state_path,
            &Snapshot {
                epoch: binding.epoch.clone(),
                revision: 0,
                operation_id: None,
                phase: Phase::Open,
            },
            !state_path.try_exists()?,
        )?;
        let binding_path = account.join(format!("{}.json", key(&root)));
        persist(&binding_path, &binding, true)?;
        Ok(Self {
            requested: None,
            account,
            binding_path,
            directory,
            binding,
        })
    }
    /// The registry scan under `registry.lock`: every record in directory
    /// order, as before #3272, except that a record the migration scan read
    /// in this same hold, and that none of the checks below can concern, is
    /// not read again.
    fn scan_registry(
        account: &Path,
        root: &Path,
        reads: &registry_reads::HoldReads,
    ) -> Result<Scan> {
        let account = account.to_owned();
        // Promote idle quick-file scopes under the registry lock. Keep their
        // records: existing handles resolve the new enclosing authority at admission.
        let mut enclosed = Vec::new();
        let ancestor_identities = root.ancestors().map(identity).collect::<Result<Vec<_>>>()?;
        for entry in fs::read_dir(&account)? {
            let entry = entry?;
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "json") {
                let name = entry.file_name();
                // Read by the migration scan in this same registry.lock hold,
                // and it cannot concern this root: nothing to do. A read
                // failure occurring only after a successful first read within
                // this single lock hold is intentionally not observed because
                // this scan reuses the first read (#3284, #3286).
                if reads.skip(&name, root, &ancestor_identities) {
                    continue;
                }
                // Otherwise read exactly as before, with the same errors.
                let b: Binding = registry_reads::read_record(&p)?;
                // A UUID-less identity (NFS, SMB, macFUSE; #3202) names its
                // export by the mount source spelling, so it cannot prove two
                // roots disjoint: another mount spelling, a child or a parent of
                // a registered root may be the same physical folder. Allow one
                // UUID-less scope; a different one is refused while any other
                // UUID-less binding is registered, whether or not it is readable.
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                ensure!(
                    !ancestor_identities[0].is_mount_source()
                        || !b.root_identity.is_mount_source()
                        || b.root_identity == ancestor_identities[0],
                    "{} is on a network or FUSE volume without a volume UUID, and another such folder ({}) already has a writer scope; only one is supported for now (#3204)",
                    root.display(),
                    b.root.display()
                );
                // Canonical path aliases such as bind mounts can still name
                // the same physical root. Never mint a second authority for it.
                if physical_candidate(&ancestor_identities, &b.root_identity) {
                    let a = Self {
                        requested: None,
                        account: account.clone(),
                        binding_path: p.clone(),
                        directory: account.join(key(&b.root)),
                        binding: b.clone(),
                    };
                    if identity(&b.root)
                        .is_ok_and(|current| physical_candidate(&[current], &b.root_identity))
                    {
                        a.validate()?;
                        return Ok(Scan::Existing(Box::new(a)));
                    }
                    // A removed inactive vault's inode may be reused for an
                    // unrelated new folder. An unfinished hold still fences a
                    // moved physical root even after its old path disappears.
                    ensure!(
                        a.state()?.phase == Phase::Open,
                        "Physical vault identity has an unfinished hold at another root; explicit recovery required"
                    );
                }
                if b.root.starts_with(root) && b.root != root {
                    let child = Self {
                        requested: None,
                        account: account.clone(),
                        binding_path: p.clone(),
                        directory: account.join(key(&b.root)),
                        binding: b,
                    };
                    let admission = file(&child.directory.join("admission.lock"), false)?;
                    admission.lock()?;
                    // A temporarily moved/deleted child root still owns its
                    // durable hold and outstanding leases. Missing paths never
                    // authorize an enclosing scope to bypass those fences.
                    if child.root().try_exists()? {
                        child.validate()?;
                    } else {
                        child.validate_binding()?;
                    }
                    ensure!(
                        child.state()?.phase == Phase::Open,
                        "Enclosed folder has an unfinished writer hold; release or recover it before opening the enclosing vault"
                    );
                    let writers = file(&child.directory.join("writers.lock"), false)?;
                    writers.try_lock().context("Enclosed folder is publishing; retry opening the enclosing vault after it finishes")?;
                    enclosed.push(Enclosed {
                        directory: child.directory,
                        _admission: admission,
                        _writers: writers,
                    });
                }
            }
        }
        Ok(Scan::Enclosed(enclosed))
    }
    /// Nothing is at the bound path. Any other lookup failure stays an error.
    fn root_absent(&self) -> Result<bool> {
        match fs::symlink_metadata(self.root()) {
            Ok(_) => Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error.into()),
        }
    }
    fn binding_at(account: &Path, root: &Path) -> Result<Option<Self>> {
        let stem = key(root);
        let binding_path = account.join(format!("{stem}.json"));
        if !binding_path.try_exists()? {
            return Ok(None);
        }
        let binding: Binding = read(&binding_path)?;
        ensure!(
            binding.root == root,
            "Writer authority root binding mismatch"
        );
        Ok(Some(Self {
            requested: None,
            directory: account.join(stem),
            account: account.to_owned(),
            binding_path,
            binding,
        }))
    }
    fn existing(account: &Path, root: &Path) -> Result<Option<Self>> {
        for ancestor in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if let Some(authority) = Self::binding_at(account, ancestor)? {
                authority.validate()?;
                return Ok(Some(authority));
            }
        }
        Ok(None)
    }
    pub fn root(&self) -> &Path {
        &self.binding.root
    }
    fn validate(&self) -> Result<()> {
        #[cfg(test)]
        VALIDATIONS.with(|count| count.set(count.get() + 1));
        if self.binding.root.canonicalize()? != self.binding.root
            || identity(&self.binding.root)? != self.binding.root_identity
        {
            return Err(RootReplaced {
                root: self.binding.root.clone(),
            }
            .into());
        }
        self.validate_binding()
    }
    /// Explicit user recovery after [`RootReplaced`] (Retry): re-admit the folder
    /// now at the bound path when it was re-created in place. Fresh lookups never
    /// do this on their own. Only the recorded root identity changes: the epoch
    /// and any unfinished hold are kept, so a hold still closes admission and
    /// authorities or leases minted for the old folder stay refused.
    pub fn rebind_replaced_root(root: &Path) -> Result<Self> {
        Self::rebind_in(&account_directory()?, root)
    }
    fn rebind_in(account: &Path, root: &Path) -> Result<Self> {
        Self::rebind_checked(account, root, None)
    }
    /// With `created`, re-register only the folder whose identity the create
    /// step read from its own handle; any other folder at the path (a
    /// replacement made after the create) is refused as [`RootReplaced`].
    fn rebind_checked(account: &Path, root: &Path, created: Option<&Identity>) -> Result<Self> {
        // Check before open_in: a symlinked path must not even register its target.
        plain_folder(root)?;
        let bound = match Self::open_in(account, root) {
            Ok(authority) => return Ok(authority),
            Err(error) => replaced_root(&error).ok_or(error)?,
        };
        let account = account.canonicalize()?;
        let registry = file(&account.join("registry.lock"), false)?;
        registry
            .lock()
            .context("Cannot serialize vault authority registration")?;
        let binding_path = account.join(format!("{}.json", key(&bound)));
        let binding: Binding = read(&binding_path)?;
        ensure!(
            binding.root == bound,
            "Writer authority root binding mismatch"
        );
        let old = Self {
            requested: None,
            directory: account.join(key(&bound)),
            account,
            binding_path,
            binding,
        };
        let admission = file(&old.directory.join("admission.lock"), false)?;
        admission
            .lock()
            .context("Cannot serialize local writer admission")?;
        #[cfg(windows)]
        if old.binding.schema == 1 {
            old.validate_legacy_windows_objects()?;
        } else {
            old.validate_binding()?;
        }
        #[cfg(not(windows))]
        old.validate_binding()?;
        plain_folder(&bound)?;
        let owner = file(&old.directory.join("owner.lock"), false)?;
        owner
            .try_lock()
            .context("A local writer hold is still running; re-attach refused")?;
        let writers = file(&old.directory.join("writers.lock"), false)?;
        writers
            .try_lock()
            .context("A writer still uses the replaced vault folder; retry after it finishes")?;
        // Never bind a second authority to one physical folder. Carry the
        // checked identity through publication, even if the path changes.
        let ancestors = bound
            .ancestors()
            .map(identity)
            .collect::<Result<Vec<_>>>()?;
        if created.is_some_and(|created| *created != ancestors[0]) {
            return Err(RootReplaced { root: bound }.into());
        }
        for entry in fs::read_dir(&old.account)? {
            let p = entry?.path();
            if p == old.binding_path || p.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let b: Binding = read(&p)?;
            // An already promoted parent can control the child's writers.
            // An alias of the replacement folder itself still blocks Retry.
            if bound.starts_with(&b.root)
                && !physical_candidate(&ancestors[..1], &b.root_identity)
                && identity(&b.root).is_ok_and(|current| current == b.root_identity)
            {
                continue;
            }
            if physical_candidate(&ancestors, &b.root_identity) {
                ensure!(
                    !identity(&b.root)
                        .is_ok_and(|current| physical_candidate(&[current], &b.root_identity)),
                    "Another vault authority owns this folder; re-attach refused"
                );
                let other = Self {
                    requested: None,
                    account: old.account.clone(),
                    directory: old.account.join(key(&b.root)),
                    binding_path: p,
                    binding: b,
                };
                ensure!(
                    other.state()?.phase == Phase::Open,
                    "Physical vault identity has an unfinished hold at another root; explicit recovery required"
                );
            }
        }
        #[cfg(test)]
        REBIND_BEFORE_PUBLISH.with(|hook| {
            if let Some(hook) = hook.take() {
                hook(&bound);
            }
        });
        if !bound.canonicalize().is_ok_and(|path| path == bound)
            || !identity(&bound).is_ok_and(|current| current == ancestors[0])
        {
            return Err(RootReplaced { root: bound }.into());
        }
        let binding = Binding {
            schema: BINDING_SCHEMA,
            root_identity: ancestors.into_iter().next().context("Missing bound root")?,
            directory: identity(&old.directory)?,
            admission: identity(&old.directory.join("admission.lock"))?,
            writers: identity(&old.directory.join("writers.lock"))?,
            owner: identity(&old.directory.join("owner.lock"))?,
            ..old.binding.clone()
        };
        persist(&old.binding_path, &binding, false)?;
        let rebound = Self { binding, ..old };
        rebound.validate()?;
        Ok(rebound)
    }
    #[cfg(windows)]
    fn validate_legacy_windows_objects(&self) -> Result<()> {
        ensure!(
            self.binding.schema == 1 && read::<Binding>(&self.binding_path)? == self.binding,
            "Writer authority replaced; stale authority refused"
        );
        for (path, old) in [
            (self.directory.clone(), &self.binding.directory),
            (
                self.directory.join("admission.lock"),
                &self.binding.admission,
            ),
            (self.directory.join("writers.lock"), &self.binding.writers),
            (self.directory.join("owner.lock"), &self.binding.owner),
        ] {
            ensure!(
                old.legacy_matches(&identity(&path)?),
                "Ambiguous or replaced legacy writer authority object; recovery required"
            );
        }
        ensure!(
            !self.account.starts_with(&self.binding.root),
            "Authority is inside canonical vault"
        );
        self.state()?;
        Ok(())
    }
    fn validate_binding(&self) -> Result<()> {
        ensure!(
            self.binding.schema == BINDING_SCHEMA,
            "Unsupported local writer authority"
        );
        ensure!(
            read::<Binding>(&self.binding_path)? == self.binding,
            "Writer authority replaced; stale authority refused"
        );
        ensure!(
            identity(&self.directory)? == self.binding.directory
                && identity(&self.directory.join("admission.lock"))? == self.binding.admission
                && identity(&self.directory.join("writers.lock"))? == self.binding.writers
                && identity(&self.directory.join("owner.lock"))? == self.binding.owner,
            "Writer authority identity replaced; recovery required"
        );
        ensure!(
            !self.account.starts_with(&self.binding.root),
            "Authority is inside canonical vault"
        );
        Ok(())
    }
    // Read the outermost published scope without validating each candidate.
    // The selected scope is validated exactly once, under its admission lock.
    fn enclosing(&self) -> Result<Option<Self>> {
        for ancestor in self
            .root()
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let binding_path = self.account.join(format!("{}.json", key(ancestor)));
            if binding_path.try_exists()? {
                let binding: Binding = read(&binding_path)?;
                ensure!(binding.root == ancestor, "Writer scope binding mismatch");
                return Ok(Some(Self {
                    requested: None,
                    account: self.account.clone(),
                    directory: self.account.join(key(ancestor)),
                    binding_path,
                    binding,
                }));
            }
        }
        Ok(None)
    }
    fn locked(&self) -> Result<(Self, File)> {
        let mut authority = self.enclosing()?.unwrap_or_else(|| self.clone());
        loop {
            let f = file(&authority.directory.join("admission.lock"), false)?;
            // This protects only bounded metadata work, never a writer's whole
            // lifetime. Contention is normal and must not become a failed save.
            f.lock()
                .context("Cannot serialize local writer admission")?;
            if let Some(parent) = authority.enclosing()? {
                drop(f);
                authority = parent;
                continue;
            }
            authority.validate()?;
            return Ok((authority, f));
        }
    }
    fn state(&self) -> Result<Snapshot> {
        let s: Snapshot = read(&self.directory.join("state.json"))?;
        ensure!(
            s.epoch == self.binding.epoch && (s.phase == Phase::Open) == s.operation_id.is_none(),
            "Invalid/replaced writer state; recovery required"
        );
        Ok(s)
    }
    fn save(&self, s: &Snapshot) -> Result<()> {
        persist(&self.directory.join("state.json"), s, false)
    }
    /// Never waits for writers. Dropped/crashed holders leave admission closed. A fresh reader
    /// additionally records RecoveryPending when the owner lock has disappeared.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let (authority, _l) = self.locked()?;
        let mut s = authority.state()?;
        if matches!(s.phase, Phase::Draining | Phase::Held) {
            let owner = file(&authority.directory.join("owner.lock"), false)?;
            if owner.try_lock().is_ok() {
                s.phase = Phase::RecoveryPending;
                s.revision = next(s.revision)?;
                authority.save(&s)?;
            }
        }
        Ok(s)
    }
    pub fn admit(&self) -> Result<WriterLease> {
        if let Some(lease) = ACTIVE.with(|a| {
            a.borrow()
                .iter()
                .find(|l| {
                    l.0.authority.binding == self.binding
                        || (l.0.authority.account == self.account
                            && self.root().starts_with(l.0.authority.root()))
                })
                .cloned()
        }) {
            lease.validate()?;
            let target = WriteTarget::check(self, &lease.0.authority, lease.1)?;
            return Ok(WriterLease(lease.0, Some(target)));
        }
        let (authority, _l) = self.locked()?;
        let s = authority.state()?;
        ensure!(
            s.phase == Phase::Open,
            "Canonical publication deferred by local writer hold {:?} (operation {:?}); draft and recovery must be retained",
            s.phase,
            s.operation_id
        );
        let writers = file(&authority.directory.join("writers.lock"), false)?;
        writers
            .try_lock_shared()
            .context("Local writer drain is active; retain draft and retry")?;
        let target = WriteTarget::check(self, &authority, None)?;

        Ok(WriterLease(
            Arc::new(LeaseInner {
                authority: authority.clone(),
                _writers: writers,
                revision: s.revision,
            }),
            Some(target),
        ))
    }
    /// Admit and enter one immediate synchronous operation. Delayed jobs use
    /// admit() and enter() separately, revalidating when publication resumes.
    pub fn operation(&self) -> Result<OperationGuard> {
        Ok(self.admit()?.enter_validated())
    }
    /// Close admission durably BEFORE testing/draining existing writers. Caller
    /// retains Hold and polls try_hold on a worker; there is no UI-thread wait.
    pub fn begin_drain(&self, operation_id: &str) -> Result<Hold> {
        ensure!(
            !operation_id.is_empty()
                && operation_id.len() <= 128
                && !operation_id.chars().any(char::is_control),
            "Invalid hold operation identity"
        );
        let (authority, _l) = self.locked()?;
        let mut s = authority.state()?;
        ensure!(
            s.phase == Phase::Open,
            "An unfinished local writer hold already exists"
        );
        let owner = file(&authority.directory.join("owner.lock"), false)?;
        exclusive(&owner)?;
        s.phase = Phase::Draining;
        s.operation_id = Some(operation_id.into());
        s.revision = next(s.revision)?;
        authority.save(&s)?;
        Ok(Hold {
            authority: authority.clone(),
            token: token(&s)?,
            _owner: owner,
        })
    }
    /// Explicit recovery adopts the exact observed state after the former holder
    /// has died/closed. It does not grant transport ownership or resume anything.
    pub fn recover(&self, observed: &Snapshot) -> Result<Hold> {
        let (authority, _l) = self.locked()?;
        let mut s = authority.state()?;
        ensure!(
            &s == observed && s.phase != Phase::Open,
            "Stale recovery observation refused"
        );
        let owner = file(&authority.directory.join("owner.lock"), false)?;
        exclusive(&owner)?;
        s.phase = Phase::RecoveryPending;
        s.revision = next(s.revision)?;
        authority.save(&s)?;
        Ok(Hold {
            authority: authority.clone(),
            token: token(&s)?,
            _owner: owner,
        })
    }
}
fn next(revision: u64) -> Result<u64> {
    revision
        .checked_add(1)
        .context("Writer authority revision exhausted")
}
fn token(s: &Snapshot) -> Result<Token> {
    Ok(Token {
        epoch: s.epoch.clone(),
        revision: s.revision,
        operation_id: s.operation_id.clone().context("No hold operation")?,
    })
}
/// Local writers drained only. Never an ExclusiveSession or daemon receipt.
pub struct Hold {
    authority: Authority,
    token: Token,
    _owner: File,
}
impl Hold {
    pub fn root(&self) -> &Path {
        self.authority.root()
    }
    /// Validate an already drained local ownership capability. Transport
    /// adapters must separately prove that their own publishers have stopped.
    pub fn validate_held(&self, expected: &Token) -> Result<()> {
        let (_authority, _lock) = self.authority.locked()?;
        let state = self.authority.state()?;
        ensure!(
            state.phase == Phase::Held && expected == &self.token && token(&state)? == *expected,
            "Local writer hold is stale or not drained"
        );
        Ok(())
    }
    pub fn token(&self) -> &Token {
        &self.token
    }
    pub fn try_hold(&mut self, expected: &Token) -> Result<bool> {
        let (_authority, _l) = self.authority.locked()?;
        let mut s = self.authority.state()?;
        ensure!(
            expected == &self.token && token(&s)? == *expected,
            "Stale/replayed hold token refused"
        );
        if s.phase == Phase::Held {
            return Ok(true);
        }
        let writers = file(&self.authority.directory.join("writers.lock"), false)?;
        match writers.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(e) => return Err(e.into()),
            Ok(()) => {}
        }
        s.phase = Phase::Held;
        s.revision = next(s.revision)?;
        self.authority.save(&s)?;
        self.token = token(&s)?;
        Ok(true)
    }
    /// Explicit release/cancel after the owner has reconciled its operation.
    /// Refuses while a previously admitted operation/rollback is still alive.
    pub fn release(self, expected: &Token) -> Result<()> {
        let (_authority, _l) = self.authority.locked()?;
        let mut s = self.authority.state()?;
        ensure!(
            expected == &self.token && token(&s)? == *expected,
            "Stale/replayed release refused"
        );
        let writers = file(&self.authority.directory.join("writers.lock"), false)?;
        exclusive(&writers)?;
        s.phase = Phase::Open;
        s.operation_id = None;
        s.revision = next(s.revision)?;
        self.authority.save(&s)
    }
}
struct LeaseInner {
    authority: Authority,
    _writers: File,
    revision: u64,
}
#[derive(Clone)]
pub struct WriterLease(Arc<LeaseInner>, Option<Arc<WriteTarget>>);

/// The requested directory can be narrower than the account's lock scope.
struct WriteTarget {
    path: PathBuf,
    canonical: PathBuf,
    scopes: Vec<(Authority, File)>,
    /// Registered child scopes whose folder was absent at admission. This
    /// operation may create them; see `create_folders_in_operation`.
    absent: Vec<Authority>,
    inherited: Option<Arc<WriteTarget>>,
}

impl WriteTarget {
    fn check(
        requested: &Authority,
        authority: &Authority,
        inherited: Option<Arc<Self>>,
    ) -> Result<Arc<Self>> {
        let (path, nested) = requested
            .requested
            .as_ref()
            .map_or((requested.root(), &[][..]), |target| {
                (target.path.as_path(), target.scopes.as_slice())
            });
        let canonical = Self::checked_path(path, requested.root())?;
        ensure!(
            requested
                .requested
                .as_ref()
                .is_none_or(|target| target.canonical == canonical),
            "The writer destination changed; reopen it before writing"
        );
        let mut scopes = Vec::new();
        let mut absent = Vec::new();
        for scope in std::iter::once(requested).chain(nested) {
            if scope.binding == authority.binding {
                continue;
            }
            if scope.root_absent()? {
                absent.push(scope.clone());
                continue;
            }
            // The enclosing writer lock controls a drain, while each child's
            // lock prevents Retry from rebinding it during publication.
            let guard = file(&scope.directory.join("writers.lock"), false)?;
            guard
                .try_lock_shared()
                .context("Child writer scope is busy; retain draft and retry")?;
            scope.validate()?;
            scopes.push((scope.clone(), guard));
        }
        Ok(Arc::new(Self {
            path: path.to_owned(),
            canonical,
            scopes,
            absent,
            inherited,
        }))
    }

    fn checked_path(path: &Path, authority: &Path) -> Result<PathBuf> {
        let existing = existing_directory(path)?;
        let canonical = existing.canonicalize()?.join(path.strip_prefix(existing)?);
        vault_descriptor::Lifecycle::check_ancestors(&canonical)?;
        if path != canonical {
            vault_descriptor::Lifecycle::check_ancestors(path)?;
        }
        if !canonical.starts_with(authority) && !path.starts_with(authority) {
            vault_descriptor::Lifecycle::check_ancestors(authority)?;
        }
        Ok(canonical)
    }

    fn validate(&self, authority: &Path) -> Result<()> {
        ensure!(
            Self::checked_path(&self.path, authority)? == self.canonical,
            "The writer destination changed; reopen it before writing"
        );
        for (scope, _) in &self.scopes {
            scope.validate()?;
        }
        if let Some(inherited) = &self.inherited {
            inherited.validate(authority)?;
        }
        Ok(())
    }
}

thread_local! { static ACTIVE: RefCell<Vec<WriterLease>> = const { RefCell::new(Vec::new()) }; }
impl WriterLease {
    pub fn validate(&self) -> Result<()> {
        self.0.authority.validate()?;
        if let Some(target) = &self.1 {
            target.validate(self.0.authority.root())?;
        }
        let state = self.0.authority.state()?;
        ensure!(
            state.revision >= self.0.revision && state.phase != Phase::Held,
            "Writer lease state replaced or rolled back; publication refused"
        );
        Ok(())
    }
    /// Explicit operation inheritance: nested synchronous writers borrow this
    /// admission, including rollback after drain closes. Delayed jobs retain a
    /// clone and enter a scope on their worker, never acquire a competing lease.
    pub fn scope<T>(&self, body: impl FnOnce() -> Result<T>) -> Result<T> {
        self.validate()?;
        struct Pop;
        impl Drop for Pop {
            fn drop(&mut self) {
                ACTIVE.with(|a| {
                    a.borrow_mut().pop();
                });
            }
        }
        ACTIVE.with(|a| a.borrow_mut().push(self.clone()));
        let _pop = Pop;
        body()
    }
}
pub fn with_root<T>(root: &Path, body: impl FnOnce() -> Result<T>) -> Result<T> {
    let _operation = operation(root)?;
    body()
}
pub fn with_path<T>(path: &Path, body: impl FnOnce() -> Result<T>) -> Result<T> {
    let _operation = operation_for_path(path)?;
    body()
}

/// Synchronous operation scope. It is intentionally !Send: transfer a cloned
/// WriterLease into a delayed job, then call enter on that worker instead.
pub struct OperationGuard {
    _lease: WriterLease,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl Drop for OperationGuard {
    fn drop(&mut self) {
        ACTIVE.with(|a| {
            a.borrow_mut().pop();
        });
    }
}
impl WriterLease {
    pub fn enter(&self) -> Result<OperationGuard> {
        self.validate()?;
        Ok(self.enter_validated())
    }
    fn enter_validated(&self) -> OperationGuard {
        ACTIVE.with(|a| a.borrow_mut().push(self.clone()));
        OperationGuard {
            _lease: self.clone(),
            _thread: std::marker::PhantomData,
        }
    }
}
/// Identity of a folder read from an open handle of that folder, so it names
/// the folder object itself rather than whatever is at its path later. Read
/// from a handle of a regular file it names that file the same way (creation
/// receipts for Undo, #3400). Where the filesystem reports a creation time it
/// is part of the identity, so a recycled inode number does not match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderIdentity(Identity);
impl FolderIdentity {
    /// Read from `folder`, a handle opened on the folder without following
    /// links (Unix: `O_DIRECTORY | O_NOFOLLOW`; Windows: backup semantics and
    /// open-reparse-point).
    pub fn from_file(folder: &File) -> Result<Self> {
        identity_from_file(folder).map(Self)
    }
}
fn identity_from_file(file: &File) -> Result<Identity> {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        filesystem_identity::from_file(file)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok(Identity(
            meta.dev(),
            meta.ino(),
            meta.created()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|time| u64::try_from(time.as_nanos()).ok()),
        ))
    }
}
fn open_folder(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

/// Folders that a create step itself made, each with the identity read from
/// a handle of the folder that create made. Record a folder only after a
/// non-recursive create returned success; a folder found already present is
/// never recorded. The identity, not the path, decides re-registration: a
/// folder put at the same path after the create is not the one recorded.
#[derive(Default)]
pub struct CreatedFolders(Vec<(PathBuf, Identity)>);
impl CreatedFolders {
    /// Record `path` as made by this create step, with `identity` read from
    /// a handle of that folder. Call it only after the create of that exact
    /// folder succeeded.
    pub fn record(&mut self, path: &Path, identity: FolderIdentity) {
        self.0.push((path.to_owned(), identity.0));
    }
    /// Create one missing level with `fs::create_dir` and record it when that
    /// call succeeded. Returns false when the folder already existed. The
    /// identity is read right after the create; when it cannot be read the
    /// folder is not recorded, so it is never re-registered automatically.
    pub fn create_dir(&mut self, path: &Path) -> std::io::Result<bool> {
        match fs::create_dir(path) {
            Ok(()) => {
                if let Ok(identity) = open_folder(path)
                    .map_err(anyhow::Error::from)
                    .and_then(|folder| FolderIdentity::from_file(&folder))
                {
                    self.record(path, identity);
                }
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        }
    }
    /// Create every missing level of `path`, one non-recursive create each.
    pub fn create_dir_all(&mut self, path: &Path) -> std::io::Result<()> {
        let missing: Vec<&Path> = path
            .ancestors()
            .take_while(|level| !level.as_os_str().is_empty() && !level.is_dir())
            .collect();
        for level in missing.into_iter().rev() {
            if !self.create_dir(level)? && !level.is_dir() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
        }
        Ok(())
    }
    /// The identity this step recorded for the folder at `root`, if it made one.
    fn made(&self, root: &Path) -> Option<&Identity> {
        self.0.iter().find_map(|(path, identity)| {
            let same = path == root
                || match (path.parent(), path.file_name()) {
                    (Some(parent), Some(name)) => parent
                        .canonicalize()
                        .is_ok_and(|parent| parent.join(name) == root),
                    _ => false,
                };
            same.then_some(identity)
        })
    }
}

/// Run `create` for the entered operation and re-register each deleted
/// registered child folder that `create` itself made, as the user's Retry
/// would, so a folder the app made is not reported as replaced.
///
/// The decision follows the result of the app's own create call: `create`
/// records each folder whose non-recursive create succeeded in
/// [`CreatedFolders`] with the identity read from that folder's own handle,
/// and only a scope that an entered lease on this thread admitted as absent,
/// whose folder was recorded and is still at its path, is re-registered. A
/// folder that replaced the created one at the same path, even before the
/// first identity read here, keeps the old record and asks for Retry. A folder
/// that already existed when the create ran (`AlreadyExists`), including one
/// another program made between an earlier check and the create, keeps its old
/// record and the next request reports `RootReplaced`. Retry's checks still
/// apply; when one refuses, the record stays unchanged and Retry stays
/// available. The result of `create` is returned unchanged.
pub fn create_folders_in_operation<T>(
    create: impl FnOnce(&mut CreatedFolders) -> Result<T>,
) -> Result<T> {
    let absent: Vec<Authority> = ACTIVE.with(|active| {
        let mut absent = Vec::<Authority>::new();
        for lease in active.borrow().iter() {
            for scope in lease.1.iter().flat_map(|target| &target.absent) {
                if !absent
                    .iter()
                    .any(|seen| seen.binding_path == scope.binding_path)
                {
                    absent.push(scope.clone());
                }
            }
        }
        absent
    });
    let mut made = CreatedFolders::default();
    let created = create(&mut made)?;
    for scope in absent {
        let Some(created) = made.made(scope.root()) else {
            continue;
        };
        if let Err(error) = Authority::rebind_checked(&scope.account, scope.root(), Some(created)) {
            eprintln!(
                "okilum: re-created folder keeps its earlier writer record; Retry required: {error:#}"
            );
        }
    }
    Ok(created)
}
pub fn operation(root: &Path) -> Result<OperationGuard> {
    Authority::for_root(root)?.operation()
}
pub fn operation_for_path(path: &Path) -> Result<OperationGuard> {
    Authority::for_path(path)?.operation()
}

/// Resolve a destination folder before create_dir_all. Never create canonical
/// scaffolding before admission; all missing suffixes remain under this scope.
pub fn operation_for_directory(directory: &Path) -> Result<OperationGuard> {
    Ok(admit_directory(directory)?.enter_validated())
}

fn existing_directory(directory: &Path) -> Result<&Path> {
    for ancestor in directory.ancestors() {
        match fs::metadata(ancestor) {
            Ok(metadata) => {
                ensure!(metadata.is_dir(), "Destination is not a directory");
                return Ok(ancestor);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("Destination has no existing parent")
}

#[cfg(test)]
thread_local! { static VALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Authority) {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("vault")).unwrap();
        let a = Authority::open_in(&t.path().join("account"), &t.path().join("vault")).unwrap();
        (t, a)
    }
    #[test]
    fn migration_review_archive_admission_checks_nested_targets_and_live_cutover() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let parent = temp.path().join("parent");
        let archive = parent.join("archive");
        let child = archive.join("child");
        fs::create_dir_all(child.join(".okilum"))?;
        let account = temp.path().join("account");
        let enclosing = Authority::open_in(&account, &parent)?;
        let writer = Authority::open_in(&account, &child)?;
        assert_eq!(writer.root(), enclosing.root());
        let previous = writer.admit()?;

        let marker = archive.join(".brain-read-only");
        fs::write(&marker, "")?;
        assert!(writer
            .admit()
            .unwrap_err()
            .to_string()
            .contains("read-only archive"));
        assert!(
            previous.enter().is_err(),
            "a delayed writer rechecks the target"
        );
        assert!(
            enclosing.admit().is_ok(),
            "the archive is a separate nested target"
        );
        fs::remove_file(marker)?;

        let metadata = child.join(".okilum/vault.json");
        for blocked in [
            r#"{"lifecycle":{"state":"archive"}}"#,
            r#"{"lifecycle":{"state":"active","read_only":true}}"#,
            r#"{"lifecycle":{"state":"future"}}"#,
            r#"{"lifecycle":{"state":"active","read_only":"false"}}"#,
            r#"{"lifecycle":{"state":"active","path_map":{}}}"#,
            r#"{"lifecycle":null}"#,
            r#"{"lifecycle":{},"lifecycle":{"state":"active"}}"#,
            r#"{"lifecycle":"#,
        ] {
            fs::write(&metadata, blocked)?;
            assert!(writer.admit().is_err(), "{blocked}");
        }
        for writable in [
            r#"{"name":"legacy"}"#,
            r#"{"lifecycle":{"state":"active","extension":true}}"#,
            r#"{"lifecycle":{"state":"active","read_only":false}}"#,
        ] {
            fs::write(&metadata, writable)?;
            assert!(writer.admit().is_ok(), "{writable}");
        }
        Ok(())
    }

    #[test]
    fn local_writer_admission_admit_without_root_pins_drains_of_an_absent_root() -> Result<()> {
        let (temp, authority) = fixture();
        let binding = authority.durable_binding()?;
        let root = authority.root().to_owned();
        let away = temp.path().join("unmounted");
        fs::rename(&root, &away)?;
        assert!(
            binding.open().is_err(),
            "ordinary admission still needs the root"
        );
        let lease = binding.admit_without_root()?;
        assert!(!root.exists(), "admission never creates the root");
        // The root returns while the lease lives: a drain cannot complete.
        fs::rename(&away, &root)?;
        let mut hold = binding.open()?.begin_drain("returning-root")?;
        let token = hold.token().clone();
        assert!(
            !hold.try_hold(&token)?,
            "a missing-root lease pins the drain"
        );
        drop(lease);
        assert!(hold.try_hold(&token)?);
        drop(hold); // the holder dies; the hold stays durable
        fs::rename(&root, &away)?;
        assert!(
            binding.admit_without_root().is_err(),
            "an unfinished hold refuses missing-root admission"
        );
        fs::rename(&away, &root)?;
        let opened = binding.open()?;
        let mut hold = opened.recover(&opened.snapshot()?)?;
        let token = hold.token().clone();
        assert!(hold.try_hold(&token)?);
        let token = hold.token().clone();
        hold.release(&token)?;
        fs::rename(&root, &away)?;
        drop(binding.admit_without_root()?);
        fs::remove_file(&authority.binding_path)?;
        assert!(
            binding.admit_without_root().is_err(),
            "a replaced authority is never admitted"
        );
        Ok(())
    }
    #[test]
    fn local_writer_admission_durable_sync_binding_never_recreates_missing_authority() -> Result<()>
    {
        let (_temp, authority) = fixture();
        let binding = authority.durable_binding()?;
        let encoded = serde_json::to_vec(&binding)?;
        let reopened: DurableBinding = serde_json::from_slice(&encoded)?;
        let lease = reopened.open()?.admit()?;
        drop(lease);
        fs::remove_file(&authority.binding_path)?;
        assert!(reopened.open().is_err());
        assert!(!authority.binding_path.exists());
        Ok(())
    }
    #[test]
    fn local_writer_admission_review_parallel_normal_writers_all_succeed() {
        let (_t, a) = fixture();
        let barrier = Arc::new(std::sync::Barrier::new(16));
        std::thread::scope(|scope| {
            let mut jobs = vec![];
            for index in 0..16 {
                let a = &a;
                let barrier = &barrier;
                jobs.push(scope.spawn(move || {
                    barrier.wait();
                    for iteration in 0..16 {
                        let _operation = a.operation().unwrap();
                        fs::write(a.root().join(format!("{index}-{iteration}.md")), b"saved")
                            .unwrap();
                    }
                }));
            }
            for job in jobs {
                job.join().unwrap();
            }
        });
        assert_eq!(fs::read_dir(a.root()).unwrap().count(), 256);
        let hold = a.begin_drain("positive-hold-control").unwrap();
        assert!(a.operation().is_err());
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        a.operation().unwrap();
    }
    #[test]
    fn local_writer_admission_review_synchronous_operation_validates_once() {
        let (_t, a) = fixture();
        VALIDATIONS.with(|count| count.set(0));
        let operation = a.operation().unwrap();
        assert_eq!(VALIDATIONS.with(|count| count.get()), 1);
        drop(operation);
        // Delayed publications still validate when their worker resumes.
        let lease = a.admit().unwrap();
        VALIDATIONS.with(|count| count.set(0));
        let _operation = lease.enter().unwrap();
        assert_eq!(VALIDATIONS.with(|count| count.get()), 1);
    }
    #[test]
    fn local_writer_admission_review_subfolder_first_promotes_and_old_handles_follow_root() {
        let (t, _) = fixture();
        let root = t.path().join("quick-vault");
        let sub = root.join("Sub");
        let sibling = root.join("Other");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir(&sibling).unwrap();
        let account = t.path().join("quick-account");
        let first = Authority::open_in(&account, &sub).unwrap();
        let other = Authority::open_in(&account, &sibling).unwrap();
        let lease = first.admit().unwrap();
        assert!(
            Authority::open_in(&account, &root).is_err(),
            "live lease fences promotion"
        );
        let moved_sub = t.path().join("moved-sub");
        fs::rename(&sub, &moved_sub).unwrap();
        assert!(
            Authority::open_in(&account, &root).is_err(),
            "a moved root's live lease also fences promotion"
        );
        fs::rename(&moved_sub, &sub).unwrap();
        drop(lease);
        let hold = other.begin_drain("subfolder-hold").unwrap();
        assert!(
            Authority::open_in(&account, &root).is_err(),
            "hold cannot be bypassed by promotion"
        );
        let moved_other = t.path().join("moved-other");
        fs::rename(&sibling, &moved_other).unwrap();
        assert!(
            Authority::open_in(&account, &root).is_err(),
            "a missing child path cannot bypass its durable hold"
        );
        fs::rename(&moved_other, &sibling).unwrap();
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        let vault = Authority::open_in(&account, &root).unwrap();
        assert_eq!(
            Authority::open_in(&account, &sub).unwrap().root(),
            vault.root()
        );
        assert_eq!(
            Authority::open_in(&account, &sibling).unwrap().root(),
            vault.root()
        );
        first.operation().unwrap();
        other.operation().unwrap();
        let hold = vault.begin_drain("whole-vault").unwrap();
        for authority in [&first, &other, &vault] {
            assert!(authority.admit().is_err());
        }
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        let _operation = vault.operation().unwrap();
        // An editor that predates promotion can join its parent's rollback.
        first.operation().unwrap();
        other.operation().unwrap();
    }
    #[test]
    fn local_writer_admission_review_interrupted_initialization_is_resumable() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("vault");
        fs::create_dir(&root).unwrap();
        let account = t.path().join("account");
        let directory = account.join(key(&root.canonicalize().unwrap()));
        private_dir(&directory).unwrap();
        file(&directory.join("admission.lock"), true).unwrap();
        let a = Authority::open_in(&account, &root).unwrap();
        a.operation().unwrap();
        assert_eq!(a.snapshot().unwrap().phase, Phase::Open);
        // Crash after state.json but before the binding was published.
        fs::remove_file(&a.binding_path).unwrap();
        let recovered = Authority::open_in(&account, &root).unwrap();
        assert_ne!(recovered.binding.epoch, a.binding.epoch);
        recovered.operation().unwrap();
        assert!(a.admit().is_err(), "the interrupted epoch cannot publish");
        // A binding lost after a real hold is operational damage, not initial
        // setup. Never erase its fencing revisions as initialization recovery.
        let hold = recovered.begin_drain("completed-hold").unwrap();
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        fs::remove_file(&recovered.binding_path).unwrap();
        let before = fs::read(recovered.directory.join("state.json")).unwrap();
        assert!(Authority::open_in(&account, &root).is_err());
        assert_eq!(
            fs::read(recovered.directory.join("state.json")).unwrap(),
            before
        );
    }
    #[test]
    fn local_writer_admission_drain_closes_before_existing_lease_and_nested_rollback() {
        let (_t, a) = fixture();
        let lease = a.admit().unwrap();
        let mut hold = a.begin_drain("merge-1").unwrap();
        assert!(a.admit().is_err());
        let token = hold.token().clone();
        assert!(!hold.try_hold(&token).unwrap());
        // Nested production helpers must be able to complete/roll back while
        // admission is closed, using the SAME lease, never a competing flock.
        lease
            .scope(|| {
                let nested = a.admit()?;
                nested.validate()
            })
            .unwrap();
        drop(lease);
        assert!(hold.try_hold(&token).unwrap());
        assert!(hold.try_hold(&token).is_err());
        assert_eq!(a.snapshot().unwrap().phase, Phase::Held);
        let token = hold.token().clone();
        hold.release(&token).unwrap();
        a.admit().unwrap();
    }
    #[test]
    fn local_writer_admission_restart_requires_explicit_fenced_recovery() {
        let (_t, a) = fixture();
        let hold = a.begin_drain("lost-holder").unwrap();
        let stale = hold.token().clone();
        drop(hold);
        let restarted = Authority::open_in(&a.account, a.root()).unwrap();
        assert!(restarted.admit().is_err());
        let observed = restarted.snapshot().unwrap();
        assert_eq!(observed.phase, Phase::RecoveryPending);
        let mut recovered = restarted.recover(&observed).unwrap();
        assert!(restarted.recover(&observed).is_err());
        assert!(recovered.try_hold(&stale).is_err());
        let token = recovered.token().clone();
        assert!(recovered.try_hold(&token).unwrap());
        let token = recovered.token().clone();
        recovered.release(&token).unwrap();
        assert!(restarted.recover(&observed).is_err());
        restarted.admit().unwrap();
    }
    #[test]
    fn local_writer_admission_replaced_authority_root_and_state_fail_closed() {
        let (_t, a) = fixture();
        let lease = a.admit().unwrap();
        let original = a.directory.join("writers.lock");
        fs::rename(&original, a.directory.join("old-writers.lock")).unwrap();
        file(&original, true).unwrap();
        assert!(a.admit().is_err());
        assert!(lease.validate().is_err());
        assert!(Authority::open_in(&a.account, a.root()).is_err());
        let (_t, a) = fixture();
        fs::rename(a.root(), a.root().with_extension("old")).unwrap();
        fs::create_dir(a.root()).unwrap();
        assert!(a.admit().is_err());
        assert!(Authority::open_in(&a.account, a.root()).is_err());
        let (_t, a) = fixture();
        let mut s = a.snapshot().unwrap();
        s.epoch = "substitute".into();
        persist(&a.directory.join("state.json"), &s, false).unwrap();
        assert!(a.admit().is_err());
    }
    #[test]
    fn local_writer_admission_unrelated_vaults_and_aliases_use_correct_authority() {
        let (t, a) = fixture();
        let hold = a.begin_drain("first").unwrap();
        let nested = a.root().join("nested");
        fs::create_dir(&nested).unwrap();
        let b = Authority::open_in(&a.account, &nested).unwrap();
        assert_eq!(a.binding, b.binding);
        assert!(b.admit().is_err());
        let other = t.path().join("other");
        fs::create_dir(&other).unwrap();
        let b = Authority::open_in(&a.account, &other).unwrap();
        b.admit().unwrap();
        let token = hold.token().clone();
        hold.release(&token).unwrap();
    }
}

impl std::fmt::Debug for WriterLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriterLease").finish_non_exhaustive()
    }
}
/// Keep the admission alive through a delayed publication/rollback even when its
/// destination folder has not been created yet.
pub fn admit_directory(directory: &Path) -> Result<WriterLease> {
    admit_directory_in(&account_directory()?, directory)
}
fn admit_directory_in(account: &Path, directory: &Path) -> Result<WriterLease> {
    let directory = std::path::absolute(directory)?;
    let existing = existing_directory(&directory)?;
    let mut authority = Authority::open_in(account, existing)?;
    let canonical = existing
        .canonicalize()?
        .join(directory.strip_prefix(existing)?);
    authority.set_requested(directory, &canonical)?;
    authority.admit()
}

#[cfg(test)]
mod root_relocation_tests {
    use super::*;
    #[test]
    fn local_writer_admission_moved_held_root_cannot_mint_new_authority() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("vault");
        fs::create_dir(&root).unwrap();
        let account = t.path().join("account");
        let a = Authority::open_in(&account, &root).unwrap();
        let h = a.begin_drain("move-held-root").unwrap();
        let moved = t.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        assert!(Authority::open_in(&account, &moved).is_err());
        fs::rename(&moved, &root).unwrap();
        let token = h.token().clone();
        h.release(&token).unwrap();
        fs::rename(&root, &moved).unwrap();
        let fresh = Authority::open_in(&account, &moved).unwrap();
        assert_ne!(fresh.binding.epoch, a.binding.epoch);
        fresh.admit().unwrap();
    }
}

#[cfg(test)]
mod account_location_tests {
    use super::*;
    #[test]
    fn local_writer_admission_rejects_in_vault_state_before_creating_any_directory() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("vault");
        fs::create_dir(&root).unwrap();
        assert!(Authority::open_in(&root.join("private/account"), &root).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        #[cfg(unix)]
        {
            let alias = t.path().join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            assert!(Authority::open_in(&alias.join("private/account"), &root).is_err());
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        }
        let allowed = Authority::open_in(&t.path().join("private/account"), &root).unwrap();
        allowed.admit().unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }
}

#[cfg(test)]
mod root_rebind_tests {
    use super::*;
    /// A vault at `base/vault`, bound once, with its account outside the vault.
    fn bound() -> (tempfile::TempDir, PathBuf, Authority) {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().canonicalize().unwrap().join("base");
        fs::create_dir_all(base.join("vault")).unwrap();
        let account = t.path().join("account");
        let a = Authority::open_in(&account, &base.join("vault")).unwrap();
        (t, account, a)
    }
    /// Sync re-receives the vault: a new folder at the same path.
    fn recreate(root: &Path, aside: &str) -> PathBuf {
        let aside = root.with_file_name(aside);
        fs::rename(root, &aside).unwrap();
        fs::create_dir(root).unwrap();
        fs::write(root.join("note.md"), b"re-received").unwrap();
        aside
    }
    #[test]
    fn local_writer_admission_recreated_root_reattaches_only_by_explicit_rebind() {
        let (_t, account, a) = bound();
        let root = a.root().to_path_buf();
        recreate(&root, "vault.previous");
        let error = Authority::open_in(&account, &root)
            .unwrap_err()
            .context("Prepare vault");
        assert_eq!(replaced_root(&error), Some(root.clone()));
        assert!(
            Authority::open_in(&account, &root).is_err(),
            "a fresh lookup never accepts the swapped folder by itself"
        );
        let rebound = Authority::rebind_in(&account, &root).unwrap();
        assert_eq!(rebound.binding.epoch, a.binding.epoch);
        {
            let _operation = Authority::open_in(&account, &root)
                .unwrap()
                .operation()
                .unwrap();
            fs::write(root.join("saved.md"), b"saved").unwrap();
        }
        assert!(
            a.admit().is_err(),
            "authorities minted for the old folder stay fenced"
        );
        assert_eq!(
            Authority::rebind_in(&account, &root).unwrap().binding,
            rebound.binding,
            "re-attaching a healthy vault changes nothing"
        );
        // The old folder may also be gone entirely.
        let aside = recreate(&root, "vault.again");
        fs::remove_dir_all(aside).unwrap();
        assert!(Authority::open_in(&account, &root).is_err());
        Authority::rebind_in(&account, &root)
            .unwrap()
            .operation()
            .unwrap();
    }
    #[test]
    fn local_writer_admission_rebind_waits_for_writers_and_never_bypasses_a_hold() {
        let (_t, account, a) = bound();
        let root = a.root().to_path_buf();
        let lease = a.admit().unwrap();
        recreate(&root, "vault.previous");
        assert!(
            Authority::rebind_in(&account, &root).is_err(),
            "a live writer still uses the old folder"
        );
        drop(lease);
        Authority::rebind_in(&account, &root).unwrap();

        let (_t, account, a) = bound();
        let root = a.root().to_path_buf();
        let hold = a.begin_drain("sync-merge").unwrap();
        recreate(&root, "vault.previous");
        assert!(
            Authority::rebind_in(&account, &root).is_err(),
            "a running hold owner is never disturbed"
        );
        // The holder exits without releasing: its durable hold remains.
        drop(hold);
        let rebound = Authority::rebind_in(&account, &root).unwrap();
        assert!(
            rebound.admit().is_err(),
            "re-attaching never reopens admission closed by a hold"
        );
        let observed = rebound.snapshot().unwrap();
        assert_eq!(observed.phase, Phase::RecoveryPending);
        let recovered = rebound.recover(&observed).unwrap();
        let token = recovered.token().clone();
        recovered.release(&token).unwrap();
        rebound.admit().unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn local_writer_admission_rebind_refuses_symlink_swaps() {
        let (_t, account, a) = bound();
        let root = a.root().to_path_buf();
        let base = root.parent().unwrap().to_path_buf();
        let binding = fs::read(&a.binding_path).unwrap();
        let registered = || fs::read_dir(&a.account).unwrap().count();
        let before = registered();
        // The vault path itself becomes a symlink to another folder.
        let elsewhere = base.with_file_name("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::rename(&root, base.join("vault.previous")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &root).unwrap();
        assert!(Authority::rebind_in(&account, &root).is_err());
        // A plain folder reached through a symlinked parent.
        fs::rename(&base, base.with_file_name("base.previous")).unwrap();
        fs::create_dir_all(elsewhere.join("vault")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &base).unwrap();
        assert!(root.is_dir());
        assert!(Authority::rebind_in(&account, &root).is_err());
        assert_eq!(registered(), before, "a symlinked path registers nothing");
        assert_eq!(fs::read(&a.binding_path).unwrap(), binding);
        assert!(a.admit().is_err());
    }
}

#[cfg(test)]
thread_local! {
    static REBIND_BEFORE_PUBLISH: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod promoted_scope_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf, Authority) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("vault");
        let child = root.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join("note.md"), "same base").unwrap();
        let quick = Authority::open_in(&temp.path().join("account"), &child).unwrap();
        (temp, root, quick)
    }

    fn replace(quick: &Authority) {
        fs::rename(quick.root(), quick.root().with_extension("away")).unwrap();
        fs::create_dir(quick.root()).unwrap();
        fs::write(quick.root().join("note.md"), "same base").unwrap();
    }

    #[test]
    fn existing_parent_cannot_open_replaced_child_for_same_base_save() {
        let (_temp, root, quick) = fixture();
        fs::rename(quick.root(), quick.root().with_extension("away")).unwrap();
        let parent = Authority::open_in(&quick.account, &root).unwrap();
        fs::create_dir(quick.root()).unwrap();
        let note = quick.root().join("note.md");
        fs::write(&note, "same base").unwrap();
        let result = Authority::open_in(&quick.account, quick.root()).and_then(|authority| {
            assert_eq!(authority.root(), parent.root());
            let _operation = authority.operation()?;
            if fs::read_to_string(&note)? == "same base" {
                fs::write(&note, "recovered draft")?;
            }
            Ok(())
        });
        assert_eq!(fs::read_to_string(&note).unwrap(), "same base");
        assert_eq!(
            replaced_root(&result.unwrap_err()).as_deref(),
            Some(quick.root())
        );
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
        Authority::open_in(&quick.account, quick.root())
            .unwrap()
            .operation()
            .unwrap();
    }

    #[test]
    fn delayed_promoted_child_and_inherited_leases_keep_the_child_fence() {
        let (_temp, root, quick) = fixture();
        let parent = Authority::open_in(&quick.account, &root).unwrap();
        let reopened = Authority::open_in(&quick.account, quick.root()).unwrap();
        let delay = quick.admit().unwrap();
        let reopened_delay = reopened.admit().unwrap();
        let inherited = {
            let _operation = parent.operation().unwrap();
            quick.admit().unwrap()
        };
        let inherited_parent = {
            let _operation = inherited.enter().unwrap();
            parent.admit().unwrap()
        };
        for lease in [&delay, &reopened_delay, &inherited, &inherited_parent] {
            lease.enter().unwrap();
        }
        replace(&quick);
        for lease in [&delay, &reopened_delay, &inherited, &inherited_parent] {
            assert!(
                lease.enter().is_err(),
                "lease entered a replaced child scope"
            );
        }
        assert!(Authority::rebind_in(&quick.account, quick.root()).is_err());
        drop((delay, reopened_delay, inherited, inherited_parent));
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
        assert!(quick.admit().is_err(), "stale handle entered after Retry");
        assert!(
            reopened.admit().is_err(),
            "stale resolved handle entered after Retry"
        );
        parent.operation().unwrap();
    }
    #[test]
    fn retry_cannot_publish_a_folder_swapped_after_the_identity_check() {
        let (_temp, _root, quick) = fixture();
        replace(&quick);
        REBIND_BEFORE_PUBLISH.with(|hook| {
            hook.set(Some(|root| {
                fs::rename(root, root.with_extension("approved")).unwrap();
                fs::create_dir(root).unwrap();
            }));
        });
        let error = Authority::rebind_in(&quick.account, quick.root()).unwrap_err();
        assert_eq!(replaced_root(&error).as_deref(), Some(quick.root()));
        assert_eq!(read::<Binding>(&quick.binding_path).unwrap(), quick.binding);
        assert!(Authority::open_in(&quick.account, quick.root()).is_err());
        Authority::rebind_in(&quick.account, quick.root())
            .unwrap()
            .operation()
            .unwrap();
    }

    #[test]
    fn deleted_promoted_child_is_recreated_through_its_parent() {
        let (temp, root, quick) = fixture();
        let parent = Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        // New note in the folder, recycle-bin restore into it, and a delayed
        // paste all admit the deleted folder's path before creating it.
        let delayed = admit_directory_in(&quick.account, quick.root()).unwrap();
        {
            let _operation = admit_directory_in(&quick.account, &quick.root().join("new"))
                .unwrap()
                .enter()
                .unwrap();
            create_folders_in_operation(|made| Ok(made.create_dir_all(&quick.root().join("new"))?))
                .unwrap();
            fs::write(quick.root().join("new/note.md"), "created").unwrap();
        }
        delayed.enter().unwrap();
        drop(delayed);
        // The folder the app made is the child's folder now, not a replacement.
        let reopened = Authority::open_in(&quick.account, quick.root()).unwrap();
        assert_eq!(reopened.root(), parent.root());
        reopened.operation().unwrap();
        admit_directory_in(&quick.account, &quick.root().join("new"))
            .unwrap()
            .enter()
            .unwrap();
        assert!(quick.admit().is_err(), "deleted folder's handle entered");
        // The re-created child keeps its own fence against a later swap.
        replace(&quick);
        assert_eq!(
            replaced_root(&Authority::open_in(&quick.account, quick.root()).unwrap_err())
                .as_deref(),
            Some(quick.root())
        );
    }

    #[test]
    fn deleted_child_replaced_outside_the_app_still_requires_retry() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        // Admitting without creating the folder re-establishes nothing.
        drop(admit_directory_in(&quick.account, quick.root()).unwrap());
        fs::create_dir(quick.root()).unwrap();
        fs::write(quick.root().join("note.md"), "same base").unwrap();
        let error = admit_directory_in(&quick.account, quick.root()).unwrap_err();
        assert_eq!(replaced_root(&error).as_deref(), Some(quick.root()));
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
        admit_directory_in(&quick.account, quick.root())
            .unwrap()
            .enter()
            .unwrap();
    }

    fn assert_replaced(quick: &Authority) {
        let error = admit_directory_in(&quick.account, quick.root()).unwrap_err();
        assert_eq!(replaced_root(&error).as_deref(), Some(quick.root()));
    }

    #[test]
    fn lease_dropped_without_enter_does_not_adopt_an_outside_folder() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        let lease = admit_directory_in(&quick.account, quick.root()).unwrap();
        // Another program puts a folder at the deleted child's path while the
        // admitted operation still waits; the operation never writes.
        fs::create_dir(quick.root()).unwrap();
        fs::write(quick.root().join("note.md"), "same base").unwrap();
        drop(lease);
        assert_replaced(&quick);
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
        admit_directory_in(&quick.account, quick.root())
            .unwrap()
            .enter()
            .unwrap();
    }

    #[test]
    fn entered_operation_does_not_adopt_a_folder_it_did_not_create() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        let lease = admit_directory_in(&quick.account, quick.root()).unwrap();
        {
            let _operation = lease.enter().unwrap();
            // The folder reappears outside the app before the create step,
            // which then finds it already present.
            fs::create_dir(quick.root()).unwrap();
            create_folders_in_operation(|made| Ok(made.create_dir_all(quick.root())?)).unwrap();
        }
        drop(lease);
        assert_replaced(&quick);
    }

    #[test]
    fn folder_made_between_the_check_and_the_create_is_not_adopted() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        let lease = admit_directory_in(&quick.account, quick.root()).unwrap();
        {
            let _operation = lease.enter().unwrap();
            create_folders_in_operation(|made| {
                // The folder is still absent when the create step starts;
                // another program makes it just before the app's own create,
                // which then finds it present. The note is still created.
                assert!(quick.root_absent().unwrap());
                fs::create_dir(quick.root()).unwrap();
                assert!(!made.create_dir(quick.root())?);
                fs::write(quick.root().join("note.md"), "created")?;
                Ok(())
            })
            .unwrap();
        }
        drop(lease);
        assert_eq!(read::<Binding>(&quick.binding_path).unwrap(), quick.binding);
        assert_replaced(&quick);
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
        admit_directory_in(&quick.account, quick.root())
            .unwrap()
            .enter()
            .unwrap();
    }

    #[test]
    fn folder_replaced_after_the_create_is_not_adopted() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        let lease = admit_directory_in(&quick.account, quick.root()).unwrap();
        {
            let _operation = lease.enter().unwrap();
            create_folders_in_operation(|made| {
                // The app's own create succeeds. Sync then replaces that
                // folder at the same path before the re-register step reads
                // anything; the create handles are already closed.
                assert!(made.create_dir(quick.root())?);
                fs::rename(quick.root(), temp.path().join("created-child"))?;
                fs::create_dir(quick.root())?;
                fs::write(quick.root().join("note.md"), "same base")?;
                Ok(())
            })
            .unwrap();
        }
        drop(lease);
        assert_eq!(read::<Binding>(&quick.binding_path).unwrap(), quick.binding);
        assert_replaced(&quick);
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
        admit_directory_in(&quick.account, quick.root())
            .unwrap()
            .enter()
            .unwrap();
    }

    #[test]
    fn create_step_without_an_entered_operation_adopts_nothing() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        let lease = admit_directory_in(&quick.account, quick.root()).unwrap();
        create_folders_in_operation(|made| Ok(made.create_dir_all(quick.root())?)).unwrap();
        drop(lease);
        assert_replaced(&quick);
    }

    #[test]
    fn refused_adoption_leaves_the_record_for_retry() {
        let (temp, root, quick) = fixture();
        Authority::open_in(&quick.account, &root).unwrap();
        fs::rename(quick.root(), temp.path().join("deleted-child")).unwrap();
        let lease = admit_directory_in(&quick.account, quick.root()).unwrap();
        // A second admitted lease on the child's writers makes Retry refuse.
        let busy = file(&quick.directory.join("writers.lock"), false).unwrap();
        busy.try_lock_shared().unwrap();
        {
            let _operation = lease.enter().unwrap();
            create_folders_in_operation(|made| Ok(made.create_dir_all(quick.root())?)).unwrap();
        }
        drop((lease, busy));
        assert_eq!(read::<Binding>(&quick.binding_path).unwrap(), quick.binding);
        assert_replaced(&quick);
        Authority::rebind_in(&quick.account, quick.root()).unwrap();
    }

    #[test]
    fn registration_preserves_an_absent_scopes_schema_two_durable_reference() {
        let (_temp, root, quick) = fixture();
        // Schema-2 clients can issue this reference without recognizing any
        // newer eligibility marker, even after another client promotes the root.
        let reference = DurableBinding {
            account: quick.account.clone(),
            binding: quick.binding.clone(),
        };
        fs::write(
            quick.directory.join("retirable"),
            serde_json::to_vec(&serde_json::json!({ "parent": identity(&root).unwrap() })).unwrap(),
        )
        .unwrap();
        replace(&quick);
        fs::remove_dir_all(quick.root()).unwrap();
        let unrelated = root.with_extension("unrelated");
        fs::create_dir(&unrelated).unwrap();
        Authority::open_in(&quick.account, &unrelated).unwrap();
        reference.admit_without_root().unwrap();
        fs::create_dir(quick.root()).unwrap();
        assert!(
            replaced_root(&Authority::open_in(&quick.account, quick.root()).unwrap_err()).is_some()
        );
    }
}
