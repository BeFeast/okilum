//! Code file viewer Reader integration harness (#3987, epic #3241).
//!
//! The Reader tests of the code and JSON viewer (provisional loading, header
//! review regressions, JSON Schema, header Find: #4001), compiled as their own test binary against
//! the `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_code_file::{find,loading,review,schema}_tests::…`) identical to its
//! former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_code_file`.
#[path = "support/file_viewer.rs"]
mod file_viewer;

mod reader_code_file {
    mod find_review_tests;
    mod find_tests;
    mod loading_tests;
    mod native_tests;
    mod review_tests;
    mod schema_tests;
    mod support;
    mod view_tests;
}
