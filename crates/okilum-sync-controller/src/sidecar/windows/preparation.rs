//! Explicit offline preparation with durable identities and resumable phases.
//! No task registration, daemon serve, pairing or canonical-vault write occurs here.
use super::{bootstrap::Receipt, payload, signature::AuthenticodePolicy};
use crate::sidecar::supervisor::ipc::windows_discovery::ImagePolicy;
use crate::sidecar::{
    store::{Selection, WindowsStore},
    Binding,
};
use crate::{
    daemon::{DaemonIdentity, CLIENT_VERSION},
    managed_launch::{ManagedInstance, Reference},
    private,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use xmltree::{Element, XMLNode};

pub(super) struct Sources {
    pub app: PathBuf,
    pub helper: PathBuf,
    pub runtime: PathBuf,
    pub resources: PathBuf,
    pub policy: AuthenticodePolicy,
}
impl Sources {
    pub fn installed() -> Result<Self> {
        let app = std::env::current_exe()?.canonicalize()?;
        ensure!(
            app.file_name().is_some_and(|name| name
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("okilum.exe"))),
            "Connect requires the installed Okilum app"
        );
        let directory = app.parent().context("installed app directory missing")?;
        let helper = directory.join("okilum-sync-supervisor.exe");
        let runtime = directory.join("syncthing.exe");
        ensure!(helper.try_exists()? && runtime.try_exists()?, "Sync requires the installed signed build; the portable app has no background Sync helper");
        let sources = Self {
            app: app.clone(),
            helper,
            runtime,
            resources: directory.join("Syncthing"),
            policy: AuthenticodePolicy::from_build()?,
        };
        sources.verify()?;
        Ok(sources)
    }
    fn verify(&self) -> Result<()> {
        self.policy.verify_image(&self.app)?;
        self.policy.verify_image(&self.helper)?;
        payload::verify(&self.runtime, &self.policy)?;
        Ok(())
    }
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Allocated,
    Staged,
    Generating,
    Generated,
    Configured,
    Ready,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    installation: Uuid,
    instance: Uuid,
    owner: String,
    helper_hash: String,
    runtime_hash: String,
    phase: Phase,
    configured: Option<Vec<u8>>,
    identity: Option<DaemonIdentity>,
    launch: Option<Reference>,
}
pub(super) struct Prepared {
    pub binding: Binding,
    pub identity: DaemonIdentity,
    pub helper_hash: String,
    pub runtime_hash: String,
    pub launch: Reference,
}
fn text(path: &Path) -> Result<String> {
    let raw = path.to_str().context("Sync path is not Unicode")?;
    let plain = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    super::path(plain)?;
    Ok(plain.into())
}
fn hash(path: &Path) -> Result<String> {
    crate::managed_launch::digest(path)
}
fn save(state: &Path, record: &Record) -> Result<()> {
    private::write(
        &state.join("preparation.json"),
        &serde_json::to_vec(record)?,
    )
}
fn stage(source: &Path, destination: &Path, expected: &str) -> Result<()> {
    match crate::sidecar::windows_preparation::observe_helper(destination)? {
        crate::sidecar::windows_preparation::HelperObserved::Symlink => {
            anyhow::bail!("symlinked Sync helper refused")
        }
        crate::sidecar::windows_preparation::HelperObserved::Other => {
            anyhow::bail!("retained Sync executable is not a file")
        }
        crate::sidecar::windows_preparation::HelperObserved::Regular { digest } => {
            ensure!(
                digest == expected,
                "retained Sync executable changed; recovery required"
            );
            return Ok(());
        }
        crate::sidecar::windows_preparation::HelperObserved::Missing => {}
    }
    let source_directory = okilum_core::windows_files::Directory::open(
        source.parent().context("source parent missing")?,
    )?;
    let mut source =
        source_directory.open_file(source.file_name().context("source name missing")?)?;
    ensure!(
        source.metadata()?.len() <= 100_000_000,
        "Sync executable exceeds preparation bound"
    );
    let mut bytes = vec![];
    (&mut source).take(100_000_001).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 100_000_000 && format!("{:x}", Sha256::digest(&bytes)) == expected,
        "Sync executable changed during preparation"
    );
    let temporary = destination.with_file_name(format!(".stage-{}", Uuid::new_v4()));
    let mut writer = private::open_rw(&temporary)?;
    writer.write_all(&bytes)?;
    writer.publish_noreplace(destination)?;
    let mut permissions = fs::metadata(destination)?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(destination, permissions)?;
    ensure!(
        hash(destination)? == expected,
        "staged Sync executable differs"
    );
    Ok(())
}
fn command_output(
    runtime: &Path,
    state: &Path,
    config_home: &Path,
    args: &[&str],
    deadline: Instant,
    limit: usize,
) -> Result<Vec<u8>> {
    ensure!(
        Instant::now() < deadline,
        "Sync preparation deadline elapsed"
    );
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let home = state.join("generated-home");
    private::directory(&home)?;
    let mut command = Command::new(runtime);
    command
        .args(args)
        .arg("--home")
        .arg(config_home)
        .env_clear()
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = Child(command.spawn()?);
    loop {
        if let Some(status) = child.0.try_wait()? {
            ensure!(status.success(), "offline Sync preparation command failed");
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "offline Sync preparation command exceeded deadline"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut bytes = vec![];
    child
        .0
        .stdout
        .take()
        .context("Sync preparation output missing")?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "Sync preparation output exceeded bound"
    );
    Ok(bytes)
}
fn set(parent: &mut Element, name: &str, value: &str) {
    parent
        .children
        .retain(|node| !matches!(node, XMLNode::Element(element) if element.name == name));
    let mut element = Element::new(name);
    element.children.push(XMLNode::Text(value.into()));
    parent.children.push(XMLNode::Element(element));
}
fn configured(state: &Path) -> Result<Vec<u8>> {
    let mut xml =
        Element::parse(private::public_file(&state.join("config").join("config.xml"))?.as_slice())?;
    // This phase accepts only its own freshly generated identity, before any
    // task exists. Existing paired configuration never enters this function.
    xml.children
        .retain(|node| !matches!(node, XMLNode::Element(element) if element.name == "folder"));
    let rest = TcpListener::bind("127.0.0.1:0")?;
    let listen = TcpListener::bind("0.0.0.0:0")?;
    let gui = xml
        .get_mut_child("gui")
        .context("generated Sync GUI configuration missing")?;
    gui.attributes.insert("tls".into(), "false".into());
    set(gui, "address", &rest.local_addr()?.to_string());
    let options = xml
        .get_mut_child("options")
        .context("generated Sync options missing")?;
    for (name, value) in [
        ("globalAnnounceEnabled", "false"),
        ("localAnnounceEnabled", "true"),
        ("natEnabled", "false"),
        ("relaysEnabled", "false"),
        ("startBrowser", "false"),
        ("autoUpgradeIntervalH", "0"),
        ("urAccepted", "-1"),
        ("crashReportingEnabled", "false"),
    ] {
        set(options, name, value);
    }
    set(
        options,
        "listenAddress",
        &format!("tcp://{}", listen.local_addr()?),
    );
    let mut bytes = vec![];
    xml.write(&mut bytes)?;
    Ok(bytes)
}

fn plan_phase(phase: Phase) -> crate::sidecar::windows_preparation::SetupPhase {
    use crate::sidecar::windows_preparation::SetupPhase;
    match phase {
        Phase::Allocated => SetupPhase::Allocated,
        Phase::Staged => SetupPhase::Staged,
        Phase::Generating => SetupPhase::Generating,
        Phase::Generated => SetupPhase::Generated,
        Phase::Configured => SetupPhase::Configured,
        Phase::Ready => SetupPhase::Ready,
    }
}

fn identity_published(state: &Path, record: &Record) -> Result<bool> {
    if record.identity.is_some()
        || matches!(
            record.phase,
            Phase::Generated | Phase::Configured | Phase::Ready
        )
    {
        return Ok(true);
    }
    match fs::symlink_metadata(state.join("prepared-identity.json")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
        Ok(metadata) => {
            crate::sidecar::windows_preparation::ensure_plain_file(&metadata)?;
            Ok(true)
        }
    }
}

/// A missing helper may take the verified current digest only before generation.
/// Returns whether the saved digest changed.
fn align_helper_digest(state: &Path, sources: &Sources, record: &mut Record) -> Result<bool> {
    let helper = state
        .join("helper")
        .join(&record.helper_hash)
        .join("okilum-sync-supervisor.exe");
    let current = hash(&sources.helper)?;
    match crate::sidecar::windows_preparation::plan_helper_digest(
        plan_phase(record.phase),
        identity_published(state, record)?,
        crate::sidecar::windows_preparation::observe_helper(&helper)?,
        &record.helper_hash,
        &current,
    )? {
        crate::sidecar::windows_preparation::HelperDigestPlan::Keep => Ok(false),
        crate::sidecar::windows_preparation::HelperDigestPlan::ReplaceWithCurrent => {
            record.helper_hash = current;
            save(state, record)?;
            Ok(true)
        }
    }
}

fn guard_config_before_helper_digest(state: &Path, record: &Record) -> Result<()> {
    if crate::sidecar::windows_preparation::digest_edit_requires_empty_config(
        plan_phase(record.phase),
        identity_published(state, record)?,
    ) {
        crate::sidecar::windows_preparation::require_empty_identity_dir(&state.join("config"))?;
    }
    Ok(())
}

/// Startup path for a setup that has no journal yet. Repairs the helper digest
/// and stages that helper. Does not generate an identity.
pub(super) fn reconcile_pre_generation_helper(state: &Path, sources: &Sources) -> Result<bool> {
    sources.verify()?;
    let file = state.join("preparation.json");
    match fs::symlink_metadata(&file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
        Ok(metadata) => crate::sidecar::windows_preparation::ensure_plain_file(&metadata)?,
    }
    let lock = private::managed_lock(&state.join("prepare.lock"), true)?;
    lock.try_lock()
        .context("another Sync preparation is in progress")?;
    let mut record: Record = serde_json::from_slice(&private::read(&file)?)?;
    ensure!(
        record.schema == 1
            && !record.installation.is_nil()
            && !record.instance.is_nil()
            && record.owner == super::security::current_sid()?,
        "Sync preparation ownership changed"
    );
    if crate::sidecar::windows_preparation::startup_without_journal(
        true,
        plan_phase(record.phase),
        identity_published(state, &record)?,
    ) == crate::sidecar::windows_preparation::StartupWithoutJournal::Idle
    {
        return Ok(false);
    }
    guard_config_before_helper_digest(state, &record)?;
    let replaced = align_helper_digest(state, sources, &mut record)?;
    let helper_parent = state.join("helper").join(&record.helper_hash);
    private::directory(&state.join("helper"))?;
    private::directory(&helper_parent)?;
    let helper = helper_parent.join("okilum-sync-supervisor.exe");
    let stage_missing = crate::sidecar::windows_preparation::helper_needs_stage(
        crate::sidecar::windows_preparation::observe_helper(&helper)?,
        &record.helper_hash,
    )?;
    if stage_missing {
        stage(&sources.helper, &helper, &record.helper_hash)?;
    }
    Ok(replaced || stage_missing)
}

pub(super) fn prepare(state: &Path, sources: &Sources, deadline: Instant) -> Result<Prepared> {
    sources.verify()?;
    let state = PathBuf::from(text(state)?);
    fs::create_dir_all(state.parent().context("Sync state parent missing")?)?;
    private::directory(&state)?;
    let lock = private::managed_lock(&state.join("prepare.lock"), true)?;
    lock.try_lock()
        .context("another Sync preparation is in progress")?;
    let file = state.join("preparation.json");
    let mut record: Record = if file.try_exists()? {
        serde_json::from_slice(&private::read(&file)?)?
    } else {
        ensure!(fs::read_dir(&state)?.all(|entry| entry.is_ok_and(|entry| entry.file_name() == "prepare.lock")),
            "existing Sync state has no preparation receipt; preserve it and review the existing connection");
        let record = Record {
            schema: 1,
            installation: Uuid::new_v4(),
            instance: Uuid::new_v4(),
            owner: super::security::current_sid()?,
            helper_hash: hash(&sources.helper)?,
            runtime_hash: payload::verify(&sources.runtime, &sources.policy)?,
            phase: Phase::Allocated,
            configured: None,
            identity: None,
            launch: None,
        };
        save(&state, &record)?;
        record
    };
    ensure!(
        record.schema == 1
            && !record.installation.is_nil()
            && !record.instance.is_nil()
            && record.owner == super::security::current_sid()?,
        "Sync preparation ownership changed"
    );
    for digest in [&record.helper_hash, &record.runtime_hash] {
        ensure!(
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid prepared executable digest"
        );
    }
    guard_config_before_helper_digest(&state, &record)?;
    align_helper_digest(&state, sources, &mut record)?;
    // Once a selection may be published, it is the runtime's receipt. A newer
    // app with another CLIENT_VERSION must not recompute the path (#3317).
    let selection = if matches!(record.phase, Phase::Configured | Phase::Ready) {
        WindowsStore::open_existing(&text(&state)?)?
            .read_selection(deadline.min(Instant::now() + Duration::from_secs(5)))?
    } else {
        None
    };
    let runtime_source = crate::sidecar::windows_transition::runtime_source(
        &state,
        record.phase == Phase::Ready,
        &record.runtime_hash,
        selection.as_ref(),
        CLIENT_VERSION,
    )?;
    let runtime = runtime_source.executable().to_owned();
    let runtime_parent = runtime
        .parent()
        .context("runtime directory missing")?
        .to_owned();
    // A receipt's directory already exists: this only re-checks its private
    // DACL, exactly as an unchanged version always did.
    private::directory(&state.join("runtime"))?;
    private::directory(&runtime_parent)?;
    let helper_parent = state.join("helper");
    private::directory(&helper_parent)?;
    let helper_parent = helper_parent.join(&record.helper_hash);
    private::directory(&helper_parent)?;
    let helper = helper_parent.join("okilum-sync-supervisor.exe");
    if record.phase == Phase::Allocated {
        stage(&sources.runtime, &runtime, &record.runtime_hash)?;
        stage(&sources.helper, &helper, &record.helper_hash)?;
        let resource_source = okilum_core::windows_files::Directory::open(&sources.resources)?;
        for name in [
            "LICENSE.txt",
            "AUTHORS.txt",
            "README.txt",
            "release-key.asc",
            "sha256sum-v2.1.6.txt.asc",
            "provenance.json",
        ] {
            let input = resource_source.open_file(std::ffi::OsStr::new(name))?;
            ensure!(
                input.metadata()?.len() <= 1024 * 1024,
                "runtime provenance/notice exceeds bound"
            );
            let mut bytes = vec![];
            input.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= 1024 * 1024,
                "runtime provenance/notice exceeds bound"
            );
            let destination = runtime_parent.join(name);
            if destination.try_exists()? {
                ensure!(
                    private::read(&destination)? == bytes,
                    "retained runtime provenance changed"
                );
            } else {
                private::write(&destination, &bytes)?;
            }
        }
        drop(resource_source);
        record.phase = Phase::Staged;
        save(&state, &record)?;
    } else if record.phase == Phase::Staged {
        stage(&sources.helper, &helper, &record.helper_hash)?;
    }
    ensure!(
        hash(&helper)? == record.helper_hash
            && payload::verify(&runtime, &sources.policy)? == record.runtime_hash,
        "retained Sync package changed"
    );
    sources.policy.verify_image(&helper)?;
    for name in ["config", "data"] {
        private::directory(&state.join(name))?;
    }
    if record.phase == Phase::Staged || record.phase == Phase::Generating {
        let stage_dir = state.join("identity-staging");
        let config_dir = state.join("config");
        private::directory(&stage_dir)?;
        let published = identity_published(&state, &record)?;
        if record.phase == Phase::Staged {
            crate::sidecar::windows_preparation::require_empty_identity_dir(&config_dir)?;
            record.phase = Phase::Generating;
            save(&state, &record)?;
        }
        if crate::sidecar::windows_preparation::resume_identity_set(
            &stage_dir,
            &config_dir,
            published,
        )? == crate::sidecar::windows_preparation::IdentityResume::Generate
        {
            command_output(&runtime, &state, &stage_dir, &["generate"], deadline, 65536)?;
            ensure!(
                crate::sidecar::windows_preparation::resume_identity_set(
                    &stage_dir,
                    &config_dir,
                    false
                )? == crate::sidecar::windows_preparation::IdentityResume::Published,
                "identity generation did not publish a complete set"
            );
        }
        for name in crate::sidecar::windows_preparation::IDENTITY_FILES {
            let path = config_dir.join(name);
            let bytes = private::public_file(&path).with_context(|| {
                "interrupted identity generation requires recovery; no identity was regenerated"
            })?;
            // Generate may run elevated while the interactive task is filtered.
            // Preserve every byte with explicit TokenUser ownership and a
            // protected owner DACL before any service may read these files.
            private::write_generated(&path, &bytes)?;
        }
        record.phase = Phase::Generated;
        save(&state, &record)?;
    }
    if record.phase == Phase::Generated {
        let xml = configured(&state)?;
        record.configured = Some(xml);
        record.phase = Phase::Configured;
        save(&state, &record)?;
    }
    if record.phase == Phase::Configured {
        let config = state.join("config").join("config.xml");
        private::write_generated(
            &config,
            record
                .configured
                .as_deref()
                .context("prepared configuration missing")?,
        )?;
        let id = command_output(
            &runtime,
            &state,
            &state.join("config"),
            &["device-id"],
            deadline,
            16384,
        )?;
        let device_id = std::str::from_utf8(&id)?.trim().to_owned();
        ensure!(
            device_id.len() == 63
                && device_id.bytes().all(|byte| byte.is_ascii_uppercase()
                    || (b'2'..=b'7').contains(&byte)
                    || byte == b'-'),
            "invalid generated device identity"
        );
        let identity = DaemonIdentity {
            config_file: config.canonicalize()?,
            device_id,
            certificate_hash: format!(
                "{:x}",
                Sha256::digest(private::public_file(
                    &state.join("config").join("cert.pem")
                )?)
            ),
        };
        identity.verify_local()?;
        let selection = Selection::new(runtime_source.version(), &record.runtime_hash, &runtime)?;
        WindowsStore::open_existing(&text(&state)?)?.publish_selection(deadline, &selection)?;
        let launch = crate::managed_launch::initialize(&ManagedInstance {
            home: state.join("config").canonicalize()?,
            executable: runtime.canonicalize()?,
        })?;
        record.identity = Some(identity);
        record.launch = Some(launch);
        record.configured = None;
        record.phase = Phase::Ready;
        save(&state, &record)?;
    }
    ensure!(
        record.phase == Phase::Ready && Instant::now() < deadline,
        "Sync preparation is not ready"
    );
    let identity = record.identity.context("prepared identity missing")?;
    let launch = record.launch.context("prepared launch reference missing")?;
    identity.verify_local()?;
    launch.validate(&ManagedInstance {
        home: state.join("config").canonicalize()?,
        executable: runtime.canonicalize()?,
    })?;
    private::write(
        &state.join("prepared-identity.json"),
        &serde_json::to_vec(&Receipt {
            identity: identity.clone(),
            launch: launch.clone(),
        })?,
    )?;
    Ok(Prepared {
        binding: Binding {
            installation: record.installation,
            instance: record.instance,
            owner: record.owner,
            supervisor: text(&helper)?,
            state_directory: text(&state)?,
            device_identity: identity.device_id.clone(),
        },
        identity,
        helper_hash: record.helper_hash,
        runtime_hash: record.runtime_hash,
        launch,
    })
}

/// Select only a verified staged helper. All other preparation bytes, especially
/// the runtime, identities and launch reference, survive helper replacement.
pub(super) fn restage_helper(
    state: &Path,
    sources: &Sources,
    binding: &Binding,
    digest: &str,
) -> Result<()> {
    restage_helper_checked(state, sources, binding, digest, |_| Ok(()))
}
fn restage_helper_checked(
    state: &Path,
    sources: &Sources,
    binding: &Binding,
    digest: &str,
    mut checkpoint: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid helper restage hash"
    );
    sources.verify()?;
    let lock = private::managed_lock(&state.join("prepare.lock"), true)?;
    lock.try_lock()
        .context("another Sync preparation is in progress")?;
    let mut record: Record =
        serde_json::from_slice(&private::read(&state.join("preparation.json"))?)?;
    ensure!(
        record.schema == 1
            && record.phase == Phase::Ready
            && record.installation == binding.installation
            && record.instance == binding.instance
            && record.owner == binding.owner
            && record.owner == super::security::current_sid()?
            && record
                .identity
                .as_ref()
                .is_some_and(|id| id.device_id == binding.device_identity),
        "helper restage preparation identity changed"
    );
    let parent = state.join("helper").join(digest);
    ensure!(
        text(&parent.join("okilum-sync-supervisor.exe"))? == binding.supervisor,
        "helper restage binding is outside its hash directory"
    );
    private::directory(&state.join("helper"))?;
    private::directory(&parent)?;
    let helper = parent.join("okilum-sync-supervisor.exe");
    checkpoint("before stage")?;
    stage(&sources.helper, &helper, digest)?;
    checkpoint("after stage")?;
    sources.policy.verify_image(&helper)?;
    let identity = record
        .identity
        .as_ref()
        .context("prepared identity missing")?;
    identity.verify_local()?;
    let launch = record.launch.as_ref().context("prepared launch missing")?;
    // Runtime selection, config and peers are never published by this path.
    private::write(
        &state.join("prepared-identity.json"),
        &serde_json::to_vec(&Receipt {
            identity: identity.clone(),
            launch: launch.clone(),
        })?,
    )?;
    checkpoint("after receipt")?;
    record.helper_hash = digest.into();
    save(state, &record)?;
    checkpoint("after preparation")
}

/// A crash may publish preparation before the journal rebind. Native Stop must
/// still authenticate the journal's old helper, never the newly staged one.
pub(super) fn for_binding(mut prepared: Prepared, binding: &Binding) -> Result<Prepared> {
    let mut expected = prepared.binding.clone();
    expected.supervisor = binding.supervisor.clone();
    ensure!(&expected == binding, "retained Sync identity changed");
    prepared.helper_hash = hash(Path::new(&binding.supervisor))?;
    prepared.binding = binding.clone();
    Ok(prepared)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    pub(crate) fn restage_crash_controls(
        state: &Path,
        sources: &Sources,
        old: &Binding,
        digest: &str,
    ) -> Result<()> {
        let preparation = private::read(&state.join("preparation.json"))?;
        let receipt = private::read(&state.join("prepared-identity.json"))?;
        let selection = private::read(&state.join("runtime.json"))?;
        let config = ["config.xml", "cert.pem", "key.pem"]
            .map(|name| private::public_file(&state.join("config").join(name)).unwrap());
        let old_hash = hash(Path::new(&old.supervisor))?;
        let mut new = old.clone();
        new.supervisor = text(
            &state
                .join("helper")
                .join(digest)
                .join("okilum-sync-supervisor.exe"),
        )?;
        for point in [
            "before stage",
            "after stage",
            "after receipt",
            "after preparation",
        ] {
            let error = restage_helper_checked(state, sources, &new, digest, |step| {
                ensure!(step != point, "injected preparation crash {point}");
                Ok(())
            })
            .err()
            .context("preparation crash did not fire")?;
            assert!(error.to_string().contains("injected preparation crash"));
            restage_helper(state, sources, &new, digest)?;
            let changed: Record =
                serde_json::from_slice(&private::read(&state.join("preparation.json"))?)?;
            assert_eq!(changed.helper_hash, digest);
            assert_eq!(selection, private::read(&state.join("runtime.json"))?);
            assert_eq!(
                receipt,
                private::read(&state.join("prepared-identity.json"))?
            );
            for (index, name) in ["config.xml", "cert.pem", "key.pem"].iter().enumerate() {
                assert_eq!(
                    config[index],
                    private::public_file(&state.join("config").join(name))?
                );
            }
            restage_helper(state, sources, old, &old_hash)?;
            assert_eq!(preparation, private::read(&state.join("preparation.json"))?);
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires pinned signed runtime and isolated LOCALAPPDATA from the native runner"]
    fn windows_offline_preparation_preserves_identity_and_refuses_uncertain_regeneration(
    ) -> Result<()> {
        let selected = PathBuf::from(
            std::env::var_os("OKILUM_WINDOWS_FIRST_SYNC_FIXTURE")
                .context("isolated fixture marker missing")?,
        );
        ensure!(
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from) == Some(selected),
            "account state is not isolated"
        );
        let runtime = PathBuf::from(
            std::env::var_os("OKILUM_SYNC_WINDOWS_CLIENT").context("signed fixture missing")?,
        );
        ensure!(
            format!("{:x}", Sha256::digest(fs::read(&runtime)?)) == payload::UPSTREAM_HASH,
            "fixture runtime pin changed"
        );
        let sources = Sources {
            app: runtime.clone(),
            helper: runtime.clone(),
            runtime: runtime.clone(),
            resources: PathBuf::from(
                std::env::var_os("OKILUM_SYNC_WINDOWS_RESOURCES")
                    .context("fixture notices missing")?,
            ),
            policy: super::super::signature::fixture_policy(&runtime)?,
        };
        let state = super::super::bootstrap::active_state_directory()?;
        let first = prepare(&state, &sources, Instant::now() + Duration::from_secs(60))?;
        let stage = state.join("identity-staging");
        assert!(
            fs::read_dir(&stage)?.next().is_none(),
            "staging must be empty after publishing generated identity"
        );
        let config = state.join("config");
        let original =
            ["config.xml", "cert.pem", "key.pem"].map(|name| fs::read(config.join(name)).unwrap());
        let envelope = fs::read(state.join("prepared-identity.json"))?;
        let second = prepare(&state, &sources, Instant::now() + Duration::from_secs(30))?;
        assert_eq!(first.binding, second.binding);
        assert_eq!(first.identity, second.identity);
        assert_eq!(envelope, fs::read(state.join("prepared-identity.json"))?);
        for (index, name) in ["config.xml", "cert.pem", "key.pem"].iter().enumerate() {
            assert_eq!(original[index], fs::read(config.join(name))?);
        }
        let saved_preparation = private::read(&state.join("preparation.json"))?;
        WindowsStore::open_existing(&text(&state)?)?
            .begin(Instant::now() + Duration::from_secs(5))?
            .commit(
                crate::sidecar::authority::Envelope::first(first.binding.clone())
                    .bind_windows_launch(first.launch.clone())?,
            )?;
        let retired_directory = state.join("retained-registry-fixture");
        fs::rename(state.join("managed-launch"), &retired_directory)?;
        fs::remove_file(state.join("preparation.json"))?;
        fs::remove_file(state.join("prepared-identity.json"))?;
        let selected_runtime = WindowsStore::open_existing(&text(&state)?)?
            .read_selection(Instant::now() + Duration::from_secs(5))?
            .context("fixture runtime selection missing")?
            .resolve(&state)?;
        let refused = crate::managed_launch::NativeLaunch::if_registered(
            &first.identity.config_file,
            &selected_runtime,
        )
        .err()
        .context("lost metadata unexpectedly restored legacy launch permission")?;
        assert!(
            format!("{refused:#}").contains("native launch registry missing"),
            "{refused:#}"
        );
        assert!(!state.join("managed-launch").exists());
        fs::rename(&retired_directory, state.join("managed-launch"))?;
        private::write(&state.join("preparation.json"), &saved_preparation)?;
        private::write(&state.join("prepared-identity.json"), &envelope)?;
        // Model a crash while the first generate was in flight: uncertainty
        // must not trigger a second invocation and mint another certificate.
        let mut interrupted: Record =
            serde_json::from_slice(&private::read(&state.join("preparation.json"))?)?;
        interrupted.phase = Phase::Generating;
        interrupted.identity = None;
        interrupted.launch = None;
        interrupted.configured = None;
        save(&state, &interrupted)?;
        for foreign_name in ["foreign.txt", ".syncthing.tmp.foreign"] {
            let foreign_path = stage.join(foreign_name);
            fs::write(&foreign_path, b"foreign")?;
            let refused_foreign =
                prepare(&state, &sources, Instant::now() + Duration::from_secs(30))
                    .err()
                    .context("foreign preparation file unexpectedly accepted")?;
            assert!(
                format!("{refused_foreign:#}").contains("foreign Sync preparation file refused"),
                "{foreign_name}: {refused_foreign:#}"
            );
            assert_eq!(fs::read(&foreign_path)?, b"foreign");
            fs::remove_file(&foreign_path)?;
        }
        fs::remove_file(config.join("key.pem"))?;
        let error = prepare(&state, &sources, Instant::now() + Duration::from_secs(30))
            .err()
            .context("uncertain generation unexpectedly succeeded")?;
        assert!(
            format!("{error:#}").contains("no identity was regenerated"),
            "{error:#}"
        );
        assert!(!config.join("key.pem").exists());
        assert_eq!(fs::read(config.join("cert.pem"))?, original[1]);
        assert_eq!(fs::read(config.join("config.xml"))?, original[0]);
        fs::remove_file(state.join("prepared-identity.json"))?;
        fs::remove_file(config.join(crate::sidecar::windows_preparation::IDENTITY_MARKER))?;
        let unpublished_foreign = stage.join("foreign-unpublished.txt");
        fs::write(&unpublished_foreign, b"foreign")?;
        let refused_unpublished =
            prepare(&state, &sources, Instant::now() + Duration::from_secs(30))
                .err()
                .context("unpublished foreign preparation file unexpectedly accepted")?;
        assert!(
            format!("{refused_unpublished:#}").contains("foreign Sync preparation file refused"),
            "{refused_unpublished:#}"
        );
        assert_eq!(fs::read(&unpublished_foreign)?, b"foreign");
        Ok(())
    }
}
