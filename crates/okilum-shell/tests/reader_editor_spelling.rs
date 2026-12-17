//! Edit-mode spelling Reader integration harness (#3999, epic #3241).
//!
//! The Reader tests of Edit-mode spelling underlines, corrections, Undo,
//! independent switches, and Ignore (#3929, #3947), compiled as their own test
//! binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The module path keeps every test name
//! (`reader_editor::spelling::tests::…`) identical to its former in-app path
//! for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_spelling`.
mod reader_editor {
    mod spelling {
        mod tests;
    }
}
