//! Fixture entry points for `tests/reader.rs` (`reader_keymap`) (#3999, epic #3241).
//! Compiled only into the `reader-test-support` library; app keymap wiring and
//! action types stay private to the app and are reached through the helpers
//! below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};

pub use okilum_shell_platform::reader_keymap::{
    adopt, context, key_label, Document, Keymap, Override,
};
pub use okilum_shell_platform::reader_keymap_panel::{matches_query, KeyboardSettings};

pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

pub fn bind_format_keys(cx: &mut App) {
    crate::reader_editor::format::bind_keys(cx);
}

pub fn install_at(path: Option<PathBuf>, cx: &mut App) {
    super::install_at(path, cx);
}

pub fn toggle_quote_action_name() -> &'static str {
    crate::reader_editor::format::ToggleQuote::name_for_type()
}

pub fn copy_as_markdown_action_name() -> &'static str {
    crate::reader_read_menu::CopyAsMarkdown::name_for_type()
}

pub fn bind_copy_as_markdown_test_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            "f6",
            crate::reader_read_menu::CopyAsMarkdown,
            Some("ReaderRead && !Input && !ReaderTree"),
        ),
        KeyBinding::new(
            "f7",
            crate::reader_read_menu::CopyAsMarkdown,
            Some("ReaderSource > Input"),
        ),
    ]);
}

pub fn copy_as_markdown_shortcuts(editing: bool, cx: &App) -> String {
    reader_shortcuts::content_shortcuts(&crate::reader_read_menu::CopyAsMarkdown, editing, cx)
}

pub fn code_file_action_names() -> CodeFileActions {
    CodeFileActions {
        show_table: reader_code_file::ShowTable::name_for_type(),
        show_tree: reader_code_file::ShowTree::name_for_type(),
        show_formatted: reader_code_file::ShowFormatted::name_for_type(),
        show_raw: reader_code_file::ShowRaw::name_for_type(),
        fold_all: reader_code_file::FoldAll::name_for_type(),
        unfold_all: reader_code_file::UnfoldAll::name_for_type(),
        copy_node: reader_code_file::CopyNode::name_for_type(),
    }
}

pub struct CodeFileActions {
    pub show_table: &'static str,
    pub show_tree: &'static str,
    pub show_formatted: &'static str,
    pub show_raw: &'static str,
    pub fold_all: &'static str,
    pub unfold_all: &'static str,
    pub copy_node: &'static str,
}

pub fn open_keyboard_settings(
    cx: &mut TestAppContext,
) -> (Entity<KeyboardSettings>, &mut VisualTestContext) {
    let mut panel = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| super::panel::new(None, window, cx));
        panel = Some(view.clone());
        Root::new(view, window, cx)
    });
    (panel.expect("KeyboardSettings view was created"), visual)
}
