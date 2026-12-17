//! Reader viewer dispatch integration harness (#3988, epic #3241).
//!
//! The Reader inline/file viewer dispatch, Canvas navigation and audio Quick
//! Look regressions, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test harness.
//! The module path keeps every test name (`reader_viewer_tests::…`) identical
//! to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_viewer`.
#[path = "reader_viewer/tests.rs"]
mod reader_viewer_tests;
