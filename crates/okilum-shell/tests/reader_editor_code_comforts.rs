//! Fenced code-block editing comforts integration harness (#4086, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`reader_editor::code_comforts::tests::…`) identical to its former
//! in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_code_comforts`.

mod reader_editor {
    mod code_comforts {
        mod tests;
    }
}
