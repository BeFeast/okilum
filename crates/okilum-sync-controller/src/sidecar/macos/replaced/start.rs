//! The check at every app start (#2931): does launchd still run a helper of an
//! earlier Okilum, although no usable snapshot says so? A Finder reinstall at the
//! same path never runs `capture`, and a snapshot write can fail.
//!
//! Only launchd's process of the account helper job is looked at, and only when
//! the account journal names this bundle's helper. It is outdated when all of
//! this was read:
//! - it does not map the file now at the bundle's helper path;
//! - its code carries the signing identifier of that file and another code
//!   directory hash, so a reinstall of the same build is left alone;
//! - it belongs to this installation: the kernel started it from exactly this
//!   bundle's helper path, its program file has since been deleted, and it is
//!   signed by the team that signed the installed helper (`prepare` checks that
//!   one against the compiled policy).
//!
//! The helper of another copy (stable, beta and a development build side by side)
//! was started from another path; one whose bundle was moved away still has its
//! file. Those and anything unread are `Unknown` and change nothing.
//!
//! An outdated helper goes through `restart_captured`, the restart used after an
//! update, once per start. The lifecycle lock shared with Connect, relocation and
//! Uninstall keeps a second app instance out, so it can never stop the runtime of
//! the restarted helper.
//!
//! A helper captured before an update is restarted as before, also while Sync is
//! switched off in the app. It is passed over only when it was read to come from
//! another path or signing team (`captured_elsewhere`). Without a snapshot, a
//! helper is stopped or started only while Sync is switched on in the app.
//!
//! A marker is written before the first stopping step and removed only once the
//! installed helper runs. If the restart did not get that far, the next start
//! asks launchd to start the helper, once, while Sync is still enabled.
use super::{restart_captured, FileId, HelperOs, Image, Kick, Outcome, Process, Waits};
use crate::{
    private,
    sidecar::{store::UnixStore, Intent},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Read-only observations repeated before the answer is `Unknown`.
const ATTEMPTS: u32 = 3;
const RETRY: Duration = Duration::from_secs(1);
/// Bound of one comparison.
const COMPARE: Duration = Duration::from_secs(4);

pub(crate) const MARKER: &str = "helper-restart.json";

/// Signing identity of one executable image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Code {
    pub identifier: String,
    /// None for ad hoc or invalidated code.
    pub team: Option<String>,
    /// Code directory hash.
    pub hash: Vec<u8>,
}

/// Where a running program came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The path the kernel executed.
    pub path: PathBuf,
    pub program: FileId,
    /// The program file still exists, under this or any other name.
    pub exists: bool,
}

/// The account state and the helper this app would run.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub state: &'a Path,
    /// `Contents/MacOS/okilum-sync-supervisor` of the running app's bundle.
    pub executable: &'a Path,
    pub uid: u32,
}

/// launchd's current helper compared with the helper installed in this bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Registered {
    NotRunning,
    /// Runs the installed file, or a replaced file with the same code.
    Installed,
    /// A proven other build that this installation started earlier.
    Outdated(Process),
    Unknown(String),
}

/// Why the running helper is not proven to come from this installation.
fn foreign(origin: &Origin, running: &Code, installed: &Code, executable: &Path) -> Option<String> {
    if origin.path != executable {
        Some(format!(
            "macOS runs the helper of another app, {}",
            origin.path.display()
        ))
    } else if origin.exists {
        Some("the app it was started from was moved and still exists".into())
    } else if running.team.is_none() || running.team != installed.team {
        Some("its signature does not match this app".into())
    } else {
        None
    }
}

/// Why the captured helper is known to belong to another copy: a hard link in
/// another bundle maps the same file. Only a contradiction that was read counts,
/// so an ordinary update is never held up: a failed read, a missing team, another
/// spelling of this path or an old app kept elsewhere all say nothing.
pub(super) fn captured_elsewhere<O: HelperOs>(
    os: &mut O,
    old: Process,
    target: &Target,
) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    if !matches!(os.process(old.pid), Ok(Some(process)) if process == old) {
        return None;
    }
    if let Ok(origin) = os.origin(old.pid) {
        let file = |path: &Path| std::fs::metadata(path).map(|file| (file.dev(), file.ino()));
        let other = origin.path != target.executable
            && match (file(&origin.path), file(target.executable)) {
                (Ok(started), Ok(installed)) => started != installed,
                (Err(error), Ok(_)) => error.kind() == ErrorKind::NotFound,
                (_, Err(_)) => false,
            };
        if other {
            return Some(format!(
                "it was started from another app, {}",
                origin.path.display()
            ));
        }
    }
    let running = os.running_code(old.pid).ok().and_then(|code| code.team);
    let installed = os.installed_code().ok().and_then(|code| code.team);
    match (running, installed) {
        (Some(running), Some(installed)) if running != installed => {
            Some(format!("it is signed by another team, {running}"))
        }
        _ => None,
    }
}

fn compare<O: HelperOs>(os: &mut O, target: &Target, deadline: Instant) -> Result<Registered> {
    let budget = || -> Result<Duration> {
        let left = deadline.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "the check took too long");
        Ok(left.min(super::LAUNCHD_READ))
    };
    let Some(pid) = os.launchd_pid(budget()?)? else {
        return Ok(Registered::NotRunning);
    };
    let Some(process) = os.process(pid)? else {
        return Ok(Registered::NotRunning);
    };
    if process.uid != target.uid {
        return Ok(Registered::Unknown(
            "the helper process belongs to another user".into(),
        ));
    }
    let registered = match os.image(pid)? {
        Image::Current => Registered::Installed,
        Image::Unknown(reason) => return Ok(Registered::Unknown(reason)),
        Image::Other => {
            let running = os.running_code(pid)?;
            let installed = os.installed_code()?;
            if running.identifier != installed.identifier {
                return Ok(Registered::Unknown(format!(
                    "macOS runs {} instead of the helper",
                    running.identifier
                )));
            }
            if running.hash == installed.hash {
                Registered::Installed
            } else {
                match foreign(&os.origin(pid)?, &running, &installed, target.executable) {
                    Some(reason) => return Ok(Registered::Unknown(reason)),
                    None => Registered::Outdated(process),
                }
            }
        }
    };
    // Everything was read from this PID; it must still be launchd's same process.
    if os.process(pid)? != Some(process) || os.launchd_pid(budget()?)? != Some(pid) {
        return Ok(Registered::Unknown(
            "the helper changed while it was checked".into(),
        ));
    }
    Ok(registered)
}

/// Read-only. A failed or unsettled observation is repeated a few times.
pub fn registered<O: HelperOs>(os: &mut O, target: &Target) -> Registered {
    let mut attempt = 1;
    loop {
        let seen = compare(os, target, Instant::now() + COMPARE)
            .unwrap_or_else(|error| Registered::Unknown(format!("{error:#}")));
        if !matches!(seen, Registered::Unknown(_)) || attempt == ATTEMPTS {
            return seen;
        }
        attempt += 1;
        os.sleep(RETRY);
    }
}

/// The helper after a start, once it runs this bundle's code or `wait` is over.
/// The deadline is absolute and bounds every launchd observation too.
fn confirm<O: HelperOs>(os: &mut O, target: &Target, wait: Duration) -> Registered {
    let deadline = Instant::now() + wait;
    let mut last = Registered::Unknown("it was not seen running in time".into());
    loop {
        match compare(os, target, deadline) {
            Ok(Registered::Installed) => return Registered::Installed,
            Ok(seen) => last = seen,
            // Running out of time says nothing new about the helper.
            Err(_) if Instant::now() >= deadline => return last,
            Err(error) => last = Registered::Unknown(format!("{error:#}")),
        }
        if Instant::now() >= deadline {
            return last;
        }
        os.sleep(super::POLL);
    }
}

/// What the check at app start did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Sync is not enabled here, or it belongs to another copy of the app.
    NotOurs,
    /// Another Okilum process is changing the helper right now.
    Busy,
    NotRunning,
    /// Sync is switched off in the app, so what was needed was not done.
    Off,
    /// Nothing to restart, or not established.
    Checked(Outcome),
    /// The one restart attempt of this start, and the helper seen after it.
    Attempted {
        outcome: Outcome,
        now: Option<Registered>,
    },
    /// An earlier restart had left the helper stopped: the one attempt to start
    /// it, and the helper seen after it.
    Started {
        kick: Kick,
        now: Registered,
    },
}

impl Start {
    /// The snapshot taken before an update is no longer needed.
    pub fn settled(&self) -> bool {
        match self {
            Self::NotOurs | Self::NotRunning | Self::Started { .. } => true,
            Self::Busy | Self::Off => false,
            Self::Checked(outcome) | Self::Attempted { outcome, .. } => outcome.settled(),
        }
    }
    pub fn outcome(self) -> Option<Outcome> {
        match self {
            Self::NotOurs | Self::Busy | Self::NotRunning | Self::Off | Self::Started { .. } => {
                None
            }
            Self::Checked(outcome) | Self::Attempted { outcome, .. } => Some(outcome),
        }
    }
}

/// What Sync Settings says about the check. `attention`: the outdated helper may
/// still be running, or none runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub attention: bool,
}

const NEXT_START: &str = "Okilum tries again the next time it starts.";

/// `pending`: the restart marker is still there after the check.
pub fn notice(result: &Result<Start>, pending: bool) -> Option<Notice> {
    let attention = |text: String| {
        Some(Notice {
            text,
            attention: true,
        })
    };
    let failed = |reason: &str| {
        attention(format!(
            "The background Sync helper is from an earlier Okilum and its restart did not finish: {reason}. {NEXT_START}"
        ))
    };
    match result {
        Err(error) => failed(&format!("{error:#}")),
        Ok(Start::Busy | Start::NotRunning) if pending => attention(format!(
            "A restart of the background Sync helper did not finish, and it has not been seen running since. {NEXT_START}"
        )),
        // Nothing is missing while Sync is off; the marker outlives it.
        Ok(Start::NotOurs | Start::Busy | Start::NotRunning | Start::Off) => None,
        Ok(Start::Checked(Outcome::Unknown(reason))) => attention(format!(
            "Okilum could not check whether the background Sync helper is up to date: {reason}. Sync was left as it is. {NEXT_START}"
        )),
        Ok(Start::Checked(_)) => None,
        Ok(Start::Started {
            now: Registered::Installed,
            ..
        }) => Some(Notice {
            text: "The background Sync helper had stopped during a restart. It is running again and is up to date.".into(),
            attention: false,
        }),
        Ok(Start::Started { kick, now }) => {
            let reason = match (kick, now) {
                (Kick::Failed(reason), _) | (_, Registered::Unknown(reason)) => {
                    format!(": {reason}")
                }
                _ => String::new(),
            };
            attention(format!(
                "The background Sync helper stopped during a restart and could not be started{reason}. {NEXT_START}"
            ))
        }
        Ok(Start::Attempted { outcome, now }) => match outcome {
            Outcome::Gone | Outcome::Current => None,
            Outcome::Unknown(reason) => failed(reason),
            Outcome::RuntimeRunning { .. } => failed("Sync did not finish stopping in time"),
            Outcome::LeftRunning { .. } => failed("it did not exit when asked"),
            Outcome::Restarted {
                kick: Kick::Withheld,
                ..
            } => None,
            Outcome::Restarted { kick, .. } => match (now, kick) {
                (Some(Registered::Installed), _) => Some(Notice {
                    text: "The background Sync helper was from an earlier Okilum. It was restarted and is up to date.".into(),
                    attention: false,
                }),
                (Some(Registered::Outdated(_)), _) => attention(format!(
                    "The background Sync helper was restarted, but macOS started an earlier Okilum's helper again. {NEXT_START}"
                )),
                (_, Kick::Failed(reason)) => attention(format!(
                    "The background Sync helper from an earlier Okilum was stopped, but the new one has not started yet: {reason}. {NEXT_START}"
                )),
                _ => attention(format!(
                    "The background Sync helper from an earlier Okilum was stopped, but the new one has not been seen running yet. {NEXT_START}"
                )),
            },
        },
    }
}

enum Account {
    /// Sync is off: no journal, or not enabled.
    Off,
    /// The journal names the helper of another copy of the app.
    OtherCopy,
    Ours {
        journal_epoch: Uuid,
    },
}

fn account(target: &Target) -> Result<Account> {
    match std::fs::symlink_metadata(target.state) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Account::Off),
        Err(error) => return Err(error.into()),
        Ok(_) => (),
    }
    let store = UnixStore::open_existing(target.state)?;
    let tx = store.begin(Instant::now() + Duration::from_secs(2))?;
    Ok(match tx.current()? {
        Some(saved) if saved.intent() == Intent::Enabled => {
            if Path::new(&saved.binding().supervisor) == target.executable {
                Account::Ours {
                    journal_epoch: saved.journal_epoch(),
                }
            } else {
                Account::OtherCopy
            }
        }
        _ => Account::Off,
    })
}

/// None: another process holds the lifecycle lock.
fn lifecycle_lock(state: &Path) -> Result<Option<private::Lock>> {
    let path = state.join("native-upgrade");
    private::directory(&path)?;
    match private::lock(&path) {
        Ok(lock) => Ok(Some(lock)),
        Err(error)
            if matches!(
                error.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A restart began stopping the helper and the installed one was not seen since.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    executable: String,
    /// The enrollment it belongs to; a repaired or new one never inherits it.
    journal_epoch: Uuid,
}

/// The restart marker exists.
pub fn pending(state: &Path) -> bool {
    std::fs::symlink_metadata(state.join(MARKER)).is_ok()
}

/// Under the lifecycle lock. A failed removal is repeated by the next check.
fn clear(state: &Path) {
    let _ = std::fs::remove_file(state.join(MARKER));
}

/// Under the lifecycle lock: the marker of this enrollment and helper. An
/// unreadable one counts, since something was being stopped.
fn pending_here(target: &Target, journal_epoch: Uuid) -> bool {
    if !pending(target.state) {
        return false;
    }
    let marker = private::read(&target.state.join(MARKER))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Marker>(&bytes).ok());
    let here = marker.is_none_or(|marker| {
        marker.journal_epoch == journal_epoch && Path::new(&marker.executable) == target.executable
    });
    if !here {
        clear(target.state);
    }
    here
}

/// Sync was switched off: nothing may be started for it later.
fn forget(state: &Path) {
    if pending(state) {
        if let Ok(Some(_lock)) = lifecycle_lock(state) {
            clear(state);
        }
    }
}

/// While the app runs: is a restart still unfinished? Read-only for the helper;
/// removes the marker once the installed helper runs or Sync was switched off.
pub fn settle<O: HelperOs>(os: &mut O, target: &Target) -> bool {
    if !pending(target.state) {
        return false;
    }
    match account(target) {
        Ok(Account::Off) => forget(target.state),
        Ok(Account::Ours { .. }) => {
            if let Ok(Some(_lock)) = lifecycle_lock(target.state) {
                if matches!(
                    compare(os, target, Instant::now() + COMPARE),
                    Ok(Registered::Installed)
                ) {
                    clear(target.state);
                }
            }
        }
        Ok(Account::OtherCopy) | Err(_) => (),
    }
    pending(target.state)
}

/// One check, and at most one restart or start of the helper, per app start.
/// `captured` is the helper this bundle recorded before an update, if any;
/// `may_start` is false while the user has Sync switched off in the app: without
/// a snapshot nothing is then stopped or started. It is asked again after the
/// slow signature checks and before each start;
/// `prepare` and `stop_runtime` are those of `restart_captured`. Err: a restart
/// or start was needed and failed; a failed observation is `Unknown` instead.
pub fn at_start<O: HelperOs, S>(
    os: &mut O,
    target: &Target,
    captured: Option<Process>,
    waits: Waits,
    may_start: impl Fn() -> bool,
    prepare: impl Fn() -> Result<S>,
    stop_runtime: impl Fn(&S) -> Result<()>,
) -> Result<Start> {
    let state = target.state;
    let unknown = |error: anyhow::Error| Start::Checked(Outcome::Unknown(format!("{error:#}")));
    let journal_epoch = match account(target) {
        Ok(Account::Ours { journal_epoch }) => journal_epoch,
        Ok(Account::Off) => {
            forget(state);
            return Ok(Start::NotOurs);
        }
        Ok(Account::OtherCopy) => return Ok(Start::NotOurs),
        Err(error) => return Ok(unknown(error.context("Sync journal unavailable"))),
    };
    let _lock = match lifecycle_lock(state) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Ok(Start::Busy),
        Err(error) => return Ok(unknown(error.context("Sync lifecycle lock unavailable"))),
    };
    let unfinished = pending_here(target, journal_epoch);
    // `restart_captured` prepares only a proven outdated helper, before any effect.
    let proven = Cell::new(false);
    let withdrawn = Cell::new(false);
    let ask = |allowed: &dyn Fn() -> bool| -> Result<()> {
        withdrawn.set(!allowed());
        ensure!(!withdrawn.get(), "Sync is switched off");
        Ok(())
    };
    let begin = |allowed: &dyn Fn() -> bool| -> Result<S> {
        proven.set(true);
        ask(allowed)?;
        let prepared = prepare()?;
        ask(allowed)?;
        let marker = Marker {
            executable: target
                .executable
                .to_str()
                .context("helper path is not Unicode")?
                .into(),
            journal_epoch,
        };
        private::write(&state.join(MARKER), &serde_json::to_vec(&marker)?)
            .context("cannot record the restart")?;
        Ok(prepared)
    };
    let restart = |os: &mut O, old, allowed: &dyn Fn() -> bool| -> Result<Start> {
        let outcome = match restart_captured(
            os,
            target.uid,
            old,
            waits,
            allowed,
            || begin(allowed),
            &stop_runtime,
        ) {
            Ok(outcome) => outcome,
            Err(_) if withdrawn.get() => return Ok(Start::Off),
            Err(error) if !proven.get() => return Ok(unknown(error)),
            Err(error) => return Err(error),
        };
        let now = matches!(&outcome, Outcome::Restarted { kick, .. } if *kick != Kick::Withheld)
            .then(|| confirm(os, target, waits.confirm));
        if now == Some(Registered::Installed) {
            clear(state);
        }
        Ok(Start::Attempted { outcome, now })
    };
    // Passed over, a captured helper still gets the stricter check below, which
    // leaves it running and says why.
    let captured = captured.filter(|old| captured_elsewhere(os, *old, target).is_none());
    if let Some(old) = captured {
        // An update restarts the helper whatever the app's own Sync switch says:
        // the account's Sync is enabled and its old helper keeps running.
        match restart(os, old, &|| true)? {
            // launchd may have started the old image again after the snapshot.
            Start::Attempted {
                outcome: Outcome::Gone | Outcome::Current,
                ..
            } => (),
            attempted => return Ok(attempted),
        }
    }
    Ok(match registered(os, target) {
        Registered::NotRunning if unfinished => {
            if !may_start() {
                return Ok(Start::Off);
            }
            // The same signed-bundle and enabled-journal checks as a restart.
            prepare()?;
            if !may_start() {
                return Ok(Start::Off);
            }
            let kick = os.kickstart();
            let now = confirm(os, target, waits.confirm);
            if now == Registered::Installed {
                clear(state);
            }
            Start::Started { kick, now }
        }
        Registered::NotRunning => Start::NotRunning,
        Registered::Installed => {
            clear(state);
            Start::Checked(Outcome::Current)
        }
        Registered::Unknown(reason) => Start::Checked(Outcome::Unknown(reason)),
        Registered::Outdated(old) => restart(os, old, &may_start)?,
    })
}
