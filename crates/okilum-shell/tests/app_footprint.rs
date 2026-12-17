//! App footprint and uninstall integration harness (#4005, epic #3241).
//!
//! The uninstall purge, Windows hook, macOS cleanup, Linux AppImage lifecycle,
//! and base-directory inventory tests, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`app_footprint::tests::…`) identical to its former in-app path for the
//! shell test inventory, self-re-exec tests, and CI filters.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test app_footprint`.
mod app_footprint {
    mod tests;
}
