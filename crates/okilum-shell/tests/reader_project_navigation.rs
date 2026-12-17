//! Project workspace integration harness (#3983, epic #3241).
//!
//! The Reader tests of Project mode's workspace (the Files snapshot across
//! Project switches, restart restore, cancelled restores, another vault's
//! project), compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_project_navigation::workspace_tests::…`) identical to its former
//! in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_project_navigation`.
mod reader_project_navigation {
    mod workspace_tests;
}
