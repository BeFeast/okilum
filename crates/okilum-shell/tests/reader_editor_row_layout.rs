//! Editor row layout Reader integration harness (#3985, epic #3241).
//!
//! The #2803 editor row-layout reuse, paragraph-direction, small-note typing
//! cache, popup-frame cache, and 4 MiB single-line JSON GPUI Reader tests,
//! compiled as their own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`reader_editor::code_operations::row_layout_tests::…`) identical
//! to its former in-app path for the shell test inventory. Linux only, as
//! before.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_row_layout`.
#[cfg(target_os = "linux")]
mod reader_editor {
    mod code_operations {
        mod row_layout_tests;
    }
}
