//! Brand theme Reader style integration harness (#4001, epic #3241).
//!
//! The brand theme tests that check `reader_text_style` as the Reader draws
//! it (live syntax palette, theme tokens, blockquote lead mark in copies),
//! compiled as their own test binary against the `reader-test-support`
//! library instead of inside the app's unit-test harness. The module path
//! keeps every test name (`brand_reader_style_tests::…`) identical to its
//! former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test brand_reader_style`.
#[path = "brand_reader_style/tests.rs"]
mod brand_reader_style_tests;
