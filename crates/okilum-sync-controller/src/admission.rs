//! One lease spans the entire Sync configuration operation, including rollback
//! and authenticated readback. A managed runtime additionally serializes with
//! its autonomous launch and records folder authority before any REST effect.
use crate::daemon::DaemonIdentity;
use anyhow::Result;
use std::path::Path;

pub(crate) struct Configuration {
    _operation: Option<okilum_write_authority::OperationGuard>,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    _runtime: Option<crate::managed_launch::Configuration>,
}
/// #3764: write admission refuses a read-only archive by design, since Okilum
/// never publishes into one. Sync effects that only restart or relabel an
/// existing folder's connections hold its admission without a write target
/// instead: a local drain hold on the archive still refuses them.
pub(crate) fn read_only_archive(root: &Path) -> bool {
    use okilum_write_authority::vault_descriptor::Lifecycle;
    Lifecycle::archived(root)
        || root
            .canonicalize()
            .is_ok_and(|root| Lifecycle::archived(&root))
}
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
