//! Shared inline completion integration harness (#4079, epic #3241).
//!
//! The Reader tests of note, heading, emoji, fence language and slash block
//! completion (#1921, #1638, #2340, #3695), compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_editor::link_complete::tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_link_complete`.
mod reader_editor {
    mod link_complete {
        mod tests;
    }
}
