//! #2825 Windows 1 MiB stack-reserve integration harness (#4004, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`issue2825_stack_tests::…`) identical to its former in-app path
//! for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test issue2825_stack`.

#[path = "support/file_viewer.rs"]
mod file_viewer;

#[path = "issue2825_stack/tests.rs"]
mod issue2825_stack_tests;
