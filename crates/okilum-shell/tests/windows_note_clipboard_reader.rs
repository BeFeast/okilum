//! WindowsNoteClipboard Reader integration harness (#3988, epic #3241).
//!
//! The Reader paste tests for the Windows note clipboard provider, compiled as
//! their own test binary against the `reader-test-support` library instead of
//! inside the app's unit-test harness. They use a fixture acquisition function,
//! so they build and run on every platform, as before. The module path keeps
//! every test name (`windows_note_clipboard_reader_tests::…`) identical to its
//! former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test windows_note_clipboard_reader`.
#[path = "windows_note_clipboard_reader/tests.rs"]
mod windows_note_clipboard_reader_tests;
