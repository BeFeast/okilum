//! Account Sync after the signed app moved to another bundle path. A non-admin
//! account cannot let Sparkle update `/Applications/Okilum.app`, so the app is
//! moved to `~/Applications`; the journal and the ServiceManagement agent still
//! name the helper at the old path, and launchd cannot spawn it (EX_CONFIG).
//!
//! The decision is portable; native effects go through `Port`. Only the running
//! app's own signed bundle, verified against the compiled team and bundle
//! identifier, is ever bound, and only when the helper the journal names no
//! longer exists and launchd runs no helper. A copy that still exists is another
//! installation and is never adopted. Device identity, configuration, peers,
//! vaults and the claimed launch generation are kept: the journal changes in one
//! revision (`Envelope::relocate_supervisor`), then the stale agent registration
//! is replaced by this bundle's, and the relocated helper re-claims under its
//! lifetime lease like after any launchd restart.
//!
//! A marker written under the journal lock before that revision lets the next
//! launch finish the registration after a crash; nothing else reads it.
use super::Status;
use crate::{
    private,
    sidecar::{authority::Envelope, store::UnixStore, Binding},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{io::ErrorKind, path::Path, time::Instant};

pub(crate) const MARKER: &str = "relocation.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    from: String,
    to: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No connected journal, or it already names this app's helper.
    NotNeeded,
    /// The journal names a helper that still exists: another installed copy
    /// owns Sync. Nothing was changed.
    OtherCopy(String),
    /// Sync now names this app's helper and its agent is registered from here.
    Relocated {
        from: String,
        approval_required: bool,
    },
}

/// Native observations and effects. Production: `bootstrap::NativeRelocation`.
pub(crate) trait Port {
    /// The running app's own signed bundle (same team and bundle identifier as
    /// the policy compiled into it) and the unchanged prepared payload, for
    /// `binding`. Never a bundle found by label or path.
    fn verify(&mut self, binding: &Binding) -> Result<()>;
    /// launchd reports a live process for the account helper job.
    fn helper_running(&mut self) -> Result<bool>;
    /// ServiceManagement status of the bundled agent.
    fn status(&mut self) -> Result<Status>;
    /// Remove the agent registration of the previous bundle location.
    fn unregister(&mut self) -> Result<()>;
    /// Register the agent from the running app's bundle. No journal lock held.
    fn register(&mut self, deadline: Instant) -> Result<()>;
}

/// Bundles are bound only from the system or the account's own Applications
/// folder: never a translocated, mounted or downloaded copy.
pub fn install_location_allowed(app: &Path, home: &Path) -> bool {
    app.extension().is_some_and(|e| e == "app")
        && app.parent().is_some_and(|parent| {
            parent == Path::new("/Applications") || parent == home.join("Applications")
        })
}

fn unregistered(status: Status) -> bool {
    matches!(status, Status::NotRegistered | Status::NotFound)
}

/// A settled, connected macOS journal: the only state relocation may touch.
fn claimed(saved: &Envelope) -> bool {
    use crate::sidecar::{authority::launch::Phase, Intent};
    saved.intent() == Intent::Enabled
        && saved.stop().is_none()
        && saved.update().is_none()
        && !saved.native_launch_retired()
        && saved
            .launch_registration()
            .is_some_and(|launch| launch.phase() == Phase::Claimed)
}

fn read_marker(path: &Path) -> Result<Option<Marker>> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => (),
    }
    match serde_json::from_slice(&private::read(path)?) {
        Ok(marker) => Ok(Some(marker)),
        Err(error) => {
            std::fs::remove_file(path)?;
            anyhow::bail!("unreadable Sync relocation marker removed: {error}")
        }
    }
}

fn remove_marker(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// `helper` is the running app's own `Contents/MacOS/okilum-sync-supervisor`.
pub(crate) fn relocate(
    state: &Path,
    helper: &str,
    port: &mut impl Port,
    deadline: Instant,
) -> Result<Outcome> {
    match std::fs::symlink_metadata(state) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Outcome::NotNeeded),
        Err(error) => return Err(error.into()),
        Ok(_) => (),
    }
    let store = UnixStore::open_existing(state)?;
    // Serialises with Connect's retirement/re-arm and with Uninstall.
    let _upgrade_lock = {
        let path = state.join("native-upgrade");
        private::directory(&path)?;
        private::lock(&path)?
    };
    let marker_path = state.join(MARKER);
    let marker = read_marker(&marker_path)?;
    let saved = {
        let tx = store.begin(deadline)?;
        tx.current()?.cloned()
    };
    let Some(saved) = saved else {
        remove_marker(&marker_path)?;
        return Ok(Outcome::NotNeeded);
    };
    let bound = saved.binding().supervisor.clone();
    if bound == helper {
        // Already bound here. Only this bundle's own unfinished relocation
        // continues; no marker, no registration change.
        return match marker {
            Some(marker) if marker.to == helper && claimed(&saved) => {
                register_relocated(&store, &saved, &marker_path, marker.from, port, deadline)
            }
            Some(_) => {
                remove_marker(&marker_path)?;
                Ok(Outcome::NotNeeded)
            }
            None => Ok(Outcome::NotNeeded),
        };
    }
    ensure!(
        claimed(&saved),
        "recovery pending: Sync is bound to {bound}; reconnect it from this app"
    );
    ensure!(
        Path::new(&saved.binding().state_directory) == state,
        "recovery pending: the Sync state folder changed"
    );
    // A helper that still exists belongs to another installed copy: never
    // adopted, even when this copy is signed the same way.
    match std::fs::symlink_metadata(&bound) {
        Err(error) if error.kind() == ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
        Ok(_) => return Ok(Outcome::OtherCopy(bound)),
    }
    ensure!(
        !port.helper_running()?,
        "the Sync helper of the previous app location is still running; Sync moves here after it exits"
    );
    let relocated = saved.relocate_supervisor(helper.into())?;
    port.verify(relocated.binding())?;
    {
        let mut tx = store.begin(deadline)?;
        ensure!(
            tx.current()? == Some(&saved),
            "Sync changed while it was moving with the app; retry"
        );
        private::write(
            &marker_path,
            &serde_json::to_vec(&Marker {
                from: bound.clone(),
                to: helper.into(),
            })?,
        )?;
        tx.commit(relocated.clone())?;
    }
    register_relocated(&store, &relocated, &marker_path, bound, port, deadline)
}

/// The journal already names this bundle's helper (`expected`). Replace the
/// previous location's agent registration with this bundle's.
fn register_relocated(
    store: &UnixStore,
    expected: &Envelope,
    marker: &Path,
    from: String,
    port: &mut impl Port,
    deadline: Instant,
) -> Result<Outcome> {
    // Nothing can run the previous location's helper any more, so a live
    // helper was started by this bundle's registration before a crash lost
    // the marker removal: done.
    if port.helper_running()? {
        remove_marker(marker)?;
        return Ok(Outcome::Relocated {
            from,
            approval_required: false,
        });
    }
    port.verify(expected.binding())?;
    if !unregistered(port.status()?) {
        port.unregister()?;
        ensure!(
            unregistered(port.status()?),
            "the previous Sync agent registration is still being removed; retry"
        );
    }
    {
        let tx = store.begin(deadline)?;
        ensure!(
            tx.current()? == Some(expected),
            "Sync changed while it was moving with the app; retry"
        );
    }
    // The helper launched by this registration takes the journal lock to
    // claim, so none is held across the native call.
    ensure!(
        Instant::now() < deadline,
        "Sync relocation deadline elapsed"
    );
    port.register(deadline)?;
    let status = port.status()?;
    ensure!(
        matches!(status, Status::Enabled | Status::RequiresApproval),
        "Sync agent registration did not persist"
    );
    remove_marker(marker)?;
    Ok(Outcome::Relocated {
        from,
        approval_required: status == Status::RequiresApproval,
    })
}

#[cfg(test)]
#[path = "relocation_tests.rs"]
mod tests;
