//! Inline creation and creation-undo Reader integration harness (#4006, epic #3241).
//!
//! The Reader tests of inline note/folder creation, templates, destination
//! selection, deleted-folder draft protection, and creation Undo, compiled as
//! their own test binary against the `reader-test-support` library instead of
//! inside the app's unit-test harness. The module path keeps every test name
//! (`reader_create::tests::…`) identical to its former in-app path for the
//! shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_create`.
mod reader_create {
    mod tests;
}
