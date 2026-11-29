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
}
