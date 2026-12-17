//! Sync settings Reader/Settings integration harness (#3981, epic #3241).
//!
//! The Sync settings GPUI Reader tests, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_settings_sync::tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_settings_sync`.
#![cfg(unix)]

mod reader_settings_sync {
    #[path = "reader_tests.rs"]
    mod tests;
}
