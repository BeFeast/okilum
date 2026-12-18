//! Note text zoom Reader integration harness (#4008, epic #3241).
//!
//! The Reader tests of app-wide document text zoom (keyboard, wheel, menu,
//! the overlay and its exact value, code fonts, the zoomed column),
//! compiled as their own test binary against the `reader-test-support`
//! library instead of inside the app's unit-test harness. The module path
//! keeps every test name (`reader_text_zoom::tests::…`) identical to its
//! former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_text_zoom`.
mod reader_text_zoom {
    mod tests;
}
