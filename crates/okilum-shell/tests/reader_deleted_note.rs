//! Deleted-note window close and Quit Reader integration harness (#3985, epic #3241).
//!
//! The native-close callback and application Quit regressions for externally
//! deleted notes (#2651, #773), compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test harness.
//! The module path keeps every test name (`reader_deleted_note::close_tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_deleted_note`.
mod reader_deleted_note {
    mod close_tests;
}
