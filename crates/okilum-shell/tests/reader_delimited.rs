//! Shared table toolbar integration harness (#3983, epic #3241).
//!
//! The delimited table GPUI Reader tests (#2812), compiled as their own test
//! binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The module path keeps every test name
//! (`reader_delimited::toolbar_tests::…`) identical to its former in-app path
//! for the shell test inventory; `scripts/ci/table-toolbar.py` runs this
//! target's `table2812_` tests and their compiled negative controls.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_delimited`.
#[path = "support/file_viewer.rs"]
mod file_viewer;

mod reader_delimited {
    mod toolbar_tests;
}
