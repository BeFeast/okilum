//! Tree Quick Look integration harness (#3988, epic #3241).
//!
//! The Tree-owned Quick Look GPUI Reader tests, compiled as their own test
//! binary against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_tree_preview::quick_look_tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_tree_preview`.
mod reader_tree_preview {
    mod keyboard_tests;
    mod quick_look_tests;
    mod tests;
}
