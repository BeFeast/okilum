//! Agent imports Reader integration harness (#3999, epic #3241).
//!
//! The Reader tests of inline `@` agent imports, nested disclosure, and
//! imported task-query read-only authority (#1588, #2939), compiled as their
//! own test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module path keeps every test name
//! (`reader_agent_imports_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_agent_imports`.
#[path = "reader_agent_imports/tests.rs"]
mod reader_agent_imports_tests;
