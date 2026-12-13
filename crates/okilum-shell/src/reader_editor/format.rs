//! Formatting keys and typed autoformat (#1636). In a Markdown note
//! Cmd/Ctrl+B, Cmd/Ctrl+I, Cmd/Ctrl+Shift+X and Cmd+` (Ctrl+` elsewhere)
//! toggle bold, italic, strikethrough and inline code; Cmd/Ctrl+1…6 set the
//! heading level and Cmd/Ctrl+Alt+0 makes a paragraph (Cmd/Ctrl+0 stays the
//! text zoom reset). Typing `*` `_` `~` `=` or `` ` `` with a selection wraps
//! it; brackets and quotes close themselves (Settings → Editor), `*` `_` and
//! `` ` `` only when that is switched on.
//!
//! A toggle finds the wrapper around the selection or the caret through the
//! same classifier that conceals it in Live Preview, so a hidden `**` is
//! removed like a visible one. Every command and every typed autoformat is
//! one Undo step; Backspace right after a typed autoformat takes back only
//! the autoformat (patch 0088). Keys are matched by key position, so Russian
//! and Hebrew layouts reach them too.

use super::ime_guard::Trigger;
use super::lists::ListEdit;
use super::*;
use gpui_base::input::{TypedEdit, TypedText, TypedTextHook};
use okilum_shell_editor::reader_editor::format::{
    heading,
    pairs::{self, Pairing},
    quote, toggle, Inline,
};
use std::ops::Range;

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

pub(crate) fn bind_keys(cx: &mut App) {
    let keys = Some(KEYS);
    cx.bind_keys([
        KeyBinding::new("secondary-b", ToggleBold, keys),
        KeyBinding::new("secondary-i", ToggleItalic, keys),
        // Letters keep shift on macOS too, so one string fits.
        KeyBinding::new("secondary-shift-x", ToggleStrikethrough, keys),
        // Control on every OS: macOS reserves Shift+Command+Q for logout.
        KeyBinding::new("ctrl-shift-q", ToggleQuote, keys),
        // Cmd+E is Edit / Read (#916): inline code is Cmd+` (Oleg, 24.10).
        // macOS may keep Cmd+` for "Move focus to next window"; Ctrl+`
        // (Typora's key) works there too. The Cmd binding comes later, so
        // it is the one menus and the shortcut sheet show.
        #[cfg(target_os = "macos")]
        KeyBinding::new("ctrl-`", ToggleInlineCode, keys),
        KeyBinding::new("secondary-`", ToggleInlineCode, keys),
        KeyBinding::new("secondary-1", Heading1, keys),
        KeyBinding::new("secondary-2", Heading2, keys),
        KeyBinding::new("secondary-3", Heading3, keys),
        KeyBinding::new("secondary-4", Heading4, keys),
        KeyBinding::new("secondary-5", Heading5, keys),
        KeyBinding::new("secondary-6", Heading6, keys),
        // Cmd/Ctrl+0 resets the text zoom, as in browsers (#1652). Windows
        // takes Ctrl+Shift+T (text): Ctrl+Alt is AltGr there.
        KeyBinding::new(crate::PARAGRAPH_KEY, Paragraph, keys),
    ]);
}

/// The app menu's Format menu; each item is enabled while a note editor
/// has focus.
pub(crate) fn format_menu() -> Menu {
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
            MenuItem::action("Format code", super::code_operations::FormatCode),
            MenuItem::action("Validate code", super::code_operations::ValidateCode),
            MenuItem::action("Repair code…", super::code_operations::RepairCode),
        ],
    }
}

fn typed_text(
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
pub(super) fn typed_hook() -> TypedTextHook {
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

impl Reader {
    /// Run a formatting command on the note editor's text and selection.
    fn format_command(
        &mut self,
        command: impl FnOnce(&str, Range<usize>) -> Option<ListEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing changes the text under a composition.
        if !self.ime_allows(Trigger::Text, cx) {
            return;
        }
        let Some(input) = self.list_input(window, cx) else {
            return;
        };
        let (text, selection) = {
            let state = input.read(cx);
            (state.value(), state.selected_range())
        };
        if let Some(edit) = command(&text, selection) {
            self.apply_list_edit(&input, edit, window, cx);
        }
    }

    fn format_inline(&mut self, kind: Inline, window: &mut Window, cx: &mut Context<Self>) {
        self.format_command(|text, selection| toggle(text, selection, kind), window, cx);
    }

    fn format_heading(&mut self, level: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.format_command(
            |text, selection| heading(text, selection, level),
            window,
            cx,
        );
    }

    /// The formatting keys and menu items on the note editor's column.
    pub(super) fn format_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .on_action(cx.listener(|this, _: &ToggleBold, window, cx| {
                this.format_inline(Inline::Bold, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleItalic, window, cx| {
                this.format_inline(Inline::Italic, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleStrikethrough, window, cx| {
                this.format_inline(Inline::Strike, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleInlineCode, window, cx| {
                this.format_inline(Inline::Code, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleQuote, window, cx| {
                this.format_command(quote, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Heading1, window, cx| this.format_heading(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading2, window, cx| this.format_heading(2, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading3, window, cx| this.format_heading(3, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading4, window, cx| this.format_heading(4, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading5, window, cx| this.format_heading(5, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading6, window, cx| this.format_heading(6, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Paragraph, window, cx| this.format_heading(0, window, cx)),
            )
    }
}

/// The keys in a real note editor, in source and in Live Preview: one Undo
/// step each, Russian and Hebrew layouts, the IME guard.
#[cfg(test)]
mod key_tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{Keystroke, Modifiers};
    use gpui_component::input::{Redo, Undo};
    use std::time::Duration;

    struct Note {
        reader: Entity<Reader>,
        input: Entity<EditorState>,
        _directory: tempfile::TempDir,
    }

    fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            crate::bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(directory.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        (
            Note {
                reader,
                input,
                _directory: directory,
            },
            visual,
        )
    }

    fn set(note: &Note, visual: &mut VisualTestContext, text: &str) {
        let (text, selection) = if text.contains(['|', '[']) {
            tests_marked(text)
        } else {
            (text.to_string(), text.len()..text.len())
        };
        note.input
            .update_in(visual, |i, window, cx| i.set_value(text, window, cx));
        select(note, visual, selection);
    }

    fn select(note: &Note, visual: &mut VisualTestContext, selection: Range<usize>) {
        note.input
            .update(visual, |i, cx| i.set_selected_range(selection, cx));
        visual.run_until_parked();
    }

    fn tests_marked(text: &str) -> (String, Range<usize>) {
        if let Some(at) = text.find('|') {
            return (text.replacen('|', "", 1), at..at);
        }
        let start = text.find('[').unwrap();
        let end = text.find(']').unwrap() - 1;
        (text.replacen('[', "", 1).replacen(']', "", 1), start..end)
    }

    fn shown(note: &Note, visual: &mut VisualTestContext) -> String {
        note.input.read_with(visual, |i, _| {
            let mut text = i.value().to_string();
            let range = i.selected_range();
            if range.is_empty() {
                text.insert(range.start, '|');
            } else {
                text.insert(range.end, ']');
                text.insert(range.start, '[');
            }
            text
        })
    }

    fn keys(visual: &mut VisualTestContext, keys: &str) {
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
    }

    /// A key as the platform reports it on another layout: the key by its
    /// position (Latin), the character the layout would type.
    fn layout_key(visual: &mut VisualTestContext, modifiers: Modifiers, key: &str, typed: &str) {
        let keystroke = Keystroke {
            modifiers,
            key: key.into(),
            key_char: Some(typed.into()),
        };
        visual.update(|window, cx| {
            window.dispatch_keystroke(keystroke, cx);
        });
        visual.run_until_parked();
    }

    fn undo(visual: &mut VisualTestContext) {
        visual.dispatch_action(Undo);
        visual.run_until_parked();
    }

    fn redo(visual: &mut VisualTestContext) {
        visual.dispatch_action(Redo);
        visual.run_until_parked();
    }

    fn quote_editor_flow(cx: &mut TestAppContext, menu: bool) {
        let (note, visual) = open(cx);
        let path = note._directory.path().join("vault/note.md");
        let original = std::fs::read(&path).unwrap();
        for live in [false, true] {
            note.reader.update_in(visual, |reader, window, cx| {
                reader.set_live_preview(live, window, cx);
            });
            set(&note, visual, "[שלום α\nмир]\nuntouched");
            let fire = |visual: &mut VisualTestContext| {
                if menu {
                    let action = format_menu()
                        .items
                        .into_iter()
                        .find_map(|item| match item {
                            MenuItem::Action { name, action, .. } if name == "Quote" => {
                                Some(action)
                            }
                            _ => None,
                        })
                        .expect("Format → Quote must be present");
                    visual.update(|window, cx| window.dispatch_action(action, cx));
                    visual.run_until_parked();
                } else {
                    keys(visual, "ctrl-shift-q");
                }
            };
            fire(visual);
            assert_eq!(shown(&note, visual), "> [שלום α\n> мир]\nuntouched");
            fire(visual);
            assert_eq!(shown(&note, visual), "[שלום α\nмир]\nuntouched");
            undo(visual);
            assert_eq!(shown(&note, visual), "> [שלום α\n> мир]\nuntouched");
            undo(visual);
            assert_eq!(shown(&note, visual), "[שלום α\nмир]\nuntouched");
            redo(visual);
            assert_eq!(shown(&note, visual), "> [שלום α\n> мир]\nuntouched");
            set(&note, visual, "one\ntw|o\nthree");
            fire(visual);
            assert_eq!(shown(&note, visual), "one\n> tw|o\nthree");
            assert_eq!(
                std::fs::read(&path).unwrap(),
                original,
                "no implicit disk save"
            );
        }
    }

    #[gpui::test]
    fn quote_2625_keyboard_source_live_toggle_and_undo(cx: &mut TestAppContext) {
        quote_editor_flow(cx, false);
    }

    #[gpui::test]
    fn quote_2625_menu_source_live_toggle_and_undo(cx: &mut TestAppContext) {
        quote_editor_flow(cx, true);
    }

    #[gpui::test]
    fn each_toggle_key_wraps_and_unwraps_in_one_undo_step(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for (key, mark) in [
            ("secondary-b", "**"),
            ("secondary-i", "*"),
            ("secondary-shift-x", "~~"),
            ("secondary-`", "`"),
        ] {
            set(&note, visual, "a [word] b");
            keys(visual, key);
            let wrapped = format!("a {mark}[word]{mark} b");
            assert_eq!(shown(&note, visual), wrapped, "{key} wraps");
            keys(visual, key);
            assert_eq!(shown(&note, visual), "a [word] b", "{key} unwraps");
            undo(visual);
            assert_eq!(shown(&note, visual), wrapped, "{key}: one step");
            undo(visual);
            assert_eq!(shown(&note, visual), "a [word] b", "{key}: one step");
            redo(visual);
            assert_eq!(shown(&note, visual), wrapped);
        }
        // The word under the caret, then the caret inside the wrapper.
        set(&note, visual, "a wo|rd b");
        keys(visual, "secondary-b");
        assert_eq!(shown(&note, visual), "a **wo|rd** b");
        keys(visual, "secondary-b");
        assert_eq!(shown(&note, visual), "a wo|rd b");
        // Code blocks keep their text.
        set(&note, visual, "```\n[x]\n```");
        keys(visual, "secondary-b");
        assert_eq!(shown(&note, visual), "```\n[x]\n```");
    }

    #[gpui::test]
    fn heading_keys_set_the_level_and_alt_zero_makes_a_paragraph(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "Title|\n\nbody");
        keys(visual, "secondary-2");
        assert_eq!(shown(&note, visual), "## Title|\n\nbody");
        keys(visual, "secondary-1");
        assert_eq!(shown(&note, visual), "# Title|\n\nbody");
        keys(visual, "secondary-6");
        assert_eq!(shown(&note, visual), "###### Title|\n\nbody");
        keys(visual, crate::PARAGRAPH_KEY);
        assert_eq!(shown(&note, visual), "Title|\n\nbody");
        undo(visual);
        assert_eq!(shown(&note, visual), "###### Title|\n\nbody", "one step");
        // Cmd/Ctrl+0 stays the text zoom reset (#1652): the text stays.
        keys(visual, "secondary-0");
        assert_eq!(shown(&note, visual), "###### Title|\n\nbody");
    }

    /// Russian and Hebrew layouts reach the keys by position: the platform
    /// reports the Latin key and the layout's character beside it.
    #[gpui::test]
    fn russian_and_hebrew_layouts_reach_the_formatting_keys(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        let secondary = Modifiers::secondary_key();
        set(&note, visual, "мир [слово] мир");
        layout_key(visual, secondary, "b", "и");
        assert_eq!(shown(&note, visual), "мир **[слово]** мир", "Russian Б");
        layout_key(visual, secondary, "b", "נ");
        assert_eq!(shown(&note, visual), "мир [слово] мир", "Hebrew נ");
        layout_key(visual, secondary, "i", "ш");
        assert_eq!(shown(&note, visual), "мир *[слово]* мир", "Russian Ш");
        undo(visual);
        let shift_secondary = Modifiers {
            shift: true,
            ..secondary
        };
        layout_key(visual, shift_secondary, "x", "Ч");
        assert_eq!(shown(&note, visual), "мир ~~[слово]~~ мир", "Russian Ч");
        undo(visual);
        layout_key(visual, secondary, "`", "ё");
        assert_eq!(shown(&note, visual), "мир `[слово]` мир", "Russian Ё");
        undo(visual);
        layout_key(visual, secondary, "1", "1");
        assert_eq!(shown(&note, visual), "# мир [слово] мир");
        undo(visual);
        // Shift+8 types `*` on the Russian layout too: it wraps.
        layout_key(visual, Modifiers::shift(), "8", "*");
        assert_eq!(shown(&note, visual), "мир *[слово]* мир");
        // A letter of the layout is plain typing.
        set(&note, visual, "|");
        layout_key(visual, Modifiers::default(), "b", "и");
        assert_eq!(shown(&note, visual), "и|");
    }

    /// In Live Preview the `**` of a bold word are hidden; the toggle finds
    /// them and the selection stays on the word.
    #[gpui::test]
    fn concealed_bold_toggles_off_and_keeps_the_selection(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        set(&note, visual, "a **bold** b\n\nother|");
        visual.run_until_parked();
        let concealed = note.reader.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .concealed_text()
        });
        let concealed = concealed.expect("Live Preview classified the note");
        assert!(
            concealed.contains("a bold b") && !concealed.contains("**"),
            "positive control: the marks are concealed: {concealed:?}"
        );
        // What a double-click on the shown word selects: the word alone.
        select(&note, visual, 4..8);
        keys(visual, "secondary-b");
        assert_eq!(shown(&note, visual), "a [bold] b\n\nother");
        undo(visual);
        assert_eq!(shown(&note, visual), "a **[bold]** b\n\nother");
        // The caret alone in the hidden-marked word.
        select(&note, visual, 6..6);
        keys(visual, "secondary-b");
        assert_eq!(shown(&note, visual), "a bo|ld b\n\nother");
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
    }

    #[gpui::test]
    fn code_fences_close_by_default_and_undo_keeps_the_typed_opener(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for live in [false, true] {
            note.reader.update_in(visual, |reader, window, cx| {
                if reader.pane.editing.as_ref().unwrap().live_preview.enabled != live {
                    reader.toggle_live_preview(window, cx);
                }
            });
            for (prefix, continued) in [
                ("", ""),
                ("- ", "  "),
                ("> ", "> "),
                ("- > ", "  > "),
                ("- [ ] Task\n  ", "  "),
                ("> - [x] Task\n>   ", ">   "),
            ] {
                set(&note, visual, &format!("{prefix}|"));
                for _ in 0..3 {
                    visual.simulate_input("`");
                }
                visual.run_until_parked();
                assert_eq!(
                    shown(&note, visual),
                    format!("{prefix}```|\n{continued}```")
                );
                undo(visual);
                assert_eq!(shown(&note, visual), format!("{prefix}```|"));
                visual.dispatch_action(Redo);
                visual.run_until_parked();
                keys(visual, "enter");
                assert_eq!(
                    shown(&note, visual),
                    format!("{prefix}```\n{continued}|\n{continued}```")
                );
            }
        }
    }

    #[gpui::test]
    fn same_line_task_fence_marks_stay_literal_without_rewriting_the_file(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        let path = note._directory.path().join("vault/note.md");
        let original_bytes = std::fs::read(&path).unwrap();
        let original_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        for live in [false, true] {
            note.reader.update_in(visual, |reader, window, cx| {
                if reader.pane.editing.as_ref().unwrap().live_preview.enabled != live {
                    reader.toggle_live_preview(window, cx);
                }
            });
            for prefix in ["- [ ] ", "> - [x] ", "- [ ] > "] {
                set(&note, visual, &format!("{prefix}|"));
                for _ in 0..3 {
                    visual.simulate_input("`");
                }
                visual.run_until_parked();
                assert_eq!(shown(&note, visual), format!("{prefix}```|"));
                assert_eq!(std::fs::read(&path).unwrap(), original_bytes);
                assert_eq!(
                    std::fs::metadata(&path).unwrap().modified().unwrap(),
                    original_modified
                );
            }
        }
    }

    #[gpui::test]
    fn disabling_fence_assistance_leaves_literal_typing(cx: &mut TestAppContext) {
        let state = tempfile::tempdir().unwrap();
        cx.update(|cx| reader_ui_state::install(state.path(), cx));
        let (note, visual) = open(cx);
        visual.update(|_, cx| reader_ui_state::set_close_code_fences(false, cx));
        set(&note, visual, "|");
        for _ in 0..3 {
            visual.simulate_input("`");
        }
        visual.run_until_parked();
        assert_eq!(shown(&note, visual), "```|");
    }

    /// A typed autoformat is its own Undo step, and Backspace right after it
    /// takes back only the autoformat.
    #[gpui::test]
    fn backspace_right_after_a_typed_autoformat_takes_back_only_it(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "a [word] b");
        visual.simulate_input("*");
        assert_eq!(shown(&note, visual), "a *[word]* b", "typing wraps");
        keys(visual, "backspace");
        assert_eq!(shown(&note, visual), "a [word] b", "Backspace unwraps");

        set(&note, visual, "x |");
        visual.simulate_input("(");
        assert_eq!(shown(&note, visual), "x (|)", "the pair closes");
        keys(visual, "backspace");
        assert_eq!(shown(&note, visual), "x (|", "the typed ( stays");
        keys(visual, "backspace");
        assert_eq!(shown(&note, visual), "x |", "then a plain delete");

        set(&note, visual, "x |");
        visual.simulate_input("(");
        undo(visual);
        assert_eq!(shown(&note, visual), "x (|", "Undo takes the closer");
        undo(visual);
        assert_eq!(shown(&note, visual), "x |");

        // Typing through a pair gives the typed text.
        set(&note, visual, "|");
        visual.simulate_input("see [link](url) \"q\"");
        assert_eq!(shown(&note, visual), "see [link](url) \"q\"|");

        // Not right after: the caret moved on, Backspace is plain.
        set(&note, visual, "x |");
        visual.simulate_input("(");
        select(&note, visual, 4..4);
        keys(visual, "backspace");
        assert_eq!(shown(&note, visual), "x (|");
    }

    /// While an input method composes no key formats; for the settle after
    /// a commit typed autoformat waits too.
    #[gpui::test]
    fn no_formatting_during_a_composition_or_its_settle(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "ab|");
        note.input.update_in(visual, |i, window, cx| {
            i.replace_and_mark_text_in_range(None, "か", None, window, cx)
        });
        visual.run_until_parked();
        keys(visual, "secondary-b");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert!(!text.contains("**"), "no toggle on preedit: {text:?}");
        note.input.update_in(visual, |i, window, cx| {
            let marked = i.marked_text_range(window, cx);
            i.replace_text_in_range(marked, "漢", window, cx)
        });
        visual.run_until_parked();
        visual.simulate_input(" (");
        assert_eq!(shown(&note, visual), "ab漢 (|", "no pair in the settle");
        visual
            .executor()
            .advance_clock(super::super::ime_guard::IME_SETTLE + Duration::from_millis(100));
        visual.run_until_parked();
        visual.simulate_input(" (");
        assert_eq!(shown(&note, visual), "ab漢 ( (|)", "after the settle");
    }
}
