//! Open/launch and missing note Reader integration harness (#4001, epic #3241).
//!
//! The tests of command-line parsing, open intents, vault/folder/file
//! delivery, link prompts, window restore and the vault destination prompt
//! (`reader_open::{tests, entry_tests, destination_tests}`), and of explicit
//! OS/CLI paths that create a missing Markdown note
//! (`reader_open::missing_note::tests`), compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module paths keep every test name identical to its
//! former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_open`.
mod reader_open {
    mod destination_tests;
    mod entry_tests;
    mod missing_note {
        mod tests;
    }
    mod tests;
}
