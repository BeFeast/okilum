//! Quick Open and content search palette Reader integration harness (#4006, epic #3241).
//!
//! The Reader tests of Quick Open, content search, aliases, Hebrew/property
//! snippets, type-ahead Enter, 5000-note incremental palette, hidden notes,
//! non-Markdown files, project scoping, Agent files filter, and non-modal popup
//! dismissal, compiled as their own test binary against the `reader-test-support`
//! library instead of inside the app's unit-test harness. The module path keeps
//! every test name (`quick_open::tests::…`) identical to its former in-app path
//! for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test quick_open`.
mod quick_open {
    mod tests;
}
