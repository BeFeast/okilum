//! Startup and start-screen Reader integration harness (#4047, epic #3241).
//!
//! The Reader tests of session restore, default-vault priority, folder/quick
//! viewer fallback, start-screen filtering/removal, preloaded startup, and
//! start-screen draft discard, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name (`reader_startup::tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_startup`.
mod reader_startup {
    mod tests;
}
