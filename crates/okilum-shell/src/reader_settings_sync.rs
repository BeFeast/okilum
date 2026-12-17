//! App-level re-exports and Reader/Settings-integration tests for
//! `okilum_shell_sync::reader_settings_sync` (#3240, epic #3241).
//! Standalone Sync settings, CLI, runtime, and unit tests live in
//! `crates/okilum-shell-sync`.

#[cfg(target_os = "linux")]
pub(crate) use okilum_shell_sync::reader_settings_sync::managed_service_directory;
#[cfg(target_os = "macos")]
pub(crate) use okilum_shell_sync::reader_settings_sync::native_signing_policy;
pub(crate) use okilum_shell_sync::reader_settings_sync::{
    active_controller, presentation, serve_paired, shared, suspend, SyncSettings,
};
#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use okilum_shell_sync::reader_settings_sync::{
    capture_helper_before_update, relocate_moved_app, restart_replaced_helper,
};
#[cfg(any(target_os = "macos", windows))]
pub(crate) use okilum_shell_sync::reader_settings_sync::{serial_actions, ADMISSION};

#[cfg(unix)]
pub(crate) mod cli {
    pub(crate) fn entry() -> Option<i32> {
        okilum_shell_sync::reader_settings_sync::cli::entry(|directory| {
            crate::reader_features::enable_saved(directory, crate::reader_features::Feature::Sync)
        })
    }
}

/// Entry points for the Sync settings integration harness (#3981, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test), unix))]
pub mod fixture;
