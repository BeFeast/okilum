//! #2957 focus Reader integration harness (#3987, epic #3241).
//!
//! The Reader tests that Maximize note and panel hides keep focus where it is
//! still drawn, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`issue2957_focus_kept_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test issue2957_focus_kept`.
#[path = "support/file_viewer.rs"]
#[allow(dead_code)]
mod file_viewer;

#[path = "issue2957_focus_kept/tests.rs"]
mod issue2957_focus_kept_tests;
