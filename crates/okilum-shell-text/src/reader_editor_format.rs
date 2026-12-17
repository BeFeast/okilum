//! Formatting actions, keybindings, Format menu, and typed-text autoformat hook
//! extracted from `reader_editor/format.rs` (epic #3241). Action names remain
//! `okilum::*` so user keymaps and the action inventory golden list are unchanged.
use gpui::{App, Menu, MenuItem};
use gpui_base::input::{TypedEdit, TypedText, TypedTextHook};
use okilum_shell_editor::reader_editor::format::pairs::{self, Pairing};
use okilum_shell_kit::actions::{FormatCode, RepairCode, ValidateCode};
use okilum_shell_kit::reader_actions::PARAGRAPH_KEY;
use okilum_shell_kit::reader_ui_state;
use std::ops::Range;
use std::rc::Rc;

gpui::actions!(
    okilum,
    [
        ToggleBold,
        ToggleItalic,
        ToggleStrikethrough,
        ToggleInlineCode,
        ToggleQuote,
        Heading1,
        Heading2,
        Heading3,
        Heading4,
        Heading5,
        Heading6,
        Paragraph,
    ]
);

/// The note editor, in source and in Live Preview.
const KEYS: &str = "ReaderSource > Input";

pub fn bind_keys(cx: &mut App) {
    let keys = Some(KEYS);
    cx.bind_keys([
        gpui::key_binding("secondary-b", ToggleBold, keys),
        gpui::key_binding("secondary-i", ToggleItalic, keys),
        // Letters keep shift on macOS too, so one string fits.
        gpui::key_binding("secondary-shift-x", ToggleStrikethrough, keys),
        // Control on every OS: macOS reserves Shift+Command+Q for logout.
        gpui::key_binding("ctrl-shift-q", ToggleQuote, keys),
        // Cmd+E is Edit / Read (#916): inline code is Cmd+` (Oleg, 24.10).
        // macOS may keep Cmd+` for "Move focus to next window"; Ctrl+`
        // (Typora's key) works there too. The Cmd binding comes later, so
        // it is the one menus and the shortcut sheet show.
        #[cfg(target_os = "macos")]
        gpui::key_binding("ctrl-`", ToggleInlineCode, keys),
        gpui::key_binding("secondary-`", ToggleInlineCode, keys),
        gpui::key_binding("secondary-1", Heading1, keys),
        gpui::key_binding("secondary-2", Heading2, keys),
        gpui::key_binding("secondary-3", Heading3, keys),
        gpui::key_binding("secondary-4", Heading4, keys),
        gpui::key_binding("secondary-5", Heading5, keys),
        gpui::key_binding("secondary-6", Heading6, keys),
        // Cmd/Ctrl+0 resets the text zoom, as in browsers (#1652). Windows
        // takes Ctrl+Shift+T (text): Ctrl+Alt is AltGr there.
        gpui::key_binding(PARAGRAPH_KEY, Paragraph, keys),
    ]);
}

/// The app menu's Format menu; each item is enabled while a note editor
/// has focus.
pub fn format_menu() -> Menu {
    Menu {
        name: "Format".into(),
        disabled: false,
        items: vec![
            MenuItem::action("Bold", ToggleBold),
            MenuItem::action("Italic", ToggleItalic),
            MenuItem::action("Strikethrough", ToggleStrikethrough),
            MenuItem::action("Inline Code", ToggleInlineCode),
            MenuItem::action("Quote", ToggleQuote),
            MenuItem::separator(),
            MenuItem::action("Heading 1", Heading1),
            MenuItem::action("Heading 2", Heading2),
            MenuItem::action("Heading 3", Heading3),
            MenuItem::action("Heading 4", Heading4),
            MenuItem::action("Heading 5", Heading5),
            MenuItem::action("Heading 6", Heading6),
            MenuItem::action("Paragraph", Paragraph),
            MenuItem::separator(),
            MenuItem::action("Format code", FormatCode),
            MenuItem::action("Validate code", ValidateCode),
            MenuItem::action("Repair code…", RepairCode),
        ],
    }
}

pub fn typed_text(
    text: &okilum_core::source_projection::revision::Text,
    selection: Range<usize>,
    ch: char,
    pairing: Pairing,
) -> Option<TypedEdit> {
    let edit = pairs::typed_text(text, selection, ch, pairing)?;
    Some(TypedEdit {
        insert_typed: edit.insert_typed,
        edits: edit.edits,
        selection: edit.selection,
    })
}

/// The typed-text hook of a Markdown note's editor.
pub fn typed_hook() -> TypedTextHook {
    Rc::new(|input: &TypedText<'_>, cx: &App| {
        let mut chars = input.typed.chars();
        let ch = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let (brackets, markdown) = reader_ui_state::auto_pair(cx);
        let pairing = Pairing {
            brackets,
            markdown,
            fences: reader_ui_state::close_code_fences(cx),
        };
        // With inline pairing off, the first two marks remain plain typing:
        // inspect only two bytes of the rope before copying a large note.
        let at = input.selection.start;
        let fence_candidate = pairing.fences
            && input.selection.is_empty()
            && matches!(ch, '`' | '~')
            && at >= 2
            && input
                .text
                .try_slice(at - 2..at)
                .is_ok_and(|slice| slice == if ch == '`' { "``" } else { "~~" });
        if !fence_candidate
            && !pairs::may_format(
                ch,
                !input.selection.is_empty(),
                Pairing {
                    fences: false,
                    ..pairing
                },
            )
        {
            return None;
        }
        let text = okilum_core::source_projection::revision::Text::from_rope(input.text.clone());
        typed_text(&text, input.selection.clone(), ch, pairing)
    })
}
