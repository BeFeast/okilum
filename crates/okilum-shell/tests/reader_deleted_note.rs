//! Deleted-note recovery, window close and Quit Reader integration harness (#3985, #4086, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module paths keep every
//! test name (`reader_deleted_note::tests::…`, `reader_deleted_note::close_tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_deleted_note`.
mod reader_deleted_note {
    mod close_tests;
    mod tests;
}
