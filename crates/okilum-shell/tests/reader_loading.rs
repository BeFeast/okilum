//! Progressive Reader loading integration harness (epic #3241).
//!
//! The tests of first publication, background reconciliation, warm caches,
//! search generations, panel preferences, network vaults and the quick
//! viewer's shallow folder listings (`reader_loading::{tests,
//! quick_view_tests}`), compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module paths keep every test name identical to its former
//! in-app path for the shell test inventory; the fresh-process relaunch probe
//! starts `reader_loading::tests::unchanged_relaunch_probe_child` by that name.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_loading`.
mod reader_loading {
    mod quick_view_tests;
    mod tests;
}
