//! Text typed, pasted or composed over a selection is one Undo step (#4259).
use super::typing_cost_tests::{open_note, Note};
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::clipboard::{
    ClipboardReadError, ClipboardReadRequest, ExactClipboardProvider,
};
use std::ops::Range;
use std::sync::Arc;

const NOTE: &str = "Kilo **lima** mike";
#[cfg(target_os = "macos")]
mod keys {
    pub const UNDO: &str = "cmd-z";
    pub const REDO: &str = "cmd-shift-z";
    pub const SELECT_WORD: &str = "alt-shift-left";
    pub const PASTE: &str = "cmd-v";
}
#[cfg(not(target_os = "macos"))]
mod keys {
    pub const UNDO: &str = "ctrl-z";
    pub const REDO: &str = "ctrl-y";
    pub const SELECT_WORD: &str = "ctrl-shift-left";
    pub const PASTE: &str = "ctrl-v";
}
use keys::*;

/// Text of an input method, given to the view that has the focus.
enum Ime {
    Mark(&'static str),
    Commit(&'static str),
    /// macOS Korean: the last character is replaced without a marked range.
    Rewrite(&'static str),
}

impl Note<'_> {
    fn press(&mut self, key: &str) {
        self.visual.simulate_keystrokes(key);
        self.visual.run_until_parked();
    }

    fn type_text(&mut self, text: &str) {
        self.visual.simulate_input(text);
        self.visual.run_until_parked();
    }

    fn selection(&self) -> Range<usize> {
        self.reader.read_with(self.visual, |reader, cx| {
            reader.editing_input().read(cx).selected_range()
        })
    }

    #[track_caller]
    fn expect(&self, text: &str, selection: Range<usize>) {
        assert_eq!((self.text().as_str(), self.selection()), (text, selection));
    }

    /// `NOTE` with ` ноябрь` typed at its end and that word selected.
    fn select_typed_word(&mut self) -> (String, Range<usize>) {
        self.place_caret(NOTE.len());
        self.type_text(" ноябрь");
        self.press(SELECT_WORD);
        let text = format!("{NOTE} ноябрь");
        let selected = NOTE.len() + 1..text.len();
        self.expect(&text, selected.clone());
        (text, selected)
    }

    /// An edit that is not typed, and the caret after it.
    fn edit_from_outside(&mut self, range: Range<usize>, text: &str, caret: usize) {
        let input = self
            .reader
            .read_with(self.visual, |reader, _| reader.editing_input());
        input.update_in(self.visual, |input, window, cx| {
            let edits = [(range, text.to_owned())];
            assert!(input.replace_source_edits(&edits, caret..caret, window, cx));
        });
        self.visual.run_until_parked();
    }

    fn ime(&mut self, live: bool, ime: Ime) {
        fn give<T: EntityInputHandler>(
            view: &mut T,
            ime: Ime,
            window: &mut Window,
            cx: &mut Context<T>,
        ) {
            match ime {
                Ime::Mark(text) => {
                    view.replace_and_mark_text_in_range(None, text, None, window, cx)
                }
                Ime::Commit(text) => view.replace_text_in_range(None, text, window, cx),
                Ime::Rewrite(text) => {
                    let caret = view.selected_text_range(false, window, cx).unwrap();
                    let at = caret.range.end;
                    view.replace_text_in_range(Some(at - 1..at), text, window, cx)
                }
            }
        }
        let (host, input) = self.reader.read_with(self.visual, |reader, _| {
            (reader.editing_live_host(), reader.editing_input())
        });
        self.visual.update(|window, cx| {
            if live {
                host.update(cx, |host, cx| give(host, ime, window, cx));
            } else {
                input.update(cx, |input, cx| give(input, ime, window, cx));
            }
        });
        self.visual.run_until_parked();
    }
}

fn typing(live: bool, cx: &mut TestAppContext) {
    let mut note = open_note(NOTE, live, cx);
    let (before, selected) = note.select_typed_word();
    note.type_text("oscar");
    let after = format!("{NOTE} oscar");
    let end = after.len()..after.len();
    note.expect(&after, end.clone());
    note.press(UNDO);
    note.expect(&before, selected);
    note.press(UNDO);
    assert_eq!(note.text(), NOTE);
    note.press(REDO);
    assert_eq!(note.text(), before);
    note.press(REDO);
    note.expect(&after, end);

    // Moving the caret away and back ends the step.
    note.press("left");
    note.press("right");
    note.type_text("s");
    assert_eq!(note.text(), format!("{after}s"));
    note.press(UNDO);
    assert_eq!(note.text(), after);
}

#[gpui::test]
fn typing_over_a_selection_in_source_is_one_undo_step(cx: &mut TestAppContext) {
    typing(false, cx);
}

#[gpui::test]
fn typing_over_a_selection_in_live_preview_is_one_undo_step(cx: &mut TestAppContext) {
    typing(true, cx);
}

struct Clipboard;

impl ExactClipboardProvider for Clipboard {
    fn read_text_now(&self, _: &App) -> Option<Result<Option<String>, ClipboardReadError>> {
        Some(Ok(Some("папа".into())))
    }
    fn read_text(
        &self,
        _: ClipboardReadRequest,
        _: &App,
    ) -> Task<Result<Option<String>, ClipboardReadError>> {
        Task::ready(Ok(Some("папа".into())))
    }
}

fn pasting(live: bool, cx: &mut TestAppContext) {
    let mut note = open_note(NOTE, live, cx);
    let input = note
        .reader
        .read_with(note.visual, |reader, _| reader.editing_input());
    input.update(note.visual, |input, cx| {
        input.set_exact_clipboard_provider(Some(Arc::new(Clipboard)), cx)
    });
    let (before, selected) = note.select_typed_word();
    note.press(PASTE);
    let pasted = format!("{NOTE} папа");
    assert_eq!(note.text(), pasted);
    // What is typed after a paste is not a part of it.
    note.type_text("ha");
    assert_eq!(note.text(), format!("{pasted}ha"));
    note.press(UNDO);
    assert_eq!(note.text(), pasted);
    note.press(UNDO);
    note.expect(&before, selected);
    note.press(REDO);
    note.expect(&pasted, pasted.len()..pasted.len());
}

#[gpui::test]
fn pasting_over_a_selection_in_source_is_one_undo_step(cx: &mut TestAppContext) {
    pasting(false, cx);
}

#[gpui::test]
fn pasting_over_a_selection_in_live_preview_is_one_undo_step(cx: &mut TestAppContext) {
    pasting(true, cx);
}

fn composing(live: bool, cx: &mut TestAppContext) {
    let mut note = open_note(NOTE, live, cx);
    let (before, selected) = note.select_typed_word();
    for ime in [
        Ime::Mark("n"),
        Ime::Mark("ni"),
        Ime::Mark("你"),
        Ime::Commit("你"),
    ] {
        note.ime(live, ime);
    }
    let after = format!("{NOTE} 你");
    note.expect(&after, after.len()..after.len());
    note.press(UNDO);
    note.expect(&before, selected.clone());
    note.press(REDO);
    note.expect(&after, after.len()..after.len());
    note.press(UNDO);
    note.expect(&before, selected.clone());

    for ime in [
        Ime::Commit("ㅎ"),
        Ime::Rewrite("하"),
        Ime::Rewrite("한"),
        Ime::Commit("ㄱ"),
        Ime::Rewrite("글"),
    ] {
        note.ime(live, ime);
    }
    let after = format!("{NOTE} 한글");
    note.expect(&after, after.len()..after.len());
    note.press(UNDO);
    note.expect(&before, selected);
    note.press(REDO);
    note.expect(&after, after.len()..after.len());
}

/// The first marked text is the selected text itself, so it changes nothing.
fn composing_the_same(live: bool, edit_between: bool, cx: &mut TestAppContext) {
    let mut note = open_note("", live, cx);
    note.type_text("a");
    note.press(SELECT_WORD);
    note.expect("a", 0..1);
    note.ime(live, Ime::Mark("a"));
    let before = if edit_between { "b" } else { "a" };
    if edit_between {
        note.edit_from_outside(0..1, "b", 1);
    }
    // The edit ended the composition, so its next text goes to the caret.
    let after = if edit_between { "bá" } else { "á" };
    note.ime(live, Ime::Mark("á"));
    note.ime(live, Ime::Commit("á"));
    assert_eq!(note.text(), after);
    note.press(UNDO);
    assert_eq!(note.text(), before);
    note.press(REDO);
    assert_eq!(note.text(), after);
    note.press(UNDO);
    note.press(UNDO);
    assert_eq!(note.text(), if edit_between { "a" } else { "" });
}

#[gpui::test]
fn composing_the_selected_letter_in_source_keeps_it_for_undo(cx: &mut TestAppContext) {
    composing_the_same(false, false, cx);
}

#[gpui::test]
fn composing_the_selected_letter_in_live_preview_keeps_it_for_undo(cx: &mut TestAppContext) {
    composing_the_same(true, false, cx);
}

#[gpui::test]
fn an_edit_during_a_composition_in_live_preview_stays_its_own_step(cx: &mut TestAppContext) {
    composing_the_same(true, true, cx);
}

/// `abc` with `b` composed over by `zw`.
fn composed_note(live: bool, cx: &mut TestAppContext) -> Note<'_> {
    let mut note = open_note("abc", live, cx);
    note.place_caret(1);
    note.press("shift-right");
    note.expect("abc", 1..2);
    note.ime(live, Ime::Mark("xy"));
    note.ime(live, Ime::Mark("zw"));
    assert_eq!(note.text(), "azwc");
    note
}

/// An input method that does not know of the Undo still commits its text.
fn undo_while_composing(live: bool, cx: &mut TestAppContext) {
    let mut note = composed_note(live, cx);
    note.press(UNDO);
    note.expect("abc", 1..2);
    note.ime(live, Ime::Commit("Q"));
    assert_eq!(note.text(), "aQc");
    note.press(UNDO);
    note.expect("abc", 1..2);
    note.press(REDO);
    note.expect("aQc", 2..2);
}

#[gpui::test]
fn a_commit_after_undo_in_source_replaces_no_other_text(cx: &mut TestAppContext) {
    undo_while_composing(false, cx);
}

#[gpui::test]
fn a_commit_after_undo_in_live_preview_replaces_no_other_text(cx: &mut TestAppContext) {
    undo_while_composing(true, cx);
}

#[gpui::test]
fn a_commit_after_redo_goes_to_the_caret(cx: &mut TestAppContext) {
    let mut note = composed_note(true, cx);
    note.press(UNDO);
    note.press(REDO);
    note.expect("azwc", 3..3);
    note.ime(true, Ime::Commit("Q"));
    assert_eq!(note.text(), "azwQc");
}

fn outside_edit_while_composing(live: bool, cx: &mut TestAppContext) {
    let mut note = composed_note(live, cx);
    note.edit_from_outside(0..0, "123 ", 7);
    assert_eq!(note.text(), "123 azwc");
    note.ime(live, Ime::Commit("Q"));
    assert_eq!(note.text(), "123 azwQc");
}

#[gpui::test]
fn a_commit_after_an_outside_edit_in_source_goes_to_the_caret(cx: &mut TestAppContext) {
    outside_edit_while_composing(false, cx);
}

#[gpui::test]
fn a_commit_after_an_outside_edit_in_live_preview_goes_to_the_caret(cx: &mut TestAppContext) {
    outside_edit_while_composing(true, cx);
}

#[gpui::test]
fn composing_over_a_selection_in_source_is_one_undo_step(cx: &mut TestAppContext) {
    composing(false, cx);
}

#[gpui::test]
fn composing_over_a_selection_in_live_preview_is_one_undo_step(cx: &mut TestAppContext) {
    composing(true, cx);
}
