//! Explicit managed bootstrap from a package-pinned runtime. Inventory/Settings reads
//! never call this module's Connect entry. No fallback to PATH or another daemon.
use crate::{
    daemon::{self, DaemonIdentity, Preparation},
    lifecycle::{Lifecycle, Systemd, UserServices},
    private,
};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(crate) const BINARY_SHA: &str =
    "d72663e4f9efe0b8de5e1dacb13c1c8decc82e76623cf2fa47fd306f3e1d3a3e";
fn verify_runtime(path: &Path) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.mode() & 0o111 != 0
            && metadata.mode() & 0o022 == 0
            && (metadata.uid() == 0 || metadata.uid() == rustix::process::geteuid().as_raw())
            && metadata.len() <= 100_000_000,
        "unsafe packaged Sync runtime"
    );
    let mut digest = Sha256::new();
    let mut block = [0u8; 8192];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        digest.update(&block[..n]);
    }
    ensure!(
        format!("{:x}", digest.finalize()) == BINARY_SHA,
        "packaged Sync runtime digest differs"
    );
    Ok(())
}

const PARTIAL_RUNTIME_NAME: &str = "syncthing.partial";

/// Publish `state/syncthing` only after the partial copy verifies. A later setup
/// reuses that file when `connection.json` is still missing, and refuses a
/// corrupted or foreign file without replacing it.
fn stage_managed_runtime(
    state: &Path,
    packaged: &Path,
    verify: impl Fn(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let runtime = state.join("syncthing");
    let partial = state.join(PARTIAL_RUNTIME_NAME);
    match fs::symlink_metadata(&runtime) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(metadata) => {
            ensure!(metadata.is_file(), "existing managed Sync runtime refused");
            verify(&runtime).context("existing managed Sync runtime refused")?;
            discard_partial_runtime(&partial)?;
            return Ok(runtime);
        }
    }
    discard_partial_runtime(&partial)?;
    copy_managed_runtime(packaged, &partial)?;
    if let Err(error) = verify(&partial) {
        match fs::remove_file(&partial) {
            Ok(()) => {}
            Err(remove_error) if remove_error.kind() == std::io::ErrorKind::NotFound => {}
            Err(remove_error) => return Err(remove_error).context(error),
        }
        return Err(error);
    }
    fs::rename(&partial, &runtime)?;
    fs::File::open(state)?.sync_all()?;
    verify(&runtime).context("published managed Sync runtime refused")?;
    Ok(runtime)
}

fn discard_partial_runtime(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "partial Sync runtime is not a regular file"
            );
            ensure!(
                metadata.uid() == rustix::process::geteuid().as_raw(),
                "partial Sync runtime owner refused"
            );
            fs::remove_file(path)?;
            Ok(())
        }
    }
}

fn copy_managed_runtime(from: &Path, to: &Path) -> Result<()> {
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(from)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .custom_flags(libc::O_NOFOLLOW)
        .open(to)?;
    let copied = std::io::copy(
        &mut std::io::Read::by_ref(&mut input).take(100_000_001),
        &mut output,
    )?;
    ensure!(copied <= 100_000_000, "packaged runtime size changed");
    output.flush()?;
    output.sync_all()?;
    Ok(())
}

fn prepare_runtime_receipt(
    state: &Path,
    packaged: &Path,
    verify: impl Fn(&Path) -> Result<()>,
) -> Result<Preparation> {
    let runtime = stage_managed_runtime(state, packaged, verify)?;
    let rest = TcpListener::bind("127.0.0.1:0")?;
    let lan = TcpListener::bind("0.0.0.0:0")?;
    let request = Preparation {
        executable: runtime,
        rest_address: rest.local_addr()?,
        listen_address: lan.local_addr()?,
    };
    private::write(
        &state.join("connection.json"),
        &serde_json::to_vec(&request)?,
    )?;
    Ok(request)
}
/// Conventional AppDir binary location, resolved from the running application,
/// never from PATH, HOME, a remote invitation, or caller-supplied executable.
pub fn packaged_runtime() -> Result<PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let bin = executable
        .parent()
        .context("application directory unavailable")?;
    let path = bin.join("../lib/okilum/syncthing/syncthing");
    verify_runtime(&path)?;
    Ok(path)
}
fn no_external(configs: &[PathBuf], owned: &Path) -> Result<()> {
    ensure!(
        configs.iter().all(|p| p == owned),
        "existing Sync configuration requires explicit connection selection"
    );
    let external: Vec<_> = configs
        .iter()
        .filter(|p| p.as_path() != owned)
        .cloned()
        .collect();
    let inventory = daemon::discover(&external);
    inventory.folders()?;
    ensure!(
        inventory
            .candidates
            .iter()
            .all(|c| c.identity.config_file == owned),
        "another Syncthing instance is already available"
    );
    Ok(())
}
const REFUSED_RUNTIME: &str = "existing managed Sync runtime refused";
const FOREIGN_RUNTIME: &str = "foreign managed Sync runtime refused";

enum RuntimeUpdate {
    Current,
    Repin,
    Replace,
}

fn hash_nofollow(path: &Path) -> Result<String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut digest = Sha256::new();
    let mut block = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(
            total <= 100_000_000,
            "{REFUSED_RUNTIME}",
            REFUSED_RUNTIME = REFUSED_RUNTIME
        );
        digest.update(&block[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn installed_runtime(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(REFUSED_RUNTIME)?;
    ensure!(
        metadata.file_type().is_file()
            && metadata.mode() & 0o111 != 0
            && metadata.mode() & 0o022 == 0
            && (metadata.uid() == 0 || metadata.uid() == rustix::process::geteuid().as_raw())
            && metadata.len() <= 100_000_000,
        "{REFUSED_RUNTIME}",
        REFUSED_RUNTIME = REFUSED_RUNTIME
    );
    Ok(())
}

struct RuntimePlan {
    update: RuntimeUpdate,
    package_hash: String,
    identity: DaemonIdentity,
    connection: Vec<u8>,
    config: Vec<u8>,
    certificate: Vec<u8>,
    key: Vec<u8>,
}

/// Decide whether the enrolled executable may be replaced. A symlink, a file
/// that fails the ownership checks, or bytes that match neither the saved pin
/// nor the verified package are refused with no writes.
fn plan_runtime_update(
    state: &Path,
    packaged: &Path,
    verify: &impl Fn(&Path) -> Result<()>,
) -> Result<RuntimePlan> {
    let runtime = state.join("syncthing");
    installed_runtime(&runtime)?;
    let current = hash_nofollow(&runtime)?;
    verify(packaged).context("packaged Sync runtime refused")?;
    let package_hash = hash_nofollow(packaged)?;
    let pin = daemon::managed_binary_pin(&state.join("prepared"))?;
    ensure!(pin.executable == runtime, "managed runtime path changed");
    let connection = private::read(&state.join("connection.json"))?;
    let saved: Preparation = serde_json::from_slice(&connection)?;
    ensure!(saved.executable == runtime, "managed runtime path changed");
    let home = state.join("prepared/syncthing");
    let config = private::read(&home.join("config.xml"))?;
    let certificate = private::read(&home.join("cert.pem"))?;
    let key = private::read(&home.join("key.pem"))?;
    let update = if current == package_hash && pin.binary_hash == package_hash {
        RuntimeUpdate::Current
    } else if current != pin.binary_hash && current != package_hash {
        anyhow::bail!("{}", FOREIGN_RUNTIME);
    } else if current == package_hash {
        RuntimeUpdate::Repin
    } else {
        RuntimeUpdate::Replace
    };
    Ok(RuntimePlan {
        update,
        package_hash,
        identity: pin.identity,
        connection,
        config,
        certificate,
        key,
    })
}

fn publish_runtime_update(
    state: &Path,
    packaged: &Path,
    verify: &impl Fn(&Path) -> Result<()>,
    plan: &RuntimePlan,
) -> Result<()> {
    let runtime = state.join("syncthing");
    if matches!(plan.update, RuntimeUpdate::Replace) {
        let partial = state.join(PARTIAL_RUNTIME_NAME);
        discard_partial_runtime(&partial)?;
        copy_managed_runtime(packaged, &partial)?;
        if let Err(error) = verify(&partial) {
            match fs::remove_file(&partial) {
                Ok(()) => {}
                Err(remove_error) if remove_error.kind() == std::io::ErrorKind::NotFound => {}
                Err(remove_error) => return Err(remove_error).context(error),
            }
            return Err(error);
        }
        ensure!(
            hash_nofollow(&partial)? == plan.package_hash,
            "staged Sync runtime digest differs"
        );
        fs::rename(&partial, &runtime)?;
        fs::File::open(state)?.sync_all()?;
        verify(&runtime).context("published managed Sync runtime refused")?;
        ensure!(
            hash_nofollow(&runtime)? == plan.package_hash,
            "published managed Sync runtime refused"
        );
    }
    daemon::repin_managed_binary(&state.join("prepared"), &plan.package_hash)?;
    let home = state.join("prepared/syncthing");
    ensure!(
        private::read(&state.join("connection.json"))? == plan.connection,
        "managed connection.json changed"
    );
    ensure!(
        private::read(&home.join("config.xml"))? == plan.config,
        "managed config.xml changed"
    );
    ensure!(
        private::read(&home.join("cert.pem"))? == plan.certificate,
        "managed certificate changed"
    );
    ensure!(
        private::read(&home.join("key.pem"))? == plan.key,
        "managed key changed"
    );
    Ok(())
}

/// Update an enrolled managed runtime and its launcher. Inventory occupancy and
/// REST readiness are not inputs: the saved pin, not a live daemon, proves
/// which executable may be replaced. `connection.json`, certificates, and
/// `config.xml` are not rewritten.
#[allow(
    clippy::too_many_arguments,
    reason = "package, verification, readiness and service adapters for isolated native verification"
)]
fn reconcile_with<S: UserServices>(
    state: &Path,
    units: &Path,
    check: impl Fn() -> Result<()>,
    package: impl Fn() -> Result<PathBuf>,
    verify: impl Fn(&Path) -> Result<()>,
    services: S,
    launcher: Option<PathBuf>,
    mut ready: impl FnMut(&DaemonIdentity) -> Result<()>,
) -> Result<()> {
    ensure!(
        state.is_absolute() && units.is_absolute(),
        "absolute managed paths required"
    );
    check()?;
    let _lock = private::lock(state)?;
    let packaged = package()?;
    let plan = plan_runtime_update(state, &packaged, &verify)?;
    check()?;
    let lifecycle = match launcher {
        Some(path) => {
            Lifecycle::new(state.join("service"), units.to_owned(), services).with_launcher(path)
        }
        None => Lifecycle::new(state.join("service"), units.to_owned(), services),
    };
    let enabled = lifecycle.desired_enabled()?;
    if !matches!(plan.update, RuntimeUpdate::Current) {
        if enabled {
            lifecycle.stop_owned()?;
        }
        if let Err(error) = publish_runtime_update(state, &packaged, &verify, &plan) {
            if enabled {
                let _ = lifecycle.reconcile();
            }
            return Err(error);
        }
    }
    check()?;
    lifecycle.reconcile()?;
    if enabled {
        wait_for_rest(&check, || ready(&plan.identity))?;
        check()?;
    }
    Ok(())
}

/// Explicit consent for an already enrolled managed identity. Safe to call when
/// the daemon is down or other Syncthing configs are visible.
pub fn reconcile(
    confirmed: bool,
    state: &Path,
    units: &Path,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    ensure!(
        confirmed && okilum_sync::NetworkAccess::current().allowed(),
        "explicit Sync consent required"
    );
    ensure!(
        state.is_absolute() && units.is_absolute(),
        "absolute managed paths required"
    );
    ensure!(
        cfg!(target_arch = "x86_64"),
        "packaged Linux Sync architecture unavailable"
    );
    reconcile_with(
        state,
        units,
        check,
        packaged_runtime,
        verify_runtime,
        Systemd,
        None,
        |identity| {
            identity.connect()?.config()?;
            Ok(())
        },
    )
}

/// Explicit user consent only. Retains preparation identity/ports on retry.
/// Returns a configuration only after the existing authenticated REST boundary
/// verifies the saved device and supported version. Never auto-selects an external home.
pub fn connect(
    confirmed: bool,
    state: &Path,
    units: &Path,
    configs: &[PathBuf],
    check: impl Fn() -> Result<()>,
) -> Result<DaemonIdentity> {
    connect_with(
        confirmed,
        state,
        units,
        configs,
        check,
        packaged_runtime,
        Systemd,
        None,
    )
}
/// Inject package/service boundaries for isolated fixtures. Consent, inventory,
/// pinned binary, preparation and the production launch path remain identical.
#[doc(hidden)]
#[allow(
    clippy::too_many_arguments,
    reason = "explicit package, cancellation and service adapters for isolated native verification"
)]
pub fn connect_with<S: UserServices>(
    confirmed: bool,
    state: &Path,
    units: &Path,
    configs: &[PathBuf],
    check: impl Fn() -> Result<()>,
    package: impl Fn() -> Result<PathBuf>,
    services: S,
    launcher: Option<PathBuf>,
) -> Result<DaemonIdentity> {
    ensure!(
        state.is_absolute() && units.is_absolute(),
        "absolute managed paths required"
    );
    ensure!(
        confirmed && okilum_sync::NetworkAccess::current().allowed(),
        "explicit Sync consent required"
    );
    ensure!(
        cfg!(target_arch = "x86_64"),
        "packaged Linux Sync architecture unavailable"
    );
    check()?;
    let owned_config = state.join("prepared/syncthing/config.xml");
    no_external(configs, &owned_config)?;
    let _lock = private::lock(state)?;
    let selection = state.join("connection.json");
    let request: Preparation = if selection.try_exists()? {
        serde_json::from_slice(&private::read(&selection)?)?
    } else {
        ensure!(
            !state.join("prepared").try_exists()?,
            "partial Sync preparation requires recovery"
        );
        let packaged = package()?;
        prepare_runtime_receipt(state, &packaged, verify_runtime)?
    };
    ensure!(
        request.executable == state.join("syncthing"),
        "managed runtime path changed"
    );
    verify_runtime(&request.executable)?;
    check()?;
    let (instance, identity) = daemon::prepare_lan(&state.join("prepared"), &request)?;
    identity.verify_local()?;
    // Repeat complete discovery immediately before acquiring lifecycle authority.
    let fresh = crate::direct::configuration_paths()?;
    no_external(&fresh, &owned_config)?;
    ensure!(
        okilum_sync::NetworkAccess::current().allowed(),
        "Sync is disabled"
    );
    check()?;
    let lifecycle = Lifecycle::new(state.join("service"), units.to_owned(), services);
    let lifecycle = match launcher {
        Some(path) => lifecycle.with_launcher(path),
        None => lifecycle,
    };
    lifecycle.enable(instance)?;
    wait_for_rest(&check, || {
        identity.connect()?;
        // REST can answer before the owned launcher finishes its authenticated
        // startup readback and releases its configuration gate. Retry only that
        // bounded contention, never a held vault or incompatible identity.
        crate::network_policy::reconcile(&state.join("prepared"), &identity, None)?;
        Ok(())
    })?;
    check()?;
    Ok(identity)
}

// systemd start confirms process launch, not authenticated REST readiness.
// Only a transport startup failure is retryable; identity/version failures stay errors.
fn wait_for_rest(
    check: impl Fn() -> Result<()>,
    mut connect: impl FnMut() -> Result<()>,
) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        check()?;
        match connect() {
            Ok(()) => return Ok(()),
            Err(error)
                if error.chain().any(|e| {
                    e.to_string() == "Syncthing REST unavailable"
                        || matches!(
                            e.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        )
                }) && std::time::Instant::now() < deadline => {}
            Err(error) => {
                return Err(error.context(
                    "Sync setup could not verify the bundled connection; refresh to retry",
                ))
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sync_2419_managed_startup_retries_rest_readiness_but_not_incompatible_identity() -> Result<()>
    {
        let mut attempts = 0;
        wait_for_rest(
            || Ok(()),
            || {
                attempts += 1;
                if attempts < 3 {
                    anyhow::bail!("Syncthing REST unavailable");
                }
                Ok(())
            },
        )?;
        assert_eq!(attempts, 3, "startup waited for actual REST readiness");
        attempts = 0;
        wait_for_rest(
            || Ok(()),
            || {
                attempts += 1;
                if attempts == 1 {
                    return Err(std::fs::TryLockError::WouldBlock.into());
                }
                Ok(())
            },
        )?;
        assert_eq!(
            attempts, 2,
            "REST-ready startup still waits for launch admission"
        );
        attempts = 0;
        let error = wait_for_rest(
            || Ok(()),
            || {
                attempts += 1;
                anyhow::bail!("unsupported Syncthing version")
            },
        )
        .unwrap_err();
        assert_eq!(
            attempts, 1,
            "positive control: incompatible identity must not retry"
        );
        assert!(format!("{error:#}").contains("unsupported Syncthing version"));
        let called = std::cell::Cell::new(false);
        assert!(wait_for_rest(
            || anyhow::bail!("Sync is disabled"),
            || {
                called.set(true);
                Ok(())
            }
        )
        .is_err());
        assert!(!called.get(), "revocation precedes another REST request");
        Ok(())
    }
    #[test]
    fn explicit_scope_rejects_other_configuration_before_discovery() {
        let owned = Path::new("/private/managed/config.xml");
        let external = vec![PathBuf::from("/external/config.xml")];
        let error = no_external(&external, owned).unwrap_err();
        assert!(error.to_string().contains("explicit connection selection"));
    }
    #[test]
    fn no_consent_or_revoked_access_never_creates_state() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("not-created");
        let units = root.path().join("not-registered");
        assert!(connect(false, &state, &units, &[], || Ok(())).is_err());
        assert!(!state.exists() && !units.exists());
        Ok(())
    }

    fn executable_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o500)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }

    fn accepts_bytes(expected: &'static [u8]) -> impl Fn(&Path) -> Result<()> {
        move |path| {
            ensure!(fs::read(path)? == expected, "digest differs");
            Ok(())
        }
    }

    #[test]
    fn issue3321_partial_temp_is_removed_without_poisoning_the_target() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("managed");
        fs::create_dir(&state)?;
        let packaged = root.path().join("packaged");
        executable_bytes(&packaged, b"verified-runtime")?;
        let partial = state.join(PARTIAL_RUNTIME_NAME);
        fs::write(&partial, b"interrupted-copy")?;
        let target = state.join("syncthing");
        prepare_runtime_receipt(&state, &packaged, accepts_bytes(b"verified-runtime"))?;
        assert_eq!(fs::read(&target)?, b"verified-runtime");
        assert!(
            !partial.exists(),
            "an interrupted partial copy must not remain beside the published runtime"
        );
        assert!(state.join("connection.json").is_file());
        let rejected = root.path().join("rejected");
        fs::create_dir(&rejected)?;
        let rejected_package = root.path().join("rejected-package");
        executable_bytes(&rejected_package, b"not-published")?;
        let error = prepare_runtime_receipt(&rejected, &rejected_package, |_| {
            anyhow::bail!("digest differs")
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("digest differs"),
            "rejected copy must surface the verification failure"
        );
        assert!(
            !rejected.join("syncthing").exists(),
            "failed verification must not leave a published runtime"
        );
        assert!(
            !rejected.join(PARTIAL_RUNTIME_NAME).exists(),
            "failed verification must remove the partial copy"
        );
        assert!(!rejected.join("connection.json").exists());
        Ok(())
    }

    #[test]
    fn issue3321_verified_runtime_resumes_when_receipt_is_missing() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir()?;
        let state = root.path().join("managed");
        fs::create_dir(&state)?;
        let target = state.join("syncthing");
        executable_bytes(&target, b"verified-runtime")?;
        let inode = fs::metadata(&target)?.ino();
        let request = prepare_runtime_receipt(
            &state,
            &root.path().join("absent-package"),
            accepts_bytes(b"verified-runtime"),
        )?;
        assert_eq!(request.executable, target);
        assert_eq!(
            fs::metadata(&target)?.ino(),
            inode,
            "resume must keep the already published runtime"
        );
        assert_eq!(fs::read(&target)?, b"verified-runtime");
        let saved: Preparation = serde_json::from_slice(&fs::read(state.join("connection.json"))?)?;
        assert_eq!(saved, request);
        Ok(())
    }

    #[test]
    fn issue3321_foreign_runtime_is_refused_without_replacement() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("managed");
        fs::create_dir(&state)?;
        let target = state.join("syncthing");
        executable_bytes(&target, b"foreign-runtime")?;
        let packaged = root.path().join("packaged");
        executable_bytes(&packaged, b"verified-runtime")?;
        let error = prepare_runtime_receipt(&state, &packaged, accepts_bytes(b"verified-runtime"))
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("existing managed Sync runtime refused"),
            "foreign runtime must fail closed, got {message}"
        );
        assert_eq!(fs::read(&target)?, b"foreign-runtime");
        assert!(!state.join("connection.json").exists());
        assert!(!state.join(PARTIAL_RUNTIME_NAME).exists());
        let linked = root.path().join("linked");
        fs::create_dir(&linked)?;
        std::os::unix::fs::symlink(&packaged, linked.join("syncthing"))?;
        let link_error =
            prepare_runtime_receipt(&linked, &packaged, accepts_bytes(b"verified-runtime"))
                .unwrap_err();
        let link_message = format!("{link_error:#}");
        assert!(
            link_message.contains("existing managed Sync runtime refused"),
            "a symlinked runtime must fail closed, got {link_message}"
        );
        assert!(fs::symlink_metadata(linked.join("syncthing"))?
            .file_type()
            .is_symlink());
        assert!(!linked.join("connection.json").exists());
        Ok(())
    }

    use crate::lifecycle::{Lifecycle, ManagedInstance, UserServices};
    use std::cell::{Cell, RefCell};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    #[derive(Default)]
    struct FakeServices {
        active: Cell<bool>,
        registered: Cell<bool>,
        calls: RefCell<Vec<String>>,
    }
    impl UserServices for &FakeServices {
        fn verify_definition(&self, _: &str, _: &Path) -> Result<()> {
            Ok(())
        }
        fn verify_stopped(&self, _: &str) -> Result<()> {
            ensure!(
                !self.active.get() && !self.registered.get(),
                "still running or registered"
            );
            Ok(())
        }
        fn reload(&self) -> Result<()> {
            self.calls.borrow_mut().push("reload".into());
            Ok(())
        }
        fn enable_start(&self, name: &str) -> Result<()> {
            self.calls.borrow_mut().push(format!("start:{name}"));
            self.registered.set(true);
            self.active.set(true);
            Ok(())
        }
        fn disable_stop(&self, name: &str) -> Result<()> {
            self.calls.borrow_mut().push(format!("stop:{name}"));
            self.registered.set(false);
            self.active.set(false);
            Ok(())
        }
    }

    struct Enrolled {
        state: PathBuf,
        units: PathBuf,
        connection: Vec<u8>,
        config: Vec<u8>,
        certificate: Vec<u8>,
        key: Vec<u8>,
        device_id: String,
    }

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn private_dir(path: &Path) -> Result<()> {
        fs::DirBuilder::new().mode(0o700).create(path)?;
        Ok(())
    }

    fn enroll(root: &Path, runtime_bytes: &[u8]) -> Result<Enrolled> {
        enroll_at(root, runtime_bytes, "127.0.0.1:9".parse()?)
    }

    fn enroll_at(
        root: &Path,
        runtime_bytes: &[u8],
        rest_address: std::net::SocketAddr,
    ) -> Result<Enrolled> {
        let state = root.join("managed");
        let home = state.join("prepared/syncthing");
        let units = root.join("units");
        private_dir(&state)?;
        private_dir(&state.join("prepared"))?;
        private_dir(&home)?;
        private_dir(&units)?;
        let runtime = state.join("syncthing");
        executable_bytes(&runtime, runtime_bytes)?;
        let config_bytes = format!(
            r#"<configuration><gui tls="false"><address>{rest_address}</address><apikey>fixture-key</apikey></gui></configuration>"#
        )
        .into_bytes();
        let certificate = b"cert-material";
        let key = b"key-material";
        private::write(&home.join("config.xml"), &config_bytes)?;
        private::write(&home.join("cert.pem"), certificate)?;
        private::write(&home.join("key.pem"), key)?;
        let config = home.join("config.xml").canonicalize()?;
        let home = home.canonicalize()?;
        let device_id = ["AAAAAAA"; 8].join("-");
        let request = Preparation {
            executable: runtime.clone(),
            rest_address,
            listen_address: "127.0.0.1:10".parse()?,
        };
        let connection = serde_json::to_vec(&request)?;
        private::write(&state.join("connection.json"), &connection)?;
        let identity = daemon::DaemonIdentity {
            config_file: config,
            device_id: device_id.clone(),
            certificate_hash: digest(certificate),
        };
        private::write(
            &state.join("prepared/prepared.json"),
            &serde_json::to_vec(&serde_json::json!({
                "request": request,
                "binary_version": "v2.1.6",
                "binary_hash": digest(runtime_bytes),
                "identity": identity,
            }))?,
        )?;
        let services = FakeServices::default();
        Lifecycle::new(state.join("service"), units.clone(), &services)
            .with_launcher(PathBuf::from("/bin/true").canonicalize()?)
            .enable(ManagedInstance {
                home,
                executable: runtime,
            })?;
        Ok(Enrolled {
            state,
            units,
            connection,
            config: config_bytes,
            certificate: certificate.to_vec(),
            key: key.to_vec(),
            device_id,
        })
    }

    fn preserved(enrolled: &Enrolled) -> Result<()> {
        let home = enrolled.state.join("prepared/syncthing");
        assert_eq!(
            private::read(&enrolled.state.join("connection.json"))?,
            enrolled.connection
        );
        assert_eq!(private::read(&home.join("config.xml"))?, enrolled.config);
        assert_eq!(private::read(&home.join("cert.pem"))?, enrolled.certificate);
        assert_eq!(private::read(&home.join("key.pem"))?, enrolled.key);
        let receipt: serde_json::Value = serde_json::from_slice(&private::read(
            &enrolled.state.join("prepared/prepared.json"),
        )?)?;
        assert_eq!(receipt["identity"]["device_id"], enrolled.device_id);
        Ok(())
    }

    #[test]
    fn issue3323_reconcile_without_consent_leaves_the_marker_untouched() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("managed");
        private_dir(&state)?;
        let marker = state.join("connection.json");
        fs::write(&marker, b"keep")?;
        let error = reconcile(false, &state, &root.path().join("units"), || Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("explicit Sync consent required"));
        assert_eq!(fs::read(&marker)?, b"keep");
        Ok(())
    }

    #[test]
    fn issue3323_hash_changed_runtime_keeps_identity_and_updates_the_launcher() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let enrolled = enroll(&root, b"previous-runtime")?;
        let packaged = root.join("packaged-new");
        executable_bytes(&packaged, b"next-runtime")?;
        let launcher = PathBuf::from("/bin/false").canonicalize()?;
        let services = FakeServices::default();
        let stops = |services: &FakeServices| {
            services
                .calls
                .borrow()
                .iter()
                .filter(|call| call.starts_with("stop:"))
                .count()
        };
        reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher.clone()),
            |_| Ok(()),
        )?;
        assert_eq!(fs::read(enrolled.state.join("syncthing"))?, b"next-runtime");
        preserved(&enrolled)?;
        let receipt: serde_json::Value = serde_json::from_slice(&private::read(
            &enrolled.state.join("prepared/prepared.json"),
        )?)?;
        assert_eq!(receipt["binary_hash"], digest(b"next-runtime"));
        assert_eq!(
            receipt["identity"]["certificate_hash"],
            digest(b"cert-material")
        );
        let journal: serde_json::Value =
            serde_json::from_slice(&fs::read(enrolled.state.join("service/lifecycle.json"))?)?;
        let helper = journal["launch"]["helper"].as_str().unwrap();
        assert_eq!(
            journal["launch"]["helper_hash"],
            crate::managed_launch::digest(&launcher)?
        );
        assert_ne!(helper, "/bin/true");
        assert!(
            services.active.get(),
            "owned service restarts on the new runtime"
        );
        let stopped = stops(&services);
        assert!(
            stopped >= 1,
            "the owned unit is stopped before the new bytes run"
        );
        reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher),
            |_| Ok(()),
        )?;
        assert_eq!(
            stops(&services),
            stopped,
            "a current runtime is not restarted"
        );
        assert_eq!(fs::read(enrolled.state.join("syncthing"))?, b"next-runtime");
        preserved(&enrolled)?;
        Ok(())
    }

    #[test]
    fn issue3323_symlink_and_foreign_runtime_are_not_replaced() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let enrolled = enroll(&root, b"previous-runtime")?;
        let runtime = enrolled.state.join("syncthing");
        let packaged = root.join("packaged-new");
        executable_bytes(&packaged, b"next-runtime")?;
        fs::remove_file(&runtime)?;
        std::os::unix::fs::symlink(&packaged, &runtime)?;
        let services = FakeServices::default();
        let launcher = PathBuf::from("/bin/false").canonicalize()?;
        let link_error = reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher.clone()),
            |_| Ok(()),
        )
        .unwrap_err();
        let link_message = format!("{link_error:#}");
        assert!(
            link_message.contains("existing managed Sync runtime refused"),
            "symlink must fail closed, got {link_message}"
        );
        assert!(services.calls.borrow().is_empty());
        assert!(fs::symlink_metadata(&runtime)?.file_type().is_symlink());
        preserved(&enrolled)?;

        fs::remove_file(&runtime)?;
        executable_bytes(&runtime, b"foreign-runtime")?;
        let foreign_error = reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher.clone()),
            |_| Ok(()),
        )
        .unwrap_err();
        let foreign_message = format!("{foreign_error:#}");
        assert!(
            foreign_message.contains("foreign managed Sync runtime refused"),
            "foreign bytes must fail closed, got {foreign_message}"
        );
        assert_eq!(fs::read(&runtime)?, b"foreign-runtime");
        assert!(services.calls.borrow().is_empty());
        preserved(&enrolled)?;

        fs::remove_file(&runtime)?;
        executable_bytes(&runtime, b"previous-runtime")?;
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o775))?;
        let mode_error = reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher),
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(
            format!("{mode_error:#}").contains("existing managed Sync runtime refused"),
            "a group-writable runtime must fail closed"
        );
        assert_eq!(fs::read(&runtime)?, b"previous-runtime");
        assert!(services.calls.borrow().is_empty());
        preserved(&enrolled)?;
        Ok(())
    }

    struct RestFixture {
        address: std::net::SocketAddr,
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        server: Option<std::thread::JoinHandle<()>>,
    }
    impl RestFixture {
        fn start(device_id: &str, api_key: &str, version: &str) -> Result<Self> {
            use std::io::{BufRead, BufReader};
            use std::sync::{
                atomic::{AtomicBool, AtomicUsize, Ordering},
                Arc,
            };
            let listener = TcpListener::bind("127.0.0.1:0")?;
            let address = listener.local_addr()?;
            listener.set_nonblocking(true)?;
            let hits = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let hits_bg = hits.clone();
            let stop_bg = stop.clone();
            let device_id = device_id.to_owned();
            let api_key = api_key.to_owned();
            let version = version.to_owned();
            let server = std::thread::spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while !stop_bg.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                    let (mut stream, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("fixture accept failed: {error}"),
                    };
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let request = line.trim().to_string();
                    let mut authenticated = false;
                    loop {
                        line.clear();
                        assert!(reader.read_line(&mut line).unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            if name.eq_ignore_ascii_case("x-api-key") {
                                authenticated = value.trim() == api_key;
                            }
                        }
                    }
                    assert!(authenticated, "REST request omitted authentication");
                    hits_bg.fetch_add(1, Ordering::SeqCst);
                    let payload = match request.as_str() {
                        "GET /rest/system/status HTTP/1.1" => {
                            serde_json::json!({"myID": device_id}).to_string()
                        }
                        "GET /rest/system/version HTTP/1.1" => {
                            serde_json::json!({"version": version}).to_string()
                        }
                        "GET /rest/config HTTP/1.1" => {
                            serde_json::json!({"folders": []}).to_string()
                        }
                        _ => panic!("unexpected REST call: {request}"),
                    };
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                    .unwrap();
                }
            });
            Ok(Self {
                address,
                hits,
                stop,
                server: Some(server),
            })
        }
        fn hits(&self) -> usize {
            self.hits.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    impl Drop for RestFixture {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(server) = self.server.take() {
                let result = server.join();
                if !std::thread::panicking() {
                    result.unwrap();
                }
            }
        }
    }

    #[test]
    fn issue3323_reconcile_waits_for_rest_when_enabled() -> Result<()> {
        let _access = okilum_sync::NetworkAccess::new(true).enter();
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let rest = RestFixture::start(&["AAAAAAA"; 8].join("-"), "fixture-key", "v2.1.6")?;
        let enrolled = enroll_at(&root, b"previous-runtime", rest.address)?;
        let packaged = root.join("packaged-new");
        executable_bytes(&packaged, b"next-runtime")?;
        let launcher = PathBuf::from("/bin/false").canonicalize()?;
        let services = FakeServices::default();
        let mut attempts = 0usize;
        reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher.clone()),
            |identity| {
                assert!(
                    services.active.get(),
                    "REST readiness wait must run after lifecycle.reconcile()"
                );
                attempts += 1;
                if attempts < 3 {
                    anyhow::bail!("Syncthing REST unavailable");
                }
                identity.connect()?.config()?;
                Ok(())
            },
        )?;
        assert_eq!(attempts, 3, "reconcile must retry transient REST startup");
        assert!(
            rest.hits() >= 3,
            "reconcile must verify authenticated REST readiness when enabled"
        );
        preserved(&enrolled)?;

        let mut incompatible_attempts = 0usize;
        let error = reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher.clone()),
            |_| {
                incompatible_attempts += 1;
                anyhow::bail!("unsupported Syncthing version")
            },
        )
        .unwrap_err();
        assert_eq!(
            incompatible_attempts, 1,
            "incompatible REST version must not retry"
        );
        assert!(format!("{error:#}").contains("unsupported Syncthing version"));

        Lifecycle::new(
            enrolled.state.join("service"),
            enrolled.units.clone(),
            &services,
        )
        .disable()?;
        let mut disabled_attempts = 0usize;
        reconcile_with(
            &enrolled.state,
            &enrolled.units,
            || Ok(()),
            || Ok(packaged.clone()),
            accepts_bytes(b"next-runtime"),
            &services,
            Some(launcher),
            |_| {
                disabled_attempts += 1;
                anyhow::bail!("must not wait when disabled")
            },
        )?;
        assert_eq!(
            disabled_attempts, 0,
            "disabled lifecycle must skip REST wait"
        );
        Ok(())
    }
}
