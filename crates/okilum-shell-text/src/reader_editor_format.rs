//! Formatting actions, keybindings, Format menu, and typed-text autoformat hook
//! extracted from `reader_editor/format.rs` (epic #3241). Action names remain
//! `okilum::*` so user keymaps and the action inventory golden list are unchanged.
use gpui::{App, Context, Menu, MenuItem, Window};
use gpui_base::input::{TypedEdit, TypedText, TypedTextHook};
use okilum_shell_editor::editor_ext::EditorSourceExt;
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

/// A disk reload keeps the native editor entity, focus, cursor and viewport.
/// set_value deliberately clears undo: the old base must not be undoable over
/// a newly arrived remote version without another revision-checked save.
pub fn replace_clean_source(
    input: &mut gpui_component::input::EditorState,
    text: String,
    window: &mut Window,
    cx: &mut Context<gpui_component::input::EditorState>,
) {
    let selection = input.selected_range();
    let cursor = input.cursor();
    let directed = if cursor == selection.start && !selection.is_empty() {
        selection.end..selection.start
    } else {
        selection
    };
    let scroll = input.scroll_offset();
    input.set_value(text, window, cx);
    input.set_selected_range_preserving_view(directed, cursor, cx);
    input.set_scroll_offset(scroll, cx);
}

/// Where a rendered block made of one image embed (`![[x.png]]` or
/// `![alt](x.png)`) starts its embed, past any indentation; None for any
/// other block.
pub fn image_embed_start(source: &str) -> Option<usize> {
    let body = source.trim();
    (body.starts_with("![") && !body.contains('\n'))
        .then(|| source.len() - source.trim_start().len())
}

/// Lines that keep one alignment when paragraphs take their own direction:
/// fenced code blocks, fences included, and table rows (S6c, #1034). A
/// right-to-left comment in code or a Hebrew table cell must not move its line.
pub fn direction_exempt_lines(source: &str) -> Vec<std::ops::Range<usize>> {
    let mut lines: Vec<std::ops::Range<usize>> = Vec::new();
    let mut push = |line: std::ops::Range<usize>| match lines.last_mut() {
        Some(last) if last.end >= line.start => last.end = last.end.max(line.end),
        _ => lines.push(line),
    };
    let mut fence: Option<(char, usize, usize)> = None;
    let mut count = 0;
    for (ix, line) in source.split('\n').enumerate() {
        count = ix + 1;
        let indent = line.len() - line.trim_start_matches(' ').len();
        let body = line
            .trim_start_matches(' ')
            .trim_end_matches(['\r', ' ', '\t']);
        let run = |ch: char| body.chars().take_while(|&c| c == ch).count();
        if let Some((ch, len, start)) = fence {
            if indent < 4 && run(ch) >= len && body.chars().all(|c| c == ch) {
                push(start..ix + 1);
                fence = None;
            }
            continue;
        }
        if indent < 4 {
            if let Some(ch) = ['`', '~'].into_iter().find(|&ch| run(ch) >= 3) {
                fence = Some((ch, run(ch), ix));
                continue;
            }
            if body.starts_with('|') {
                push(ix..ix + 1);
            }
        }
    }
    if let Some((_, _, start)) = fence {
        push(start..count);
    }
    lines
}

#[cfg(test)]
mod display_tests {
    use super::direction_exempt_lines;
    use ::core::prelude::v1::test;
    #[test]
    fn code_blocks_and_tables_keep_one_alignment() {
        let source = "שלום\n```\n# הערה\n```\n| שם | Name |\n|---|---|\nטקסט\n~~~~\nopen";
        assert_eq!(
            direction_exempt_lines(source),
            [1..6, 7..9],
            "adjacent ranges merge"
        );
        assert!(
            direction_exempt_lines("a\n    ```\nb").is_empty(),
            "indented: not a fence"
        );
        assert_eq!(
            direction_exempt_lines("```\nx\n`````\ny"),
            vec![std::ops::Range { start: 0, end: 3 }],
            "longer close fence"
        );
    }
}
