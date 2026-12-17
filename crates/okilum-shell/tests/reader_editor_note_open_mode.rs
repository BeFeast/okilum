//! Note open mode Reader integration harness (#3981, epic #3241).
//!
//! The #2817 note open mode GPUI Reader tests, compiled as their own test
//! binary against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_editor::note_open_mode_tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_note_open_mode`.
mod reader_editor {
    mod note_open_mode_tests;
}
