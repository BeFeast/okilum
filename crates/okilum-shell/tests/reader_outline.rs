//! Reader outline integration harness (#3517, epic #3241).
//!
//! The outline's GPUI Reader tests, compiled as their own test binary against
//! the `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name (`reader_outline::tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_outline`.
mod reader_outline {
    mod tests;
}
