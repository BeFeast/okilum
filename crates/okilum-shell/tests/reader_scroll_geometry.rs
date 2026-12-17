//! Reader wheel geometry integration harness (#4001, epic #3241).
//!
//! The Reader wheel regression across the document top, which asserts painted
//! text and not only the list offset, compiled as its own test binary against
//! the `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_scroll_geometry_tests::…`) identical to its former in-app path
//! for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_scroll_geometry`.
#[path = "reader_scroll_geometry/tests.rs"]
mod reader_scroll_geometry_tests;
