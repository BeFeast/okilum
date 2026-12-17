//! HAR viewer integration harness (#3977, epic #3241).
//!
//! The HAR viewer's GPUI Reader tests, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_har::tests::…`) identical to its former in-app path for the shell
//! test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_har`.
mod reader_har {
    mod tests;
}
