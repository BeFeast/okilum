//! Editor context menu Reader integration harness (#4001, epic #3241).
//!
//! The editor's right-click Format menu: which editors offer it, and (Linux
//! only, as before) formatting and Quote from the real right-click menu in
//! Source and Live Preview with selection and Undo kept. Compiled as its own
//! test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module path keeps every test name
//! (`reader_editor::context_menu::tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_context_menu`.
mod reader_editor {
    mod context_menu {
        mod tests;
    }
}
