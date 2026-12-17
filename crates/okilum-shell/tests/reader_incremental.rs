//! Incremental reconcile Reader integration harness (#4001, epic #3241).
//!
//! The Reader tests of incremental batches (#2803): an identical hint
//! restores retired Tasks, Projects and Now views without rewriting the
//! search generation, and the launch copies no Projects snapshot on the UI
//! thread. Compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_incremental::{reconcile,save_work}_tests::…`) identical to its
//! former in-app path for the shell test inventory. Unix only, as before.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_incremental`.
#[cfg(unix)]
#[path = "reader_incremental/work.rs"]
mod work;

#[cfg(unix)]
mod reader_incremental {
    mod reconcile_tests;
    mod save_work_tests;
}
