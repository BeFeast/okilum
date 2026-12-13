//! Isolated offline composition fixtures, not native daemon/service acceptance.
use super::*;
use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

fn fixture(root: &Path) -> Result<(PathBuf, String)> {
    let runtime = root.join("fixture-runtime");
    let id = ["AAAAAAA"; 8].join("-");
    let source = format!(
        r##"#!/bin/sh
case "$1" in
--version) echo 'syncthing v2.1.6 fixture' ;;
generate)
    test "$2" = --home || exit 2
    test ! -e "$3/fixture-fired" || exit 3
    /bin/echo fired > "$3/fixture-fired"
    /bin/cat > "$3/config.xml" <<'XML'
<configuration><folder id="default" path="/must-not-sync"/><gui tls="false"><address>127.0.0.1:8384</address><apikey>isolated-fixture-key</apikey></gui><options><listenAddress>default</listenAddress></options></configuration>
XML
    /bin/echo fixture-certificate > "$3/cert.pem"
    /bin/echo fixture-private-key > "$3/key.pem"
    ;;
device-id) echo '{id}' ;;
*) exit 2 ;;
esac
"##
    );
    fs::write(&runtime, source)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o500))?;
    let digest = format!("{:x}", Sha256::digest(fs::read(&runtime)?));
    Ok((runtime, digest))
}
fn state(root: &Path, name: &str) -> Result<PathBuf> {
    let state = root.join(name);
    fs::create_dir(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    Ok(state)
}
#[test]
fn offline_preparation_stages_exact_bytes_and_creates_private_lan_config() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = root.path().canonicalize()?;
    let (source, digest) = fixture(&root)?;
    let state = state(&root, "state")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let identity = prepare_payload(&state, &source, &digest, b"fixture provenance", deadline)?;
    assert!(
        state.join("config/fixture-fired").is_file(),
        "generator positive control"
    );
    let selection = UnixStore::open_existing(&state)?
        .read_selection(deadline)?
        .unwrap();
    assert_eq!(fs::read(selection.verify_file(&state)?)?, fs::read(source)?);
    identity.verify_local()?;
    let xml = xmltree::Element::parse(private::read(&identity.config_file)?.as_slice())?;
    assert!(xml.get_child("folder").is_none());
    let options = xml.get_child("options").unwrap();
    assert_eq!(
        options
            .get_child("globalAnnounceEnabled")
            .unwrap()
            .get_text()
            .as_deref(),
        Some("false")
    );
    assert_eq!(
        options
            .get_child("localAnnounceEnabled")
            .unwrap()
            .get_text()
            .as_deref(),
        Some("true")
    );
    assert!(
        prepare_payload(
            &state,
            &root.join("fixture-runtime"),
            &digest,
            b"fixture provenance",
            deadline
        )
        .is_err(),
        "never replace generated identity"
    );
    Ok(())
}
#[test]
fn changed_runtime_refuses_before_offline_generation_or_selection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = root.path().canonicalize()?;
    let (source, _) = fixture(&root)?;
    let state = state(&root, "refused")?;
    assert!(prepare_payload(
        &state,
        &source,
        &"0".repeat(64),
        b"fixture",
        Instant::now() + Duration::from_secs(3)
    )
    .is_err());
    assert!(!state.join("config/fixture-fired").exists());
    assert!(UnixStore::open_existing(&state)?
        .read_selection(Instant::now() + Duration::from_secs(1))?
        .is_none());
    Ok(())
}
#[test]
fn no_opt_in_cannot_reach_inventory_state_or_bundle() {
    let requirement =
        CodeRequirement::team_and_identifier("ABCDE12345", "org.example.fixture").unwrap();
    let policy = SigningPolicy {
        app: requirement.clone(),
        helper: requirement.clone(),
        runtime: requirement,
    };
    let error = connect_current_app(false, policy, ConnectBudget::CONNECT).unwrap_err();
    assert!(error.to_string().contains("explicit Connect consent"));
}

#[test]
fn native_launch_preparation_preserves_existing_identity_and_never_repairs_a_lost_registry(
) -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let (source, digest) = fixture(&root)?;
    let state = state(&root, "existing")?;
    let identity = prepare_payload(
        &state,
        &source,
        &digest,
        b"fixture provenance",
        Instant::now() + Duration::from_secs(5),
    )?;
    let vault = root.join("existing-vault");
    fs::create_dir(&vault)?;
    fs::write(vault.join("kept.bin"), [0, 255, 42])?;
    let config = state.join("config/config.xml");
    let mut xml = xmltree::Element::parse(private::read(&config)?.as_slice())?;
    let mut folder = xmltree::Element::new("folder");
    folder
        .attributes
        .insert("id".into(), "existing-folder-id".into());
    folder
        .attributes
        .insert("path".into(), vault.to_str().unwrap().into());
    xml.children.push(xmltree::XMLNode::Element(folder));
    let mut bytes = vec![];
    xml.write(&mut bytes)?;
    private::write(&config, &bytes)?;
    let certificate = fs::read(state.join("config/cert.pem"))?;
    let secret = fs::read(state.join("config/key.pem"))?;
    let instance = crate::managed_launch::ManagedInstance {
        home: state.join("config"),
        executable: UnixStore::open_existing(&state)?
            .read_selection(Instant::now() + Duration::from_secs(5))?
            .unwrap()
            .verify_file(&state)?,
    };
    pin_launch_reference(&state, &instance)?;
    let pinned = managed_launch_reference(&state)?.context("launch reference was not persisted")?;
    pin_launch_reference(&state, &instance)?;
    assert_eq!(managed_launch_reference(&state)?, Some(pinned));
    assert_eq!(fs::read(&config)?, bytes);
    assert_eq!(fs::read(state.join("config/cert.pem"))?, certificate);
    assert_eq!(fs::read(state.join("config/key.pem"))?, secret);
    assert_eq!(fs::read(vault.join("kept.bin"))?, [0, 255, 42]);
    identity.verify_local()?;
    fs::rename(
        state.join("managed-launch"),
        state.join("retained-registry"),
    )?;
    assert!(managed_launch_reference(&state).is_err());
    assert!(pin_launch_reference(&state, &instance).is_err());
    assert!(
        !state.join("managed-launch").exists(),
        "lost authority must never be regenerated"
    );
    assert_eq!(fs::read(&config)?, bytes);
    Ok(())
}

#[test]
fn resume_payload_completes_interrupted_generate_without_regenerating_identity() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let (source, digest) = fixture(&root)?;
    let state = root.join("interrupted-generate");
    let deadline = Instant::now() + Duration::from_secs(5);

    // Simulate interruption right after `syncthing generate` (before chmod 0600,
    // config rewrite, receipt, selection, or Envelope commit).
    let err = preparation::fresh(&state, deadline, |installation, instance| {
        let (_selection, runtime) = stage_runtime(
            &state,
            &source,
            &digest,
            b"fixture provenance",
            deadline,
            false,
        )?;
        preparation::record_stage(
            &state,
            installation,
            instance,
            preparation::Stage::RuntimeStaged,
        )?;
        let config = state.join("config");
        let mut generate_cmd = Command::new(&runtime);
        generate_cmd.args(["generate", "--home"]).arg(&config);
        inventory::output(&mut generate_cmd, deadline, 65536)?;
        anyhow::bail!("simulated crash right after generate")
    })
    .unwrap_err();
    assert!(err.to_string().contains("simulated crash"));
    assert!(!state.join("prepared-identity.json").exists());
    assert!(!state.join("sidecar.json").exists());

    let cert_before = fs::read(state.join("config/cert.pem"))?;
    let key_before = fs::read(state.join("config/key.pem"))?;
    let preparation::ExistingState::Resumable(intent) = preparation::inspect(&state)? else {
        panic!("expected Resumable state after interrupted generate");
    };

    let mut resumed_identity = None;
    let prep_lock = preparation::PreparationLock::acquire(&state, deadline)?;
    let binding = preparation::resume(&state, &intent, deadline, &prep_lock, |seen| {
        let identity = resume_payload(
            &state,
            seen,
            &source,
            &digest,
            b"fixture provenance",
            deadline,
        )?;
        let binding = Binding {
            installation: seen.installation,
            instance: seen.instance,
            owner: rustix::process::geteuid().as_raw().to_string(),
            supervisor: "/fixture/helper".into(),
            state_directory: state.to_str().unwrap().into(),
            device_identity: identity.device_id.clone(),
        };
        resumed_identity = Some(identity);
        Ok(binding)
    })?;
    drop(prep_lock);
    let identity = resumed_identity.unwrap();
    assert_eq!(fs::read(state.join("config/cert.pem"))?, cert_before);
    assert_eq!(fs::read(state.join("config/key.pem"))?, key_before);
    assert_eq!(
        preparation::inspect(&state)?,
        preparation::ExistingState::HasJournal
    );
    let selection = UnixStore::open_existing(&state)?
        .read_selection(deadline)?
        .context("selection must be published on resume")?;
    Payload::new(binding.clone(), selection, identity.clone()).verify(&binding)?;
    let xml = xmltree::Element::parse(private::read(&identity.config_file)?.as_slice())?;
    assert!(xml.get_child("folder").is_none());
    assert!(is_configured_lan_xml(&xml));
    Ok(())
}

#[test]
fn resume_payload_preserves_configured_ports_and_fills_missing_receipt_and_envelope() -> Result<()>
{
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().canonicalize()?;
    let (source, digest) = fixture(&root)?;
    let state = root.join("interrupted-configured");
    let deadline = Instant::now() + Duration::from_secs(5);

    // Simulate interruption right after configuring config.xml (before receipt/Envelope).
    let err = preparation::fresh(&state, deadline, |installation, instance| {
        let (_selection, runtime) = stage_runtime(
            &state,
            &source,
            &digest,
            b"fixture provenance",
            deadline,
            false,
        )?;
        preparation::record_stage(
            &state,
            installation,
            instance,
            preparation::Stage::RuntimeStaged,
        )?;
        let config = state.join("config");
        let mut generate_cmd = Command::new(&runtime);
        generate_cmd.args(["generate", "--home"]).arg(&config);
        inventory::output(&mut generate_cmd, deadline, 65536)?;
        ensure_identity_permissions(&config)?;
        preparation::record_stage(
            &state,
            installation,
            instance,
            preparation::Stage::IdentityGenerated,
        )?;
        let _reserved = configure_generated_config(&config.join("config.xml"))?;
        preparation::record_stage(
            &state,
            installation,
            instance,
            preparation::Stage::Configured,
        )?;
        anyhow::bail!("simulated crash before receipt and Envelope")
    })
    .unwrap_err();
    assert!(err.to_string().contains("simulated crash"));
    let config_before = fs::read(state.join("config/config.xml"))?;

    let preparation::ExistingState::Resumable(intent) = preparation::inspect(&state)? else {
        panic!("expected Resumable state after configured config.xml");
    };
    assert_eq!(intent.stage, preparation::Stage::Configured);

    let mut resumed_identity = None;
    let prep_lock = preparation::PreparationLock::acquire(&state, deadline)?;
    let binding = preparation::resume(&state, &intent, deadline, &prep_lock, |seen| {
        let identity = resume_payload(
            &state,
            seen,
            &source,
            &digest,
            b"fixture provenance",
            deadline,
        )?;
        let binding = Binding {
            installation: seen.installation,
            instance: seen.instance,
            owner: rustix::process::geteuid().as_raw().to_string(),
            supervisor: "/fixture/helper".into(),
            state_directory: state.to_str().unwrap().into(),
            device_identity: identity.device_id.clone(),
        };
        resumed_identity = Some(identity);
        Ok(binding)
    })?;
    drop(prep_lock);
    assert_eq!(
        fs::read(state.join("config/config.xml"))?,
        config_before,
        "already configured ports and LAN options must be preserved byte-for-byte"
    );
    let selection = UnixStore::open_existing(&state)?
        .read_selection(deadline)?
        .context("selection must be published on resume")?;
    Payload::new(binding.clone(), selection, resumed_identity.unwrap()).verify(&binding)?;
    Ok(())
}
