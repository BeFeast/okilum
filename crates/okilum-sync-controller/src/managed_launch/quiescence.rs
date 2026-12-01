//! A scoped transport proof composed with a drained local writer capability.
//! Dropping this value never releases the durable local hold or resumes Sync.
use super::*;
use okilum_write_authority::Hold;
use serde_json::{json, Value};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Pausing,
    Quiescent,
    ResumeAuthorized,
    Complete,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    operation: String,
    epoch: String,
    root: PathBuf,
    folder: String,
    generation: Generation,
    cursor: u64,
    paused_event: Option<u64>,
    pause_label: String,
    before: Value,
    phase: Phase,
    #[cfg(target_os = "linux")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resume_generation: Option<Uuid>,
}

/// Whether `folder` has a scoped transport hold that has not completed. Such a
/// folder's configuration is compared field by field on resume, so the launch
/// command never rewrites its marker (#2582).
pub(super) fn unfinished(reference: &Path, folder: &str) -> Result<bool> {
    let path = reference
        .join("scoped-holds")
        .join(format!("{:x}.json", Sha256::digest(folder.as_bytes())));
    if !path.try_exists()? {
        return Ok(false);
    }
    let record: Record = serde_json::from_slice(&private::read(&path)?)?;
    Ok(record.phase != Phase::Complete)
}

/// The gate prevents a new managed generation/configuration from entering while
/// publication uses this proof. A crash releases the OS gate, but the local hold
/// keeps future launches fenced. Ordinary transfers of other folders continue.
pub struct ScopedHold {
    hold: Hold,
    daemon: DaemonIdentity,
    reference: Reference,
    gate: Arc<LockFile>,
    path: PathBuf,
    record: Record,
}

fn events(value: &Value) -> Result<&[Value]> {
    let values = value.as_array().context("pause event inventory missing")?;
    ensure!(values.len() <= 256, "pause event inventory exceeds bound");
    let mut previous = 0;
    for event in values {
        let id = event["id"].as_u64().context("pause event cursor missing")?;
        ensure!(
            id > previous && event["type"] == "FolderPaused" && event["data"]["id"].is_string(),
            "pause event inventory malformed or unordered"
        );
        previous = id;
    }
    Ok(values)
}
fn paused(record: &Record) -> Value {
    let mut result = record.before.clone();
    result["paused"] = json!(true);
    result["label"] = json!(record.pause_label);
    result
}
#[cfg(target_os = "linux")]
fn startup_paused(record: &Record, generation: &Generation) -> Option<Value> {
    if record.generation == *generation
        || record.generation.binding != generation.binding
        || !generation.paused_at_start.contains(&record.folder)
    {
        return None;
    }
    // The pause PATCH and its disk save are independent. On restart the
    // launcher fences the exact folder even if its old label was still on disk.
    let mut original = record.before.clone();
    original["paused"] = json!(true);
    Some(original)
}
fn record_path(reference: &Reference, folder: &str) -> PathBuf {
    reference
        .directory
        .join("scoped-holds")
        .join(format!("{:x}.json", Sha256::digest(folder.as_bytes())))
}
fn same_generation(expected: &Generation, actual: &Generation) -> Result<()> {
    ensure!(
        actual == expected,
        "transport generation changed; recovery required"
    );
    Ok(())
}
impl ScopedHold {
    /// Cancellation before ANY merge publication needs no exclusive transport
    /// receipt: it restores normal Sync, never publishes a canonical byte.
    pub fn cancel_unpublished(daemon: &DaemonIdentity, folder: &str, hold: Hold) -> Result<()> {
        hold.validate_held(hold.token())?;
        let home = daemon
            .config_file
            .parent()
            .context("managed home missing")?;
        let reference = existing(home)?;
        let gate = lock_file(&reference.directory.join("gate.lock"), false, false)?;
        let binding = reference.load()?;
        let registered = binding
            .folders
            .get(folder)
            .context("managed folder missing")?;
        ensure!(
            registered.root == hold.root(),
            "unpublished cancellation root changed"
        );
        let path = record_path(&reference, folder);
        let has_record = path.try_exists()?;
        if has_record {
            let record: Record = serde_json::from_slice(&private::read(&path)?)?;
            ensure!(
                record.operation == hold.token().operation_id
                    && record.epoch == hold.token().epoch
                    && record.folder == folder
                    && matches!(
                        record.phase,
                        Phase::Pausing | Phase::Quiescent | Phase::ResumeAuthorized
                    ),
                "unpublished cancellation transport identity differs"
            );
            #[cfg(target_os = "linux")]
            return Self::finish_resume(daemon, &reference, &path, record, Some(hold));
            #[cfg(not(target_os = "linux"))]
            {
                let mut record = record;
                record.phase = Phase::ResumeAuthorized;
                private::write(&path, &serde_json::to_vec(&record)?)?;
            }
        } else {
            ensure!(
                daemon.connect()?.folder(folder)?["paused"] == false,
                "unpublished folder has an unknown pause; review before cancellation"
            );
        }
        let operation = hold.token().operation_id.clone();
        let token = hold.token().clone();
        hold.release(&token)?;
        drop(gate);
        if has_record {
            Self::resume_committed(daemon, folder, &operation)?;
        }
        Ok(())
    }
    /// Cancellation can die after reopening local admission but before the
    /// selected transport is restored. A staging-only operation has no record.
    #[cfg(target_os = "linux")]
    pub(crate) fn retry_unpublished_cancel(
        daemon: &DaemonIdentity,
        folder: &str,
        operation: &str,
    ) -> Result<()> {
        let reference = existing(
            daemon
                .config_file
                .parent()
                .context("managed home missing")?,
        )?;
        let _gate = reference.gate()?;
        let path = record_path(&reference, folder);
        if path.try_exists()? {
            let record: Record = serde_json::from_slice(&private::read(&path)?)?;
            if record.operation == operation {
                ensure!(
                    record.folder == folder,
                    "unpublished cancellation folder differs"
                );
                if record.phase != Phase::Complete {
                    ensure!(
                        record.phase == Phase::ResumeAuthorized,
                        "unpublished cancellation was not authorized"
                    );
                    Self::finish_resume(daemon, &reference, &path, record, None)?;
                }
            }
        }
        Ok(())
    }
    pub fn configuration_before_pause(&self) -> Result<Value> {
        self.validate()?;
        let mut config = self.daemon.connect()?.config()?;
        let folder = config["folders"]
            .as_array_mut()
            .context("folder inventory missing")?
            .iter_mut()
            .find(|folder| folder["id"] == self.record.folder)
            .context("held folder missing")?;
        *folder = self.record.before.clone();
        Ok(config)
    }
    pub fn runtime_started(&self) -> Option<&str> {
        self.record.generation.rest_start_time.as_deref()
    }
    /// Explicit recovery after the distributed journal durably records both
    /// publications. This resumes only the exact saved configuration; it grants
    /// no canonical publication authority and never reruns a completed merge.
    pub fn resume_committed(daemon: &DaemonIdentity, folder: &str, operation: &str) -> Result<()> {
        let home = daemon
            .config_file
            .parent()
            .context("managed home missing")?;
        let reference = existing(home)?;
        let gate = lock_file(&reference.directory.join("gate.lock"), false, false)?;
        let path = record_path(&reference, folder);
        let record: Record = serde_json::from_slice(&private::read(&path)?)?;
        ensure!(
            record.operation == operation
                && record.folder == folder
                && matches!(
                    record.phase,
                    Phase::Quiescent | Phase::ResumeAuthorized | Phase::Complete
                ),
            "first Sync resume has no committed transport hold"
        );
        if record.phase == Phase::Complete {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            let _gate = gate;
            Self::finish_resume(daemon, &reference, &path, record, None)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let binding = reference.load()?;
            let mut record = record;
            let registered = binding
                .folders
                .get(folder)
                .context("managed folder binding missing")?;
            ensure!(
                registered.root == record.root,
                "committed first Sync root changed"
            );
            live_generation(home)?;
            let api = daemon.connect()?;
            let current = api.folder(folder)?;
            ensure!(
                current == paused(&record) || current == record.before,
                "committed resume configuration changed"
            );
            record.phase = Phase::ResumeAuthorized;
            private::write(&path, &serde_json::to_vec(&record)?)?;
            let authority = registered.authority.open()?;
            let observed = authority.snapshot()?;
            if observed.phase != okilum_write_authority::Phase::Open {
                ensure!(
                    observed.operation_id.as_deref() == Some(operation)
                        && observed.epoch == record.epoch,
                    "another operation owns the committed first Sync root"
                );
                let mut hold = authority.recover(&observed)?;
                let token = hold.token().clone();
                ensure!(
                    hold.try_hold(&token)?,
                    "committed first Sync still drains writers"
                );
                let token = hold.token().clone();
                hold.release(&token)?;
            }
            drop(gate);
            let _admission = crate::admission::configuration(daemon, folder, &record.root)?;
            if current != record.before {
                ensure!(
                    api.folder(folder)? == current,
                    "first Sync resume changed before admission"
                );
                api.patch_folder(
                    folder,
                    &json!({"paused":false,"label":record.before["label"]}),
                )?;
            }
            record.phase = Phase::Complete;
            private::write(&path, &serde_json::to_vec(&record)?)
        }
    }

    /// Only the exact journal owner can resume through an unfinished record.
    /// The caller retains the runtime gate through authorization and readback.
    #[cfg(target_os = "linux")]
    fn finish_resume(
        daemon: &DaemonIdentity,
        reference: &Reference,
        path: &Path,
        mut record: Record,
        hold: Option<Hold>,
    ) -> Result<()> {
        let binding = reference.load()?;
        let home = &binding.home;
        ensure!(
            record.schema == 1
                && crate::daemon::managed_transport_identity(
                    home.parent().context("preparation missing")?
                )? == *daemon,
            "committed transport identity changed"
        );
        let registered = binding
            .folders
            .get(&record.folder)
            .context("managed folder binding missing")?;
        ensure!(
            registered.root == record.root && identity(&record.root)? == registered.identity,
            "committed first Sync root changed"
        );
        let authority = registered.authority.open()?;
        let observed = authority.snapshot()?;
        ensure!(
            observed.epoch == record.epoch,
            "committed first Sync authority changed"
        );
        let generation = live_generation(home)?;
        let api = daemon.connect()?;
        let current = api.folder(&record.folder)?;
        let original_at_start = startup_paused(&record, &generation);
        let resuming_here = record.phase == Phase::ResumeAuthorized
            && record.resume_generation.unwrap_or(record.generation.id) == generation.id;
        ensure!(
            (record.generation == generation || original_at_start.is_some())
                && (current == paused(&record)
                    || original_at_start.as_ref() == Some(&current)
                    || (current == record.before
                        && (resuming_here
                            || (record.generation == generation
                                && record.phase == Phase::Pausing)))),
            "committed resume configuration changed"
        );
        let hold = match hold {
            Some(hold) => Some(hold),
            None if observed.phase != okilum_write_authority::Phase::Open => {
                ensure!(
                    observed.operation_id.as_deref() == Some(record.operation.as_str()),
                    "another operation owns the committed first Sync root"
                );
                Some(authority.recover(&observed)?)
            }
            None => None,
        };
        let hold = if let Some(mut hold) = hold {
            let token = hold.token().clone();
            ensure!(
                hold.try_hold(&token)?,
                "committed first Sync still drains writers"
            );
            Some(hold)
        } else {
            None
        };
        if !resuming_here || record.resume_generation.is_none() {
            record.phase = Phase::ResumeAuthorized;
            record.resume_generation = Some(generation.id);
            private::write(path, &serde_json::to_vec(&record)?)?;
        }
        if let Some(hold) = hold {
            let token = hold.token().clone();
            hold.release(&token)?;
        }
        let _admission = authority.operation()?;
        same_generation(&generation, &live_generation(home)?)?;
        ensure!(
            api.folder(&record.folder)? == current,
            "first Sync resume changed before admission"
        );
        if current != record.before {
            ensure!(
                api.patch_folder(
                    &record.folder,
                    &json!({"paused":false,"label":record.before["label"]})
                )? == record.before,
                "committed resume did not restore the selected configuration"
            );
        }
        #[cfg(feature = "first-sync-fixture")]
        if let Some(directory) = std::env::var_os("OKILUM_SCOPED_RESUME_FIXTURE_PAUSE") {
            fs::write(
                PathBuf::from(directory).join("resume-readback"),
                b"runtime resumed; receipt not complete",
            )?;
            loop {
                std::thread::park();
            }
        }
        // The pinned runtime coalesces config saves. A live REST readback can
        // precede the saved XML; completing the receipt now could strand a
        // paused folder after a crash, with no unfinished record to recover.
        let deadline = Instant::now() + Duration::from_secs(20);
        let label = record.before["label"]
            .as_str()
            .context("folder label missing")?;
        loop {
            // Release the gate promptly if the daemon dies while its save is
            // pending, so systemd can restart it before hitting its start limit.
            ensure!(
                process_start(generation.pid).is_ok_and(|started| started == generation.start_time),
                "runtime exited before saving resume; recovery required"
            );
            let xml = Element::parse(read_configuration(&daemon.config_file)?.as_slice())?;
            let saved = xml
                .children
                .iter()
                .filter_map(XMLNode::as_element)
                .find(|e| e.name == "folder" && e.attributes.get("id") == Some(&record.folder))
                .context("saved resume folder missing")?;
            if saved
                .attributes
                .get("label")
                .map(String::as_str)
                .unwrap_or_default()
                == label
                && saved
                    .get_child("paused")
                    .and_then(Element::get_text)
                    .as_deref()
                    != Some("true")
            {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "resumed configuration not saved; recovery required"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        same_generation(&generation, &live_generation(home)?)?;
        ensure!(
            api.folder(&record.folder)? == record.before,
            "committed resume configuration changed before completion"
        );
        record.phase = Phase::Complete;
        private::write(path, &serde_json::to_vec(&record)?)
    }
    /// Caller drains local writers first. Recovery is explicit and requires a
    /// Hold adopted through the authority's exact observed-state recovery API.
    pub fn acquire(
        daemon: DaemonIdentity,
        folder: &str,
        hold: Hold,
        recovery: bool,
    ) -> Result<Self> {
        hold.validate_held(hold.token())?;
        let home = daemon
            .config_file
            .parent()
            .context("managed home missing")?;
        let reference = existing(home)?;
        let binding = reference.load()?;
        let gate = Arc::new(lock_file(
            &reference.directory.join("gate.lock"),
            false,
            false,
        )?);
        let binding_after = reference.load()?;
        ensure!(binding.id == binding_after.id, "managed binding changed");
        ensure!(
            crate::daemon::managed_transport_identity(
                home.parent().context("preparation missing")?
            )? == daemon,
            "external runtime cannot grant scoped ownership"
        );
        let registered = binding_after
            .folders
            .get(folder)
            .context("managed folder binding missing")?;
        ensure!(
            registered.root == hold.root()
                && registered.authority.open()?.root() == hold.root()
                && identity(hold.root())? == registered.identity,
            "transport and local ownership name different roots"
        );
        let generation = live_generation(home)?;
        let api = daemon.connect()?;
        ensure!(
            api.version()?["version"] == crate::daemon::CLIENT_VERSION,
            "scoped quiescence requires the pinned runtime"
        );
        let directory = reference.directory.join("scoped-holds");
        private::directory(&directory)?;
        let path = record_path(&reference, folder);
        let before = api.folder(folder)?;
        ensure!(
            before["id"] == folder
                && Path::new(before["path"].as_str().context("folder path missing")?)
                    .canonicalize()?
                    == hold.root(),
            "managed folder identity changed"
        );
        let mut record = if recovery {
            let record: Record = serde_json::from_slice(&private::read(&path)?)?;
            ensure!(
                record.schema == 1
                    && record.operation == hold.token().operation_id
                    && record.epoch == hold.token().epoch
                    && record.root == hold.root()
                    && record.folder == folder
                    && matches!(record.phase, Phase::Pausing | Phase::Quiescent),
                "stale or completed transport recovery refused"
            );
            #[cfg(target_os = "linux")]
            let startup = startup_paused(&record, &generation);
            #[cfg(not(target_os = "linux"))]
            let startup: Option<Value> = None;
            ensure!(
                before == paused(&record)
                    || startup.as_ref() == Some(&before)
                    || (record.phase == Phase::Pausing
                        && before == record.before
                        && (!cfg!(target_os = "linux") || generation == record.generation)),
                "held folder configuration changed"
            );
            if before == record.before || startup.as_ref() == Some(&before) {
                // The prior process may have died after persisting its cursor
                // but before submitting PATCH. Never infer acknowledgement.
                api.patch_folder(folder, &json!({"paused":true,"label":record.pause_label}))?;
            }
            record
        } else {
            if path.try_exists()? {
                let old: Record = serde_json::from_slice(&private::read(&path)?)?;
                ensure!(
                    old.phase == Phase::Complete,
                    "unfinished transport hold requires recovery"
                );
            }
            ensure!(
                before["paused"] == false,
                "already paused folder requires explicit recovery proof"
            );
            let history = api.folder_pause_events(0)?;
            let cursor = events(&history)?
                .last()
                .map(|e| e["id"].as_u64().unwrap())
                .unwrap_or(0);
            let record = Record {
                schema: 1,
                operation: hold.token().operation_id.clone(),
                epoch: hold.token().epoch.clone(),
                root: hold.root().to_owned(),
                folder: folder.into(),
                generation: generation.clone(),
                cursor,
                paused_event: None,
                // FolderPaused includes the committed label. This binds the
                // event to THIS pause, even if an older event was buffered late.
                pause_label: format!("Okilum first Sync {}", Uuid::new_v4()),
                before,
                phase: Phase::Pausing,
                #[cfg(target_os = "linux")]
                resume_generation: None,
            };
            // The cursor and intent must survive a lost PATCH reply or holder.
            private::write(&path, &serde_json::to_vec(&record)?)?;
            api.patch_folder(folder, &json!({"paused":true,"label":record.pause_label}))?;
            record
        };
        if record.generation != generation {
            // Only the owned launcher proves an already-paused startup. A
            // historical event from another process generation is never reused.
            ensure!(
                recovery
                    && generation.binding == record.generation.binding
                    && generation.paused_at_start.iter().any(|id| id == folder),
                "new generation has no startup fence for held folder"
            );
            record.generation = generation.clone();
            record.paused_event = None;
        } else if record.phase == Phase::Pausing {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                same_generation(&generation, &live_generation(home)?)?;
                let history = api.folder_pause_events(record.cursor)?;
                if let Some(event) = events(&history)?.iter().find(|e| {
                    e["id"].as_u64().unwrap() > record.cursor
                        && e["data"]["id"] == folder
                        && e["data"]["label"] == record.pause_label
                }) {
                    record.paused_event = event["id"].as_u64();
                    break;
                }
                ensure!(
                    Instant::now() < deadline,
                    "folder drain acknowledgement missing; durable hold retained for recovery"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        ensure!(
            api.folder(folder)? == paused(&record),
            "folder changed during drain"
        );
        same_generation(&generation, &live_generation(home)?)?;
        hold.validate_held(hold.token())?;
        record.phase = Phase::Quiescent;
        private::write(&path, &serde_json::to_vec(&record)?)?;
        Ok(Self {
            hold,
            daemon,
            reference,
            gate,
            path,
            record,
        })
    }
    pub fn root(&self) -> &Path {
        self.hold.root()
    }
    /// Call immediately before publication and after readback. It never creates
    /// authority or accepts an offline REST endpoint as a stop proof.
    pub fn validate(&self) -> Result<()> {
        self.hold.validate_held(self.hold.token())?;
        let home = self
            .daemon
            .config_file
            .parent()
            .context("managed home missing")?;
        same_generation(&self.record.generation, &live_generation(home)?)?;
        ensure!(
            self.record.phase == Phase::Quiescent
                && self.daemon.connect()?.folder(&self.record.folder)? == paused(&self.record),
            "quiescence scope changed"
        );
        let saved: Record = serde_json::from_slice(&private::read(&self.path)?)?;
        ensure!(
            serde_json::to_vec(&saved)? == serde_json::to_vec(&self.record)?,
            "transport hold record changed"
        );
        self.reference.load()?;
        Ok(())
    }
    /// The distributed owner calls this ONLY after both durable completions.
    /// Local/transport admission never opens automatically on timeout or Drop.
    pub fn release_and_resume(self) -> Result<()> {
        self.validate()?;
        #[cfg(target_os = "linux")]
        {
            let _gate = self.gate;
            Self::finish_resume(
                &self.daemon,
                &self.reference,
                &self.path,
                self.record,
                Some(self.hold),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut this = self;
            this.record.phase = Phase::ResumeAuthorized;
            private::write(&this.path, &serde_json::to_vec(&this.record)?)?;
            let token = this.hold.token().clone();
            this.hold.release(&token)?;
            drop(this.gate);
            let _admission = crate::admission::configuration(
                &this.daemon,
                &this.record.folder,
                &this.record.root,
            )?;
            let api = this.daemon.connect()?;
            ensure!(
                api.folder(&this.record.folder)? == paused(&this.record),
                "resume configuration changed"
            );
            api.patch_folder(
                &this.record.folder,
                &json!({"paused":false,"label":this.record.before["label"]}),
            )?;
            this.record.phase = Phase::Complete;
            private::write(&this.path, &serde_json::to_vec(&this.record)?)
        }
    }
}

/// An ordinary destination has no transport publisher. Hold its local writers
/// and the managed configuration/launch gate so it cannot become enrolled while
/// the merge publishes. Other already-configured folders keep transferring.
pub struct OrdinaryHold {
    hold: Hold,
    _gate: LockFile,
    daemon: DaemonIdentity,
    generation: Generation,
    config: Value,
}
impl OrdinaryHold {
    pub fn acquire(daemon: DaemonIdentity, hold: Hold) -> Result<Self> {
        hold.validate_held(hold.token())?;
        let home = daemon
            .config_file
            .parent()
            .context("managed home missing")?;
        let reference = existing(home)?;
        let gate = lock_file(&reference.directory.join("gate.lock"), false, false)?;
        let generation = live_generation(home)?;
        let config = daemon.connect()?.config()?;
        for folder in config["folders"]
            .as_array()
            .context("folder inventory missing")?
        {
            let root = Path::new(folder["path"].as_str().context("folder path missing")?)
                .canonicalize()?;
            ensure!(
                !root.starts_with(hold.root()) && !hold.root().starts_with(root),
                "ordinary first Sync destination overlaps a transport folder"
            );
        }
        Ok(Self {
            hold,
            _gate: gate,
            daemon,
            generation,
            config,
        })
    }
    pub fn configuration(&self) -> &Value {
        &self.config
    }
    pub fn runtime_started(&self) -> Option<&str> {
        self.generation.rest_start_time.as_deref()
    }
    pub fn validate(&self) -> Result<()> {
        self.hold.validate_held(self.hold.token())?;
        same_generation(
            &self.generation,
            &live_generation(
                self.daemon
                    .config_file
                    .parent()
                    .context("managed home missing")?,
            )?,
        )?;
        ensure!(
            self.daemon.connect()?.config()? == self.config,
            "ordinary destination runtime configuration changed"
        );
        Ok(())
    }
    pub fn release(self) -> Result<()> {
        let token = self.hold.token().clone();
        self.hold.release(&token)
    }
}
