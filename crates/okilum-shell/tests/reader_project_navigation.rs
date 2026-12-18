//! Project workspace integration harness (#3983, #4008, epic #3241).
//!
//! The Reader tests of Project mode's workspace (the Files snapshot across
//! Project switches, restart restore, cancelled restores, another vault's
//! project), of project icons (cache, Save, refusal) and of a local Reader
//! that never contacts T3 on its own (#1521, #2346), compiled as their own
//! test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module path keeps every test name
//! (`reader_project_navigation::workspace_tests::…`,
//! `reader_project_navigation::icon_save_tests::…`,
//! `reader_project_navigation::local_reader_without_t3_tests::…`) identical
//! to its former in-app path for the shell test inventory; the libc boundary
//! test re-executes this binary under that exact name.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_project_navigation`.
mod reader_project_navigation {
    mod icon_save_tests;
    #[cfg(target_os = "linux")]
    mod libc_boundary;
    mod local_reader_without_t3_tests;
    mod workspace_tests;
}
