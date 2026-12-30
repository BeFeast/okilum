//! Incremental vault and reconcile Reader integration harness (#4000, #4001,
//! epic #3241).
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_incremental`.
#[cfg(unix)]
#[path = "reader_incremental/work.rs"]
mod work;

#[cfg(unix)]
mod reader_incremental {
    mod reconcile_tests;
    mod save_work_tests;
    mod tests;
}
