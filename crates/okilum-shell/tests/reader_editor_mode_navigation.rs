//! Editor mode navigation integration harness (#4093, epic #3241).
//!
//! The Reader tests of the Read/Source/Live Preview choice across file
//! switches (GitHub #6), Edit mode selection shortcuts (#3287) and typing
//! without Reader re-renders (#3564), compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_editor::mode_navigation_tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_mode_navigation`.
mod reader_editor {
    mod mode_navigation_tests;
}
