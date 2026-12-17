//! Read context menu and rich copy Reader integration harness (#3985, epic #3241).
//!
//! The Read context menu, Markdown copy, and rich-text clipboard GPUI Reader
//! tests, compiled as their own test binary against the `reader-test-support`
//! library instead of inside the app's unit-test harness. The module path keeps
//! every test name (`reader_read_menu::rich_tests::…`) identical to its former
//! in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_read_menu`.
mod reader_read_menu {
    mod rich_tests;
}
