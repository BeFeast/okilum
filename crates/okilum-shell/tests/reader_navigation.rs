//! Document navigation Reader integration harness (#4001, epic #3241).
//!
//! The Reader tests of returning to the remembered section and reading place
//! (file list and Back/Forward, folder and vault mode), compiled as their own
//! test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module path keeps every test name
//! (`reader_navigation::tests::…`) identical to its former in-app path for the
//! shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_navigation`.
mod reader_navigation {
    mod tests;
}
