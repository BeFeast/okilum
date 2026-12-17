//! Document link landing integration harness (#3972, epic #3241).
//!
//! The Reader tests of link landing, the outline and «Linked from» lists,
//! tables, the sidebar tree and the side panels, compiled as their own test
//! binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The module path keeps every test name
//! (`document_link_landing_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test document_link_landing`.
#[path = "document_link_landing/tests.rs"]
mod document_link_landing_tests;
