//! One-use fresh preparation intent. Creation is explicit, never on Settings open.
//! An interrupted attempt remains recovery pending; it cannot regenerate identity.
use crate::{
    daemon::DaemonIdentity,
    private,
    sidecar::{authority::Envelope, store::UnixStore, Binding},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::{
    ffi::OsString,
    fs::{self, TryLockError},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectReceipt {
    identity: DaemonIdentity,
    #[serde(default)]
    launch: Option<serde_json::Value>,
}

/// Exclusive lock stored in `state.parent()` (outside the movable `state` root)
/// so classification, set-aside rename, preparation, and Envelope publication
/// are serialized across threads and processes.
#[derive(Debug)]
pub struct PreparationLock {
    file: fs::File,
    parent_dev: u64,
    parent_ino: u64,
    state_name: OsString,
}

impl PreparationLock {
    pub fn acquire(state: &Path, deadline: Instant) -> Result<Self> {
        ensure!(plain_absolute(state), "plain absolute state root required");
        let parent = state.parent().context("missing state parent")?;
        let state_name = state
            .file_name()
            .context("missing state name")?
            .to_os_string();
        let state_label = state_name
            .to_str()
            .context("state directory name must be UTF-8")?;
        ensure!(
            !state_label.is_empty() && !state_label.contains('/') && !state_label.contains('\0'),
            "invalid state directory name"
        );
        let parent_fd = directory_at(parent)?;
        let parent_meta = parent_fd.metadata()?;
        let lock_name = format!(".{state_label}.prepare.lock");
        use rustix::fs::{openat, Mode, OFlags};
        let file = fs::File::from(openat(
            &parent_fd,
            lock_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let lock_meta = file.metadata()?;
        ensure!(
            lock_meta.is_file()
                && !lock_meta.file_type().is_symlink()
                && lock_meta.uid() == rustix::process::geteuid().as_raw()
                && lock_meta.mode() & 0o077 == 0,
            "private owned preparation lock required"
        );
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(Self {
                        file,
                        parent_dev: parent_meta.dev(),
                        parent_ino: parent_meta.ino(),
                        state_name,
                    });
                }
                Err(TryLockError::WouldBlock) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    ensure!(!left.is_zero(), "Sync preparation is already in progress");
                    std::thread::sleep(left.min(Duration::from_millis(2)));
                }
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }

    pub(crate) fn verify_covers(&self, state: &Path) -> Result<()> {
        ensure!(plain_absolute(state), "plain absolute state root required");
        let parent = state.parent().context("missing state parent")?;
        let name = state.file_name().context("missing state name")?;
        ensure!(
            name == self.state_name,
            "preparation lock does not cover this state directory"
        );
        let parent_meta = directory_at(parent)?.metadata()?;
        ensure!(
            parent_meta.dev() == self.parent_dev && parent_meta.ino() == self.parent_ino,
            "preparation lock parent directory changed"
        );
        Ok(())
    }
}

impl Drop for PreparationLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Directory and `preparation.json` created; no runtime or identity yet.
    #[default]
    Intent,
    /// Verified runtime binary copied and `provenance.json` written.
    RuntimeStaged,
    /// `syncthing generate` produced `config.xml`, `cert.pem`, and `key.pem`.
    IdentityGenerated,
    /// `config.xml` rewritten with private LAN defaults and ephemeral ports.
    Configured,
    /// `prepared-identity.json` and `runtime.json` written and verified.
    ReceiptWritten,
    /// First `Envelope` committed to `sidecar.json`.
    Committed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub schema: u32,
    pub installation: Uuid,
    pub instance: Uuid,
    #[serde(default)]
    pub stage: Stage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExistingState {
    /// `state` does not exist yet: ready for a fresh preparation.
    Absent,
    /// `sidecar.json` exists: active or normal recovery path.
    HasJournal,
    /// Interrupted first preparation before the first Envelope commit, with
    /// valid `preparation.json` (not `Committed`) and verified identity files.
    Resumable(Intent),
    /// Provably not-started, unrecoverable preparation: safe to set aside and
    /// start fresh.
    UnrecoverableNotStarted { reason: String },
    /// Ambiguous or potentially started/active state without `sidecar.json`:
    /// must never be resumed or set aside automatically.
    RecoveryRequired { reason: String },
}

fn plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
}

fn private_dir_ok(m: &fs::Metadata) -> bool {
    m.is_dir()
        && !m.file_type().is_symlink()
        && m.uid() == rustix::process::geteuid().as_raw()
        && m.mode() & 0o7077 == 0
}

fn is_syncthing_generate_temp(name: &str) -> bool {
    name.strip_prefix(".syncthing.tmp.")
        .is_some_and(|suffix| suffix.len() == 9 && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn is_generated_default_folder_path(path: &str) -> bool {
    if path == "~/Sync" {
        return true;
    }
    let candidate = Path::new(path);
    if let Some(home) = std::env::var_os("HOME") {
        if candidate == Path::new(&home).join("Sync") {
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(home) = super::account_home() {
        if candidate == home.join("Sync") {
            return true;
        }
    }
    false
}

/// Returns true only when any `<folder>` elements in `xml` are positively
/// identified as Syncthing's unconfigured generated default folder (never an
/// arbitrary user vault path, and never permitted at `Stage::Configured`+).
pub(crate) fn folders_safe_for_stage(xml: &xmltree::Element, stage: Stage) -> bool {
    let folders: Vec<&xmltree::Element> = xml
        .children
        .iter()
        .filter_map(|node| match node {
            xmltree::XMLNode::Element(el) if el.name == "folder" => Some(el),
            _ => None,
        })
        .collect();
    if folders.is_empty() {
        return true;
    }
    if stage >= Stage::Configured {
        return false;
    }
    if folders.len() != 1 {
        return false;
    }
    let folder = folders[0];
    let is_default_id = folder.attributes.get("id").map(String::as_str) == Some("default");
    let is_default_path = folder
        .attributes
        .get("path")
        .map(String::as_str)
        .is_some_and(is_generated_default_folder_path);
    let raw_gui_address = xml
        .get_child("gui")
        .and_then(|gui| gui.get_child("address"))
        .and_then(xmltree::Element::get_text)
        .as_deref()
        == Some("127.0.0.1:8384");
    let raw_listen_address = xml
        .get_child("options")
        .and_then(|opts| opts.get_child("listenAddress"))
        .and_then(xmltree::Element::get_text)
        .as_deref()
        == Some("default");
    is_default_id && is_default_path && raw_gui_address && raw_listen_address
}

fn read_intent(state: &Path) -> Result<Intent> {
    let intent: Intent = serde_json::from_slice(&private::read(&state.join("preparation.json"))?)
        .context("invalid preparation intent")?;
    ensure!(
        intent.schema == 1 && !intent.installation.is_nil() && !intent.instance.is_nil(),
        "invalid preparation intent fields"
    );
    Ok(intent)
}

/// Inspect an existing Sync state directory before Connect decides whether to
/// prepare fresh, resume an interrupted preparation, set aside a provably
/// not-started unrecoverable directory, or require manual recovery.
pub fn inspect(state: &Path) -> Result<ExistingState> {
    ensure!(plain_absolute(state), "plain absolute state root required");
    let root_meta = match fs::symlink_metadata(state) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ExistingState::Absent),
        Err(e) => return Err(e.into()),
    };
    if !private_dir_ok(&root_meta) {
        return Ok(ExistingState::RecoveryRequired {
            reason: "state directory is not a private owned directory".into(),
        });
    }
    let Ok(opened) = directory_at(state).and_then(|dir| Ok(dir.metadata()?)) else {
        return Ok(ExistingState::RecoveryRequired {
            reason: "state directory has a linked or inaccessible ancestor".into(),
        });
    };
    if opened.dev() != root_meta.dev() || opened.ino() != root_meta.ino() {
        return Ok(ExistingState::RecoveryRequired {
            reason: "state directory changed during inspection".into(),
        });
    }
    match fs::symlink_metadata(state.join("sidecar.json")) {
        Ok(_) => return Ok(ExistingState::HasJournal),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Negative controls: any artifact that only exists after launch authority
    // or daemon startup means the directory is NOT provably not-started.
    for marker in ["update.json", "managed-launch", "native-upgrade"] {
        match fs::symlink_metadata(state.join(marker)) {
            Ok(_) => {
                return Ok(ExistingState::RecoveryRequired {
                    reason: format!("state contains {marker} without a journal"),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    match fs::symlink_metadata(state.join("data")) {
        Ok(m) => {
            if !private_dir_ok(&m) {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "data directory is not private owned".into(),
                });
            }
            if fs::read_dir(state.join("data"))?.next().is_some() {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "data directory is not empty".into(),
                });
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut has_receipt = false;
    match fs::symlink_metadata(state.join("prepared-identity.json")) {
        Ok(_) => {
            has_receipt = true;
            let Ok(bytes) = private::read(&state.join("prepared-identity.json")) else {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "prepared identity receipt is unreadable".into(),
                });
            };
            let Ok(receipt) = serde_json::from_slice::<InspectReceipt>(&bytes) else {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "prepared identity receipt is structurally invalid".into(),
                });
            };
            if receipt.launch.is_some() {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "preparation already pinned a managed launch".into(),
                });
            }
            let valid_receipt = !receipt.identity.device_id.is_empty()
                && receipt.identity.config_file == state.join("config/config.xml")
                && receipt.identity.certificate_hash.len() == 64
                && receipt
                    .identity
                    .certificate_hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit());
            if !valid_receipt {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "prepared identity receipt has invalid fields".into(),
                });
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let has_selection = match fs::symlink_metadata(state.join("runtime.json")) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let intent = match fs::symlink_metadata(state.join("preparation.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if fs::read_dir(state)?.next().is_none() {
                return Ok(ExistingState::UnrecoverableNotStarted {
                    reason: "empty preparation directory".into(),
                });
            }
            return Ok(ExistingState::RecoveryRequired {
                reason: "state directory has no preparation intent".into(),
            });
        }
        Err(e) => return Err(e.into()),
        Ok(m) => {
            if !m.is_file()
                || m.file_type().is_symlink()
                || m.uid() != rustix::process::geteuid().as_raw()
                || m.mode() & 0o077 != 0
            {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "preparation intent is not a private file".into(),
                });
            }
            if m.len() == 0 {
                let only_intent = fs::read_dir(state)?
                    .collect::<std::io::Result<Vec<_>>>()?
                    .len()
                    == 1;
                return if only_intent {
                    Ok(ExistingState::UnrecoverableNotStarted {
                        reason: "empty preparation intent".into(),
                    })
                } else {
                    Ok(ExistingState::RecoveryRequired {
                        reason: "empty preparation intent with leftover state".into(),
                    })
                };
            }
            let Ok(intent) = read_intent(state) else {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "preparation intent is unreadable".into(),
                });
            };
            if intent.stage == Stage::Committed {
                return Ok(ExistingState::RecoveryRequired {
                    reason: "committed preparation is missing its journal".into(),
                });
            }
            intent
        }
    };
    let can_set_aside_pre_generation =
        !has_receipt && !has_selection && intent.stage < Stage::IdentityGenerated;
    let config = state.join("config");
    match fs::symlink_metadata(&config) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if can_set_aside_pre_generation {
                Ok(ExistingState::UnrecoverableNotStarted {
                    reason: "interrupted before identity generation".into(),
                })
            } else {
                Ok(ExistingState::RecoveryRequired {
                    reason: "config directory missing after identity or receipt stage".into(),
                })
            };
        }
        Err(e) => return Err(e.into()),
        Ok(m) if !private_dir_ok(&m) => {
            return Ok(ExistingState::RecoveryRequired {
                reason: "config directory is not private owned".into(),
            });
        }
        Ok(_) => {}
    }
    let mut present_count = 0usize;
    let mut all_valid_files = true;
    for name in ["config.xml", "cert.pem", "key.pem"] {
        match fs::symlink_metadata(config.join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                all_valid_files = false;
            }
            Err(e) => return Err(e.into()),
            Ok(m) => {
                present_count += 1;
                if !m.is_file()
                    || m.file_type().is_symlink()
                    || m.uid() != rustix::process::geteuid().as_raw()
                {
                    return Ok(ExistingState::RecoveryRequired {
                        reason: format!("generated {name} is foreign or linked"),
                    });
                }
                if m.len() == 0 {
                    all_valid_files = false;
                }
            }
        }
    }
    if present_count == 0 {
        let only_temp_files = fs::read_dir(&config)?
            .collect::<std::io::Result<Vec<_>>>()?
            .iter()
            .all(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(is_syncthing_generate_temp)
            });
        return if can_set_aside_pre_generation && only_temp_files {
            Ok(ExistingState::UnrecoverableNotStarted {
                reason: "interrupted before identity files were created".into(),
            })
        } else {
            Ok(ExistingState::RecoveryRequired {
                reason: "config directory has unexpected contents or inconsistent stage".into(),
            })
        };
    }
    // Fail closed once any identity file exists: never classify partial,
    // malformed, or missing-key identity state as safe to rename and regenerate.
    if !all_valid_files {
        return Ok(ExistingState::RecoveryRequired {
            reason: "partial or empty identity files require recovery".into(),
        });
    }
    let Ok(xml_bytes) = private::public_file(&config.join("config.xml")) else {
        return Ok(ExistingState::RecoveryRequired {
            reason: "generated config.xml is unreadable".into(),
        });
    };
    let Ok(xml) = xmltree::Element::parse(xml_bytes.as_slice()) else {
        return Ok(ExistingState::RecoveryRequired {
            reason: "generated config.xml is malformed".into(),
        });
    };
    let valid_structure = xml.name == "configuration"
        && xml
            .get_child("gui")
            .and_then(|gui| gui.get_child("apikey"))
            .and_then(xmltree::Element::get_text)
            .is_some_and(|key| !key.is_empty())
        && xml.get_child("options").is_some();
    if !valid_structure {
        return Ok(ExistingState::RecoveryRequired {
            reason: "generated config.xml is missing required fields".into(),
        });
    }
    if !folders_safe_for_stage(&xml, intent.stage) {
        return Ok(ExistingState::RecoveryRequired {
            reason: "config.xml contains configured or unexpected vault folders".into(),
        });
    }
    Ok(ExistingState::Resumable(intent))
}

/// Record monotonic progress in `preparation.json` for an active preparation.
pub fn record_stage(state: &Path, installation: Uuid, instance: Uuid, stage: Stage) -> Result<()> {
    ensure!(plain_absolute(state), "plain absolute state root required");
    let root_meta = directory_at(state)?.metadata()?;
    ensure!(
        private_dir_ok(&root_meta),
        "private owned state root required"
    );
    let current = read_intent(state)?;
    ensure!(
        current.installation == installation && current.instance == instance,
        "preparation intent changed"
    );
    ensure!(
        current.stage != Stage::Committed,
        "committed preparation stage cannot be modified"
    );
    ensure!(stage >= current.stage, "preparation stage cannot regress");
    if stage == current.stage {
        return Ok(());
    }
    let updated = Intent {
        schema: 1,
        installation,
        instance,
        stage,
    };
    private::write(
        &state.join("preparation.json"),
        &serde_json::to_vec(&updated)?,
    )?;
    Ok(())
}

/// Complete a previously interrupted preparation whose identity files are
/// intact, preserving its original installation/instance identifiers and
/// committing the first Envelope. Callers must hold [`PreparationLock`] from
/// before [`inspect`] through this call.
pub fn resume(
    state: &Path,
    expected: &Intent,
    deadline: Instant,
    lock: &PreparationLock,
    complete: impl FnOnce(&Intent) -> Result<Binding>,
) -> Result<Binding> {
    lock.verify_covers(state)?;
    resume_with_clock(state, expected, deadline, complete, Instant::now)
}

fn resume_with_clock(
    state: &Path,
    expected: &Intent,
    deadline: Instant,
    complete: impl FnOnce(&Intent) -> Result<Binding>,
    mut now: impl FnMut() -> Instant,
) -> Result<Binding> {
    ensure!(now() < deadline, "preparation deadline elapsed");
    ensure!(plain_absolute(state), "plain absolute state root required");
    let root_fd = directory_at(state)?;
    let opened = root_fd.metadata()?;
    ensure!(private_dir_ok(&opened), "private owned state root required");
    ensure!(
        inspect(state)? == ExistingState::Resumable(expected.clone()),
        "recovery pending: preparation state changed before resume"
    );
    ensure!(now() < deadline, "preparation deadline elapsed");
    let binding = complete(expected)?;
    ensure!(now() < deadline, "preparation deadline elapsed");
    let m = directory_at(state)?.metadata()?;
    ensure!(
        m.dev() == opened.dev() && m.ino() == opened.ino(),
        "recovery pending: preparation root replaced"
    );
    ensure!(private_dir_ok(&m), "private owned state root required");
    ensure!(
        binding.installation == expected.installation
            && binding.instance == expected.instance
            && Path::new(&binding.state_directory) == state
            && binding.owner == rustix::process::geteuid().as_raw().to_string()
            && !binding.device_identity.is_empty(),
        "prepared binding changed"
    );
    let store = UnixStore::open_existing(state)?;
    let mut tx = store.begin(deadline)?;
    ensure!(
        tx.current()?.is_none(),
        "recovery pending: preparation already has authority"
    );
    ensure!(now() < deadline, "preparation deadline elapsed");
    tx.commit(Envelope::first_with_launch(binding.clone()))?;
    let _ = record_stage(
        state,
        expected.installation,
        expected.instance,
        Stage::Committed,
    );
    Ok(binding)
}

/// Move a provably not-started, unrecoverable preparation directory aside to
/// `Sync.incomplete-<timestamp>` so a fresh preparation can start cleanly.
/// Callers must hold [`PreparationLock`] across [`inspect`], this call, and
/// any follow-up [`fresh_with_lock`].
pub fn set_aside_incomplete(state: &Path, lock: &PreparationLock) -> Result<PathBuf> {
    lock.verify_covers(state)?;
    let status = inspect(state)?;
    ensure!(
        matches!(status, ExistingState::UnrecoverableNotStarted { .. }),
        "refusing to set aside state that is not a provably not-started incomplete preparation"
    );
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let mut aside = state.with_file_name(format!("Sync.incomplete-{ts}"));
    if fs::symlink_metadata(&aside).is_ok() {
        let mut found = None;
        for suffix in 1..=100 {
            let candidate = state.with_file_name(format!("Sync.incomplete-{ts}-{suffix}"));
            if fs::symlink_metadata(&candidate).is_err() {
                found = Some(candidate);
                break;
            }
        }
        aside = found.context("too many incomplete Sync backups in this second")?;
    }
    fs::rename(state, &aside)?;
    if let Some(parent) = state.parent() {
        let _ = fs::File::open(parent).and_then(|f| f.sync_all());
    }
    Ok(aside)
}

fn directory_flags() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}
fn directory_at(path: &Path) -> Result<fs::File> {
    use rustix::fs::{openat, Mode, CWD};
    let mut directory = fs::File::from(openat(CWD, "/", directory_flags(), Mode::empty())?);
    for component in path.components() {
        if let Component::Normal(name) = component {
            directory = fs::File::from(openat(&directory, name, directory_flags(), Mode::empty())?);
        }
    }
    Ok(directory)
}

/// Call only after explicit opt-in and trusted package verification. The callback
/// prepares offline payload/configuration, never registers or starts a daemon.
/// The account root MUST be new: an existing root without a journal is uncertainty,
/// not permission to generate another identity. No automatic resume is offered.
pub fn fresh(
    state: &Path,
    deadline: Instant,
    prepare: impl FnOnce(Uuid, Uuid) -> Result<Binding>,
) -> Result<Binding> {
    let lock = PreparationLock::acquire(state, deadline)?;
    fresh_with_lock(state, deadline, &lock, prepare)
}

/// Same as [`fresh`], using an already-held [`PreparationLock`] so a caller
/// can serialize [`inspect`], [`set_aside_incomplete`], and fresh creation
/// under a single uninterrupted lock.
pub fn fresh_with_lock(
    state: &Path,
    deadline: Instant,
    lock: &PreparationLock,
    prepare: impl FnOnce(Uuid, Uuid) -> Result<Binding>,
) -> Result<Binding> {
    lock.verify_covers(state)?;
    fresh_with_clock(state, deadline, prepare, Instant::now)
}

fn fresh_with_clock(
    state: &Path,
    deadline: Instant,
    prepare: impl FnOnce(Uuid, Uuid) -> Result<Binding>,
    mut now: impl FnMut() -> Instant,
) -> Result<Binding> {
    ensure!(now() < deadline, "preparation deadline elapsed");
    ensure!(
        state.is_absolute()
            && state
                .components()
                .all(|c| !matches!(c, Component::ParentDir | Component::CurDir)),
        "plain absolute state root required"
    );
    let parent = state.parent().context("missing state parent")?;
    use rustix::fs::{mkdirat, openat, Mode, OFlags};
    let parent_fd = directory_at(parent)?;
    let name = state.file_name().context("missing state name")?;
    mkdirat(&parent_fd, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)
        .context("recovery pending: state already exists or cannot be created")?;
    // All creation and flushes stay bound to the opened directory chain.
    // A crash retains this root, even before the intent is complete.
    let root_fd = fs::File::from(openat(&parent_fd, name, directory_flags(), Mode::empty())?);
    let created = root_fd.metadata()?;
    let installation = Uuid::new_v4();
    let instance = Uuid::new_v4();
    let mut intent = fs::File::from(openat(
        &root_fd,
        "preparation.json",
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    let initial = Intent {
        schema: 1,
        installation,
        instance,
        stage: Stage::Intent,
    };
    intent.write_all(&serde_json::to_vec(&initial)?)?;
    intent.sync_all()?;
    root_fd.sync_all()?;
    parent_fd.sync_all()?;
    ensure!(now() < deadline, "preparation deadline elapsed");
    let binding = prepare(installation, instance)?;
    ensure!(now() < deadline, "preparation deadline elapsed");
    let m = directory_at(state)?.metadata()?;
    ensure!(
        m.dev() == created.dev() && m.ino() == created.ino(),
        "recovery pending: preparation root replaced"
    );
    ensure!(
        m.is_dir()
            && !m.file_type().is_symlink()
            && m.uid() == rustix::process::geteuid().as_raw()
            && m.mode() & 0o7077 == 0,
        "private owned state root required"
    );
    ensure!(
        binding.installation == installation
            && binding.instance == instance
            && Path::new(&binding.state_directory) == state
            && binding.owner == rustix::process::geteuid().as_raw().to_string()
            && !binding.device_identity.is_empty(),
        "prepared binding changed"
    );
    let store = UnixStore::open_existing(state)?;
    let mut tx = store.begin(deadline)?;
    ensure!(
        tx.current()?.is_none(),
        "recovery pending: preparation already has authority"
    );
    // Lock acquisition and journal reads also consume the preparation budget.
    // Retain the intent for explicit recovery if that budget expired: publishing
    // launch authority here would turn a timed-out attempt into a prepared one.
    ensure!(now() < deadline, "preparation deadline elapsed");
    tx.commit(Envelope::first_with_launch(binding.clone()))?;
    let _ = record_stage(state, installation, instance, Stage::Committed);
    Ok(binding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        os::unix::fs::{symlink, DirBuilderExt},
        time::Duration,
    };
    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }
    fn binding(state: &Path, installation: Uuid, instance: Uuid) -> Binding {
        Binding {
            installation,
            instance,
            owner: rustix::process::geteuid().as_raw().to_string(),
            supervisor: "/fixture/helper".into(),
            state_directory: state.to_str().unwrap().into(),
            device_identity: "fixture".into(),
        }
    }
    #[test]
    fn explicit_fresh_attempt_persists_intent_before_payload_and_never_repeats() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().canonicalize()?.join("new-state");
        let calls = Cell::new(0);
        let saved = fresh(&state, soon(), |installation, instance| {
            calls.set(calls.get() + 1);
            assert!(state.join("preparation.json").is_file());
            assert!(!state.join("sidecar.json").exists());
            Ok(binding(&state, installation, instance))
        })?;
        assert!(fresh(&state, soon(), |_, _| {
            calls.set(calls.get() + 1);
            unreachable!()
        })
        .is_err());
        assert_eq!(calls.get(), 1);
        let store = UnixStore::open_existing(&state)?;
        let tx = store.begin(soon())?;
        assert_eq!(tx.current()?.unwrap().binding(), &saved);
        assert_eq!(
            tx.current()?
                .unwrap()
                .launch_registration()
                .unwrap()
                .phase(),
            crate::sidecar::authority::launch::Phase::Ready
        );
        Ok(())
    }
    #[test]
    fn failed_or_missing_preparation_cannot_regenerate_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        for partial in [false, true] {
            let state = root.join(if partial { "partial" } else { "existing" });
            if partial {
                assert!(fresh(&state, soon(), |_, _| anyhow::bail!(
                    "injected offline failure"
                ))
                .is_err());
            } else {
                fs::create_dir(&state)?;
            }
            assert!(fresh(&state, soon(), |_, _| panic!("must not regenerate")).is_err());
            assert!(!state.join("sidecar.json").exists());
        }
        Ok(())
    }
    #[test]
    fn cancelled_payload_retains_original_intent_without_authority() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().canonicalize()?.join("cancelled");
        let mut original = Vec::new();
        let error = fresh(&state, soon(), |_, _| {
            original = fs::read(state.join("preparation.json"))?;
            anyhow::bail!("preparation cancelled")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "preparation cancelled");
        let intent: serde_json::Value = serde_json::from_slice(&original)?;
        assert!(Uuid::parse_str(intent["installation"].as_str().unwrap()).is_ok());
        assert!(Uuid::parse_str(intent["instance"].as_str().unwrap()).is_ok());
        assert!(fresh(&state, soon(), |_, _| panic!("must not regenerate")).is_err());
        assert_eq!(fs::read(state.join("preparation.json"))?, original);
        let store = UnixStore::open_existing(&state)?;
        assert!(store.begin(soon())?.current()?.is_none());
        assert!(!state.join("sidecar.json").exists());
        Ok(())
    }

    #[test]
    fn timeout_at_each_preparation_boundary_never_publishes_authority() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        // The final boundary is after acquiring the store lock and reading its
        // journal. Inject time rather than relying on scheduler or disk latency.
        for expire_at in 1..=4 {
            let state = root.join(format!("timeout-{expire_at}"));
            let before = Instant::now();
            let deadline = before + Duration::from_secs(60);
            let checks = Cell::new(0);
            let called = Cell::new(false);
            let result = fresh_with_clock(
                &state,
                deadline,
                |installation, instance| {
                    called.set(true);
                    Ok(binding(&state, installation, instance))
                },
                || {
                    checks.set(checks.get() + 1);
                    if checks.get() == expire_at {
                        deadline
                    } else {
                        before
                    }
                },
            );
            assert!(result.unwrap_err().to_string().contains("deadline elapsed"));
            assert_eq!(checks.get(), expire_at);
            assert_eq!(called.get(), expire_at >= 3);
            assert!(!state.join("sidecar.json").exists());
            if expire_at == 1 {
                assert!(!state.exists());
                // A pre-intent timeout is retryable with a fresh explicit attempt.
                fresh(&state, soon(), |a, b| Ok(binding(&state, a, b)))?;
            } else {
                let intent = fs::read(state.join("preparation.json"))?;
                assert!(fresh(&state, soon(), |_, _| panic!("must not regenerate")).is_err());
                assert_eq!(fs::read(state.join("preparation.json"))?, intent);
                let store = UnixStore::open_existing(&state)?;
                assert!(store.begin(soon())?.current()?.is_none());
            }
        }
        // Positive control: all boundaries within budget publish Ready authority.
        let state = root.join("within-budget");
        let before = Instant::now();
        fresh_with_clock(&state, soon(), |a, b| Ok(binding(&state, a, b)), || before)?;
        let store = UnixStore::open_existing(&state)?;
        assert!(store.begin(soon())?.current()?.is_some());
        Ok(())
    }

    #[test]
    fn changed_binding_or_replaced_root_never_publishes_launch_authority() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        for replace in [false, true] {
            let state = root.join(if replace { "replaced" } else { "wrong-binding" });
            assert!(fresh(&state, soon(), |installation, instance| {
                let mut prepared = binding(&state, installation, instance);
                if replace {
                    fs::rename(&state, root.join("retained-original"))?;
                    fs::DirBuilder::new().mode(0o700).create(&state)?;
                } else {
                    prepared.instance = Uuid::new_v4();
                }
                Ok(prepared)
            })
            .is_err());
            assert!(!state.join("sidecar.json").exists());
        }
        Ok(())
    }
    #[test]
    fn symlinked_ancestor_cannot_redirect_fresh_intent() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        let real = root.join("real");
        fs::create_dir(&real)?;
        symlink(&real, root.join("alias"))?;
        assert!(fresh(&root.join("alias/state"), soon(), |_, _| panic!(
            "must not prepare through link"
        ))
        .is_err());
        assert!(!real.join("state").exists());
        // Positive control: the real directory remains usable.
        let state = real.join("state");
        fresh(&state, soon(), |a, b| Ok(binding(&state, a, b)))?;
        Ok(())
    }

    fn write_generated_identity(state: &Path, config_xml: &str) -> Result<()> {
        let config = state.join("config");
        fs::DirBuilder::new().mode(0o700).create(&config)?;
        fs::write(config.join("config.xml"), config_xml)?;
        fs::write(config.join("cert.pem"), b"fixture-certificate\n")?;
        fs::write(config.join("key.pem"), b"fixture-private-key\n")?;
        Ok(())
    }

    const RAW_CONFIG_XML: &str = r#"<configuration><folder id="default" path="~/Sync"/><gui tls="false"><address>127.0.0.1:8384</address><apikey>fixture-key</apikey></gui><options><listenAddress>default</listenAddress></options></configuration>"#;
    const CONFIGURED_XML: &str = r#"<configuration><gui tls="false"><address>127.0.0.1:18384</address><apikey>fixture-key</apikey></gui><options><globalAnnounceEnabled>false</globalAnnounceEnabled><localAnnounceEnabled>true</localAnnounceEnabled><natEnabled>false</natEnabled><relaysEnabled>false</relaysEnabled><startBrowser>false</startBrowser><autoUpgradeIntervalH>0</autoUpgradeIntervalH><urAccepted>-1</urAccepted><crashReportingEnabled>false</crashReportingEnabled><listenAddress>tcp://0.0.0.0:22001</listenAddress></options></configuration>"#;

    #[test]
    fn interrupted_preparation_with_valid_config_resumes_to_envelope() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;
        for (name, stage_to_record, xml, legacy_intent) in [
            (
                "after-generate",
                Some(Stage::IdentityGenerated),
                RAW_CONFIG_XML,
                false,
            ),
            (
                "after-configure",
                Some(Stage::Configured),
                CONFIGURED_XML,
                false,
            ),
            (
                "after-receipt",
                Some(Stage::ReceiptWritten),
                CONFIGURED_XML,
                false,
            ),
            ("legacy-no-stage", None, CONFIGURED_XML, true),
        ] {
            let state = root.join(name);
            let mut captured = None;
            let err = fresh(&state, soon(), |installation, instance| {
                captured = Some((installation, instance));
                write_generated_identity(&state, xml)?;
                if let Some(stage) = stage_to_record {
                    record_stage(&state, installation, instance, stage)?;
                }
                if legacy_intent {
                    // Simulate pre-#3314 preparation.json without a "stage" field.
                    fs::write(
                        state.join("preparation.json"),
                        serde_json::to_vec(&serde_json::json!({
                            "schema": 1,
                            "installation": installation,
                            "instance": instance,
                        }))?,
                    )?;
                }
                anyhow::bail!("simulated crash before Envelope commit")
            })
            .unwrap_err();
            assert!(err.to_string().contains("simulated crash"), "{name}: {err}");
            let (installation, instance) = captured.unwrap();
            let inspected = inspect(&state)?;
            let ExistingState::Resumable(intent) = inspected else {
                panic!("{name}: expected Resumable, got {inspected:?}");
            };
            assert_eq!(intent.installation, installation);
            assert_eq!(intent.instance, instance);
            assert_eq!(
                intent.stage,
                stage_to_record.unwrap_or(Stage::Intent),
                "{name}"
            );
            let cert_before = fs::read(state.join("config/cert.pem"))?;
            let key_before = fs::read(state.join("config/key.pem"))?;

            let lock = PreparationLock::acquire(&state, soon())?;
            let resumed = resume(&state, &intent, soon(), &lock, |seen| {
                assert_eq!(seen, &intent);
                record_stage(
                    &state,
                    seen.installation,
                    seen.instance,
                    Stage::ReceiptWritten,
                )?;
                Ok(binding(&state, seen.installation, seen.instance))
            })?;
            drop(lock);
            assert_eq!(resumed.installation, installation);
            assert_eq!(resumed.instance, instance);
            assert_eq!(fs::read(state.join("config/cert.pem"))?, cert_before);
            assert_eq!(fs::read(state.join("config/key.pem"))?, key_before);
            assert_eq!(inspect(&state)?, ExistingState::HasJournal);
            let store = UnixStore::open_existing(&state)?;
            let tx = store.begin(soon())?;
            let env = tx.current()?.expect("Envelope must be committed");
            assert_eq!(env.binding(), &resumed);
            assert_eq!(
                env.launch_registration().unwrap().phase(),
                crate::sidecar::authority::launch::Phase::Ready
            );
        }
        Ok(())
    }

    #[test]
    fn provably_not_started_unrecoverable_preparation_sets_aside_and_starts_fresh() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;

        // 1. Empty directory (crash right after mkdir).
        let empty = root.join("Sync-empty");
        fs::DirBuilder::new().mode(0o700).create(&empty)?;
        {
            let lock = PreparationLock::acquire(&empty, soon())?;
            assert!(matches!(
                inspect(&empty)?,
                ExistingState::UnrecoverableNotStarted { .. }
            ));
            let aside1 = set_aside_incomplete(&empty, &lock)?;
            assert!(aside1.is_dir());
            assert!(!empty.exists());
            fresh_with_lock(&empty, soon(), &lock, |a, b| Ok(binding(&empty, a, b)))?;
            assert_eq!(inspect(&empty)?, ExistingState::HasJournal);
        }

        // 2. Crashed after preparation.json with no config/.
        let no_config = root.join("Sync-no-config");
        assert!(fresh(&no_config, soon(), |_, _| anyhow::bail!("early fail")).is_err());
        let aside2 = {
            let lock = PreparationLock::acquire(&no_config, soon())?;
            assert!(matches!(
                inspect(&no_config)?,
                ExistingState::UnrecoverableNotStarted { .. }
            ));
            let aside = set_aside_incomplete(&no_config, &lock)?;
            assert!(aside.is_dir());
            assert!(!no_config.exists());
            fresh_with_lock(&no_config, soon(), &lock, |a, b| {
                Ok(binding(&no_config, a, b))
            })?;
            aside
        };

        // 3. Crashed at RuntimeStaged with empty config/ (or only .syncthing.tmp.*).
        let pre_generate = root.join("Sync-pre-generate");
        assert!(fresh(&pre_generate, soon(), |installation, instance| {
            let config = pre_generate.join("config");
            fs::DirBuilder::new().mode(0o700).create(&config)?;
            fs::write(config.join(".syncthing.tmp.123456789"), b"partial")?;
            record_stage(&pre_generate, installation, instance, Stage::RuntimeStaged)?;
            anyhow::bail!("crashed before generate wrote identity files")
        })
        .is_err());
        let aside3 = {
            let lock = PreparationLock::acquire(&pre_generate, soon())?;
            assert!(matches!(
                inspect(&pre_generate)?,
                ExistingState::UnrecoverableNotStarted { .. }
            ));
            let aside = set_aside_incomplete(&pre_generate, &lock)?;
            assert!(aside.is_dir());
            assert_ne!(aside2, aside, "same-second set-aside must not collide");
            fresh_with_lock(&pre_generate, soon(), &lock, |a, b| {
                Ok(binding(&pre_generate, a, b))
            })?;
            aside
        };
        assert!(aside3.is_dir());
        Ok(())
    }

    #[test]
    fn active_or_started_state_is_never_clobbered_or_resumed() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path().canonicalize()?;

        // 1. Committed journal with missing config.xml must NEVER be set aside.
        let active_no_cfg = root.join("active-no-cfg");
        fresh(&active_no_cfg, soon(), |a, b| {
            Ok(binding(&active_no_cfg, a, b))
        })?;
        assert_eq!(inspect(&active_no_cfg)?, ExistingState::HasJournal);
        {
            let lock = PreparationLock::acquire(&active_no_cfg, soon())?;
            assert!(set_aside_incomplete(&active_no_cfg, &lock).is_err());
        }
        assert!(active_no_cfg.is_dir());

        // 2. managed-launch present without sidecar.json -> RecoveryRequired, never set aside.
        let with_launch = root.join("with-managed-launch");
        assert!(fresh(&with_launch, soon(), |_, _| {
            write_generated_identity(&with_launch, CONFIGURED_XML)?;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(with_launch.join("managed-launch"))?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&with_launch)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&with_launch, soon())?;
            assert!(set_aside_incomplete(&with_launch, &lock).is_err());
        }

        // 3. Non-empty data/ without sidecar.json -> RecoveryRequired, never set aside.
        let with_data = root.join("with-data");
        assert!(fresh(&with_data, soon(), |_, _| {
            let data = with_data.join("data");
            fs::DirBuilder::new().mode(0o700).create(&data)?;
            fs::write(data.join("index-v0.14.0.db"), b"db")?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&with_data)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&with_data, soon())?;
            assert!(set_aside_incomplete(&with_data, &lock).is_err());
        }

        // 4. prepared-identity.json with launch: Some(...) -> RecoveryRequired.
        let with_pinned = root.join("with-pinned");
        assert!(fresh(&with_pinned, soon(), |_, _| {
            write_generated_identity(&with_pinned, CONFIGURED_XML)?;
            private::write(
                &with_pinned.join("prepared-identity.json"),
                &serde_json::to_vec(&serde_json::json!({
                    "identity": {
                        "config_file": with_pinned.join("config/config.xml"),
                        "device_id": "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA",
                        "certificate_hash": "0".repeat(64)
                    },
                    "launch": { "some": "reference" }
                }))?,
            )?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&with_pinned)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&with_pinned, soon())?;
            assert!(set_aside_incomplete(&with_pinned, &lock).is_err());
        }

        // 5. update.json present without sidecar.json -> RecoveryRequired.
        let with_update = root.join("with-update");
        assert!(fresh(&with_update, soon(), |_, _| {
            fs::write(with_update.join("update.json"), b"{}")?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&with_update)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&with_update, soon())?;
            assert!(set_aside_incomplete(&with_update, &lock).is_err());
        }

        // 6. preparation.json marked Committed without sidecar.json -> RecoveryRequired.
        let committed_no_journal = root.join("committed-no-journal");
        assert!(
            fresh(&committed_no_journal, soon(), |installation, instance| {
                write_generated_identity(&committed_no_journal, CONFIGURED_XML)?;
                private::write(
                    &committed_no_journal.join("preparation.json"),
                    &serde_json::to_vec(&Intent {
                        schema: 1,
                        installation,
                        instance,
                        stage: Stage::Committed,
                    })?,
                )?;
                anyhow::bail!("stop")
            })
            .is_err()
        );
        assert!(matches!(
            inspect(&committed_no_journal)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&committed_no_journal, soon())?;
            assert!(set_aside_incomplete(&committed_no_journal, &lock).is_err());
        }

        // 7. User vault folder in config.xml -> RecoveryRequired, never set aside or resumed.
        let user_vault = root.join("user-vault");
        assert!(fresh(&user_vault, soon(), |_, _| {
            write_generated_identity(
                &user_vault,
                r#"<configuration><folder id="real-vault" path="/Users/me/Vault"/><gui tls="false"><address>127.0.0.1:18384</address><apikey>k</apikey></gui><options><listenAddress>tcp://0.0.0.0:22001</listenAddress></options></configuration>"#,
            )?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&user_vault)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&user_vault, soon())?;
            assert!(set_aside_incomplete(&user_vault, &lock).is_err());
        }

        // 7b. Folder named "default" at Stage::Configured (even with intact identity files)
        // contradicts Stage::Configured because configuration strips all folders -> RecoveryRequired.
        let default_at_configured = root.join("default-at-configured");
        assert!(fresh(&default_at_configured, soon(), |installation, instance| {
            write_generated_identity(
                &default_at_configured,
                r#"<configuration><folder id="default" path="/Users/me/Vault"/><gui tls="false"><address>127.0.0.1:18384</address><apikey>k</apikey></gui><options><listenAddress>tcp://0.0.0.0:22001</listenAddress></options></configuration>"#,
            )?;
            record_stage(
                &default_at_configured,
                installation,
                instance,
                Stage::Configured,
            )?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&default_at_configured)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&default_at_configured, soon())?;
            assert!(set_aside_incomplete(&default_at_configured, &lock).is_err());
        }

        // 7c. Folder named "default" pointing at a user vault path even at Stage::IdentityGenerated
        // must never be stripped or resumed -> RecoveryRequired.
        let default_user_path_early = root.join("default-user-path-early");
        assert!(fresh(&default_user_path_early, soon(), |installation, instance| {
            write_generated_identity(
                &default_user_path_early,
                r#"<configuration><folder id="default" path="/Users/me/Vault"/><gui tls="false"><address>127.0.0.1:8384</address><apikey>k</apikey></gui><options><listenAddress>default</listenAddress></options></configuration>"#,
            )?;
            record_stage(
                &default_user_path_early,
                installation,
                instance,
                Stage::IdentityGenerated,
            )?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&default_user_path_early)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&default_user_path_early, soon())?;
            assert!(set_aside_incomplete(&default_user_path_early, &lock).is_err());
        }

        // 8. Combined negative control: user vault config + missing key.pem -> RecoveryRequired.
        let vault_missing_key = root.join("vault-missing-key");
        assert!(fresh(&vault_missing_key, soon(), |_, _| {
            let config = vault_missing_key.join("config");
            fs::DirBuilder::new().mode(0o700).create(&config)?;
            fs::write(
                config.join("config.xml"),
                r#"<configuration><folder id="real-vault" path="/Users/me/Vault"/><gui tls="false"><address>127.0.0.1:18384</address><apikey>k</apikey></gui><options><listenAddress>tcp://0.0.0.0:22001</listenAddress></options></configuration>"#,
            )?;
            fs::write(config.join("cert.pem"), b"fixture-certificate\n")?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&vault_missing_key)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&vault_missing_key, soon())?;
            assert!(set_aside_incomplete(&vault_missing_key, &lock).is_err());
        }

        // 9. Malformed XML -> RecoveryRequired (fail closed, never set aside).
        let malformed_xml = root.join("malformed-xml");
        assert!(fresh(&malformed_xml, soon(), |_, _| {
            write_generated_identity(&malformed_xml, "<configuration><gui")?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&malformed_xml)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&malformed_xml, soon())?;
            assert!(set_aside_incomplete(&malformed_xml, &lock).is_err());
        }

        // 10. Missing required XML fields (no apikey / no options) -> RecoveryRequired.
        let missing_xml_fields = root.join("missing-xml-fields");
        assert!(fresh(&missing_xml_fields, soon(), |_, _| {
            write_generated_identity(&missing_xml_fields, "<configuration><gui/></configuration>")?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&missing_xml_fields)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&missing_xml_fields, soon())?;
            assert!(set_aside_incomplete(&missing_xml_fields, &lock).is_err());
        }

        // 11. Structurally invalid receipt ({}) + missing config -> RecoveryRequired.
        let invalid_receipt = root.join("invalid-receipt");
        assert!(fresh(&invalid_receipt, soon(), |_, _| {
            private::write(&invalid_receipt.join("prepared-identity.json"), b"{}")?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&invalid_receipt)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&invalid_receipt, soon())?;
            assert!(set_aside_incomplete(&invalid_receipt, &lock).is_err());
        }

        // 12. Valid receipt + missing config -> RecoveryRequired.
        let receipt_no_config = root.join("receipt-no-config");
        assert!(fresh(&receipt_no_config, soon(), |_, _| {
            private::write(
                &receipt_no_config.join("prepared-identity.json"),
                &serde_json::to_vec(&serde_json::json!({
                    "identity": {
                        "config_file": receipt_no_config.join("config/config.xml"),
                        "device_id": "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA",
                        "certificate_hash": "0".repeat(64)
                    }
                }))?,
            )?;
            anyhow::bail!("stop")
        })
        .is_err());
        assert!(matches!(
            inspect(&receipt_no_config)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&receipt_no_config, soon())?;
            assert!(set_aside_incomplete(&receipt_no_config, &lock).is_err());
        }

        // 13. Unknown files without preparation.json -> RecoveryRequired.
        let unknown = root.join("unknown");
        fs::DirBuilder::new().mode(0o700).create(&unknown)?;
        fs::write(unknown.join("stranger.txt"), b"keep")?;
        assert!(matches!(
            inspect(&unknown)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&unknown, soon())?;
            assert!(set_aside_incomplete(&unknown, &lock).is_err());
        }

        // 14. Symlinked state directory -> RecoveryRequired.
        let real = root.join("real-target");
        fs::DirBuilder::new().mode(0o700).create(&real)?;
        let link = root.join("linked-state");
        symlink(&real, &link)?;
        assert!(matches!(
            inspect(&link)?,
            ExistingState::RecoveryRequired { .. }
        ));
        {
            let lock = PreparationLock::acquire(&link, soon())?;
            assert!(set_aside_incomplete(&link, &lock).is_err());
        }

        Ok(())
    }

    #[test]
    fn concurrent_connect_on_resumable_root_is_serialized_without_overlapping_writes() -> Result<()>
    {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        };
        let root = tempfile::tempdir()?;
        let state = root.path().canonicalize()?.join("Sync");
        let mut expected_ids = None;
        assert!(fresh(&state, soon(), |installation, instance| {
            expected_ids = Some((installation, instance));
            write_generated_identity(&state, CONFIGURED_XML)?;
            record_stage(&state, installation, instance, Stage::Configured)?;
            anyhow::bail!("interrupted before commit")
        })
        .is_err());
        let (installation, instance) = expected_ids.unwrap();

        let writes = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let state_a = state.clone();
        let writes_a = writes.clone();
        let thread_a = std::thread::spawn(move || -> Result<Binding> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let lock = PreparationLock::acquire(&state_a, deadline)?;
            let ExistingState::Resumable(intent) = inspect(&state_a)? else {
                anyhow::bail!("thread A expected Resumable");
            };
            resume(&state_a, &intent, deadline, &lock, |seen| {
                writes_a.fetch_add(1, Ordering::SeqCst);
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                record_stage(
                    &state_a,
                    seen.installation,
                    seen.instance,
                    Stage::ReceiptWritten,
                )?;
                Ok(binding(&state_a, seen.installation, seen.instance))
            })
        });

        // Wait until thread A is inside resume's callback holding PreparationLock.
        entered_rx.recv().unwrap();

        // While thread A holds the lock, a short-deadline acquire must fail as busy.
        assert!(
            PreparationLock::acquire(&state, Instant::now() + Duration::from_millis(20))
                .unwrap_err()
                .to_string()
                .contains("already in progress")
        );

        let state_b = state.clone();
        let writes_b = writes.clone();
        let (b_started_tx, b_started_rx) = mpsc::channel();
        let thread_b = std::thread::spawn(move || -> Result<(ExistingState, Binding)> {
            let deadline = Instant::now() + Duration::from_secs(5);
            b_started_tx.send(()).unwrap();
            let _lock = PreparationLock::acquire(&state_b, deadline)?;
            let observed = inspect(&state_b)?;
            match observed {
                ExistingState::HasJournal => {
                    let store = UnixStore::open_existing(&state_b)?;
                    let tx = store.begin(deadline)?;
                    let b = tx.current()?.context("journal missing")?.binding().clone();
                    Ok((observed, b))
                }
                other => {
                    writes_b.fetch_add(1, Ordering::SeqCst);
                    anyhow::bail!("thread B must observe HasJournal after A, got {other:?}")
                }
            }
        });

        b_started_rx.recv().unwrap();
        // Give thread B a moment to contend on the lock while A is still paused.
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(writes.load(Ordering::SeqCst), 1);

        // Allow thread A to finish and release PreparationLock.
        release_tx.send(()).unwrap();

        let binding_a = thread_a.join().unwrap()?;
        let (observed_b, binding_b) = thread_b.join().unwrap()?;
        assert_eq!(observed_b, ExistingState::HasJournal);
        assert_eq!(binding_a, binding_b);
        assert_eq!(binding_a.installation, installation);
        assert_eq!(binding_a.instance, instance);
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "second Connect must never perform preparation writes"
        );
        Ok(())
    }

    #[test]
    fn concurrent_set_aside_cannot_move_replacement_sync_root() -> Result<()> {
        use std::sync::mpsc;
        let root = tempfile::tempdir()?;
        let root_path = root.path().canonicalize()?;
        let state = root_path.join("Sync");
        assert!(fresh(&state, soon(), |_, _| anyhow::bail!("early fail")).is_err());

        let (moved_tx, moved_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();

        let state_a = state.clone();
        let thread_a = std::thread::spawn(move || -> Result<Binding> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let lock = PreparationLock::acquire(&state_a, deadline)?;
            assert!(matches!(
                inspect(&state_a)?,
                ExistingState::UnrecoverableNotStarted { .. }
            ));
            let _aside = set_aside_incomplete(&state_a, &lock)?;
            moved_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
            fresh_with_lock(&state_a, deadline, &lock, |a, b| {
                Ok(binding(&state_a, a, b))
            })
        });

        moved_rx.recv().unwrap();

        let state_b = state.clone();
        let (b_started_tx, b_started_rx) = mpsc::channel();
        let thread_b = std::thread::spawn(move || -> Result<ExistingState> {
            let deadline = Instant::now() + Duration::from_secs(5);
            b_started_tx.send(()).unwrap();
            let lock = PreparationLock::acquire(&state_b, deadline)?;
            let observed = inspect(&state_b)?;
            assert!(
                set_aside_incomplete(&state_b, &lock).is_err(),
                "concurrent waiter must not set aside the replacement Sync root"
            );
            Ok(observed)
        });

        b_started_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(25));
        finish_tx.send(()).unwrap();

        let replacement = thread_a.join().unwrap()?;
        let observed_b = thread_b.join().unwrap()?;
        assert_eq!(observed_b, ExistingState::HasJournal);

        // Exactly one Sync.incomplete-* backup exists and the replacement root is intact.
        let incomplete_dirs: Vec<_> = fs::read_dir(&root_path)?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("Sync.incomplete-"))
            })
            .collect();
        assert_eq!(incomplete_dirs.len(), 1);
        let store = UnixStore::open_existing(&state)?;
        assert_eq!(
            store.begin(soon())?.current()?.unwrap().binding(),
            &replacement
        );
        Ok(())
    }
}
