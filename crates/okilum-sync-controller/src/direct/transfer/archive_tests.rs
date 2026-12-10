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
        ("GET", "/rest/system/status") => Some(json!({"myID":"receiver","startTime":"fixture"})),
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

#[test]
fn issue3764_read_only_archive_folder_does_not_poison_refresh() -> Result<()> {
    let access = okilum_sync::NetworkAccess::new(true);
    let _scope = access.enter();
    let runtime = tempfile::tempdir()?;
    let base = runtime.path().canonicalize()?;
    let prepared = base.join("prepared");
    let home = prepared.join("syncthing");
    private::directory(&prepared)?;
    private::directory(&home)?;
    let archive = base.join(ARCHIVE);
    let synced = base.join(SYNCED);
    std::fs::create_dir(&archive)?;
    std::fs::create_dir(&synced)?;
    let rest = Arc::new(Mutex::new(json!({
        "folders": {},
        "devices": {"sender": {"deviceID":"sender","addresses":["dynamic"],"introducer":true}},
        "mutations": [],
    })));
    let address = serve(rest.clone())?;
    let config = home.join("config.xml");
    private::write(&config, format!(r#"<configuration><gui tls="false"><address>{address}</address><apikey>fixture-key</apikey></gui></configuration>"#).as_bytes())?;
    private::write(&home.join("cert.pem"), b"fixture certificate")?;
    let identity = DaemonIdentity {
        config_file: config.canonicalize()?,
        device_id: "receiver".into(),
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
        home: home.clone(),
        executable: PathBuf::from("/bin/true").canonicalize()?,
    })?;
    let peer = Uuid::new_v4();
    let (archive_transfer, archive_folder) = received(&archive, ARCHIVE, &identity, peer)?;
    let (synced_transfer, synced_folder) = received(&synced, SYNCED, &identity, peer)?;
    {
        let mut state = rest.lock().unwrap();
        state["folders"][ARCHIVE] = archive_folder.clone();
        state["folders"][SYNCED] = synced_folder.clone();
    }
    // Both folders were received writable; the archive lifecycle arrived later
    // through Sync itself, as the vault's own descriptor.
    for (id, root) in [(ARCHIVE, &archive), (SYNCED, &synced)] {
        drop(crate::managed_launch::configuration(&identity, id, root)?);
    }
    std::fs::write(
        archive.join(".okilum/vault.json"),
        br#"{"version":1,"lifecycle":{"state":"archive","read_only":true}}"#,
    )?;
    assert!(
        okilum_write_authority::operation(&archive)
            .err()
            .is_some_and(|error| error.to_string().contains("read-only archive")),
        "control: write admission refuses the archive"
    );

    // Runtime-wide effects keep every folder's admission, without a write
    // target for the archive.
    drop(crate::managed_launch::runtime_configuration(&identity)?);
    for root in [&archive, &synced] {
        let hold =
            okilum_write_authority::Authority::for_root(root)?.begin_drain("fixture-drain")?;
        assert!(
            crate::managed_launch::runtime_configuration(&identity).is_err(),
            "a local drain hold still refuses runtime-wide effects"
        );
        let token = hold.token().clone();
        hold.release(&token)?;
    }

    let controller = Controller::open(base.join("direct"), vec![config.clone()])?;
    let public = wire::public(&wire::random()?)?;
    {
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
                allowed: vec![ARCHIVE.into(), SYNCED.into()],
                syncthing_device: Some("sender".into()),
                addresses: vec!["tcp://192.0.2.10:22000".into()],
            },
        );
        db.transfers.push(archive_transfer);
        db.transfers.push(synced_transfer);
    }
    for root in [&archive, &synced] {
        let attached = inspect_existing(std::slice::from_ref(&config), root)?;
        controller.shared.db.lock().unwrap().attached.push(attached);
    }
    let mutations = || rest.lock().unwrap()["mutations"].clone();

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
        mutations(),
        json!([
            "PATCH /rest/config/devices/sender",
            format!("POST /rest/db/scan?folder={SYNCED}"),
        ])
    );
    assert_eq!(
        rest.lock().unwrap()["devices"]["sender"]["addresses"],
        json!(["dynamic", "tcp://192.0.2.10:22000"])
    );
    let local = shared_ignores::pre_staging_copy();
    assert_eq!(std::fs::read_to_string(archive.join(".stignore"))?, local);
    assert_eq!(rest.lock().unwrap()["folders"][ARCHIVE], archive_folder);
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
    assert_eq!(mutations().as_array().unwrap().len(), 2);
    controller.shutdown();
    Ok(())
}
