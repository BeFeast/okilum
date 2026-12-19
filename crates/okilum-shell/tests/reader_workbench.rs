//! Now workbench integration harness (epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`reader_workbench::tests::…`) identical to its former in-app path
//! for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_workbench`.

mod reader_workbench {
    mod tests;
}
