//! #3764: a read-only archive among the managed runtime's folders, received
//! with a local `.stignore` recorded before the staging rule, next to an
//! ordinary received vault in the same state.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Mutex;

const ARCHIVE: &str = "archive-vault";
const SYNCED: &str = "synced-vault";

/// Loopback Syncthing REST double. Every request other than a GET is recorded.
fn serve(state: Arc<Mutex<Value>>) -> Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = respond(&mut stream, &state);
        }
    });
    Ok(address)
}
fn respond(stream: &mut std::net::TcpStream, state: &Mutex<Value>) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let mut state = state.lock().unwrap();
    if method != "GET" {
        state["mutations"]
            .as_array_mut()
            .unwrap()
            .push(json!(format!("{method} {path}")));
    }
    let folder = path.strip_prefix("/rest/config/folders/");
    let device = path.strip_prefix("/rest/config/devices/");
    let reply = match (method.as_str(), path.as_str()) {
        ("GET", "/rest/system/status") => Some(state["status"].clone()),
        ("GET", "/rest/system/version") => Some(json!({"version":"v2.1.6"})),
        ("GET", "/rest/system/connections") => Some(json!({"connections":{}})),
        ("GET", "/rest/config") => Some(json!({
            "folders": state["folders"].as_object().unwrap().values().cloned().collect::<Vec<_>>(),
            "devices": state["devices"].as_object().unwrap().values().cloned().collect::<Vec<_>>(),
        })),
        ("GET", _) if folder.is_some() => state["folders"].get(folder.unwrap()).cloned(),
        ("GET", _) if device.is_some() => state["devices"].get(device.unwrap()).cloned(),
        ("GET", _) if path.starts_with("/rest/db/ignores?folder=") => {
            let id = path.trim_start_matches("/rest/db/ignores?folder=");
            let root = state["folders"][id]["path"].as_str().map(PathBuf::from);
            root.and_then(|root| std::fs::read_to_string(root.join(".stignore")).ok())
                .map(|text| json!({"ignore": text.lines().collect::<Vec<_>>(), "error": null}))
        }
        ("POST", _) if path.starts_with("/rest/db/scan?folder=") => Some(Value::Null),
        ("PATCH", _) if device.is_some_and(|id| state["devices"].get(id).is_some()) => {
            let id = device.unwrap().to_owned();
            let changes: Value = serde_json::from_slice(&body)?;
            for (key, value) in changes.as_object().context("patch object")? {
                state["devices"][&id][key] = value.clone();
            }
            Some(Value::Null)
        }
        _ => None,
    };
    let (status, body) = match reply {
        Some(Value::Null) => ("200 OK", String::new()),
        Some(value) => ("200 OK", value.to_string()),
        None => ("404 Not Found", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    Ok(())
}

/// A received, bidirectional vault whose create-ignore migration never ran.
fn received(
    root: &Path,
    id: &str,
    daemon: &DaemonIdentity,
    peer: Uuid,
) -> Result<(Transfer, Value)> {
    let local = shared_ignores::pre_staging_copy();
    std::fs::write(root.join(".stignore"), &local)?;
    std::fs::create_dir(root.join(".okilum"))?;
    std::fs::write(
        root.join(shared_ignores::POLICY_PATH),
        shared_ignores::shared_policy(),
    )?;
    let mut transfer = Transfer {
        history: history::Policy::default(),
        create_ignores: create_ignores::Policy::default(),
        peer,
        vault: id.into(),
        path: root.to_owned(),
        daemon: daemon.clone(),
        connection: Some(Connection {
            folder_id: id.into(),
            device_id: "sender".into(),
            ignores: local.lines().map(str::to_owned).collect(),
            policy: None,
            local_ignores: None,
        }),
        active: true,
        owner: Some(Uuid::new_v4()),
        destination_identity: Some(DirectoryIdentity::read(root)?),
        phase: Phase::Bidirectional,
        witness: None,
        label: None,
    };
    let max_age = (u64::from(transfer.history.days.days()) * 86400).to_string();
    let folder = json!({"id":id,"label":owned_label(&transfer)?,"path":root,"type":"sendreceive",
        "paused":false,"devices":[{"deviceID":"receiver"},{"deviceID":"sender"}],
        "versioning":{"type":"staggered","params":{"maxAge":max_age}}});
    transfer.witness = Some(folder.clone());
    transfer.label = Some(owned_label(&transfer)?);
    Ok((transfer, folder))
}

/// A managed runtime behind the loopback double, with nothing configured yet.
struct Runtime {
    _directory: tempfile::TempDir,
    base: PathBuf,
    rest: Arc<Mutex<Value>>,
    identity: DaemonIdentity,
    config: PathBuf,
}
impl Runtime {
    fn new() -> Result<Self> {
        Self::device("receiver")
    }
    /// A managed runtime whose daemon is `device`, advertising no LAN address.
    fn device(device: &str) -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let base = directory.path().canonicalize()?;
        let prepared = base.join("prepared");
        let home = prepared.join("syncthing");
        private::directory(&prepared)?;
        private::directory(&home)?;
        let rest = Arc::new(Mutex::new(json!({
            "folders": {},
            "devices": {"sender": {"deviceID":"sender","addresses":["dynamic"],"introducer":true}},
            "mutations": [],
            "status": {"myID":device,"startTime":"fixture"},
        })));
        let address = serve(rest.clone())?;
        let config = home.join("config.xml");
        private::write(&config, format!(r#"<configuration><gui tls="false"><address>{address}</address><apikey>fixture-key</apikey></gui></configuration>"#).as_bytes())?;
        private::write(&home.join("cert.pem"), b"fixture certificate")?;
        let identity = DaemonIdentity {
            config_file: config.canonicalize()?,
            device_id: device.into(),
            certificate_hash: format!("{:x}", Sha256::digest(b"fixture certificate")),
        };
        let receipt = json!({
            "request": {"executable": base.join("syncthing"), "rest_address": address,
                "listen_address": "127.0.0.1:22000"},
            "binary_version": crate::daemon::CLIENT_VERSION,
            "binary_hash": crate::linux_bootstrap::BINARY_SHA,
            "identity": identity,
        });
        private::write(
            &prepared.join("prepared.json"),
            &serde_json::to_vec(&receipt)?,
        )?;
        crate::managed_launch::initialize(&crate::lifecycle::ManagedInstance {
            home,
            executable: PathBuf::from("/bin/true").canonicalize()?,
        })?;
        Ok(Self {
            _directory: directory,
            base,
            rest,
            identity,
            config,
        })
    }
    fn mutations(&self) -> Value {
        self.rest.lock().unwrap()["mutations"].clone()
    }
    /// Configure `id` at `root` and register it while it is still writable:
    /// an archive lifecycle arrives later through Sync, as the vault's own
    /// descriptor.
    fn configure(&self, id: &str, root: &Path, folder: Value) -> Result<()> {
        self.rest.lock().unwrap()["folders"][id] = folder;
        drop(crate::managed_launch::configuration(
            &self.identity,
            id,
            root,
        )?);
        Ok(())
    }
    /// A received vault at `base/id`, configured and registered writable.
    fn receive(&self, id: &str, peer: Uuid) -> Result<(PathBuf, Transfer, Value)> {
        let root = self.base.join(id);
        self.receive_at(id, root, peer)
    }
    /// A received vault at `root`, configured and registered writable.
    fn receive_at(
        &self,
        id: &str,
        root: PathBuf,
        peer: Uuid,
    ) -> Result<(PathBuf, Transfer, Value)> {
        std::fs::create_dir(&root)?;
        let (transfer, folder) = received(&root, id, &self.identity, peer)?;
        self.configure(id, &root, folder.clone())?;
        Ok((root, transfer, folder))
    }
    /// A controller that paired with `peer` and received `transfers`, each
    /// attached as an existing vault.
    fn controller(&self, peer: Uuid, transfers: Vec<Transfer>) -> Result<Controller> {
        let controller = Controller::open(self.base.join("direct"), vec![self.config.clone()])?;
        let public = wire::public(&wire::random()?)?;
        let mut attached = Vec::new();
        for transfer in &transfers {
            attached.push(inspect_existing(
                std::slice::from_ref(&self.config),
                &transfer.path,
            )?);
        }
        let mut db = controller.shared.db.lock().unwrap();
        db.peers.insert(
            peer,
            Paired {
                peer: Peer {
                    id: peer,
                    name: "Source computer".into(),
                    device_id: wire::fingerprint(&public),
                },
                public,
                key: [0; 32],
                endpoint: "127.0.0.1:9".parse()?,
                allowed: transfers.iter().map(|t| t.vault.clone()).collect(),
                syncthing_device: Some("sender".into()),
                addresses: vec!["tcp://192.0.2.10:22000".into()],
            },
        );
        db.transfers.extend(transfers);
        db.attached.extend(attached);
        drop(db);
        Ok(controller)
    }
}
/// The archive descriptor alone: the filesystem stays writable.
fn archive(root: &Path) -> Result<()> {
    std::fs::write(
        root.join(".okilum/vault.json"),
        br#"{"version":1,"lifecycle":{"state":"archive","read_only":true}}"#,
    )?;
    assert!(
        okilum_write_authority::operation(root)
            .err()
            .is_some_and(|error| error.to_string().contains("read-only archive")),
        "control: write admission refuses the archive"
    );
    Ok(())
}

#[test]
fn issue3764_read_only_archive_folder_does_not_poison_refresh() -> Result<()> {
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    let runtime = Runtime::new()?;
    let identity = &runtime.identity;
    let peer = Uuid::new_v4();
    let (archive, archive_transfer, archive_folder) = runtime.receive(ARCHIVE, peer)?;
    let (synced, synced_transfer, _) = runtime.receive(SYNCED, peer)?;
    self::archive(&archive)?;

    // Runtime-wide effects keep every folder's admission, without a write
    // target for the archive.
    drop(crate::managed_launch::runtime_configuration(identity)?);
    for root in [&archive, &synced] {
        let hold =
            okilum_write_authority::Authority::for_root(root)?.begin_drain("fixture-drain")?;
        assert!(
            crate::managed_launch::runtime_configuration(identity).is_err(),
            "a local drain hold still refuses runtime-wide effects"
        );
        let token = hold.token().clone();
        hold.release(&token)?;
    }

    let controller = runtime.controller(peer, vec![archive_transfer, synced_transfer])?;
    let snapshot = controller.refresh()?;
    assert!(
        snapshot.policy_warnings.is_empty(),
        "{:?}",
        snapshot
            .policy_warnings
            .iter()
            .map(|w| &w.message)
            .collect::<Vec<_>>()
    );
    assert!(snapshot.history_warnings.is_empty());
    // The address hint applied under the runtime admission; the synced vault's
    // include was published and rescanned. Nothing touched the archive folder.
    assert_eq!(
        runtime.mutations(),
        json!([
            "PATCH /rest/config/devices/sender",
            format!("POST /rest/db/scan?folder={SYNCED}"),
        ])
    );
    assert_eq!(
        runtime.rest.lock().unwrap()["devices"]["sender"]["addresses"],
        json!(["dynamic", "tcp://192.0.2.10:22000"])
    );
    let local = shared_ignores::pre_staging_copy();
    assert_eq!(std::fs::read_to_string(archive.join(".stignore"))?, local);
    assert_eq!(
        runtime.rest.lock().unwrap()["folders"][ARCHIVE],
        archive_folder
    );
    let upgraded = std::fs::read_to_string(synced.join(".stignore"))?;
    assert!(
        upgraded.starts_with(shared_ignores::INCLUDE) && upgraded.ends_with(&local),
        "{upgraded}"
    );
    {
        let db = controller.shared.db.lock().unwrap();
        let state = |id: &str| db.transfers.iter().find(|t| t.vault == id).unwrap().clone();
        assert!(state(SYNCED).create_ignores.complete);
        assert!(
            !state(ARCHIVE).create_ignores.complete,
            "an archive's recorded policy is left for when it becomes writable"
        );
    }

    // Steady state: a second refresh changes nothing and still reports nothing.
    let snapshot = controller.refresh()?;
    assert!(snapshot.policy_warnings.is_empty());
    assert_eq!(runtime.mutations().as_array().unwrap().len(), 2);
    controller.shutdown();
    Ok(())
}

/// Post-merge review of #3768: the configured path reaches the vault through a
/// symlink inside an archive, but the vault itself sits under a folder whose
/// lifecycle descriptor is malformed. Write admission checks the canonical
/// lifecycle first and refuses it; runtime-wide effects and the folder's own
/// configuration must refuse it too, not hold it as an archive without a write
/// target. Review of #3770: the same holds when the vault was registered under
/// an enclosing writer scope, whose saved authority admits only its own root.
#[test]
fn issue3764_archive_symlink_does_not_mask_an_unverifiable_lifecycle() -> Result<()> {
    use okilum_write_authority::vault_descriptor::{Lifecycle, ARCHIVE_MARKER};
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    for enclosing in [false, true] {
        let runtime = Runtime::new()?;
        let archive = runtime.base.join("archive");
        let scope = runtime.base.join("scope");
        let unverifiable = scope.join("unverifiable");
        let vault = unverifiable.join("shelf/vault");
        std::fs::create_dir(&archive)?;
        std::fs::create_dir_all(&vault)?;
        if enclosing {
            drop(okilum_write_authority::operation(&scope)?);
        }
        // Only an intermediate component is a symlink, so the folder root and
        // its identity still match the managed binding. The malformed
        // descriptor is an ancestor of the canonical vault only, never of the
        // configured path.
        std::os::unix::fs::symlink(unverifiable.join("shelf"), archive.join("linked"))?;
        let configured = archive.join("linked/vault");
        runtime.configure(
            "linked",
            &configured,
            json!({"id":"linked","label":"linked","path":configured,"type":"sendreceive",
                "paused":false,"devices":[{"deviceID":"receiver"}]}),
        )?;
        drop(crate::managed_launch::runtime_configuration(
            &runtime.identity,
        )?);

        std::fs::write(archive.join(ARCHIVE_MARKER), b"")?;
        std::fs::create_dir(unverifiable.join(".okilum"))?;
        std::fs::write(unverifiable.join(".okilum/vault.json"), b"{not json")?;
        // Controls: lexically the path is inside an archive, while its
        // canonical vault's lifecycle cannot be verified, which write
        // admission reports. An enclosing scope's own root stays writable.
        assert!(Lifecycle::archived(&configured));
        let refused = okilum_write_authority::operation(&configured)
            .err()
            .unwrap();
        assert!(
            format!("{refused:#}").contains("lifecycle cannot be verified"),
            "{refused:#}"
        );
        if enclosing {
            drop(okilum_write_authority::operation(&scope)?);
        }

        assert!(!crate::admission::read_only_archive(&configured));
        let error = crate::managed_launch::runtime_configuration(&runtime.identity)
            .err()
            .expect("runtime-wide effects refuse the unverifiable vault");
        assert!(
            format!("{error:#}").contains("lifecycle cannot be verified"),
            "enclosing {enclosing}: {error:#}"
        );
        let error = crate::managed_launch::configuration(&runtime.identity, "linked", &configured)
            .err()
            .expect("the folder's own configuration refuses the unverifiable vault");
        assert!(
            format!("{error:#}").contains("lifecycle cannot be verified"),
            "enclosing {enclosing}: {error:#}"
        );
        assert_eq!(runtime.mutations(), json!([]));
    }
    Ok(())
}

/// Review of #3770: received vaults whose own descriptors are malformed,
/// inside a read-only archive, have an unverifiable lifecycle, not an archive
/// one. A full Refresh with a pending address hint for the paired computer
/// keeps the runtime-wide refusal (no address PATCH) and still reconciles and
/// reports every vault: one whose recorded retention differs from its
/// versioning, and one in steady state that transfer reconciliation reaches.
/// An explicit retention choice and Save shared ignores refuse it too. No file
/// write, rescan or PATCH happens, and each warning says why.
#[test]
fn issue3764_unverifiable_lifecycle_blocks_sync_mutations() -> Result<()> {
    use okilum_write_authority::vault_descriptor::ARCHIVE_MARKER;
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    let runtime = Runtime::new()?;
    let peer = Uuid::new_v4();
    let shelf = runtime.base.join("shelf");
    std::fs::create_dir(&shelf)?;
    let (vault, mut transfer, folder) = runtime.receive_at("nested", shelf.join("nested"), peer)?;
    let (steady, steady_transfer, steady_folder) =
        runtime.receive_at("steady", shelf.join("steady"), peer)?;
    // The recorded retention differs from the folder's versioning: a
    // reconciliation would PATCH it.
    transfer.history.days = history::RetentionDays::try_from(90)?;
    let controller = runtime.controller(peer, vec![transfer, steady_transfer])?;
    std::fs::write(shelf.join(ARCHIVE_MARKER), b"")?;
    for root in [&vault, &steady] {
        std::fs::write(root.join(".okilum/vault.json"), b"{not json")?;
        assert!(!crate::admission::read_only_archive(root));
        let refused = okilum_write_authority::operation(root).err().unwrap();
        assert!(
            format!("{refused:#}").contains("lifecycle cannot be verified"),
            "control: write admission refuses it: {refused:#}"
        );
    }
    // Control: the paired computer's saved hint is not yet on the daemon.
    let addresses = || runtime.rest.lock().unwrap()["devices"]["sender"]["addresses"].clone();
    assert_eq!(addresses(), json!(["dynamic"]));
    let files = || -> Result<Vec<Vec<u8>>> {
        let mut bytes = Vec::new();
        for root in [&vault, &steady] {
            bytes.push(std::fs::read(root.join(shared_ignores::POLICY_PATH))?);
            bytes.push(std::fs::read(root.join(".stignore"))?);
        }
        Ok(bytes)
    };
    let before = files()?;
    let unverifiable = |message: &str| message.contains("lifecycle cannot be verified");
    let messages = |warnings: &[PolicyWarning]| {
        warnings
            .iter()
            .map(|w| format!("{}: {}", w.path.display(), w.message))
            .collect::<Vec<_>>()
    };

    for _ in 0..2 {
        let snapshot = controller.refresh()?;
        let policy = &snapshot.policy_warnings;
        assert!(
            policy.iter().any(|w| (w.path == vault || w.path == steady)
                && w.message
                    .starts_with("Paired computer addresses were not updated: ")
                && unverifiable(&w.message)),
            "{:?}",
            messages(policy)
        );
        for root in [&vault, &steady] {
            assert!(
                policy
                    .iter()
                    .any(|w| &w.path == root && unverifiable(&w.message)),
                "{}: {:?}",
                root.display(),
                messages(policy)
            );
        }
        assert!(
            snapshot
                .history_warnings
                .iter()
                .any(|w| w.path == vault && unverifiable(&w.message)),
            "{:?}",
            snapshot
                .history_warnings
                .iter()
                .map(|w| &w.message)
                .collect::<Vec<_>>()
        );
        assert_eq!(addresses(), json!(["dynamic"]), "no address PATCH");
        assert_eq!(runtime.mutations(), json!([]), "no rescan or PATCH");
    }
    let error = controller
        .set_history_retention(&vault, history::RetentionDays::try_from(30)?)
        .expect_err("an explicit retention choice refuses it");
    assert!(unverifiable(&format!("{error:#}")), "{error:#}");
    let preview = controller.preview_ignore_policy(&vault)?;
    let error = controller
        .apply_ignore_policy(&preview, &preview.text)
        .expect_err("an explicit save refuses it");
    assert!(unverifiable(&format!("{error:#}")), "{error:#}");

    assert_eq!(files()?, before, "no file write");
    assert_eq!(runtime.mutations(), json!([]), "no rescan or PATCH");
    assert_eq!(runtime.rest.lock().unwrap()["folders"]["nested"], folder);
    assert_eq!(
        runtime.rest.lock().unwrap()["folders"]["steady"],
        steady_folder
    );
    controller.shutdown();
    Ok(())
}

/// Post-merge review of #3768: versioning governs cleanup of `.stversions`.
/// A received archive whose versioning differs from its recorded retention,
/// with the change already journaled, keeps it through refresh, and an
/// explicit retention choice is refused.
#[test]
fn issue3764_refresh_and_retention_leave_archive_versioning() -> Result<()> {
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    let runtime = Runtime::new()?;
    let peer = Uuid::new_v4();
    let (archive, mut archive_transfer, archive_folder) = runtime.receive(ARCHIVE, peer)?;
    archive_transfer.history.days = history::RetentionDays::try_from(90)?;
    assert!(
        archive_transfer.history.prepare(&archive_folder)?,
        "control: the recorded retention needs a versioning PATCH"
    );
    self::archive(&archive)?;
    let controller = runtime.controller(peer, vec![archive_transfer])?;

    let snapshot = controller.refresh()?;
    assert!(
        snapshot.history_warnings.is_empty(),
        "{:?}",
        snapshot
            .history_warnings
            .iter()
            .map(|w| &w.message)
            .collect::<Vec<_>>()
    );
    let error = controller
        .set_history_retention(&archive, history::RetentionDays::try_from(30)?)
        .expect_err("an explicit retention choice refuses the archive");
    assert!(error.to_string().contains("read-only archive"), "{error:#}");
    assert_eq!(
        runtime.mutations(),
        json!(["PATCH /rest/config/devices/sender"]),
        "only the runtime-wide address hint; no versioning PATCH"
    );
    assert_eq!(
        runtime.rest.lock().unwrap()["folders"][ARCHIVE],
        archive_folder
    );
    let db = controller.shared.db.lock().unwrap();
    let saved = db.transfers.iter().find(|t| t.vault == ARCHIVE).unwrap();
    assert!(saved.history.has_pending(), "the journaled change waits");
    assert_eq!(u64::from(saved.history.days.days()), 90);
    drop(db);
    controller.shutdown();
    Ok(())
}

/// Post-merge review of #3768: Save shared ignores on an attached vault whose
/// archive lifecycle is only its descriptor, with writable files, changes
/// neither `.okilum/sync-ignore` nor `.stignore`, and asks for no rescan.
#[test]
fn issue3764_save_shared_ignores_refuses_a_descriptor_only_archive() -> Result<()> {
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    let runtime = Runtime::new()?;
    let peer = Uuid::new_v4();
    let (archive, archive_transfer, _) = runtime.receive(ARCHIVE, peer)?;
    let (synced, synced_transfer, _) = runtime.receive(SYNCED, peer)?;
    self::archive(&archive)?;
    let controller = runtime.controller(peer, vec![archive_transfer, synced_transfer])?;
    let files = |root: &Path| -> Result<(Vec<u8>, Vec<u8>)> {
        Ok((
            std::fs::read(root.join(shared_ignores::POLICY_PATH))?,
            std::fs::read(root.join(".stignore"))?,
        ))
    };

    // Control: the same save on the writable vault publishes the include.
    let before = files(&synced)?;
    let preview = controller.preview_ignore_policy(&synced)?;
    controller.apply_ignore_policy(&preview, &preview.text)?;
    assert_ne!(files(&synced)?, before, "control: the save writes");
    assert_eq!(
        runtime.mutations(),
        json!([format!("POST /rest/db/scan?folder={SYNCED}")])
    );

    let metadata = std::fs::metadata(archive.join(".stignore"))?;
    assert!(!metadata.permissions().readonly(), "writable filesystem");
    let before = files(&archive)?;
    let preview = controller.preview_ignore_policy(&archive)?;
    let error = controller
        .apply_ignore_policy(&preview, &preview.text)
        .expect_err("an explicit save refuses the archive");
    assert!(error.to_string().contains("read-only archive"), "{error:#}");
    assert_eq!(files(&archive)?, before);
    assert_eq!(runtime.mutations().as_array().unwrap().len(), 1);
    controller.shutdown();
    Ok(())
}

/// Review of #3770 (round 3): a reachable paired computer answers the
/// address refresh with its current transport hints. When they change while a
/// vault in this runtime has an unverifiable lifecycle, the second address
/// application meets the same runtime-wide refusal: Refresh reports it as that
/// vault's warning, changes no daemon address and does not fail.
#[test]
fn issue3764_reachable_peer_hints_meet_the_lifecycle_refusal() -> Result<()> {
    use okilum_write_authority::vault_descriptor::ARCHIVE_MARKER;
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    // Transport hints pass the Syncthing device ID syntax gate.
    const RECEIVER: &str = "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA";
    const SOURCE: &str = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB";
    let receiver = Runtime::device(RECEIVER)?;
    let source = Runtime::device(SOURCE)?;
    receiver.rest.lock().unwrap()["devices"][SOURCE] =
        json!({"deviceID":SOURCE,"addresses":["dynamic"],"introducer":true});
    let advertise = |address: &str| {
        source.rest.lock().unwrap()["status"]["connectionServiceStatus"] =
            json!({"tcp://0.0.0.0:22000": {"lanAddresses": [address]}});
    };
    advertise("tcp://192.0.2.21:22000");
    // Pair first, then select each computer's managed runtime: the address
    // refresh is what exchanges transport hints.
    let sender = Controller::open(source.base.join("direct"), vec![])?;
    let controller = Controller::open(receiver.base.join("direct"), vec![])?;
    let url = sender
        .begin_pairing_at(
            "Source computer",
            "127.0.0.1:0".parse()?,
            "127.0.0.1".parse()?,
        )?
        .offer_url
        .context("pairing link")?;
    controller.redeem(&url, "Receiver")?;
    sender.approve(
        sender
            .snapshot()?
            .pending
            .context("pending request")?
            .request_id,
    )?;
    controller.refresh_pairing()?;
    // An approved pairing records the receiver's Syncthing identity on the
    // source; the source accepts transport hints only from such a computer.
    for paired in sender.shared.db.lock().unwrap().peers.values_mut() {
        paired.syncthing_device = Some(RECEIVER.into());
    }
    controller.set_configurations(vec![receiver.config.clone()])?;
    sender.set_configurations(vec![source.config.clone()])?;
    let peer = || {
        controller
            .shared
            .db
            .lock()
            .unwrap()
            .peers
            .values()
            .next()
            .cloned()
            .unwrap()
    };
    let shelf = receiver.base.join("shelf");
    std::fs::create_dir(&shelf)?;
    let (vault, _, _) = receiver.receive_at("nested", shelf.join("nested"), peer().peer.id)?;
    let addresses = || receiver.rest.lock().unwrap()["devices"][SOURCE]["addresses"].clone();

    // Control: the reachable computer's new hint reaches the daemon through
    // the reply to the address refresh.
    advertise("tcp://192.0.2.22:22000");
    controller.refresh()?;
    assert_eq!(
        addresses(),
        json!(["dynamic", "tcp://192.0.2.22:22000"]),
        "{:?}",
        receiver.mutations()
    );
    assert_eq!(peer().syncthing_device.as_deref(), Some(SOURCE));

    advertise("tcp://192.0.2.23:22000");
    std::fs::write(shelf.join(ARCHIVE_MARKER), b"")?;
    std::fs::write(vault.join(".okilum/vault.json"), b"{not json")?;
    receiver.rest.lock().unwrap()["mutations"] = json!([]);
    for _ in 0..2 {
        let snapshot = controller.refresh()?;
        assert!(
            snapshot.policy_warnings.iter().any(|w| w.path == vault
                && w.message
                    .starts_with("Paired computer addresses were not updated: ")
                && w.message.contains("lifecycle cannot be verified")),
            "{:?}",
            snapshot
                .policy_warnings
                .iter()
                .map(|w| format!("{}: {}", w.path.display(), w.message))
                .collect::<Vec<_>>()
        );
        assert_eq!(addresses(), json!(["dynamic", "tcp://192.0.2.22:22000"]));
        assert_eq!(receiver.mutations(), json!([]), "no address PATCH");
    }
    controller.shutdown();
    sender.shutdown();
    Ok(())
}
