//! Explicit Linux runtime reuse. Discovery and selection never start or stop a daemon.
use super::*;
use anyhow::{ensure, Context as _};
use okilum_sync_controller::daemon::{self, DaemonIdentity, Discovery};

/// Shared by managed installation and uninstall's live-service refusal. This
/// directory is shared with other apps and must never be recursively purged.
pub fn managed_service_directory() -> anyhow::Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .context("user service location unavailable")?;
    ensure!(
        config.is_absolute(),
        "absolute user service location required"
    );
    Ok(config.join("systemd/user"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Availability {
    Selectable,
    /// Saved `config.xml` path no longer matches this device.
    Moved,
    Unavailable,
    Unsupported {
        version: String,
    },
}
#[derive(Clone)]
pub(super) struct Choice {
    pub identity: DaemonIdentity,
    pub folders: usize,
    pub managed: bool,
    pub selected: bool,
    pub network: Option<okilum_sync_controller::network_policy::State>,
    pub availability: Availability,
}
pub(super) struct Runtime {
    pub inventory: Discovery,
    pub configs: Vec<PathBuf>,
    pub choices: Vec<Choice>,
}
/// An explicit Share click on an existing replica opens inspection/consent;
/// it must never try to prepare a second daemon over that replica.
pub(super) fn route_share(operation: Operation, runtime: &Runtime) -> anyhow::Result<Operation> {
    let Operation::Share(path) = &operation else {
        return Ok(operation);
    };
    let canonical = path
        .canonicalize()
        .with_context(|| format!("resolve vault to share {}", path.display()))?;
    let managed_selected = runtime
        .choices
        .iter()
        .any(|choice| choice.selected && choice.managed);
    let marker = canonical.join(".stfolder");
    let marked = match std::fs::symlink_metadata(&marker) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspect Syncthing marker {}", marker.display()))
        }
    };
    let external = runtime.inventory.candidates.iter().any(|candidate| {
        candidate
            .folders
            .iter()
            .any(|(_, folder)| folder == &canonical)
            && !runtime
                .choices
                .iter()
                .any(|choice| choice.managed && choice.identity == candidate.identity)
    });
    if external || marked && !managed_selected {
        return Ok(Operation::Inspect(path.clone()));
    }
    Ok(operation)
}
pub(super) fn state_path(profile: &Path) -> anyhow::Result<PathBuf> {
    // Reader owns the profile and may legitimately create it with mode 0755.
    // Only Sync's child directory must be private; never chmod an existing profile.
    let sync = profile.join("sync");
    ensure_private_sync_directory(&sync)?;
    Ok(sync.join("direct"))
}
fn selection_path(state: &Path) -> anyhow::Result<PathBuf> {
    Ok(state
        .parent()
        .context("Sync state parent unavailable")?
        .join("runtime.json"))
}
fn saved_identity(state: &Path) -> anyhow::Result<Option<DaemonIdentity>> {
    let saved = selection_path(state)?;
    if !saved.try_exists()? {
        return Ok(None);
    }
    ensure!(
        std::fs::symlink_metadata(&saved)?.is_file(),
        "Sync runtime selection replaced"
    );
    Ok(Some(serde_json::from_slice(&std::fs::read(saved)?)?))
}
pub(super) fn inspect(state: &Path, configs: &[PathBuf]) -> anyhow::Result<Runtime> {
    let mut configs = configs.to_vec();
    let managed = state
        .parent()
        .context("Sync state parent unavailable")?
        .join("managed/prepared/syncthing/config.xml");
    if managed.try_exists()? && !configs.contains(&managed) {
        configs.push(managed.clone());
    }
    let inventory = daemon::discover(&configs);
    let selected = saved_identity(state)?;
    let managed_identity = if inventory
        .candidates
        .iter()
        .any(|c| paths_match(&c.identity.config_file, &managed))
    {
        Some(daemon::managed_identity(
            managed.parent().unwrap().parent().unwrap(),
        )?)
    } else {
        None
    };
    let mut choices = inventory
        .candidates
        .iter()
        .map(|c| {
            let availability = if daemon::compatible_external_version(&c.version) {
                Availability::Selectable
            } else {
                Availability::Unsupported {
                    version: c.version.clone(),
                }
            };
            Choice {
                identity: c.identity.clone(),
                folders: c.folders.len(),
                managed: managed_identity.as_ref() == Some(&c.identity),
                selected: false,
                network: None,
                availability,
            }
        })
        .chain(inventory.incompatible.iter().map(|c| Choice {
            identity: c.identity.clone(),
            folders: c.folders.len(),
            managed: paths_match(&c.identity.config_file, &managed),
            selected: false,
            network: None,
            availability: Availability::Unsupported {
                version: c.version.clone(),
            },
        }))
        .collect::<Vec<_>>();
    if inventory
        .unavailable
        .iter()
        .any(|path| paths_match(path, &managed))
        && !choices
            .iter()
            .any(|choice| paths_match(&choice.identity.config_file, &managed))
        && managed_installed(state)?
    {
        choices.push(Choice {
            identity: daemon::managed_prepared_identity(
                managed.parent().unwrap().parent().unwrap(),
            )?,
            folders: 0,
            managed: true,
            selected: false,
            network: None,
            availability: Availability::Unavailable,
        });
    }
    let chosen = if let Some(selected) = selected {
        let selectable = choices.iter().position(|choice| {
            choice.identity == selected && choice.availability == Availability::Selectable
        });
        if let Some(index) = selectable {
            match choices[index].identity.connect() {
                Ok(_) => {
                    choices[index].selected = true;
                    Some(choices[index].identity.config_file.clone())
                }
                Err(_) => None,
            }
        } else if !choices.iter().any(|choice| choice.identity == selected) {
            let managed_saved = paths_match(&selected.config_file, &managed);
            choices.insert(
                0,
                Choice {
                    identity: selected,
                    folders: 0,
                    managed: managed_saved,
                    selected: false,
                    network: None,
                    availability: Availability::Moved,
                },
            );
            None
        } else {
            None
        }
    } else if choices.len() == 1
        && choices[0].availability == Availability::Selectable
        && inventory.unavailable.is_empty()
        && inventory.incompatible.is_empty()
        && paths_match(&choices[0].identity.config_file, &managed)
    {
        choices[0].selected = true;
        Some(choices[0].identity.config_file.clone())
    } else {
        None
    };
    if let Some(choice) = choices.iter_mut().find(|c| c.selected) {
        choice.network = Some(okilum_sync_controller::network_policy::read(
            &choice.identity,
        )?);
    }
    Ok(Runtime {
        configs: chosen.map(|p| vec![p]).unwrap_or_else(|| configs.clone()),
        inventory,
        choices,
    })
}
pub(super) fn connection_error(runtime: &Runtime) -> Option<String> {
    if runtime.choices.iter().any(|choice| choice.selected) {
        return None;
    }
    if runtime
        .choices
        .iter()
        .any(|choice| choice.availability == Availability::Moved)
    {
        return Some(
            "The saved Sync connection moved. Choose the existing Sync connection if it is the same computer."
                .into(),
        );
    }
    let selectable = runtime
        .choices
        .iter()
        .any(|choice| choice.availability == Availability::Selectable);
    if !selectable
        && runtime
            .choices
            .iter()
            .any(|choice| matches!(choice.availability, Availability::Unsupported { .. }))
    {
        return Some(
            "This Syncthing version is not supported. Check again after using Syncthing v2.1.6 or v2.1.7."
                .into(),
        );
    }
    if !selectable
        && runtime
            .choices
            .iter()
            .any(|choice| choice.managed && choice.availability == Availability::Unavailable)
    {
        return Some(UNREACHABLE_MANAGED.into());
    }
    if runtime.inventory.candidates.is_empty()
        && runtime.inventory.incompatible.is_empty()
        && runtime.inventory.unavailable.is_empty()
    {
        None
    } else {
        Some(user_error(&anyhow::anyhow!(
            "Syncthing connection requires explicit selection"
        )))
    }
}
pub(super) fn select(
    state: &Path,
    runtime: &mut Runtime,
    path: &Path,
    snapshot: &Snapshot,
    controller: &Controller,
) -> anyhow::Result<()> {
    // The locally verified managed runtime may be stopped. Let the user
    // select another connection, while keeping the full inventory (including
    // the stopped runtime) for folder overlap and enrollment checks.
    ensure!(
        runtime.inventory.unavailable.iter().all(|path| {
            runtime.choices.iter().any(|choice| {
                choice.managed
                    && choice.availability == Availability::Unavailable
                    && paths_match(path, &choice.identity.config_file)
            })
        }),
        "resolve unavailable Syncthing configurations before enrollment"
    );
    let path = path.canonicalize()?;
    let selected = runtime
        .inventory
        .candidates
        .iter()
        .find(|candidate| candidate.identity.config_file == path)
        .context("explicit daemon selection required")?;
    ensure!(
        daemon::compatible_external_version(&selected.version),
        "unsupported Syncthing version"
    );
    let folders = selected.folders.clone();
    let identity = selected.identity.clone();
    identity.connect()?;
    if connection_in_use(snapshot) {
        ensure!(
            !snapshot.preparing,
            "Sync connection is already in use; keep its existing identity"
        );
        let saved = saved_identity(state)?.context(
            "Selected Sync connection is unavailable or changed; restore it and refresh",
        )?;
        ensure!(
            saved.device_id == identity.device_id
                && saved.certificate_hash == identity.certificate_hash
                && saved.config_file != identity.config_file,
            "Sync connection is already in use; keep its existing identity"
        );
        for vault in &snapshot.attached {
            ensure!(
                folders
                    .iter()
                    .any(|(id, folder)| id == &vault.folder_id && folder == &vault.path),
                "existing replica is not on the selected connection"
            );
        }
        for shared in &snapshot.shared {
            ensure!(
                folders.iter().any(|(_, folder)| folder == shared),
                "existing replica is not on the selected connection"
            );
        }
        controller.rebind_moved_configuration(&saved, &identity, &folders)?;
    }
    let file = selection_path(state)?;
    let mut temporary = tempfile::NamedTempFile::new_in(file.parent().unwrap())?;
    use std::io::Write;
    temporary.write_all(&serde_json::to_vec(&identity)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(file)?;
    runtime.configs = vec![identity.config_file.clone()];
    for choice in &mut runtime.choices {
        choice.selected = choice.identity == identity;
    }
    Ok(())
}

/// A saved connection still owns replicas. Active shared folders are
/// `snapshot.shared`; they are not peers and not attached vaults.
pub(super) fn connection_in_use(snapshot: &Snapshot) -> bool {
    !snapshot.peers.is_empty()
        || !snapshot.attached.is_empty()
        || snapshot.preparing
        || !snapshot.shared.is_empty()
}

/// "Use connection" for one discovered row. An unrelated device stays disabled
/// while `connection_in_use` is set; the moved same device stays selectable.
pub(super) fn use_connection_disabled(
    locked: bool,
    selectable: bool,
    selected: bool,
    preparing: bool,
    in_use: bool,
    same_saved_device: bool,
) -> bool {
    locked || !selectable || selected || preparing || (in_use && !same_saved_device)
}

pub(super) fn check_destination(runtime: &Runtime, path: &Path) -> anyhow::Result<()> {
    let path = destination::canonical_path(path)?;
    let selected = runtime
        .configs
        .first()
        .context("Choose a Sync connection")?;
    runtime.inventory.folders()?;
    for candidate in runtime
        .inventory
        .candidates
        .iter()
        .chain(&runtime.inventory.incompatible)
    {
        if &candidate.identity.config_file == selected {
            continue;
        }
        for (_, other) in &candidate.folders {
            ensure!(
                !path.starts_with(other) && !other.starts_with(&path),
                "destination overlaps another Syncthing folder"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[test]
    fn isolated_profile_keeps_sync_local_without_changing_reader_permissions() -> anyhow::Result<()>
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = tempfile::tempdir()?;
        let first = root.path().join("first");
        let second = root.path().join("second");
        for p in [&first, &second] {
            std::fs::create_dir(p)?;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))?;
        }
        assert_eq!(state_path(&first)?, first.join("sync/direct"));
        assert_eq!(state_path(&second)?, second.join("sync/direct"));
        assert_eq!(std::fs::metadata(first)?.mode() & 0o777, 0o755);
        assert_eq!(
            std::fs::metadata(second.join("sync"))?.mode() & 0o777,
            0o700
        );
        Ok(())
    }
    #[test]
    fn selecting_one_runtime_does_not_hide_another_vault_overlap() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let vault = root.path().join("external-vault");
        std::fs::create_dir(&vault)?;
        let selected = root.path().join("selected.xml");
        let runtime = Runtime {
            configs: vec![selected],
            choices: vec![],
            inventory: Discovery {
                unavailable: vec![],
                incompatible: vec![],
                candidates: vec![daemon::Candidate {
                    identity: DaemonIdentity {
                        config_file: root.path().join("other.xml"),
                        device_id: "other".into(),
                        certificate_hash: "other".into(),
                    },
                    folders: vec![("external".into(), vault.clone())],
                    version: "v2.1.7".into(),
                }],
            },
        };
        assert!(check_destination(&runtime, &vault).is_err());
        let free = root.path().join("free");
        std::fs::create_dir(&free)?;
        check_destination(&runtime, &free)?;
        Ok(())
    }
}

pub(super) const UNREACHABLE_MANAGED: &str = "The bundled Sync runtime on this computer needs an update before this connection can be repaired.";

#[derive(Debug)]
pub(super) struct UnreachableManaged;
impl std::fmt::Display for UnreachableManaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(UNREACHABLE_MANAGED)
    }
}
impl std::error::Error for UnreachableManaged {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ManagedRepair {
    Reconcile,
    MigrateLegacy,
}

/// Status-line action for an enrolled runtime. Legacy setup stays blocked until
/// the separate confirmed migration; a selected or unreachable managed runtime
/// can be reconciled without an empty inventory.
pub(super) fn managed_repair(error: Option<&str>) -> Option<ManagedRepair> {
    if error == Some(super::legacy::MESSAGE) {
        Some(ManagedRepair::MigrateLegacy)
    } else if error == Some(UNREACHABLE_MANAGED) {
        Some(ManagedRepair::Reconcile)
    } else {
        None
    }
}

pub(super) fn repair_label(error: Option<&str>) -> Option<&'static str> {
    match managed_repair(error) {
        Some(ManagedRepair::Reconcile) => Some("Update Sync runtime"),
        Some(ManagedRepair::MigrateLegacy) => Some("Set up a new Sync connection"),
        None => None,
    }
}

fn paths_match(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

pub(super) fn offer_managed_update(choices: &[Choice]) -> bool {
    choices.iter().any(|choice| choice.managed)
}

fn regular_file(path: &Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
        Ok(metadata) => Ok(metadata.is_file()),
    }
}

pub(super) fn managed_installed(state: &Path) -> anyhow::Result<bool> {
    let root = state
        .parent()
        .context("Sync state parent unavailable")?
        .join("managed");
    Ok(regular_file(&root.join("connection.json"))?
        && regular_file(&root.join("prepared/prepared.json"))?)
}

/// Repair stays available when discovery already sees this runtime, another
/// config, or an unreachable daemon. First-time preparation keeps the empty
/// inventory requirement in `prepare_for_pairing`.
pub(super) fn reconcile_when_installed(
    installed: bool,
    _runtime: Option<&Runtime>,
    reconcile: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    // Inventory is intentionally unused. A live candidate or an unreachable
    // config must not block this repair; first-time setup stays in prepare_for_pairing.
    if !installed {
        anyhow::bail!("managed Sync runtime is not installed");
    }
    reconcile()
}

pub(super) fn reconcile_installed(
    state: &Path,
    check: impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let root = state
        .parent()
        .context("Sync state parent unavailable")?
        .join("managed");
    ensure!(
        managed_installed(state)?,
        "managed Sync runtime is not installed"
    );
    let units = managed_service_directory()?;
    okilum_sync_controller::linux_bootstrap::reconcile(true, &root, &units, check)
}

pub(super) fn offer_runtime_repair(state: &Path, error: &anyhow::Error) -> anyhow::Result<bool> {
    if !managed_installed(state)? {
        return Ok(false);
    }
    let text = format!("{error:#}");
    Ok(text.contains("Selected Sync connection is unavailable")
        || text.contains("Syncthing REST unavailable")
        || text.contains("selected managed runtime preparation changed")
        || text.contains("verify managed Sync executable"))
}

/// Pairing entry can prepare only after a complete, empty external inventory.
/// Unavailable, incompatible and unselected external instances cannot imply absence.
pub(super) fn prepare_for_pairing(
    runtime: Runtime,
    prepare: impl FnOnce() -> anyhow::Result<Runtime>,
) -> anyhow::Result<Runtime> {
    if runtime.inventory.candidates.is_empty()
        && runtime.inventory.unavailable.is_empty()
        && runtime.inventory.incompatible.is_empty()
    {
        prepare()
    } else {
        Ok(runtime)
    }
}

/// Explicit pairing consent only; never called by inspect/Read or selection failure.
pub(super) fn prepare_managed(
    state: &Path,
    configs: &[PathBuf],
    check: impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let parent = state.parent().context("Sync state parent unavailable")?;
    let snapshot_file = state.join("direct.json");
    // Existing association is not permission to change runtime identity.
    if snapshot_file.try_exists()? {
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&snapshot_file)?)?;
        ensure!(
            value["peers"].as_object().is_some_and(|v| v.is_empty())
                && value["attached"].as_array().is_some_and(|v| v.is_empty())
                && value["outbound"].is_null()
                && value["invitation"].is_null(),
            "Sync connection is already in use"
        );
    }
    let units = managed_service_directory()?;
    let identity = okilum_sync_controller::linux_bootstrap::connect(
        true,
        &parent.join("managed"),
        &units,
        configs,
        &check,
    )?;
    check()?;
    let file = selection_path(state)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    temporary.write_all(&serde_json::to_vec(&identity)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&file)?;
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod guided_tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[test]
    fn guided_first_run_prepares_only_with_complete_absence_of_existing_syncthing(
    ) -> anyhow::Result<()> {
        let runtime = |unavailable, candidates| Runtime {
            configs: vec![],
            choices: vec![],
            inventory: Discovery {
                unavailable,
                incompatible: vec![],
                candidates,
            },
        };
        assert!(
            connection_error(&runtime(vec![], vec![])).is_none(),
            "fresh preparation is not an existing-instance error"
        );
        let called = std::cell::Cell::new(false);
        prepare_for_pairing(runtime(vec![], vec![]), || {
            called.set(true);
            Ok(runtime(vec![], vec![]))
        })?;
        assert!(
            called.get(),
            "positive control: fresh pairing invokes bundled preparation implicitly"
        );
        called.set(false);
        let external = || daemon::Candidate {
            identity: DaemonIdentity {
                config_file: PathBuf::from("/external/config.xml"),
                device_id: "external".into(),
                certificate_hash: "external".into(),
            },
            folders: vec![],
            version: "v1.29.5".into(),
        };
        let existing = prepare_for_pairing(runtime(vec![], vec![external()]), || {
            called.set(true);
            anyhow::bail!("must not prepare")
        })?;
        assert!(!called.get());
        assert!(
            connection_error(&existing)
                .unwrap()
                .starts_with("No compatible Syncthing"),
            "positive control: an unselected existing instance keeps the actionable error"
        );
        assert!(
            existing.choices.is_empty(),
            "external inventory never grants implicit selection"
        );
        prepare_for_pairing(
            runtime(vec![PathBuf::from("/unavailable.xml")], vec![]),
            || {
                called.set(true);
                anyhow::bail!("must not prepare")
            },
        )?;
        assert!(!called.get(), "unavailable inventory is not absence");
        for unreachable in [false, true] {
            let make = || {
                if unreachable {
                    runtime(vec![PathBuf::from("/managed/config.xml")], vec![])
                } else {
                    runtime(vec![], vec![external()])
                }
            };
            let existing = make();
            let mut prepared = false;
            prepare_for_pairing(make(), || {
                prepared = true;
                anyhow::bail!("must not prepare")
            })?;
            assert!(
                !prepared,
                "occupied or unreachable inventory still blocks first-time preparation"
            );
            let mut reconciled = false;
            reconcile_when_installed(true, Some(&existing), || {
                reconciled = true;
                Ok(())
            })?;
            assert!(
                reconciled,
                "an enrolled runtime is reconciled while inventory is occupied or unreachable"
            );
        }
        let mut reconciled = false;
        let error = reconcile_when_installed(false, None, || {
            reconciled = true;
            Ok(())
        })
        .unwrap_err();
        assert!(!reconciled);
        assert!(format!("{error:#}").contains("not installed"));
        Ok(())
    }

    #[test]
    fn issue3323_settings_offers_reconcile_or_confirmed_migration() {
        assert_eq!(
            managed_repair(Some(super::legacy::MESSAGE)),
            Some(ManagedRepair::MigrateLegacy)
        );
        assert_eq!(
            repair_label(Some(super::legacy::MESSAGE)),
            Some("Set up a new Sync connection")
        );
        assert_eq!(
            managed_repair(Some(UNREACHABLE_MANAGED)),
            Some(ManagedRepair::Reconcile)
        );
        assert_eq!(
            repair_label(Some(UNREACHABLE_MANAGED)),
            Some("Update Sync runtime")
        );
        assert_eq!(managed_repair(Some("No compatible Syncthing")), None);
        assert_eq!(managed_repair(None), None);
        let down = Choice {
            identity: DaemonIdentity {
                config_file: PathBuf::from("/managed/config.xml"),
                device_id: "down".into(),
                certificate_hash: "down".into(),
            },
            folders: 0,
            managed: true,
            selected: false,
            network: None,
            availability: Availability::Unavailable,
        };
        assert!(
            offer_managed_update(std::slice::from_ref(&down)),
            "an unreachable managed runtime still offers an update"
        );
        let mut external = down.clone();
        external.managed = false;
        external.availability = Availability::Selectable;
        assert!(!offer_managed_update(std::slice::from_ref(&external)));
    }
}

#[cfg(test)]
mod destination_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn sync_new_destination_overlap_is_checked_before_leaf_creation() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let other = root.path().join("other-vault");
        std::fs::create_dir(&other)?;
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&other, &alias)?;
        let runtime = Runtime {
            configs: vec![root.path().join("selected.xml")],
            choices: vec![],
            inventory: Discovery {
                unavailable: vec![],
                incompatible: vec![],
                candidates: vec![daemon::Candidate {
                    identity: DaemonIdentity {
                        config_file: root.path().join("other.xml"),
                        device_id: "other".into(),
                        certificate_hash: "other".into(),
                    },
                    folders: vec![("other".into(), other.clone())],
                    version: "v2.1.6".into(),
                }],
            },
        };
        for path in [other.join("Notes"), alias.join("Notes")] {
            assert!(check_destination(&runtime, &path).is_err());
            assert!(!path.exists());
        }
        let free = root.path().join("Notes");
        check_destination(&runtime, &free)?;
        assert!(
            !free.exists(),
            "preflight does not create the proposed destination"
        );
        Ok(())
    }
}

#[cfg(test)]
mod moved_config_tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_sync_controller::direct::{ExistingVault, Snapshot};
    use serde_json::json;
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        os::unix::fs::PermissionsExt,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread,
        time::Duration,
    };

    const DEVICE: &str = "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA";
    const KEY: &str = "synthetic-fixture-key";

    struct Rest {
        root: Option<tempfile::TempDir>,
        config: PathBuf,
        vault: PathBuf,
        address: std::net::SocketAddr,
        stop: Arc<AtomicBool>,
        server: Option<thread::JoinHandle<()>>,
    }
    impl Rest {
        fn start() -> anyhow::Result<Self> {
            let root = tempfile::tempdir()?;
            let base = root.path().canonicalize()?;
            let mut rest = Self::start_at(base.join("moved"), base.join("Notes"), "v2.1.6")?;
            rest.root = Some(root);
            Ok(rest)
        }
        fn start_at(home: PathBuf, vault: PathBuf, version: &'static str) -> anyhow::Result<Self> {
            fs::create_dir_all(&home)?;
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
            if !vault.exists() {
                fs::create_dir_all(&vault)?;
            }
            let vault = vault.canonicalize()?;
            let config = home.join("config.xml");
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let address = listener.local_addr()?;
            listener.set_nonblocking(true)?;
            fs::write(
                &config,
                format!(
                    "<configuration><gui tls=\"false\"><address>{address}</address><apikey>{KEY}</apikey></gui></configuration>",
                ),
            )?;
            fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
            fs::write(home.join("cert.pem"), b"synthetic certificate")?;
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            let body = json!({
                "folders": [{"id": "notes", "path": vault}],
                "options": {
                    "globalAnnounceEnabled": false,
                    "relaysEnabled": false,
                    "natEnabled": false,
                },
            })
            .to_string();
            let server = thread::spawn(move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(30);
                while !stopping.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                    let (mut stream, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("fixture accept failed: {error}"),
                    };
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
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
                                authenticated = value.trim() == KEY;
                            }
                        }
                    }
                    assert!(authenticated, "inspection omitted authentication");
                    let payload = match request.as_str() {
                        "GET /rest/system/version HTTP/1.1" => {
                            json!({"version": version}).to_string()
                        }
                        "GET /rest/system/status HTTP/1.1" => json!({"myID":DEVICE}).to_string(),
                        "GET /rest/system/connections HTTP/1.1" => {
                            json!({"connections": {}}).to_string()
                        }
                        "GET /rest/stats/device HTTP/1.1" => "{}".into(),
                        "GET /rest/config HTTP/1.1" => body.clone(),
                        _ => panic!("unexpected REST call: {request}"),
                    };
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
                }
            });
            Ok(Self {
                root: None,
                config: config.canonicalize()?,
                vault,
                address,
                stop,
                server: Some(server),
            })
        }
        fn root_path(&self) -> &Path {
            self.root.as_ref().expect("owned root tempdir").path()
        }
        fn identity(&self) -> anyhow::Result<DaemonIdentity> {
            Ok(daemon::discover(std::slice::from_ref(&self.config))
                .select(&self.config)?
                .identity
                .clone())
        }
    }
    impl Drop for Rest {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(server) = self.server.take() {
                let result = server.join();
                if !thread::panicking() {
                    result.unwrap();
                }
            }
        }
    }
    fn state_for(root: &Path, saved: &DaemonIdentity) -> anyhow::Result<PathBuf> {
        let sync = root.join("profile/sync");
        let state = sync.join("direct");
        fs::create_dir_all(&state)?;
        fs::set_permissions(&sync, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
        fs::write(sync.join("runtime.json"), serde_json::to_vec(saved)?)?;
        Ok(state)
    }
    fn attached(path: PathBuf) -> ExistingVault {
        ExistingVault {
            daemon: DaemonIdentity {
                config_file: PathBuf::from("/unused/config.xml"),
                device_id: DEVICE.into(),
                certificate_hash: "unused".into(),
            },
            version: "v2.1.6".into(),
            folder_id: "notes".into(),
            path,
            label: "Notes".into(),
            paused: false,
            folder_type: "sendreceive".into(),
            peers: vec![],
            root_identity: None,
            stable_root_identity: None,
        }
    }
    fn snapshot(vault: PathBuf) -> Snapshot {
        Snapshot {
            computers: vec![],
            pending_removals: 0,
            policy_warnings: vec![],
            history_warnings: vec![],
            history_retention: vec![],
            offer_url: None,
            pending: None,
            peers: vec![],
            catalog: vec![],
            attached: vec![attached(vault)],
            shared: vec![],
            status: String::new(),
            preparing: false,
        }
    }

    #[test]
    fn issue_3322_moved_config_lists_the_saved_connection_and_the_live_one() -> anyhow::Result<()> {
        let fixture = Rest::start()?;
        let mut saved = fixture.identity()?;
        let live = saved.config_file.clone();
        saved.config_file = fixture.root_path().join("old/config.xml");
        let state = state_for(fixture.root_path(), &saved)?;
        let runtime = inspect(&state, std::slice::from_ref(&live))
            .expect("a moved config must still list the saved connection and the live one");
        assert!(
            runtime
                .choices
                .iter()
                .any(|choice| choice.identity.config_file == live),
            "the live connection has to stay available"
        );
        assert!(
            runtime.choices.iter().any(|choice| !choice.selected),
            "the old path must not stay selected"
        );
        let message = connection_error(&runtime).unwrap();
        assert!(
            message.contains("Choose the existing Sync connection"),
            "{message}"
        );
        Ok(())
    }

    #[test]
    fn issue_3322_rebind_accepts_the_same_device_and_refuses_a_different_one() -> anyhow::Result<()>
    {
        let fixture = Rest::start()?;
        let identity = fixture.identity()?;
        let inventory = daemon::discover(std::slice::from_ref(&identity.config_file));
        assert_eq!(inventory.candidates.len(), 1, "positive inventory control");
        let mut runtime = Runtime {
            configs: vec![identity.config_file.clone()],
            choices: vec![Choice {
                identity: identity.clone(),
                folders: 1,
                managed: false,
                selected: false,
                network: None,
                availability: Availability::Selectable,
            }],
            inventory,
        };
        let snapshot = snapshot(fixture.vault.clone());
        let mut other = identity.clone();
        other.device_id = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB".into();
        other.config_file = fixture.root_path().join("old/config.xml");
        let state = state_for(fixture.root_path(), &other)?;
        let controller = Controller::open(state.clone(), vec![])?;
        assert!(
            select(
                &state,
                &mut runtime,
                &identity.config_file,
                &snapshot,
                &controller
            )
            .is_err(),
            "a different device must stay refused while replicas exist"
        );
        let mut saved = identity.clone();
        saved.config_file = other.config_file.clone();
        fs::write(
            state.parent().unwrap().join("runtime.json"),
            serde_json::to_vec(&saved)?,
        )?;
        select(
            &state,
            &mut runtime,
            &identity.config_file,
            &snapshot,
            &controller,
        )
        .expect("the same certificate and device can rebind when the replica is still there");
        let stored: DaemonIdentity =
            serde_json::from_slice(&fs::read(state.parent().unwrap().join("runtime.json"))?)?;
        assert_eq!(stored.config_file, identity.config_file);
        assert_eq!(stored.device_id, identity.device_id);
        assert_eq!(stored.certificate_hash, identity.certificate_hash);
        Ok(())
    }

    fn shared_only(vault: PathBuf) -> Snapshot {
        Snapshot {
            computers: vec![],
            pending_removals: 0,
            policy_warnings: vec![],
            history_warnings: vec![],
            history_retention: vec![],
            offer_url: None,
            pending: None,
            peers: vec![],
            catalog: vec![],
            attached: vec![],
            shared: vec![vault],
            status: String::new(),
            preparing: false,
        }
    }

    fn write_source_journal(
        state: &Path,
        saved: &DaemonIdentity,
        vault: &Path,
    ) -> anyhow::Result<()> {
        let journal = serde_json::json!({
            "seed": ([0u8; 32]),
            "name": "",
            "endpoint": null,
            "invitation": null,
            "outbound": null,
            "peers": {},
            "attached": [],
            "sources": [{
                "id": "notes",
                "path": vault,
                "root_identity": [0, 0],
                "daemon": saved,
                "ignores": [],
                "folder": {},
                "witness": null,
                "active": true
            }]
        });
        let file = state.join("direct.json");
        fs::write(&file, serde_json::to_vec(&journal)?)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    fn source_config(state: &Path) -> anyhow::Result<String> {
        let journal: serde_json::Value =
            serde_json::from_slice(&fs::read(state.join("direct.json"))?)?;
        journal["sources"][0]["daemon"]["config_file"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("saved source config missing"))
    }

    #[test]
    fn issue_3322_shared_only_snapshot_rejects_another_device_and_rebinds_sources(
    ) -> anyhow::Result<()> {
        let fixture = Rest::start()?;
        let identity = fixture.identity()?;
        let snapshot = shared_only(fixture.vault.clone());
        assert!(snapshot.peers.is_empty());
        assert!(snapshot.attached.is_empty());
        assert!(!snapshot.preparing);
        assert!(!snapshot.shared.is_empty());
        let in_use = connection_in_use(&snapshot);
        assert!(
            in_use,
            "shared folders alone keep the saved connection in use"
        );
        assert!(
            use_connection_disabled(false, true, false, false, in_use, false),
            "an unrelated device stays disabled"
        );
        assert!(
            !use_connection_disabled(false, true, false, false, in_use, true),
            "the moved same device stays selectable"
        );
        let mut idle = snapshot.clone();
        idle.shared.clear();
        assert!(
            !connection_in_use(&idle),
            "an empty journal does not disable a connection"
        );

        let inventory = daemon::discover(std::slice::from_ref(&identity.config_file));
        assert_eq!(inventory.candidates.len(), 1, "positive inventory control");
        let mut runtime = Runtime {
            configs: vec![identity.config_file.clone()],
            choices: vec![Choice {
                identity: identity.clone(),
                folders: 1,
                managed: false,
                selected: false,
                network: None,
                availability: Availability::Selectable,
            }],
            inventory,
        };
        let mut saved = identity.clone();
        saved.config_file = fixture.root_path().join("old/config.xml");
        let mut other = saved.clone();
        other.device_id = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB".into();
        let state = state_for(fixture.root_path(), &other)?;
        write_source_journal(&state, &saved, &fixture.vault)?;
        let controller = Controller::open(state.clone(), vec![])?;
        let before = source_config(&state)?;
        assert!(
            select(
                &state,
                &mut runtime,
                &identity.config_file,
                &snapshot,
                &controller
            )
            .is_err(),
            "a different device must stay refused while a shared folder exists"
        );
        assert_eq!(source_config(&state)?, before);
        fs::write(
            state.parent().unwrap().join("runtime.json"),
            serde_json::to_vec(&saved)?,
        )?;
        select(
            &state,
            &mut runtime,
            &identity.config_file,
            &snapshot,
            &controller,
        )
        .expect("the same certificate and device rebind a shared-only journal");
        assert_eq!(
            source_config(&state)?,
            identity.config_file.to_str().unwrap()
        );
        Ok(())
    }

    #[test]
    fn issue3323_incompatible_managed_runtime_still_offers_update() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let sync = base.join("profile/sync");
        let state = sync.join("direct");
        let managed = sync.join("managed");
        let prepared = managed.join("prepared");
        let managed_home = prepared.join("syncthing");
        for dir in [&sync, &state, &managed, &prepared, &managed_home] {
            fs::create_dir_all(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let _fixture = Rest::start_at(managed_home, base.join("Notes"), "v2.0.0")?;
        let runtime = inspect(&state, &[])?;
        assert_eq!(
            runtime.inventory.incompatible.len(),
            1,
            "positive control: incompatible managed daemon landed in incompatible"
        );
        assert_eq!(runtime.choices.len(), 1);
        assert_eq!(
            runtime.choices[0].availability,
            Availability::Unsupported {
                version: "v2.0.0".into()
            }
        );
        assert!(!runtime.choices[0].selected);
        assert!(
            runtime.choices[0].managed,
            "an incompatible managed runtime must stay marked managed"
        );
        assert!(
            offer_managed_update(&runtime.choices),
            "an incompatible managed runtime must still offer Update Sync runtime"
        );

        let runtime_file = sync.join("runtime.json");
        fs::write(
            &runtime_file,
            serde_json::to_vec(&runtime.choices[0].identity)?,
        )?;
        fs::set_permissions(&runtime_file, fs::Permissions::from_mode(0o600))?;
        let with_saved = inspect(&state, &[])?;
        assert_eq!(with_saved.choices.len(), 1);
        assert!(with_saved.choices[0].managed);
        assert!(offer_managed_update(&with_saved.choices));
        let msg = connection_error(&with_saved).expect("unsupported version message expected");
        assert!(msg.contains("not supported"), "{msg}");

        let ext_root = tempfile::tempdir()?;
        let ext_base = ext_root.path().canonicalize()?;
        let ext_state = ext_base.join("other/sync/direct");
        fs::create_dir_all(&ext_state)?;
        let external = Rest::start_at(ext_base.join("external"), ext_base.join("Notes"), "v2.0.0")?;
        let ext_runtime = inspect(&ext_state, std::slice::from_ref(&external.config))?;
        assert_eq!(ext_runtime.choices.len(), 1);
        assert!(!ext_runtime.choices[0].managed);
        assert!(!offer_managed_update(&ext_runtime.choices));
        Ok(())
    }

    #[test]
    fn issue3323_unavailable_managed_without_runtime_json_offers_repair() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let sync = base.join("profile/sync");
        let state = sync.join("direct");
        let managed = sync.join("managed");
        let prepared = managed.join("prepared");
        let home = prepared.join("syncthing");
        for dir in [&sync, &state, &managed, &prepared, &home] {
            fs::create_dir_all(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        let fixture = Rest::start_at(home.clone(), base.join("Notes"), "v2.1.6")?;
        let identity = fixture.identity()?;
        let rest_address = fixture.address;
        let external =
            Rest::start_at(base.join("external"), base.join("External Notes"), "v2.1.7")?;
        drop(fixture);
        identity.verify_local()?;
        let offline = identity
            .connect()
            .err()
            .expect("managed REST must be stopped");
        assert!(format!("{offline:#}").contains("Syncthing REST unavailable"));

        fs::write(home.join("key.pem"), b"synthetic key")?;
        fs::set_permissions(home.join("key.pem"), fs::Permissions::from_mode(0o600))?;
        let runtime_bin = managed.join("syncthing");
        fs::write(&runtime_bin, b"old-runtime")?;
        // SHA-256 of the fixture executable above, representing the previously enrolled package.
        let binary_hash = "d8994843c77be961f40bdb98ff3b41c15165405aa0097307f62b1ad806517c9f";
        fs::set_permissions(&runtime_bin, fs::Permissions::from_mode(0o500))?;
        let request = daemon::Preparation {
            executable: runtime_bin,
            rest_address,
            listen_address: "0.0.0.0:10".parse()?,
        };
        fs::write(
            managed.join("connection.json"),
            serde_json::to_vec(&request)?,
        )?;
        fs::set_permissions(
            managed.join("connection.json"),
            fs::Permissions::from_mode(0o600),
        )?;
        fs::write(
            prepared.join("prepared.json"),
            serde_json::to_vec(&json!({
                "request": request,
                "binary_version": "v2.1.6",
                "binary_hash": binary_hash,
                "identity": identity,
            }))?,
        )?;
        fs::set_permissions(
            prepared.join("prepared.json"),
            fs::Permissions::from_mode(0o600),
        )?;
        assert!(!sync.join("runtime.json").exists());
        assert!(managed_installed(&state)?);

        let ticket = Epoch::default().ticket();
        let locations = || Ok((state.clone(), vec![external.config.clone()]));
        let both = perform_with_locations(None, Operation::Read, &ticket, locations)
            .context("Read must publish a healthy external runtime beside a stopped managed one")?;
        assert!(offer_managed_update(&both.runtimes));
        assert!(both.runtimes.iter().any(|choice| {
            choice.identity.config_file == external.config
                && choice.availability == Availability::Selectable
                && !choice.selected
                && !choice.managed
        }));

        let stopped = perform_with_locations(
            Some(both.controller.clone()),
            Operation::Read,
            &ticket,
            || Ok((state.clone(), vec![])),
        )?;
        assert!(offer_managed_update(&stopped.runtimes));
        assert!(!stopped
            .runtimes
            .iter()
            .any(|choice| choice.availability == Availability::Selectable));

        let selected = perform_with_locations(
            Some(both.controller),
            Operation::SelectConnection(external.config.clone()),
            &ticket,
            locations,
        )?;
        assert_eq!(saved_identity(&state)?, Some(external.identity()?));
        assert!(selected
            .runtimes
            .iter()
            .any(|choice| choice.selected && choice.identity.config_file == external.config));
        assert!(offer_managed_update(&selected.runtimes));
        fs::remove_file(selection_path(&state)?)?;

        fs::write(home.join("cert.pem"), b"tampered")?;
        let cert_err = inspect(&state, &[])
            .err()
            .expect("tampered cert must fail closed");
        assert!(
            !offer_runtime_repair(&state, &cert_err)?,
            "tampered cert must not offer repair: {cert_err:#}"
        );
        fs::write(home.join("cert.pem"), b"synthetic certificate")?;

        fs::remove_file(managed.join("connection.json"))?;
        assert!(!managed_installed(&state)?);
        let uninstalled = inspect(&state, &[])?;
        assert!(uninstalled.choices.is_empty());
        assert!(!offer_managed_update(&uninstalled.choices));
        Ok(())
    }
}
