//! Read-only compatibility boundary for the pre-direct Linux desktop setup.
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) const MESSAGE: &str = "An older Sync connection is saved on this computer. Your files and connection settings have been kept. This version cannot finish or manage that connection. Existing syncing can continue while Syncthing is running. If notes are not arriving, check this connection in Syncthing on both computers before setting up a new connection.";

#[derive(Debug)]
pub(super) struct PreviousConnection;
impl std::fmt::Display for PreviousConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(MESSAGE)
    }
}
impl std::error::Error for PreviousConnection {}

// Match the canonical old record without exposing any enrollment actions.
// A lone `retired` flag in a damaged record cannot authorize a new daemon.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSetup {
    #[serde(rename = "setup")]
    _setup: okilum_sync_controller::desktop::Setup,
    #[serde(rename = "generation")]
    _generation: uuid::Uuid,
    retired: bool,
}

pub(super) fn check(direct_state: &Path) -> anyhow::Result<()> {
    let Some(parent) = direct_state.parent() else {
        anyhow::bail!("Sync state parent unavailable");
    };
    let setup = parent.join("setup.json");
    match std::fs::symlink_metadata(&setup) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            // Only a completed removal retires the old setup. Missing, corrupt
            // or unreadable records remain visible, without exposing credentials.
            let retired = (|| -> anyhow::Result<bool> {
                let mut bytes = Vec::new();
                std::fs::File::open(&setup)?
                    .take(65537)
                    .read_to_end(&mut bytes)?;
                anyhow::ensure!(bytes.len() <= 65536, "oversized setup");
                let record: SavedSetup = serde_json::from_slice(&bytes)?;
                Ok(record.retired)
            })();
            if matches!(retired, Ok(true)) {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(PreviousConnection.into())
}

fn write_and_replace_setup(parent_dir: &Path, target: &Path, encoded: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let temporary = parent_dir.join(format!(".setup-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    let publish = (|| -> anyhow::Result<()> {
        file.write_all(encoded)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, target)?;
        Ok(())
    })();
    if let Err(error) = publish {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    std::fs::File::open(parent_dir)?.sync_all()?;
    Ok(())
}

/// Confirmed migration retires the saved setup so a new connection can be
/// created. Notes, the old configuration, and the enrollment journal stay.
/// Unconfirmed calls and unreadable records change nothing.
pub(super) fn migrate(direct_state: &Path, confirmed: bool) -> anyhow::Result<()> {
    if !confirmed {
        return check(direct_state);
    }
    let Some(parent) = direct_state.parent() else {
        anyhow::bail!("Sync state parent unavailable");
    };
    let setup = parent.join("setup.json");
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&setup)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(PreviousConnection.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(PreviousConnection.into());
    }
    let mut bytes = Vec::new();
    file.take(65537).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 65536, "oversized setup");
    let record: SavedSetup = match serde_json::from_slice(&bytes) {
        Ok(record) => record,
        Err(_) => return Err(PreviousConnection.into()),
    };
    if record.retired {
        return Ok(());
    }
    let mut value: serde_json::Value = serde_json::from_slice(&bytes)?;
    value["retired"] = serde_json::Value::Bool(true);
    let parent_dir = setup
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Sync state parent unavailable"))?;
    let encoded = serde_json::to_vec(&value)?;
    write_and_replace_setup(parent_dir, &setup, &encoded)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader_settings_sync::{perform_with_locations, user_error, Epoch, Operation};
    use okilum_sync_controller::{
        daemon::DaemonIdentity,
        desktop::{Desktop, Setup},
        pairing::{Session, State},
        runtime::Selection,
    };
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
    };

    #[test]
    fn issue2049_enrolled_install_is_explained_before_any_direct_operation() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("sync");
        fs::DirBuilder::new().mode(0o700).create(&state)?;
        let generation = uuid::Uuid::new_v4();
        let journal = state.join(generation.to_string()).join("enrollment");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&journal)?;
        let config = root.path().join("config.xml");
        let note = root.path().join("note.md");
        fs::write(&config, b"existing Syncthing configuration")?;
        fs::write(&note, b"keep these notes")?;
        let setup = Setup {
            origin: "https://not-contacted.invalid".into(),
            name: "Old computer".into(),
            destination: root.path().to_owned(),
            selection: Selection::Reuse(DaemonIdentity {
                config_file: config.clone(),
                device_id: ["AAAAAAA"; 8].join("-"),
                certificate_hash: "fixture".into(),
            }),
        };
        let runtime = state.join(generation.to_string()).join("runtime");
        fs::DirBuilder::new().mode(0o700).create(&runtime)?;
        let Selection::Reuse(identity) = &setup.selection else {
            unreachable!()
        };
        let runtime_file = runtime.join("runtime.json");
        fs::write(
            &runtime_file,
            serde_json::to_vec(&okilum_sync_controller::runtime::Snapshot {
                selection: setup.selection.clone(),
                desired_enabled: true,
                removed: false,
                identity: Some(identity.clone()),
            })?,
        )?;
        fs::write(
            state.join("setup.json"),
            serde_json::to_vec(&serde_json::json!({
                "setup": setup, "generation": generation, "retired": false
            }))?,
        )?;
        let session = Session::new(["AAAAAAA"; 8].join("-"), "Old computer".into())?;
        fs::write(
            journal.join("pairing.json"),
            serde_json::to_vec(&serde_json::json!({
                "origin": "https://not-contacted.invalid", "session": session,
                "intent": "Pair", "exchange_started": true, "vault": null,
                "descriptor": null, "removal": null,
                "registration": {"id": uuid::Uuid::new_v4(), "vault": uuid::Uuid::new_v4(),
                    "device_id": (["AAAAAAA"; 8].join("-")), "name": "Old computer",
                    "state": "hub_ready", "last_error": null}
            }))?,
        )?;
        for path in [
            state.join("setup.json"),
            journal.join("pairing.json"),
            runtime_file.clone(),
        ] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        // Positive control: this is a readable production enrollment, not an
        // arbitrary marker that could hide an unfired compatibility test.
        let desktop = Desktop {
            state: state.clone(),
            home: root.path().to_owned(),
            state_home: root.path().to_owned(),
            config_home: root.path().to_owned(),
        };
        assert_eq!(
            desktop.read()?.pairing.unwrap().registration.unwrap().state,
            State::HubReady
        );
        assert!(desktop.read()?.runtime.unwrap().desired_enabled);
        let files = [
            state.join("setup.json"),
            journal.join("pairing.json"),
            runtime_file,
            config.clone(),
            note,
        ];
        let before = files
            .iter()
            .map(fs::read)
            .collect::<std::io::Result<Vec<_>>>()?;
        let direct = state.join("direct");
        for operation in [
            Operation::Read,
            Operation::EnterPairing,
            Operation::Begin("New computer".into()),
            Operation::SelectConnection(config.clone()),
            Operation::Share(root.path().to_owned()),
            Operation::Cancel,
            Operation::Catalog(uuid::Uuid::new_v4()),
        ] {
            let error = perform_with_locations(None, operation, &Epoch::default().ticket(), || {
                Ok((direct.clone(), vec![config.clone()]))
            })
            .err()
            .expect("legacy setup must stop direct bootstrap");
            assert_eq!(user_error(&error), MESSAGE);
            assert!(
                !direct.exists(),
                "no direct controller or second daemon was prepared"
            );
        }
        assert_eq!(
            before,
            files
                .iter()
                .map(fs::read)
                .collect::<std::io::Result<Vec<_>>>()?
        );
        assert_eq!(
            desktop.read()?.pairing.unwrap().registration.unwrap().state,
            State::HubReady
        );
        Ok(())
    }

    #[test]
    fn issue2049_absent_and_retired_setups_allow_direct_but_uncertain_ones_do_not(
    ) -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let direct = root.path().join("direct");
        check(&direct)?;
        assert_eq!(fs::read_dir(root.path())?.count(), 0, "absence stays inert");
        let setup = root.path().join("setup.json");
        let retired = serde_json::json!({
            "setup": Setup {
                origin: "https://not-contacted.invalid".into(),
                name: "Old computer".into(), destination: root.path().to_owned(),
                selection: Selection::Reuse(DaemonIdentity {
                    config_file: root.path().join("config.xml"),
                    device_id: ["AAAAAAA"; 8].join("-"), certificate_hash: "fixture".into(),
                }),
            },
            "generation": uuid::Uuid::new_v4(), "retired": true
        });
        fs::write(&setup, serde_json::to_vec(&retired)?)?;
        check(&direct)?;
        for bytes in [
            br#"{"retired":false}"#.as_slice(),
            br#"{"retired":true}"#,
            b"{broken",
            b"{}",
        ] {
            fs::write(&setup, bytes)?;
            assert_eq!(user_error(&check(&direct).unwrap_err()), MESSAGE);
            assert_eq!(fs::read(&setup)?, bytes);
        }
        fs::remove_file(&setup)?;
        std::os::unix::fs::symlink(root.path().join("missing"), &setup)?;
        assert_eq!(user_error(&check(&direct).unwrap_err()), MESSAGE);
        assert!(!direct.exists());
        Ok(())
    }

    #[test]
    fn issue3323_legacy_migration_requires_confirmation() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("sync");
        fs::DirBuilder::new().mode(0o700).create(&state)?;
        let generation = uuid::Uuid::new_v4();
        let note = root.path().join("note.md");
        let config = root.path().join("config.xml");
        fs::write(&note, b"keep these notes")?;
        fs::write(&config, b"existing Syncthing configuration")?;
        let setup_value = serde_json::json!({
            "setup": Setup {
                origin: "https://not-contacted.invalid".into(),
                name: "Old computer".into(),
                destination: root.path().to_owned(),
                selection: Selection::Reuse(DaemonIdentity {
                    config_file: config.clone(),
                    device_id: ["AAAAAAA"; 8].join("-"),
                    certificate_hash: "fixture".into(),
                }),
            },
            "generation": generation,
            "retired": false
        });
        let setup = state.join("setup.json");
        fs::write(&setup, serde_json::to_vec(&setup_value)?)?;
        let direct = state.join("direct");
        let before_note = fs::read(&note)?;
        let before_config = fs::read(&config)?;
        let before_setup = fs::read(&setup)?;
        assert_eq!(user_error(&migrate(&direct, false).unwrap_err()), MESSAGE);
        assert_eq!(fs::read(&setup)?, before_setup);
        assert_eq!(fs::read(&note)?, before_note);
        assert_eq!(fs::read(&config)?, before_config);
        assert!(!direct.exists());
        migrate(&direct, true)?;
        let retired: serde_json::Value = serde_json::from_slice(&fs::read(&setup)?)?;
        assert_eq!(retired["retired"], true);
        assert_eq!(retired["generation"], setup_value["generation"]);
        assert_eq!(retired["setup"], setup_value["setup"]);
        assert_eq!(fs::read(&note)?, before_note);
        assert_eq!(fs::read(&config)?, before_config);
        check(&direct)?;
        let retired_bytes = fs::read(&setup)?;
        migrate(&direct, true)?;
        assert_eq!(fs::read(&setup)?, retired_bytes);
        for bytes in [br#"{"retired":false}"#.as_slice(), b"{broken", b"{}"] {
            fs::write(&setup, bytes)?;
            assert_eq!(user_error(&migrate(&direct, true).unwrap_err()), MESSAGE);
            assert_eq!(fs::read(&setup)?, bytes);
        }
        fs::remove_file(&setup)?;
        std::os::unix::fs::symlink(root.path().join("missing"), &setup)?;
        let link = fs::read_link(&setup)?;
        assert_eq!(user_error(&migrate(&direct, true).unwrap_err()), MESSAGE);
        assert_eq!(fs::read_link(&setup)?, link);
        assert!(!direct.exists());
        Ok(())
    }

    #[test]
    fn issue3323_legacy_migration_nofollow_and_temp_cleanup() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("sync");
        fs::DirBuilder::new().mode(0o700).create(&state)?;
        let config = root.path().join("config.xml");
        fs::write(&config, b"existing Syncthing configuration")?;
        let target_setup = root.path().join("target_setup.json");
        let setup_bytes = serde_json::to_vec(&serde_json::json!({
            "setup": Setup {
                origin: "https://not-contacted.invalid".into(),
                name: "Old computer".into(),
                destination: root.path().to_owned(),
                selection: Selection::Reuse(DaemonIdentity {
                    config_file: config,
                    device_id: ["AAAAAAA"; 8].join("-"),
                    certificate_hash: "fixture".into(),
                }),
            },
            "generation": uuid::Uuid::new_v4(),
            "retired": false
        }))?;
        fs::write(&target_setup, &setup_bytes)?;
        let setup = state.join("setup.json");
        std::os::unix::fs::symlink(&target_setup, &setup)?;
        let direct = state.join("direct");
        let error = migrate(&direct, true).unwrap_err();
        assert_eq!(user_error(&error), MESSAGE);
        assert!(fs::symlink_metadata(&setup)?.file_type().is_symlink());
        assert_eq!(fs::read(&target_setup)?, setup_bytes);

        let blocked = state.join("blocked");
        fs::create_dir(&blocked)?;
        fs::write(blocked.join("keep"), b"non-empty")?;
        assert!(
            write_and_replace_setup(&state, &blocked, b"{}").is_err(),
            "replacing a non-empty directory must fail"
        );
        for entry in fs::read_dir(&state)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            assert!(
                !(name.starts_with(".setup-") && name.ends_with(".tmp")),
                "failed write/rename must not leave temp file {name}"
            );
        }
        Ok(())
    }
}
