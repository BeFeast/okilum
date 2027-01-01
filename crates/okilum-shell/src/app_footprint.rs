//! App-supplied paths and lifecycle hooks for platform uninstall and AppImage integration.
use okilum_shell_platform::app_footprint as platform;
use std::path::PathBuf;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

fn state_directory() -> Option<PathBuf> {
    crate::reader_history::state_directory().ok()
}

fn roots() -> Vec<PathBuf> {
    platform::roots(
        state_directory(),
        crate::reader_layout::config_base(),
        crate::reader_open::cache_base().ok(),
    )
}

pub(crate) fn sweep_stale_search_sessions() {
    platform::sweep_stale_search_sessions(state_directory());
}

#[cfg(target_os = "linux")]
pub(crate) use platform::publish_unpacked_after_first_frame;

#[cfg(target_os = "linux")]
pub(crate) fn enter_managed_appimage(refused: Option<okilum_appimage::Refusal>) {
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        return;
    }
    platform::enter_managed_appimage(refused, env!("OKILUM_BUILD_VERSION"));
}

#[cfg(target_os = "linux")]
pub(crate) fn install_appimage_desktop() {
    if crate::linux_sprint::enabled() {
        return; // The Sprint installer owns only okilum-sprint.desktop.
    }
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        return;
    }
    platform::install_appimage_desktop();
}

#[cfg(target_os = "linux")]
pub(crate) fn uninstall_data(assume_yes: bool) -> i32 {
    platform::uninstall_data(
        assume_yes,
        crate::linux_sprint::enabled(),
        state_directory,
        || crate::reader_settings_sync::managed_service_directory().ok(),
        roots,
    )
}

#[cfg(any(target_os = "macos", windows))]
const PATHS: platform::AppPaths = platform::AppPaths {
    roots,
    state_directory,
    isolated: || crate::reader_history::isolated_state_directory().is_some(),
};

#[cfg(windows)]
pub(crate) fn uninstall() {
    platform::uninstall(PATHS);
}

pub(crate) fn settings_uninstall_available() -> bool {
    platform::settings_uninstall_available(
        #[cfg(windows)]
        PATHS,
    )
}

#[cfg(any(target_os = "macos", windows))]
pub(crate) fn uninstall_from_settings(window: &mut gpui::Window, cx: &mut gpui::App) {
    use crate::reader_settings_sync::{serial_actions, serve_paired, suspend, ADMISSION};

    platform::uninstall_from_settings(
        window,
        cx,
        PATHS,
        platform::SettingsUninstall {
            protect_editors: crate::reader_update_restart::protect_editors,
            #[cfg(target_os = "macos")]
            close_sync: || ADMISSION.close(),
            #[cfg(windows)]
            try_close_sync: || ADMISSION.try_close(),
            reopen_sync: || ADMISSION.reopen(),
            suspend_sync: suspend,
            serve_paired,
            serial_actions,
            #[cfg(target_os = "macos")]
            signing_policy: crate::reader_settings_sync::native_signing_policy,
        },
    );
}
