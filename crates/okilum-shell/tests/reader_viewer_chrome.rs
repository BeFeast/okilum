//! File viewer chrome integration harness (#3976, epic #3241).
//!
//! The Reader tests of the file header (slots, overflow, Copy, Open with,
//! Find and PDF zoom), compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_viewer_chrome::tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_viewer_chrome`.
#[path = "support/file_viewer.rs"]
mod file_viewer;

mod reader_viewer_chrome {
    mod tests;
}
