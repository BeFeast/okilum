//! Feedback window integration harness (#3977, epic #3241).
//!
//! The Feedback window's GPUI tests mounted on a Reader, compiled as their
//! own test binary against the `reader-test-support` library instead of
//! inside the app's unit-test harness. The module path keeps every test name
//! (`reader_feedback::ui_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_feedback`.
mod reader_feedback {
    mod ui_tests;
}
