//! Desktop Reader Markdown conformance ratchet harness (#4004, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`reader_markdown_conformance_tests::…`) identical to its former
//! in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_markdown_conformance`.

mod reader_markdown_conformance_tests {
    //! Run the shared Markdown conformance fixtures through the desktop Reader plugins.

    #[test]
    fn reader_render_model_conformance_ratchet() {
        okilum_shell_text::reader_markdown_conformance_tests::assert_conformance(
            okilum_shell::reader_markdown_plugins,
        );
    }
}
