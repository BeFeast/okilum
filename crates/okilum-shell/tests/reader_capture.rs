//! Quick capture menu integration harness (#3988, epic #3241).
//!
//! The mounted capture menu and composer GPUI Reader tests, compiled as their
//! own test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module path keeps every test name
//! (`reader_capture::mounted_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_capture`.
mod reader_capture {
    mod mounted_tests;
}
