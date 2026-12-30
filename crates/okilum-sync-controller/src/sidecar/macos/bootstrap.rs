//! Production opt-in composition. No caller-supplied executable, HOME or daemon path.
//! Only Ready contains an authenticated live REST identity; approval is not readiness.
use super::{
    bundle::{self, BundleGuard, NativeSignature},
    connect::{complete_explicit_connect, verify_rest, ConnectRegistration},
    inventory,
    payload::Payload,
    preparation,
    recovery::ManagedStatus,
    registration::NativeRegistrationGuard,
    Status,
};
use crate::{
    daemon::{DaemonIdentity, CLIENT_VERSION},
    private,
    sidecar::{
        store::{Selection, UnixStore},
        supervisor::ipc::code_requirement::CodeRequirement,
        Binding,
    },
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    net::TcpListener,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::Command,
    time::Instant,
};

pub use super::connect::{ConnectBudget, ConnectOutcome};

pub struct SigningPolicy {
    pub app: CodeRequirement,
    pub helper: CodeRequirement,
    pub runtime: CodeRequirement,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    identity: DaemonIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<crate::managed_launch::Reference>,
}

/// Explicit Add computer / Connect action only; never call while opening Settings.
/// Existing state is retained and verified, never repaired or regenerated here.
/// An error/approval response must never trigger a fallback daemon spawn.
pub fn connect_current_app(
    confirmed_connect: bool,
    policy: SigningPolicy,
    budget: ConnectBudget,
) -> Result<ConnectOutcome> {
    ensure!(confirmed_connect, "explicit Connect consent required");
    ensure!(
        okilum_sync::NetworkAccess::current().allowed(),
        "Sync is disabled"
    );
    // Preparation only; registration and the helper's start have their own bound.
    let deadline = Instant::now()
        .checked_add(budget.preparation())
        .context("deadline overflow")?;
    let own = std::env::current_exe()?.canonicalize()?;
    let executable = own
        .file_name()
        .and_then(|s| s.to_str())
        .context("app executable unavailable")?;
    let app = own
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context("app bundle unavailable")?;
    ensure!(
        app.extension().is_some_and(|s| s == "app")
            && own == app.join("Contents/MacOS").join(executable),
        "Connect requires its signed installed app"
    );
    let state = super::active_state_directory()?;
    let parent = state.parent().context("state parent missing")?;
    private::directory(parent)?;
    // Serialize classification, set-aside, preparation/resume, and Envelope
    // publication under one lock outside the movable state root (#3314).
    let prep_lock = preparation::PreparationLock::acquire(&state, deadline)?;
    let (binding, identity) = match preparation::inspect(&state)? {
        preparation::ExistingState::HasJournal => {
            // No inference from a missing endpoint, config, or interrupted intent.
            let store = UnixStore::open_existing(&state)?;
            let binding = {
                let tx = store.begin(deadline)?;
                tx.current()?
                    .context("recovery pending: incomplete preparation")?
                    .binding()
                    .clone()
            };
            let saved: Receipt =
                serde_json::from_slice(&private::read(&state.join("prepared-identity.json"))?)?;
            ensure!(
                saved.identity.device_id == binding.device_identity,
                "saved identity binding changed"
            );
            (binding, saved.identity)
        }
        preparation::ExistingState::Absent => {
            prepare_fresh(&state, app, executable, &policy, deadline, &prep_lock)?
        }
        preparation::ExistingState::Resumable(intent) => resume_incomplete(
            &state, &intent, app, executable, &policy, deadline, &prep_lock,
        )?,
        preparation::ExistingState::UnrecoverableNotStarted { .. } => {
            // A provably not-started, unrecoverable preparation can be kept
            // aside for diagnosis and prepared from scratch (#2589, #3314).
            ensure!(
                super::isolation::selected()?.is_none(),
                "recovery pending: incomplete isolated preparation"
            );
            require_fresh_scope(deadline)?;
            preparation::set_aside_incomplete(&state, &prep_lock)?;
            prepare_fresh(&state, app, executable, &policy, deadline, &prep_lock)?
        }
        preparation::ExistingState::RecoveryRequired { reason } => {
            anyhow::bail!("recovery pending: {reason}");
        }
    };
    drop(prep_lock);
    let store = UnixStore::open_existing(&state)?;
    let selection = store
        .read_selection(deadline)?
        .context("recovery pending: missing runtime selection")?;
    let bundle = BundleGuard::new(
        app,
        executable,
        binding.clone(),
        policy.app.clone(),
        policy.helper.clone(),
        NativeSignature,
    )?;
    bundle.bundled_runtime(&binding, &policy.runtime)?;
    // The retained v2.1.6 payload was copied from an earlier signed beta. Its
    // sealed digest can differ after codesigning a newer package; preserve its
    // identity/configuration and independently verify the retained signature.
    use super::bundle::SignatureVerifier as _;
    NativeSignature.verify(&selection.verify_file(&state)?, &policy.runtime)?;
    let payload = Payload::new(binding.clone(), selection, identity.clone());
    payload.verify(&binding)?;
    let _upgrade_lock = {
        let path = state.join("native-upgrade");
        private::directory(&path)?;
        private::lock(&path)?
    };
    prepare_launch_ownership(
        &state, app, executable, &binding, &payload, &bundle, &policy, deadline,
    )?;
    let ready_to_dispatch = {
        let tx = store.begin(deadline)?;
        tx.current()?
            .context("recovery pending: missing journal")?
            .launch_registration()
            .is_some_and(|r| r.phase() == crate::sidecar::authority::launch::Phase::Ready)
    };
    if ready_to_dispatch {
        require_fresh_scope(deadline)?;
    }
    ensure!(
        Instant::now() < deadline,
        "Connect deadline elapsed before registration"
    );
    ensure!(
        okilum_sync::NetworkAccess::current().allowed(),
        "Sync is disabled"
    );
    // The registration guard's per-call budget is the startup bound, not what
    // preparation left over: a nearly spent remainder could consume the one
    // dispatch before the native register call (#2589).
    let mut registration = NativeRegistrationGuard::open(
        app,
        executable,
        binding,
        payload,
        policy.app,
        policy.helper,
        budget.startup(),
    )?;
    complete_explicit_connect(&mut registration, identity, budget, verify_rest)
}

/// Source enrollment after explicit signed Connect. This does not launch,
/// register, repair or select a runtime; it verifies the same claimed receipt.
pub fn managed_source_identity(state: &Path) -> Result<DaemonIdentity> {
    let identity = managed_transport_identity(state)?;
    identity.connect()?;
    Ok(identity)
}

pub(crate) fn managed_transport_identity(state: &Path) -> Result<DaemonIdentity> {
    use crate::sidecar::{authority::launch::Phase, Intent};
    ensure!(
        state == super::active_state_directory()?,
        "Mac source requires its account-owned Sync state"
    );
    let store = UnixStore::open_existing(state)?;
    let saved = {
        let tx = store.begin(Instant::now() + std::time::Duration::from_secs(5))?;
        tx.current()?
            .context("Mac source launch receipt missing")?
            .clone()
    };
    ensure!(
        saved.intent() == Intent::Enabled
            && saved.stop().is_none()
            && saved.update().is_none()
            && saved
                .launch_registration()
                .is_some_and(|launch| launch.phase() == Phase::Claimed),
        "Mac source requires a ready claimed Sync connection"
    );
    let receipt: Receipt =
        serde_json::from_slice(&private::read(&state.join("prepared-identity.json"))?)?;
    let binding = saved.binding();
    ensure!(
        binding.owner == rustix::process::geteuid().as_raw().to_string()
            && binding.state_directory == state.to_string_lossy().as_ref()
            && binding.device_identity == receipt.identity.device_id
            && receipt.identity.config_file == state.join("config/config.xml").canonicalize()?,
        "Mac source identity binding changed"
    );
    receipt.identity.verify_local()?;
    verify_launch_reference(state, &receipt)?;
    Ok(receipt.identity)
}

impl ConnectRegistration for NativeRegistrationGuard {
    fn register_prepared(&mut self) -> Result<ManagedStatus> {
        NativeRegistrationGuard::register_or_retry_prepared(self)
    }
    fn native_status(&mut self) -> Result<Status> {
        NativeRegistrationGuard::native_status(self)
    }
    fn managed_status(&mut self, deadline: Instant) -> ManagedStatus {
        NativeRegistrationGuard::status_until(self, deadline)
    }
}

const PRIVATE_LAN_OPTIONS: [(&str, &str); 8] = [
    ("globalAnnounceEnabled", "false"),
    ("localAnnounceEnabled", "true"),
    ("natEnabled", "false"),
    ("relaysEnabled", "false"),
    ("startBrowser", "false"),
    ("autoUpgradeIntervalH", "0"),
    ("urAccepted", "-1"),
    ("crashReportingEnabled", "false"),
];

fn prepare_fresh(
    state: &Path,
    app: &Path,
    executable: &str,
    policy: &SigningPolicy,
    deadline: Instant,
    prep_lock: &preparation::PreparationLock,
) -> Result<(Binding, DaemonIdentity)> {
    require_fresh_scope(deadline)?;
    // Independent package verification precedes identity generation: no fake Binding.
    let (source, digest, provenance) = bundle::trusted_preparation_runtime(
        app,
        executable,
        &policy.app,
        &policy.helper,
        &policy.runtime,
    )?;
    ensure!(Instant::now() < deadline, "preparation deadline elapsed");
    let parent = state.parent().context("state parent missing")?;
    private::directory(parent)?;
    let mut identity = None;
    let binding =
        preparation::fresh_with_lock(state, deadline, prep_lock, |installation, instance| {
            let prepared = prepare_payload_with_intent(
                state,
                &source,
                &digest,
                &provenance,
                deadline,
                Some((installation, instance)),
            )?;
            let binding = bind_prepared_bundle(
                state,
                app,
                executable,
                policy,
                installation,
                instance,
                &prepared,
                &digest,
                &provenance,
                deadline,
            )?;
            identity = Some(prepared);
            Ok(binding)
        })?;
    Ok((binding, identity.context("prepared identity unavailable")?))
}

fn resume_incomplete(
    state: &Path,
    intent: &preparation::Intent,
    app: &Path,
    executable: &str,
    policy: &SigningPolicy,
    deadline: Instant,
    prep_lock: &preparation::PreparationLock,
) -> Result<(Binding, DaemonIdentity)> {
    require_fresh_scope(deadline)?;
    let (source, digest, provenance) = bundle::trusted_preparation_runtime(
        app,
        executable,
        &policy.app,
        &policy.helper,
        &policy.runtime,
    )?;
    ensure!(Instant::now() < deadline, "preparation deadline elapsed");
    let mut identity = None;
    let binding = preparation::resume(state, intent, deadline, prep_lock, |intent| {
        let prepared = resume_payload(state, intent, &source, &digest, &provenance, deadline)?;
        let binding = bind_prepared_bundle(
            state,
            app,
            executable,
            policy,
            intent.installation,
            intent.instance,
            &prepared,
            &digest,
            &provenance,
            deadline,
        )?;
        identity = Some(prepared);
        Ok(binding)
    })?;
    Ok((binding, identity.context("prepared identity unavailable")?))
}

#[allow(clippy::too_many_arguments)]
fn bind_prepared_bundle(
    state: &Path,
    app: &Path,
    executable: &str,
    policy: &SigningPolicy,
    installation: uuid::Uuid,
    instance: uuid::Uuid,
    prepared: &DaemonIdentity,
    digest: &str,
    provenance: &[u8],
    deadline: Instant,
) -> Result<Binding> {
    let binding = Binding {
        installation,
        instance,
        owner: rustix::process::geteuid().as_raw().to_string(),
        supervisor: app
            .join(bundle::HELPER)
            .to_str()
            .context("helper path must be UTF-8")?
            .into(),
        state_directory: state.to_str().context("state path must be UTF-8")?.into(),
        device_identity: prepared.device_id.clone(),
    };
    let guard = BundleGuard::new(
        app,
        executable,
        binding.clone(),
        policy.app.clone(),
        policy.helper.clone(),
        NativeSignature,
    )?;
    let (_, bound_digest, bound_provenance) = guard.bundled_runtime(&binding, &policy.runtime)?;
    ensure!(
        bound_digest == digest && bound_provenance == provenance,
        "signed bundle changed during preparation"
    );
    // Repeat complete absence evidence before publishing launch authority.
    require_fresh_scope(deadline)?;
    Ok(binding)
}

fn copy_runtime_file(
    source: &Path,
    runtime: &Path,
    deadline: Instant,
    replace: bool,
) -> Result<()> {
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)?;
    ensure!(
        input.metadata()?.is_file() && input.metadata()?.len() <= 128 * 1024 * 1024,
        "invalid signed runtime size"
    );
    let destination = if replace {
        runtime.with_file_name(format!(".syncthing-{}.tmp", uuid::Uuid::new_v4()))
    } else {
        runtime.to_path_buf()
    };
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&destination)?;
    let copied = std::io::copy(
        &mut std::io::Read::by_ref(&mut input).take(128 * 1024 * 1024 + 1),
        &mut target,
    )?;
    if copied > 128 * 1024 * 1024 || Instant::now() >= deadline {
        drop(target);
        if replace {
            let _ = fs::remove_file(&destination);
        }
        anyhow::bail!("runtime copy exceeded preparation bounds");
    }
    target.sync_all()?;
    drop(target);
    if replace {
        fs::rename(&destination, runtime)?;
    }
    fs::File::open(runtime.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn stage_runtime(
    state: &Path,
    source: &Path,
    digest: &str,
    provenance: &[u8],
    deadline: Instant,
    allow_replace: bool,
) -> Result<(Selection, std::path::PathBuf)> {
    for directory in [
        state.join("runtime"),
        state.join("runtime").join(CLIENT_VERSION),
        state.join("config"),
        state.join("data"),
    ] {
        private::directory(&directory)?;
    }
    let runtime = state.join("runtime").join(CLIENT_VERSION).join("syncthing");
    let selection = Selection::new(CLIENT_VERSION, digest, &runtime)?;
    let already_valid = allow_replace && selection.verify_file(state).is_ok();
    if !already_valid {
        copy_runtime_file(source, &runtime, deadline, allow_replace)?;
    }
    selection.verify_file(state)?;
    private::write(&runtime.with_file_name("provenance.json"), provenance)?;
    let mut version_cmd = Command::new(&runtime);
    version_cmd.arg("--version");
    let version = inventory::output(&mut version_cmd, deadline, 16384)?;
    ensure!(
        std::str::from_utf8(&version)?.split_whitespace().nth(1) == Some(CLIENT_VERSION),
        "unsupported signed runtime version"
    );
    selection.verify_file(state)?;
    Ok((selection, runtime))
}

fn ensure_identity_permissions(config: &Path) -> Result<()> {
    for name in ["config.xml", "cert.pem", "key.pem"] {
        let path = config.join(name);
        let m = fs::symlink_metadata(&path)?;
        ensure!(
            m.is_file() && !m.file_type().is_symlink(),
            "generated identity file replaced"
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn is_configured_lan_xml(xml: &xmltree::Element) -> bool {
    if xml
        .children
        .iter()
        .any(|n| matches!(n, xmltree::XMLNode::Element(e) if e.name == "folder"))
    {
        return false;
    }
    let Some(gui) = xml.get_child("gui") else {
        return false;
    };
    if gui.attributes.get("tls").map(String::as_str) != Some("false") {
        return false;
    }
    let rest_ok = gui
        .get_child("address")
        .and_then(xmltree::Element::get_text)
        .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|addr| addr.ip().is_loopback() && addr.port() != 0);
    if !rest_ok {
        return false;
    }
    let Some(options) = xml.get_child("options") else {
        return false;
    };
    let options_ok = PRIVATE_LAN_OPTIONS.iter().all(|(name, expected)| {
        options
            .get_child(*name)
            .and_then(xmltree::Element::get_text)
            .as_deref()
            == Some(*expected)
    });
    if !options_ok {
        return false;
    }
    let listen_addresses: Vec<_> = options
        .children
        .iter()
        .filter_map(|n| match n {
            xmltree::XMLNode::Element(e) if e.name == "listenAddress" => e.get_text(),
            _ => None,
        })
        .collect();
    listen_addresses.len() == 1
        && listen_addresses[0]
            .strip_prefix("tcp://")
            .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
            .is_some_and(|addr| addr.port() != 0)
}

fn configure_generated_config(
    config_file: &Path,
    stage: Option<preparation::Stage>,
) -> Result<Option<(TcpListener, TcpListener)>> {
    let mut xml = xmltree::Element::parse(private::read(config_file)?.as_slice())?;
    if is_configured_lan_xml(&xml) {
        return Ok(None);
    }
    if let Some(recorded) = stage {
        ensure!(
            recorded < preparation::Stage::Configured,
            "configured config.xml unexpectedly changed or contains folders"
        );
        ensure!(
            preparation::folders_safe_for_stage(&xml, recorded),
            "refusing to rewrite configuration with existing or unexpected vault folders"
        );
    }
    // These are newly generated defaults only. No existing config is rewritten.
    xml.children
        .retain(|n| !matches!(n, xmltree::XMLNode::Element(e) if e.name == "folder"));
    let rest = TcpListener::bind("127.0.0.1:0")?;
    let rest_address = rest.local_addr()?;
    let listener = TcpListener::bind("0.0.0.0:0")?;
    let listen_address = listener.local_addr()?;
    let gui = xml.get_mut_child("gui").context("generated GUI missing")?;
    gui.attributes.insert("tls".into(), "false".into());
    set(gui, "address", &rest_address.to_string());
    let options = xml
        .get_mut_child("options")
        .context("generated options missing")?;
    for (name, value) in PRIVATE_LAN_OPTIONS {
        set(options, name, value);
    }
    options
        .children
        .retain(|n| !matches!(n, xmltree::XMLNode::Element(e) if e.name == "listenAddress"));
    set(options, "listenAddress", &format!("tcp://{listen_address}"));
    let mut bytes = Vec::new();
    xml.write(&mut bytes)?;
    private::write(config_file, &bytes)?;
    Ok(Some((rest, listener)))
}

fn finalize_identity_and_selection(
    state: &Path,
    config: &Path,
    config_file: std::path::PathBuf,
    runtime: &Path,
    selection: &Selection,
    deadline: Instant,
) -> Result<DaemonIdentity> {
    selection.verify_file(state)?;
    let mut id_cmd = Command::new(runtime);
    id_cmd.args(["device-id", "--home"]).arg(config);
    let id = inventory::output(&mut id_cmd, deadline, 16384)?;
    let device_id = std::str::from_utf8(&id)?.trim().to_owned();
    ensure!(
        device_id.len() == 63
            && device_id
                .bytes()
                .all(|c| c.is_ascii_uppercase() || (b'2'..=b'7').contains(&c) || c == b'-'),
        "invalid generated device identity"
    );
    let identity = DaemonIdentity {
        config_file,
        device_id,
        certificate_hash: format!(
            "{:x}",
            Sha256::digest(private::public_file(&config.join("cert.pem"))?)
        ),
    };
    identity.verify_local()?;
    let receipt_path = state.join("prepared-identity.json");
    match fs::symlink_metadata(&receipt_path) {
        Ok(_) => {
            let existing: Receipt = serde_json::from_slice(&private::read(&receipt_path)?)?;
            ensure!(
                existing.launch.is_none(),
                "prepared identity already pinned a managed launch"
            );
            ensure!(
                existing.identity == identity,
                "existing prepared identity does not match generated certificate/config"
            );
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            private::write(
                &receipt_path,
                &serde_json::to_vec(&Receipt {
                    identity: identity.clone(),
                    launch: None,
                })?,
            )?;
        }
        Err(e) => return Err(e.into()),
    }
    UnixStore::open_existing(state)?.publish_selection(deadline, selection)?;
    Ok(identity)
}

#[cfg(test)]
fn prepare_payload(
    state: &Path,
    source: &Path,
    digest: &str,
    provenance: &[u8],
    deadline: Instant,
) -> Result<DaemonIdentity> {
    prepare_payload_with_intent(state, source, digest, provenance, deadline, None)
}

fn prepare_payload_with_intent(
    state: &Path,
    source: &Path,
    digest: &str,
    provenance: &[u8],
    deadline: Instant,
    intent: Option<(uuid::Uuid, uuid::Uuid)>,
) -> Result<DaemonIdentity> {
    let record = |stage| -> Result<()> {
        if let Some((installation, instance)) = intent {
            preparation::record_stage(state, installation, instance, stage)?;
        }
        Ok(())
    };
    let (selection, runtime) = stage_runtime(state, source, digest, provenance, deadline, false)?;
    record(preparation::Stage::RuntimeStaged)?;
    let config = state.join("config");
    let mut generate_cmd = Command::new(&runtime);
    generate_cmd.args(["generate", "--home"]).arg(&config);
    inventory::output(&mut generate_cmd, deadline, 65536)?;
    ensure_identity_permissions(&config)?;
    record(preparation::Stage::IdentityGenerated)?;
    let config_file = config.join("config.xml");
    let reserved = configure_generated_config(&config_file, None)?;
    record(preparation::Stage::Configured)?;
    let identity = finalize_identity_and_selection(
        state,
        &config,
        config_file,
        &runtime,
        &selection,
        deadline,
    )?;
    record(preparation::Stage::ReceiptWritten)?;
    // Releasing ephemeral reservations has a normal bind race: startup/readback must fail,
    // never select another endpoint or kill an occupant to compensate.
    drop(reserved);
    Ok(identity)
}

fn resume_payload(
    state: &Path,
    intent: &preparation::Intent,
    source: &Path,
    digest: &str,
    provenance: &[u8],
    deadline: Instant,
) -> Result<DaemonIdentity> {
    let record = |stage: preparation::Stage| -> Result<()> {
        if stage > intent.stage {
            preparation::record_stage(state, intent.installation, intent.instance, stage)?;
        }
        Ok(())
    };
    let (selection, runtime) = stage_runtime(state, source, digest, provenance, deadline, true)?;
    record(preparation::Stage::RuntimeStaged)?;
    let config = state.join("config");
    ensure_identity_permissions(&config)?;
    record(preparation::Stage::IdentityGenerated)?;
    let config_file = config.join("config.xml");
    let reserved = configure_generated_config(&config_file, Some(intent.stage))?;
    record(preparation::Stage::Configured)?;
    let identity = finalize_identity_and_selection(
        state,
        &config,
        config_file,
        &runtime,
        &selection,
        deadline,
    )?;
    record(preparation::Stage::ReceiptWritten)?;
    drop(reserved);
    Ok(identity)
}
fn set(parent: &mut xmltree::Element, name: &str, value: &str) {
    if parent.get_child(name).is_none() {
        parent
            .children
            .push(xmltree::XMLNode::Element(xmltree::Element::new(name)));
    }
    parent.get_mut_child(name).unwrap().children = vec![xmltree::XMLNode::Text(value.into())];
}

#[cfg(test)]
#[path = "bootstrap_tests.rs"]
mod tests;

fn require_fresh_scope(deadline: Instant) -> Result<()> {
    if let Some(profile) = super::isolation::selected()? {
        // An isolated connection has its own ports, files and one-use launch.
        // It never inventories, adopts or changes the account registration.
        profile.verify()
    } else {
        inventory::require_fresh(deadline)
    }
}

/// Terminal cleanup of an explicitly selected synthetic native acceptance
/// connection. No account registration, PID signal or deletion fallback exists.
pub fn stop_isolated_current_app(policy: SigningPolicy) -> Result<()> {
    use super::connection::NativeSupervisor;
    use crate::sidecar::{
        authority::{Reason, StopToken},
        discovery::Discovered,
        Intent,
    };
    let profile =
        super::isolation::selected()?.context("qa-stop requires an isolated Sync profile")?;
    profile.verify()?;
    let state = profile.state();
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    let store = UnixStore::open_existing(&state)?;
    let saved = {
        let tx = store.begin(deadline)?;
        tx.current()?.context("QA journal missing")?.clone()
    };
    let own = std::env::current_exe()?.canonicalize()?;
    let executable = own
        .file_name()
        .and_then(|name| name.to_str())
        .context("app name missing")?;
    let app = own
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context("app bundle missing")?;
    let supervisor = NativeSupervisor::open(
        app,
        executable,
        saved.binding().clone(),
        policy.app,
        policy.helper,
        std::time::Duration::from_secs(20),
    )?;
    let Discovered::Live(scope) = supervisor.inspect_until(deadline)? else {
        anyhow::bail!("QA helper exit cannot be verified without its authenticated generation");
    };
    let token = {
        let mut tx = store.begin(deadline)?;
        ensure!(
            tx.current()? == Some(&saved),
            "QA journal changed during stop inspection"
        );
        if let Some(operation) = saved.stop() {
            ensure!(
                operation.reason == Reason::Disable && operation.scope == scope,
                "a different lifecycle operation needs recovery"
            );
            StopToken {
                journal_epoch: saved.journal_epoch(),
                operation: operation.clone(),
            }
        } else {
            ensure!(
                saved.intent() == Intent::Enabled,
                "QA connection is already disabled"
            );
            let (next, token) = saved.disable(scope.clone())?;
            tx.commit(next)?;
            token
        }
    };
    supervisor.stop_and_wait(&token)?;
    profile.verify()?;
    let mut tx = store.begin(deadline)?;
    let next = tx
        .current()?
        .context("QA stop journal missing")?
        .complete_stop(&token, &scope)?;
    tx.commit(next)?;
    Ok(())
}

/// Stop the claimed generation or finish its saved Disable after observing
/// exit of the helper and its tree. The caller serializes native lifecycle work.
fn retire_native_generation(
    store: &UnixStore,
    saved: &crate::sidecar::authority::Envelope,
    app: &Path,
    executable: &str,
    policy: &SigningPolicy,
    deadline: Instant,
) -> Result<()> {
    use super::connection::NativeSupervisor;

    let binding = saved.binding();
    let supervisor = NativeSupervisor::open(
        app,
        executable,
        binding.clone(),
        policy.app.clone(),
        policy.helper.clone(),
        std::time::Duration::from_secs(20),
    )?;
    // Preserve time for process observations when the old helper is unreachable.
    let inspect_deadline = if saved.stop().is_some() {
        deadline.min(Instant::now() + std::time::Duration::from_secs(2))
    } else {
        deadline
    };
    let peer = supervisor.inspect_until(inspect_deadline)?;
    super::retirement::retire(
        store,
        saved,
        peer,
        deadline,
        |token| supervisor.retire_for_upgrade(token),
        |token| {
            let state = Path::new(&binding.state_directory);
            let reference = managed_launch_reference(state)?
                .context("no pinned runtime launch receipt for this connection")?;
            crate::managed_launch::observe_stopped_tree(
                &reference,
                &state.join("config"),
                token.operation.scope.generation,
                deadline,
            )
        },
    )
}

/// Settings → Sync → Fix can finish the saved account Stop. It does not re-arm
/// Sync. A later explicit Connect may start the next generation.
pub fn resume_current_app_stop(policy: impl FnOnce() -> Result<SigningPolicy>) -> Result<bool> {
    use crate::sidecar::authority::launch::UninstallStop;
    if super::isolation::selected()?.is_some() {
        return Ok(false);
    }
    let state = super::account_state_directory()?;
    if !state.try_exists()? {
        return Ok(false);
    }
    let store = UnixStore::open_existing(&state)?;
    let read = |deadline| -> Result<_> { Ok(store.begin(deadline)?.current()?.cloned()) };
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    let pending = |saved: &crate::sidecar::authority::Envelope| {
        saved.native_launch_retired() || saved.stop().is_some()
    };
    if !read(deadline)?.as_ref().is_some_and(pending) {
        return Ok(false);
    }
    let lock_path = state.join("native-upgrade");
    private::directory(&lock_path)?;
    let _upgrade_lock = private::lock(&lock_path)?;
    let saved = read(deadline)?.context("native stop journal missing")?;
    if !pending(&saved) {
        return Ok(false);
    }
    let outcome = saved.uninstall_stop()?;
    let mut port = NativeUninstall {
        policy: Some(policy),
        signed: None,
    };
    use super::uninstall::Port as _;
    port.verify_bundle(saved.binding())?;
    match outcome {
        UninstallStop::Retire => port.retire(&store, &saved, deadline)?,
        UninstallStop::Unregister => (),
        UninstallStop::NotLaunched => anyhow::bail!("pending Sync Stop has no claimed helper"),
    }
    port.verify_bundle(saved.binding())?;
    port.unregister_retired(saved.binding(), deadline)?;
    Ok(true)
}

/// Settings → Uninstall Okilum… (#588), the macOS counterpart of Windows
/// `disable_current_app`: stop the account helper and unregister its agent
/// before anything is removed (`uninstall::stop`). The agent is checked even
/// when the state folder is missing. The signing policy is built only when a
/// journal exists. Identity, configuration and journal stay; hub revocation is
/// not part of uninstall. Any error means the caller must remove nothing.
pub fn disable_current_app(policy: impl FnOnce() -> Result<SigningPolicy>) -> Result<()> {
    ensure!(
        super::isolation::selected()?.is_none(),
        "an isolated Sync profile is stopped with qa-stop"
    );
    let state = super::account_state_directory()?;
    let mut port = NativeUninstall {
        policy: Some(policy),
        signed: None,
    };
    super::uninstall::stop(
        &state,
        &mut port,
        Instant::now() + std::time::Duration::from_secs(30),
    )
}

struct NativeUninstall<F> {
    policy: Option<F>,
    signed: Option<(std::path::PathBuf, String, SigningPolicy)>,
}
impl<F: FnOnce() -> Result<SigningPolicy>> NativeUninstall<F> {
    fn signed(&mut self) -> Result<&(std::path::PathBuf, String, SigningPolicy)> {
        if self.signed.is_none() {
            let policy = self
                .policy
                .take()
                .context("Sync signing policy unavailable")?()?;
            let (app, executable) = installed_app()?;
            self.signed = Some((app, executable, policy));
        }
        Ok(self.signed.as_ref().unwrap())
    }
}
impl<F: FnOnce() -> Result<SigningPolicy>> super::uninstall::Port for NativeUninstall<F> {
    fn status(&mut self) -> Result<Status> {
        super::native::service_status(super::PLIST)
    }
    fn helper_running(&mut self) -> Result<bool> {
        super::health::account_helper_running()
    }
    fn verify_bundle(&mut self, binding: &Binding) -> Result<()> {
        let (app, executable, policy) = self.signed()?;
        BundleGuard::new(
            app,
            executable,
            binding.clone(),
            policy.app.clone(),
            policy.helper.clone(),
            NativeSignature,
        )?
        .verify(binding)
    }
    fn retire(
        &mut self,
        store: &UnixStore,
        saved: &crate::sidecar::authority::Envelope,
        deadline: Instant,
    ) -> Result<()> {
        let (app, executable, policy) = self.signed()?;
        retire_native_generation(store, saved, app, executable, policy, deadline)
    }
    fn unregister_retired(&mut self, binding: &Binding, deadline: Instant) -> Result<()> {
        super::native::unregister_retired(binding, deadline)
    }
    fn unregister_unowned(&mut self) -> Result<()> {
        super::native::unregister_unowned()
    }
}

/// The signed app was moved (for example from `/Applications`, which a
/// non-admin account cannot update, to `~/Applications`): rebind account Sync
/// to this bundle's helper and register its agent from here (`relocation`).
/// Cheap when nothing moved: the journal is read, no signature is checked.
pub fn relocate_current_app(
    policy: impl FnOnce() -> Result<SigningPolicy>,
) -> Result<super::relocation::Outcome> {
    use super::relocation::{relocate, Outcome};
    if super::isolation::selected()?.is_some() {
        return Ok(Outcome::NotNeeded);
    }
    let state = super::account_state_directory()?;
    let (app, executable) = installed_app()?;
    let helper = app
        .join(bundle::HELPER)
        .to_str()
        .context("helper path must be UTF-8")?
        .to_owned();
    let mut port = NativeRelocation {
        state: state.clone(),
        home: super::account_home()?,
        app,
        executable,
        policy: Some(policy),
        signed: None,
    };
    relocate(
        &state,
        &helper,
        &mut port,
        Instant::now() + std::time::Duration::from_secs(30),
    )
}

struct NativeRelocation<F> {
    state: std::path::PathBuf,
    home: std::path::PathBuf,
    app: std::path::PathBuf,
    executable: String,
    policy: Option<F>,
    signed: Option<SigningPolicy>,
}
impl<F: FnOnce() -> Result<SigningPolicy>> super::relocation::Port for NativeRelocation<F> {
    fn verify(&mut self, binding: &Binding) -> Result<()> {
        ensure!(
            super::relocation::install_location_allowed(&self.app, &self.home),
            "Sync moves only with an app in /Applications or ~/Applications"
        );
        ensure!(
            okilum_sync::NetworkAccess::current().allowed(),
            "Sync is disabled"
        );
        if self.signed.is_none() {
            let policy = self
                .policy
                .take()
                .context("Sync signing policy unavailable")?;
            self.signed = Some(policy()?);
        }
        let policy = self.signed.as_ref().unwrap();
        // The whole bundle and its helper against the compiled team and bundle
        // identifiers: a differently signed copy never passes.
        BundleGuard::new(
            &self.app,
            &self.executable,
            binding.clone(),
            policy.app.clone(),
            policy.helper.clone(),
            NativeSignature,
        )?
        .verify(binding)?;
        // The prepared runtime and identity live in private state and are the
        // same ones the helper will verify; the move changes neither.
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let selection = UnixStore::open_existing(&self.state)?
            .read_selection(deadline)?
            .context("recovery pending: missing runtime selection")?;
        let saved: Receipt =
            serde_json::from_slice(&private::read(&self.state.join("prepared-identity.json"))?)?;
        ensure!(
            saved.identity.device_id == binding.device_identity,
            "saved identity binding changed"
        );
        use super::bundle::SignatureVerifier as _;
        NativeSignature.verify(&selection.verify_file(&self.state)?, &policy.runtime)?;
        Payload::new(binding.clone(), selection, saved.identity).verify(binding)?;
        Ok(())
    }
    fn helper_running(&mut self) -> Result<bool> {
        super::health::account_helper_running()
    }
    fn status(&mut self) -> Result<Status> {
        super::native::service_status(super::PLIST)
    }
    fn unregister(&mut self) -> Result<()> {
        super::native::unregister_relocated()
    }
    fn register(&mut self, deadline: Instant) -> Result<()> {
        use super::registration::RegistrationPort as _;
        super::native::RegistrationService.register(deadline)
    }
}

/// The signed installed app running this process: its bundle and executable name.
fn installed_app() -> Result<(std::path::PathBuf, String)> {
    let own = std::env::current_exe()?.canonicalize()?;
    let executable = own
        .file_name()
        .and_then(|s| s.to_str())
        .context("app executable unavailable")?
        .to_owned();
    let app = own
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context("app bundle unavailable")?
        .to_path_buf();
    ensure!(
        app.extension().is_some_and(|s| s == "app")
            && own == app.join("Contents/MacOS").join(&executable),
        "Sync requires its signed installed app"
    );
    Ok((app, executable))
}

pub(crate) fn managed_launch_reference(
    state: &Path,
) -> Result<Option<crate::managed_launch::Reference>> {
    match fs::symlink_metadata(state.join("prepared-identity.json")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => (),
    }
    let receipt: Receipt =
        serde_json::from_slice(&private::read(&state.join("prepared-identity.json"))?)?;
    verify_launch_reference(state, &receipt)?;
    Ok(receipt.launch)
}
fn verify_launch_reference(state: &Path, receipt: &Receipt) -> Result<()> {
    if let Some(reference) = &receipt.launch {
        let selection = UnixStore::open_existing(state)?
            .read_selection(Instant::now() + std::time::Duration::from_secs(5))?
            .context("managed runtime selection missing")?;
        reference.validate(&crate::managed_launch::ManagedInstance {
            home: state.join("config"),
            executable: selection.verify_file(state)?,
        })?;
    }
    Ok(())
}
fn pin_launch_reference(
    state: &Path,
    instance: &crate::managed_launch::ManagedInstance,
) -> Result<()> {
    let mut receipt: Receipt =
        serde_json::from_slice(&private::read(&state.join("prepared-identity.json"))?)?;
    if let Some(reference) = &receipt.launch {
        reference.validate(instance)?;
    } else {
        receipt.launch = Some(crate::managed_launch::initialize(instance)?);
        private::write(
            &state.join("prepared-identity.json"),
            &serde_json::to_vec(&receipt)?,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn prepare_launch_ownership(
    state: &Path,
    app: &Path,
    executable: &str,
    binding: &Binding,
    payload: &Payload,
    bundle: &BundleGuard<NativeSignature>,
    policy: &SigningPolicy,
    deadline: Instant,
) -> Result<()> {
    use crate::sidecar::authority::launch::Phase;
    let store = UnixStore::open_existing(state)?;
    let saved = {
        let tx = store.begin(deadline)?;
        tx.current()?.context("launch journal missing")?.clone()
    };
    ensure!(saved.binding() == binding, "native launch binding changed");
    let instance = crate::managed_launch::ManagedInstance {
        home: state.join("config"),
        executable: payload.verify(binding)?.executable.into(),
    };
    // A pinned but missing/damaged registry is recovery, never a legacy upgrade.
    managed_launch_reference(state)?;
    if saved
        .launch_registration()
        .is_some_and(|launch| matches!(launch.phase(), Phase::Ready | Phase::Dispatched))
    {
        ensure!(
            saved.intent() == crate::sidecar::Intent::Enabled
                && saved.stop().is_none()
                && saved.update().is_none(),
            "native launch has a pending lifecycle operation; retain its existing generation"
        );
        pin_launch_reference(state, &instance)?;
        return Ok(());
    }
    ensure!(
        saved
            .launch_registration()
            .is_some_and(|launch| launch.phase() == Phase::Claimed),
        "native launch is still unconfirmed; retain its existing generation"
    );
    if !saved.native_launch_retired()
        && saved.stop().is_none()
        && crate::managed_launch::live_generation(&instance.home).is_ok()
    {
        return Ok(());
    }
    if !saved.native_launch_retired() {
        retire_native_generation(&store, &saved, app, executable, policy, deadline)?;
    }
    // The durable retirement can resume after interruption. No missing hint,
    // REST pause, process name or PID provides this permission.
    bundle.verify(binding)?;
    payload.verify(binding)?;
    if super::isolation::selected()?.is_none() {
        super::native::unregister_retired(binding, deadline)?;
    }
    pin_launch_reference(state, &instance)?;
    bundle.verify(binding)?;
    let mut tx = store.begin(deadline)?;
    let next = tx
        .current()?
        .context("native retirement journal missing")?
        .enable_retired_native_launch()?;
    tx.commit(next)?;
    Ok(())
}
