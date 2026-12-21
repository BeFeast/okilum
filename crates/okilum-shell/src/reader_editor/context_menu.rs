//! Editing-only context actions. Read-mode menus remain independent (#2025).
use super::*;
use gpui_component::native_menu::NativeMenu;

fn formatting_menu(markdown: bool, editable: bool) -> Option<Menu> {
    // Use the app menu's actions unchanged: formatting, selection and Undo have
    // one implementation for keyboard, app menu and right-click.
    (markdown && editable).then(format::format_menu)
}

pub(super) fn editor_menu(
    menu: NativeMenu,
    facts: &reader_reminder::MenuFacts,
    markdown: bool,
    cx: &App,
) -> NativeMenu {
    let menu = reader_reminder::editor_menu(menu, facts, cx);
    match formatting_menu(markdown, facts.editable()) {
        Some(format) => menu.separator().submenu("Format", NativeMenu::from(format)),
        None => menu,
    }
}

/// Entry points for `tests/reader.rs` (`reader_editor::context_menu`) (#4001, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture {
    /// The right-click Format submenu offered for this kind of editor.
    pub fn formatting_menu(markdown: bool, editable: bool) -> Option<super::Menu> {
        super::formatting_menu(markdown, editable)
    }
}
