//! Reminder selection integration harness (#3980, epic #3241).
//!
//! The Reminder selection GPUI Reader tests, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_reminder::selected_tests::…`) identical to its former in-app path
//! for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_reminder`.
#[cfg(unix)]
mod reader_reminder {
    mod selected_tests;
}
