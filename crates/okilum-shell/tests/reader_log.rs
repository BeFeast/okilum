//! Reader log integration harness (epic #3241).
//!
//! The Logs viewer's GPUI Reader tests, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_log::tests::…`, `reader_log::virtual_sources::tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_log`.
mod reader_log {
    mod tests;
    mod virtual_sources {
        mod tests;
    }
}
