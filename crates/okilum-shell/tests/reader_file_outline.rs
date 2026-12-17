//! Contents integration harness (#3976, epic #3241).
//!
//! The Reader tests of the right panel's Contents for data files (rows,
//! groups, where you are, Edit, table columns), compiled as their own test
//! binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The test names keep their `contents2814_` and
//! `linked28…_` prefixes, which `scripts/ci/contents-tree.py` selects.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_file_outline`.
mod reader_file_outline {
    mod contents_tests;
    mod panel_tests;
}
