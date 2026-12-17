//! Agent language marks and term hover Reader integration harness (#3987,
//! epic #3241).
//!
//! The Reader tests of inline language marks and the term hover in Source and
//! Live Preview, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_agent_language_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_agent_language`.
#[path = "reader_agent_language/tests.rs"]
mod reader_agent_language_tests;
