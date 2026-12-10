//! One lease spans the entire Sync configuration operation, including rollback
//! and authenticated readback. A managed runtime additionally serializes with
//! its autonomous launch and records folder authority before any REST effect.
use crate::daemon::DaemonIdentity;
use anyhow::Result;
use okilum_write_authority::vault_descriptor::Lifecycle;
use std::path::{Path, PathBuf};

pub(crate) struct Configuration {
    _operation: Option<okilum_write_authority::OperationGuard>,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    _runtime: Option<crate::managed_launch::Configuration>,
}
/// #3764: write admission refuses a read-only archive by design, since Okilum
/// never publishes into one. Sync effects that only restart or relabel an
/// existing folder's connections hold its admission without a write target
/// instead: a local drain hold on the archive still refuses them.
///
/// Write admission checks the canonical path's lifecycle before the configured
/// one, so the refusal it reports decides: an archive reached lexically through
/// a symlink never masks an unverifiable lifecycle around the real vault.
pub(crate) fn read_only_archive(root: &Path) -> bool {
    lifecycle(root) == Lifecycle::Archive
}
/// The lifecycle write admission reports for `root`: the first refusal on the
/// canonical vault or an enclosing folder, then on the configured path.
fn lifecycle(root: &Path) -> Lifecycle {
    let refusal = |directory: &Path| {
        directory
            .ancestors()
            .map(Lifecycle::load)
            .find(|lifecycle| *lifecycle != Lifecycle::Writable)
    };
    let canonical = canonical(root);
    refusal(&canonical)
        .or_else(|| (canonical != root).then(|| refusal(root)).flatten())
        .unwrap_or(Lifecycle::Writable)
}
/// The nearest existing ancestor resolved, with the missing rest appended, as
/// write admission resolves a destination.
fn canonical(root: &Path) -> PathBuf {
    root.ancestors()
        .find_map(|existing| {
            let rest = root.strip_prefix(existing).ok()?;
            Some(existing.canonicalize().ok()?.join(rest))
        })
        .unwrap_or_else(|| root.to_owned())
}
/// Every Sync change to a vault's own files or versioning, and every write
/// admission through a saved (possibly enclosing) authority, requires the
/// vault's own lifecycle to be writable: a read-only archive keeps its archive
/// refusal, and an unverifiable lifecycle is refused too (#3764). The order and
/// messages are those of write admission.
pub(crate) fn ensure_writable_lifecycle(root: &Path) -> Result<()> {
    let canonical = canonical(root);
    Lifecycle::check_ancestors(&canonical)
        .and_then(|()| {
            if canonical != root {
                Lifecycle::check_ancestors(root)?;
            }
            Ok(())
        })
        .map_err(|error| {
            LifecycleRefusal {
                vault: root.to_owned(),
                reason: format!("{error:#}"),
            }
            .into()
        })
}
/// One vault's lifecycle refused a Sync change. Refresh reports it as that
/// vault's warning instead of failing every other vault (#3764).
#[derive(Debug)]
pub(crate) struct LifecycleRefusal {
    pub vault: PathBuf,
    reason: String,
}
impl std::fmt::Display for LifecycleRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}
impl std::error::Error for LifecycleRefusal {}
pub(crate) fn configuration(
    daemon: &DaemonIdentity,
    folder: &str,
    root: &Path,
) -> Result<Configuration> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let runtime = crate::managed_launch::configuration(daemon, folder, root)?;
    // Acquire after the runtime gate, just like launch. The operation remains
    // admitted if begin_drain closes admission during effects/readback.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    let operation = if runtime.is_none() {
        Some(okilum_write_authority::operation(root)?)
    } else {
        None
    };
    Ok(Configuration {
        _operation: operation,
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        _runtime: runtime,
    })
}
