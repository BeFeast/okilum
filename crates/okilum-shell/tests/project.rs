//! Project Reader integration harness (#3981, epic #3241).
//!
//! The Project/Manager GPUI Reader tests, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`project::tests::…`) identical to its former in-app path for the shell test
//! inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test project`.
mod project {
    mod tests;
}
