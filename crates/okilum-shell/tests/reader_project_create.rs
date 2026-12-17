//! Project creation and local binding Reader integration harness (#3985, epic #3241).
//!
//! The New Project dialog, «Make this a project…», T3 creation, and local owner
//! binding GPUI Reader tests, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test harness.
//! The module path keeps every test name (`reader_project_create::tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_project_create`.
mod reader_project_create {
    mod tests;
}
