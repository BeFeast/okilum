//! Settings window and section integration harness (#4005, epic #3241).
//!
//! The Reader Settings GPUI tests, compiled as their own test binary against
//! the `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_settings::tests::…`) identical to its former in-app path for the
//! shell test inventory and CI filters.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_settings`.
mod reader_settings {
    mod tests;
}
