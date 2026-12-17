//! Project terminal Reader integration harness (#3999, epic #3241).
//!
//! The Reader and launcher tests of project terminal shortcuts, palette
//! dispatch, manifest/override resolution, and trusted folder launching,
//! compiled as their own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`project_terminal::tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test project_terminal`.
mod project_terminal {
    mod tests;
}
