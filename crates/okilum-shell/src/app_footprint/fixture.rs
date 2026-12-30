//! Fixture entry points for `tests/reader.rs` (`app_footprint`) (#4005, epic #3241).
//! Compiled only into the `reader-test-support` library; uninstall orchestration
//! stays private to the app and is reached through the helpers below.
use super::*;

pub use super::WindowsHost;
pub use okilum_shell_platform::app_footprint_purge::{
    kept_drafts_notice, Plan, Report, DRAFT_EXPORT_FOLDER, IGNORE_CASE, NOTICE_DIALOG,
};
pub use okilum_shell_platform::windows_uninstall::{windows_hook, HookHost, Launch};

pub const MACOS_CLEANUP: &str = super::MACOS_CLEANUP;

#[cfg(target_os = "linux")]
pub fn enter_managed_appimage() {
    super::enter_managed_appimage(None);
}

#[cfg(target_os = "linux")]
pub fn desktop_payload(home: &Path) -> Vec<PathBuf> {
    super::desktop_payload(home)
}

#[cfg(target_os = "linux")]
pub fn remove_appimage_desktop(home: &Path, report: &mut Report) {
    super::remove_appimage_desktop(home, report);
}

pub fn purge(roots: &[PathBuf], state: Option<&Path>, temp: &Path, documents: &Path) -> Report {
    super::purge(roots, state, temp, documents)
}

pub fn purge_planned(plan: &Plan, state: Option<&Path>, temp: &Path, documents: &Path) -> Report {
    super::purge_planned(plan, state, temp, documents)
}

pub fn windows_retention_plan(host: &impl WindowsHost) -> anyhow::Result<Plan> {
    super::windows_retention_plan(host)
}

pub fn stop_windows_sync(host: &impl WindowsHost) -> anyhow::Result<()> {
    super::stop_windows_sync(host)
}

pub fn preflight_windows_uninstall(host: &impl WindowsHost, update: &Path) -> anyhow::Result<()> {
    super::preflight_windows_uninstall(host, update)
}

pub fn drafts_stay_notice(drafts: &[PathBuf]) -> Option<String> {
    super::drafts_stay_notice(drafts)
}

pub fn draft_spellings(state: &Path) -> Vec<PathBuf> {
    super::draft_spellings(state)
}

pub fn stop_then_remove<K, T>(
    stop: impl FnOnce() -> anyhow::Result<K>,
    remove: impl FnOnce(K) -> T,
) -> anyhow::Result<T> {
    super::stop_then_remove(stop, remove)
}

pub fn macos_uninstall<P, C, T>(
    preflight: impl FnOnce() -> anyhow::Result<(PathBuf, String)>,
    stop_sync: impl FnOnce() -> anyhow::Result<P>,
    discover_cli: impl FnOnce() -> C,
    trash: impl FnOnce(&Path) -> anyhow::Result<()>,
    purge: impl FnOnce(P, String, C) -> T,
) -> anyhow::Result<T> {
    super::macos_uninstall(preflight, stop_sync, discover_cli, trash, purge)
}
