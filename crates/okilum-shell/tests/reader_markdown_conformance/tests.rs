//! Run the shared Markdown conformance fixtures through the desktop Reader plugins.

#[test]
fn reader_render_model_conformance_ratchet() {
    okilum_shell_text::reader_markdown_conformance_tests::assert_conformance(
        okilum_shell::reader_markdown_plugins,
    );
}
