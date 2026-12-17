//! Keymap settings and override integration harness (#3999, epic #3241).
//!
//! The Reader keymap tests (#2625, #2626, #2809), compiled as their own test
//! binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The module path keeps every test name
//! (`reader_keymap::tests::…`) identical to its former in-app path for the
//! shell test inventory and CI filters (`keymap_2626_`, `quote_2625_`).
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_keymap`.
mod reader_keymap {
    mod tests;
}
