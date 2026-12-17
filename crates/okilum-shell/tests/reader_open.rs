//! Missing note open Reader integration harness (#4001, epic #3241).
//!
//! The tests of explicit OS/CLI paths that create a missing Markdown note
//! (never overwriting, never creating folders, refusing read-only archives)
//! and open it in a new or running Reader, compiled as their own test binary
//! against the `reader-test-support` library instead of inside the app's
//! unit-test harness. The module path keeps every test name
//! (`reader_open::missing_note::tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_open`.
mod reader_open {
    mod missing_note {
        mod tests;
    }
}
