//! The check at every app start (#2931): does launchd still run a helper of an
//! earlier Okilum, although no usable snapshot says so? A Finder reinstall at the
//! same path never runs `capture`, and a snapshot write can fail.
//!
//! Only launchd's process of the account helper job is looked at, and only when
//! the account journal names this bundle's helper. It is outdated when all of
//! this was read:
//! - it does not map the file now at the bundle's helper path;
//! - its code carries the signing identifier of that file, so it is an Okilum
//!   Sync helper and not, for example, launchd's own `xpcproxy` before exec;
//! - its code directory hash differs, so a reinstall of the same build is left alone.
//!
//! Anything unread is `Unknown` and changes nothing. An outdated helper goes
//! through `restart_captured`, the restart used after an update, once per start.
//! The lifecycle lock shared with Connect, relocation and Uninstall keeps a second
//! app instance out, so it can never stop the runtime of the restarted helper.
use super::{restart_captured, HelperOs, Image, Kick, Outcome, Process, Waits};
use crate::{
    private,
    sidecar::{store::UnixStore, Intent},
};
use anyhow::{Context, Result};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Read-only observations repeated before the answer is `Unknown`.
const ATTEMPTS: u32 = 3;
const RETRY: Duration = Duration::from_secs(1);
/// How long the restarted helper gets to appear from this bundle.
const CONFIRM: Duration = Duration::from_secs(10);

/// Signing identity of one executable image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Code {
    pub identifier: String,
    /// Code directory hash.
    pub hash: Vec<u8>,
}

/// launchd's current helper compared with the helper installed in this bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Registered {
    NotRunning,
    /// Runs the installed file, or a replaced file with the same code.
    Installed,
    /// A proven other build of the same helper.
    Outdated(Process),
    Unknown(String),
}

fn compare<O: HelperOs>(os: &mut O, uid: u32) -> Result<Registered> {
    let Some(pid) = os.launchd_pid()? else {
        return Ok(Registered::NotRunning);
    };
    let Some(process) = os.process(pid)? else {
        return Ok(Registered::NotRunning);
    };
    if process.uid != uid {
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
                    "launchd runs {} instead of the helper",
                    running.identifier
                )));
            }
            if running.hash == installed.hash {
                Registered::Installed
            } else {
                Registered::Outdated(process)
            }
        }
    };
    // Everything was read from this PID; it must still be launchd's same process.
    if os.process(pid)? != Some(process) || os.launchd_pid()? != Some(pid) {
        return Ok(Registered::Unknown(
            "the helper changed while it was checked".into(),
        ));
    }
    Ok(registered)
}

/// Read-only. A failed or unsettled observation is repeated a few times.
pub fn registered<O: HelperOs>(os: &mut O, uid: u32) -> Registered {
    let mut attempt = 1;
    loop {
        let seen =
            compare(os, uid).unwrap_or_else(|error| Registered::Unknown(format!("{error:#}")));
        if !matches!(seen, Registered::Unknown(_)) || attempt == ATTEMPTS {
            return seen;
        }
        attempt += 1;
        os.sleep(RETRY);
    }
}

/// The helper after a restart, once it runs this bundle's code or the wait ends.
fn confirm<O: HelperOs>(os: &mut O, uid: u32) -> Registered {
    let polls = CONFIRM.as_millis() / super::POLL.as_millis();
    for _ in 0..polls {
        if matches!(compare(os, uid), Ok(Registered::Installed)) {
            return Registered::Installed;
        }
        os.sleep(super::POLL);
    }
    compare(os, uid).unwrap_or_else(|error| Registered::Unknown(format!("{error:#}")))
}

/// What the check at app start did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// Sync is not enabled here, or it belongs to another copy of the app.
    NotOurs,
    /// Another Okilum process is changing the helper right now.
    Busy,
    NotRunning,
    /// Nothing to restart, or not established.
    Checked(Outcome),
    /// The one restart attempt of this start, and the helper seen after it.
    Attempted {
        outcome: Outcome,
        now: Option<Registered>,
    },
}

impl Start {
    /// The snapshot taken before an update is no longer needed.
    pub fn settled(&self) -> bool {
        match self {
            Self::NotOurs | Self::NotRunning => true,
            Self::Busy => false,
            Self::Checked(outcome) | Self::Attempted { outcome, .. } => outcome.settled(),
        }
    }
    pub fn outcome(self) -> Option<Outcome> {
        match self {
            Self::NotOurs | Self::Busy | Self::NotRunning => None,
            Self::Checked(outcome) | Self::Attempted { outcome, .. } => Some(outcome),
        }
    }
}

/// What Sync Settings says about the check. `attention`: the outdated helper may
/// still be running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub attention: bool,
}

const NEXT_START: &str = "Okilum tries again the next time it starts.";

pub fn notice(result: &Result<Start>) -> Option<Notice> {
    let attention = |text: String| {
        Some(Notice {
            text,
            attention: true,
        })
    };
    let failed = |reason: &str| {
        attention(format!(
            "The background Sync helper is from an earlier Okilum and was not restarted: {reason}. {NEXT_START}"
        ))
    };
    match result {
        Err(error) => failed(&format!("{error:#}")),
        Ok(Start::NotOurs | Start::Busy | Start::NotRunning) => None,
        Ok(Start::Checked(Outcome::Unknown(reason))) => attention(format!(
            "Okilum could not check whether the background Sync helper is up to date: {reason}. Sync was left as it is. {NEXT_START}"
        )),
        Ok(Start::Checked(_)) => None,
        Ok(Start::Attempted { outcome, now }) => match outcome {
            Outcome::Gone | Outcome::Current => None,
            Outcome::Unknown(reason) => failed(reason),
            Outcome::RuntimeRunning { .. } => failed("Sync did not finish stopping in time"),
            Outcome::LeftRunning { .. } => failed("it did not exit when asked"),
            Outcome::Restarted { kick, .. } => match (now, kick) {
                (Some(Registered::Installed), _) => Some(Notice {
                    text: "The background Sync helper was from an earlier Okilum. It was restarted and is up to date.".into(),
                    attention: false,
                }),
                (Some(Registered::Outdated(_)), _) => attention(format!(
                    "The background Sync helper was restarted, but macOS started an earlier Okilum's helper again. {NEXT_START}"
                )),
                (_, Kick::Failed(reason)) => attention(format!(
                    "The background Sync helper from an earlier Okilum was stopped, but the new one has not started yet: {reason}"
                )),
                _ => attention(
                    "The background Sync helper from an earlier Okilum was stopped, but the new one has not been seen running yet.".into(),
                ),
            },
        },
    }
}

/// Sync is enabled for this account and the journal names `executable`.
fn ours(state: &Path, executable: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(state) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
        Ok(_) => (),
    }
    let store = UnixStore::open_existing(state)?;
    let tx = store.begin(Instant::now() + Duration::from_secs(2))?;
    Ok(tx.current()?.is_some_and(|saved| {
        saved.intent() == Intent::Enabled && Path::new(&saved.binding().supervisor) == executable
    }))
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

/// One check, and at most one restart, per app start. `captured` is the helper
/// this bundle recorded before an update, if any; `prepare` and `stop_runtime`
/// are those of `restart_captured`. Err: a restart was needed and failed.
#[allow(clippy::too_many_arguments)]
pub fn at_start<O: HelperOs, S>(
    os: &mut O,
    state: &Path,
    executable: &Path,
    uid: u32,
    captured: Option<Process>,
    waits: Waits,
    prepare: impl Fn() -> Result<S>,
    stop_runtime: impl Fn(&S) -> Result<()>,
) -> Result<Start> {
    let unknown = |error: anyhow::Error| Start::Checked(Outcome::Unknown(format!("{error:#}")));
    match ours(state, executable) {
        Ok(true) => (),
        Ok(false) => return Ok(Start::NotOurs),
        Err(error) => return Ok(unknown(error.context("Sync journal unavailable"))),
    }
    let _lock = match lifecycle_lock(state) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Ok(Start::Busy),
        Err(error) => return Ok(unknown(error.context("Sync lifecycle lock unavailable"))),
    };
    let restart = |os: &mut O, old| -> Result<Start> {
        let outcome = restart_captured(os, uid, old, waits, &prepare, &stop_runtime)
            .context("restart failed")?;
        let now = matches!(outcome, Outcome::Restarted { .. }).then(|| confirm(os, uid));
        Ok(Start::Attempted { outcome, now })
    };
    if let Some(old) = captured {
        match restart(os, old)? {
            // launchd may have started the old image again after the snapshot.
            Start::Attempted {
                outcome: Outcome::Gone | Outcome::Current,
                ..
            } => (),
            attempted => return Ok(attempted),
        }
    }
    Ok(match registered(os, uid) {
        Registered::NotRunning => Start::NotRunning,
        Registered::Installed => Start::Checked(Outcome::Current),
        Registered::Unknown(reason) => Start::Checked(Outcome::Unknown(reason)),
        Registered::Outdated(old) => restart(os, old)?,
    })
}
