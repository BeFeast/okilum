//! Prepared links Reader integration harness (#4006, epic #3241).
//!
//! The source-bound link presentation, tooltip, pointer selection, and Reader
//! link refresh tests, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test harness.
//! The module path keeps every test name (`prepared_links::tests::…`) identical
//! to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test prepared_links`.
mod prepared_links {
    mod tests;
}
