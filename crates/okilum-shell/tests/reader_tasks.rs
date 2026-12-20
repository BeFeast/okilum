//! Tasks and Snooze calendar integration harness (#3983, epic #3241).
//!
//! Native query and Snooze calendar Reader tests, compiled as their own
//! test binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The module path keeps every test name
//! (`reader_tasks::snooze_tests::…`) identical to its former in-app path for
//! the shell test inventory. Unix only, as before.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_tasks`.
#[cfg(unix)]
mod reader_tasks {
    mod snooze_tests;
    mod tests;
}

#[cfg(unix)]
#[path = "support/reader_temp.rs"]
mod reader_temp;
