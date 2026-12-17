//! Reader pointer gesture integration harness (#3988, epic #3241).
//!
//! The real-event regressions for a MouseUp consumed by a compositor resize
//! grab, compiled as their own test binary against the `reader-test-support`
//! library instead of inside the app's unit-test harness. The module path keeps
//! every test name (`reader_split::pointer_gesture_tests::…`) identical to its
//! former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_split`.
mod reader_split {
    mod pointer_gesture_tests;
}
