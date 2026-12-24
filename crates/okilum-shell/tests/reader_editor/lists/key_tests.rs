//! The keys in a real note editor: the capture on the editor column, the
//! input's own handling around it, and Undo.
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use gpui_component::input::{Redo, Undo};
use okilum_shell::reader_editor_live_preview_fixture::{
    bind_keys, ime_settle, test_init, LivePreviewReader, Opts,
};
use std::ops::Range;
use std::time::Duration;

struct Note {
    reader: LivePreviewReader,
    input: Entity<EditorState>,
}

fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let directory = crate::reader_temp::directory(cx);
    let root = directory.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "\n").unwrap();
    let (reader, visual) = LivePreviewReader::open(
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("note.md")),
            index_dir: Some(directory.join("index")),
            session_directory: Some(directory.join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    (Note { reader, input }, visual)
}

/// Replace the note with `text` (no history) and put the caret at `|` or
/// the selection at `[` … `]`.
fn set(note: &Note, visual: &mut VisualTestContext, text: &str) {
    let (text, selection) = if text.contains(['|', '[']) {
        tests_marked(text)
    } else {
        (text.to_string(), text.len()..text.len())
    };
    note.input
        .update_in(visual, |i, window, cx| i.set_value(text, window, cx));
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

/// The note with its caret marked, as `set` takes it.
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

fn undo(visual: &mut VisualTestContext) {
    visual.dispatch_action(Undo);
    visual.run_until_parked();
}

fn redo(visual: &mut VisualTestContext) {
    visual.dispatch_action(Redo);
    visual.run_until_parked();
}

/// Each prefix continues; one Undo takes the continuation back and
/// leaves what was typed, Redo brings it again.
#[gpui::test]
fn every_prefix_continues_and_one_undo_takes_it_back(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for (prefix, next) in [
        ("- ", "- "),
        ("* ", "* "),
        ("+ ", "+ "),
        ("1. ", "2. "),
        ("1) ", "2) "),
        ("> ", "> "),
        ("- [x] ", "- [ ] "),
        ("  - ", "  - "),
    ] {
        set(&note, visual, "");
        visual.simulate_input(&format!("{prefix}item"));
        visual.run_until_parked();
        keys(visual, "enter");
        assert_eq!(
            shown(&note, visual),
            format!("{prefix}item\n{next}|"),
            "{prefix:?} continues"
        );
        undo(visual);
        assert_eq!(
            shown(&note, visual),
            format!("{prefix}item|"),
            "{prefix:?}: one Undo keeps the typing"
        );
        redo(visual);
        assert_eq!(shown(&note, visual), format!("{prefix}item\n{next}|"));
    }
    // Not a list, or a list inside a fence: the input's own Enter.
    set(&note, visual, "text|");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "text\n|");
    set(&note, visual, "```\n- a|");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "```\n- a\n|", "no list in code");
}

#[gpui::test]
fn typing_after_a_continuation_is_its_own_undo_step(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "");
    visual.simulate_input("- a");
    keys(visual, "enter");
    visual.simulate_input("b");
    visual.run_until_parked();
    assert_eq!(shown(&note, visual), "- a\n- b|");
    undo(visual);
    assert_eq!(shown(&note, visual), "- a\n- |");
    undo(visual);
    assert_eq!(shown(&note, visual), "- a|");
}

/// The continuation and the renumbering below it are one Undo step.
#[gpui::test]
fn renumbering_is_part_of_the_same_undo_step(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "1. a|\n2. b\n3. c");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "1. a\n2. |\n3. b\n4. c");
    undo(visual);
    assert_eq!(shown(&note, visual), "1. a|\n2. b\n3. c");
    redo(visual);
    assert_eq!(shown(&note, visual), "1. a\n2. |\n3. b\n4. c");
}

#[gpui::test]
fn enter_on_an_empty_item_outdents_then_leaves_the_list(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "- a\n  - b\n  - |");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "- a\n  - b\n- |", "outdent");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "- a\n  - b\n|", "out of the list");
    undo(visual);
    assert_eq!(shown(&note, visual), "- a\n  - b\n- |");
    set(&note, visual, "> quote\n> |");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "> quote\n|");
}

#[gpui::test]
fn shift_enter_breaks_the_line_without_a_marker(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "- [ ] a|");
    keys(visual, "shift-enter");
    assert_eq!(shown(&note, visual), "- [ ] a\n      |");
    undo(visual);
    assert_eq!(shown(&note, visual), "- [ ] a|");
}

#[gpui::test]
fn tab_and_shift_tab_work_from_anywhere_and_on_a_selection(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "1. a\n2. b|c\n3. d");
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "1. a\n   1. b|c\n2. d");
    keys(visual, "shift-tab");
    assert_eq!(shown(&note, visual), "1. a\n2. b|c\n3. d");
    undo(visual);
    assert_eq!(shown(&note, visual), "1. a\n   1. b|c\n2. d", "one step");
    undo(visual);
    assert_eq!(shown(&note, visual), "1. a\n2. b|c\n3. d", "one step");

    set(&note, visual, "- a\n[- b\n- c]\n- d");
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "- a\n[  - b\n  - c]\n- d");
    keys(visual, "shift-tab");
    assert_eq!(shown(&note, visual), "- a\n[- b\n- c]\n- d");
    undo(visual);
    undo(visual);
    assert_eq!(shown(&note, visual), "- a\n[- b\n- c]\n- d");

    // Plain text keeps the input's Tab.
    set(&note, visual, "ab|");
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "ab  |");
}

#[gpui::test]
fn backspace_right_after_a_continuation_takes_back_only_the_marker(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "1. a|\n2. b");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "1. a\n2. |\n3. b");
    keys(visual, "backspace");
    assert_eq!(shown(&note, visual), "1. a\n   |\n2. b", "the line stays");
    keys(visual, "backspace");
    assert_eq!(
        shown(&note, visual),
        "1. a\n  |\n2. b",
        "then a plain delete"
    );

    // Not right after: the caret moved away and the text changed.
    set(&note, visual, "- a|");
    keys(visual, "enter");
    visual.simulate_input("x");
    keys(visual, "backspace");
    keys(visual, "backspace");
    assert_eq!(shown(&note, visual), "- a\n-|");
}

/// Live Preview edits the same source through the same keys: the list
/// commands run there too, each one Undo step.
#[gpui::test]
fn lists_continue_and_indent_in_live_preview(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    note.reader
        .update_in(visual, |r, window| r.set_live_preview(true, window));
    visual.run_until_parked();
    assert!(note
        .reader
        .read_with(visual, |r, _| r.live_preview_enabled()));
    set(&note, visual, "- [x] a|");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "- [x] a\n- [ ] |");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "- [x] a\n|", "out of the list");
    undo(visual);
    assert_eq!(shown(&note, visual), "- [x] a\n- [ ] |");
    undo(visual);
    assert_eq!(shown(&note, visual), "- [x] a|");

    set(&note, visual, "1. a\n2. b|c");
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "1. a\n   1. b|c");
    undo(visual);
    assert_eq!(shown(&note, visual), "1. a\n2. b|c");
    assert!(note
        .reader
        .read_with(visual, |r, _| r.live_preview_enabled()));
}

fn compose(note: &Note, visual: &mut VisualTestContext, text: &str) {
    note.input.update_in(visual, |i, window, cx| {
        i.replace_and_mark_text_in_range(None, text, None, window, cx)
    });
    visual.run_until_parked();
}

/// While an input method composes nothing runs: no continuation, no list
/// indent. The Enter that commits the composition continues no list;
/// after the settle Enter continues again (positive control).
#[gpui::test]
fn no_list_command_runs_during_a_composition(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "- a|");
    compose(&note, visual, "か");
    keys(visual, "enter");
    let text = note.input.read_with(visual, |i, _| i.value().to_string());
    assert!(
        !text.contains("\n- "),
        "no continuation on preedit: {text:?}"
    );

    set(&note, visual, "- a\n- b|");
    compose(&note, visual, "か");
    keys(visual, "tab");
    let text = note.input.read_with(visual, |i, _| i.value().to_string());
    assert!(
        text.starts_with("- a\n- b"),
        "no list indent on preedit: {text:?}"
    );

    set(&note, visual, "- a|");
    compose(&note, visual, "か");
    note.input.update_in(visual, |i, window, cx| {
        let marked = i.marked_text_range(window, cx);
        i.replace_text_in_range(marked, "漢", window, cx)
    });
    visual.run_until_parked();
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "- a漢\n|", "the committing Enter");
    visual
        .executor()
        .advance_clock(ime_settle() + Duration::from_millis(100));
    visual.run_until_parked();
    note.input
        .update(visual, |i, cx| i.set_selected_range(6..6, cx));
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "- a漢\n- |\n", "after the settle");
}
