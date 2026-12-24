//! Formatting keys in Source and Live Preview, keyboard layouts and IME protection.
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use gpui_component::input::{Redo, Undo};
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use okilum_shell::reader_file_viewer_fixture::install_ui_state;
use okilum_shell_kit::reader_ui_state;
use okilum_shell_text::reader_editor_format::format_menu;
use std::ops::Range;
use std::time::Duration;

struct Note {
    reader: EditorReader,
    input: Entity<EditorState>,
    _directory: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "\n").unwrap();
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("note.md")),
            index_dir: Some(directory.path().join("index")),
            session_directory: Some(directory.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |r| r.input());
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
        note.reader.update_in(visual, |reader, window| {
            reader.set_live_preview(live, window);
        });
        set(&note, visual, "[שלום α\nмир]\nuntouched");
        let fire = |visual: &mut VisualTestContext| {
            if menu {
                let action = format_menu()
                    .items
                    .into_iter()
                    .find_map(|item| match item {
                        MenuItem::Action { name, action, .. } if name == "Quote" => Some(action),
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
    keys(visual, okilum_shell_kit::reader_actions::PARAGRAPH_KEY);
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
    let secondary = visual.update(|_, cx| Modifiers::secondary_key(cx));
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
        .update_in(visual, |r, window| r.set_live_preview(true, window));
    visual.run_until_parked();
    set(&note, visual, "a **bold** b\n\nother|");
    visual.run_until_parked();
    let concealed = note.reader.read_with(visual, |r| r.concealed_text());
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
    assert!(note.reader.read_with(visual, |r| r.live_enabled()));
}

#[gpui::test]
fn code_fences_close_by_default_and_undo_keeps_the_typed_opener(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for live in [false, true] {
        note.reader.update_in(visual, |reader, window| {
            if reader.view().live_enabled() != live {
                reader.toggle_live_preview(window);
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
        note.reader.update_in(visual, |reader, window| {
            if reader.view().live_enabled() != live {
                reader.toggle_live_preview(window);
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
    cx.update(|cx| install_ui_state(state.path(), cx));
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
    visual.executor().advance_clock(
        okilum_shell::reader_editor_code_comforts_fixture::IME_SETTLE + Duration::from_millis(100),
    );
    visual.run_until_parked();
    visual.simulate_input(" (");
    assert_eq!(shown(&note, visual), "ab漢 ( (|)", "after the settle");
}
