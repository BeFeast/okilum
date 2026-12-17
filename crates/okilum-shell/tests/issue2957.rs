//! #2957 chord focus Reader integration harness (#3999, epic #3241).
//!
//! The Reader tests that Maximize note and panel hides keep keyboard focus in
//! the drawn document (or Reader when no note is selected), compiled as their
//! own test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module path keeps every test name
//! (`issue2957_tests::…`) identical to its former in-app path for the shell
//! test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test issue2957`.
#[path = "issue2957/tests.rs"]
mod issue2957_tests;
