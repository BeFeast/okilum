//! #2821 @-root index header and mixed-folder activation integration harness (#4004, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`issue2821_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test issue2821`.

#[path = "issue2821/tests.rs"]
mod issue2821_tests;
