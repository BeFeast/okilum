//! Fixture entry points for the shell Reader integration tests.

pub use okilum_shell_platform::app_footprint::fixture::*;

#[cfg(target_os = "linux")]
pub fn enter_managed_appimage() {
    super::enter_managed_appimage(None);
}
