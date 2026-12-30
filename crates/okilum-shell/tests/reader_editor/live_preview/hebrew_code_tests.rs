//! #4417: every character of code with Hebrew letters is drawn in its own
//! place, in inline code and in code blocks, in Read and in Live Preview. As in
//! `hebrew_ligature_tests`, what is checked is the ink of the shaped glyphs.
use super::hebrew_ligature_tests::{recording_context, unreadable, Shaped, TOWER, WORDS};
use super::tests::viewport;
use super::typing_cost_tests::{open_note, Note};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_live_preview_fixture as harness;
use okilum_shell::reader_read_menu_fixture::ReadMenuReader;
use std::ops::Range;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Read,
    /// The code is drawn as in Read.
    Live,
    /// The caret is in the code, which shows its marks.
    LiveOpen,
}

/// The theme names the code font.
fn themed(visual: &mut VisualTestContext) {
    visual.update(|window, cx| {
        okilum_shell_kit::brand::apply_theme(cx);
        window.refresh();
    });
    settle(visual);
}

pub(super) fn settle(visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

/// The lines of code shaped while `body` was drawn between two Latin lines.
fn shaped(body: &str, mode: Mode) -> Vec<Shaped> {
    let mut lines = Vec::new();
    match mode {
        Mode::Read => with_read(body, |_, recorded| lines = code(recorded)),
        Mode::Live => with_live(body, |_, _, recorded| lines = code(recorded)),
        Mode::LiveOpen => with_live(body, |note, text, recorded| {
            note.place_caret(text.find(TOWER).unwrap());
            settle(note.visual);
            // A new letter, as an unchanged line is not shaped again.
            recorded.lock().unwrap().clear();
            note.visual.simulate_input(LETTER);
            settle(note.visual);
            lines = code(recorded);
        }),
    }
    lines
}

const LETTER: &str = "\u{5d0}";

pub(super) fn code(recorded: &Recorded) -> Vec<Shaped> {
    let mut lines = recorded.lock().unwrap().clone();
    lines.retain(|line| line.code);
    lines
}

pub(super) type Recorded = Arc<Mutex<Vec<Shaped>>>;

fn page(body: &str) -> String {
    format!("First words\n\n{body}\n\nLast words\n")
}

pub(super) fn with_live(body: &str, check: impl FnOnce(&mut Note, &str, &Recorded)) {
    let (mut cx, recorded) = recording_context();
    let text = page(body);
    {
        let mut note = open_note(&text, true, &mut cx);
        themed(note.visual);
        note.place_caret(text.len() - 2);
        settle(note.visual);
        check(&mut note, &text, &recorded);
    }
    cx.executor().forbid_parking();
    cx.quit();
}

pub(super) struct Read<'a> {
    pub reader: ReadMenuReader,
    pub visual: &'a mut VisualTestContext,
}

pub(super) fn with_read(body: &str, check: impl FnOnce(&mut Read, &Recorded)) {
    let (mut cx, recorded) = recording_context();
    {
        let files = tempfile::tempdir().unwrap();
        let vault = files.path().join("notes");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("Note.md"), page(body)).unwrap();
        cx.update(|cx| {
            harness::test_init(cx);
            harness::bind_keys(cx);
            harness::install_ui_state(&files.path().join("state"), cx);
            harness::set_test_session_directory(files.path().join("history"), cx);
            cx.set_reduce_motion(true);
        });
        let (reader, visual) = ReadMenuReader::open(
            vault,
            "Note.md",
            files.path().join("state"),
            files.path().join("index"),
            &mut cx,
        );
        visual.simulate_resize(size(px(1366.), px(900.)));
        themed(visual);
        check(&mut Read { reader, visual }, &recorded);
    }
    cx.executor().forbid_parking();
    cx.quit();
}

/// Every line of `expected` is drawn in the code font, and nothing in it is
/// covered wherever it was shaped, to measure or to draw it.
fn check_readable(lines: &[Shaped], expected: &[String], mode: Mode) {
    let mut faults = Vec::new();
    for text in expected {
        faults.extend(all_of(lines, text).into_iter().filter_map(unreadable));
    }
    assert!(faults.is_empty(), "{mode:?}: {faults:#?}");
}

fn all_of<'a>(lines: &'a [Shaped], text: &str) -> Vec<&'a Shaped> {
    let found: Vec<_> = lines
        .iter()
        .filter(|line| line.text.trim_end() == text)
        .collect();
    let near: Vec<_> = lines.iter().map(|line| &line.text).collect();
    assert!(
        !found.is_empty(),
        "{text:?} is shaped as one line: {near:?}"
    );
    found
}

fn code_lines() -> Vec<String> {
    vec![
        format!("{TOWER}** {WORDS}// {TOWER}"),
        format!("let a = \"{TOWER}**\"; // {TOWER} ** {TOWER}"),
        format!("{TOWER}->b != {TOWER}"),
    ]
}

/// The line as `shaped` leaves it.
fn as_drawn(line: &str, mode: Mode) -> String {
    match mode {
        Mode::LiveOpen => line.replacen(TOWER, &format!("{LETTER}{TOWER}"), 1),
        _ => line.to_owned(),
    }
}

fn inline_code_is_readable(mode: Mode) {
    for code in code_lines() {
        let lines = shaped(&format!("{WORDS}`{code}` {WORDS}"), mode);
        check_readable(&lines, &[as_drawn(&code, mode)], mode);
    }
}

#[test]
fn inline_code_with_hebrew_is_readable_in_read() {
    inline_code_is_readable(Mode::Read);
}

#[test]
fn inline_code_with_hebrew_is_readable_in_live_preview() {
    inline_code_is_readable(Mode::Live);
}

#[test]
fn open_inline_code_with_hebrew_is_readable_in_live_preview() {
    inline_code_is_readable(Mode::LiveOpen);
}

/// A block with syntax colors, which cut a line into runs, and one without.
fn code_blocks_are_readable(mode: Mode) {
    for language in ["", "rust"] {
        // The line with the caret comes first.
        for first in 0..code_lines().len() {
            let mut code = code_lines();
            code.rotate_left(first);
            let block = format!("```{language}\n{}\n```", code.join("\n"));
            let drawn = [as_drawn(&code[0], mode)];
            check_readable(&shaped(&block, mode), &drawn, mode);
        }
    }
}

#[test]
fn code_blocks_with_hebrew_are_readable_in_read() {
    code_blocks_are_readable(Mode::Read);
}

#[test]
fn code_blocks_with_hebrew_are_readable_in_live_preview() {
    code_blocks_are_readable(Mode::Live);
}

#[test]
fn open_code_blocks_with_hebrew_are_readable_in_live_preview() {
    code_blocks_are_readable(Mode::LiveOpen);
}

/// Inline code on two rows, the second one with no Hebrew letter: the rows and
/// what measured them agree, so a mark has ink in all of them or in none.
#[test]
fn inline_code_on_two_rows_is_readable() {
    let code = format!("{}** {}", WORDS.repeat(4), "a != b // c ".repeat(6));
    let code = code.trim_end();
    for mode in [Mode::Read, Mode::Live] {
        let lines = shaped(&format!("{WORDS}`{code}` {WORDS}"), mode);
        let parts: Vec<_> = lines
            .iter()
            .filter(|line| line.text.contains("**") || line.text.contains("!="))
            .filter(|line| code.contains(line.text.trim_end()))
            .collect();
        assert!(
            parts.iter().any(|line| line.text.is_ascii()),
            "{mode:?}: a part of the code is Latin only: {parts:#?}"
        );
        let faults: Vec<_> = parts.iter().filter_map(|line| unreadable(line)).collect();
        assert!(faults.is_empty(), "{mode:?}: {faults:#?}");
    }
}

/// Control: Latin code keeps its ligatures, also in a line beside a Hebrew one.
#[test]
fn latin_code_keeps_its_ligatures() {
    let line = "a != b // c";
    let body = format!("`{line}`\n\n```\n{line} d\n{TOWER}** a\n```\n\n```\n{line} e\n```");
    for mode in [Mode::Read, Mode::Live] {
        let lines = shaped(&body, mode);
        for text in [line.to_owned(), format!("{line} d"), format!("{line} e")] {
            for line in all_of(&lines, &text) {
                let fault = unreadable(line);
                let fault = fault.unwrap_or_else(|| panic!("{mode:?}: {text:?}: no ligature"));
                assert!(fault.contains("has no ink"), "{mode:?}: {fault}");
            }
        }
    }
}

/// Where the cells of `range` are in the row.
pub(super) fn span(row: &Shaped, range: &Range<usize>) -> Range<f32> {
    let mut span = f32::MAX..f32::MIN;
    for (ix, glyph) in row.glyphs.iter().enumerate() {
        if range.contains(&glyph.index) {
            let end = row.glyphs.get(ix + 1).map_or(row.width, |next| next.left);
            span = span.start.min(glyph.left)..span.end.max(end);
        }
    }
    span
}

fn last_shaped(recorded: &Recorded, text: &str) -> Shaped {
    (*all_of(&code(recorded), text).last().unwrap()).clone()
}

impl Read<'_> {
    fn quads(&mut self) -> Vec<Bounds<Pixels>> {
        self.visual.update(|window, _| {
            let scale = window.scale_factor();
            let quads = window.painted_quads().into_iter();
            quads
                .map(|quad| quad.bounds.map(|value| px(value.0 / scale)))
                .collect()
        })
    }

    /// What find paints over `text` in the block `ix` of the note.
    pub fn found(&mut self, ix: usize, text: &str) -> Bounds<Pixels> {
        self.visual
            .simulate_click(point(px(700.), px(860.)), Modifiers::default());
        settle(self.visual);
        let before = self.quads();
        self.visual.simulate_keystrokes("ctrl-f");
        settle(self.visual);
        self.visual.simulate_input(text);
        settle(self.visual);
        let reader = self.reader.clone();
        let area = self
            .visual
            .update(|_, cx| reader.content_item_bounds(ix, cx))
            .expect("the code is drawn");
        let mut marks = self.quads();
        marks.retain(|mark| {
            !before.contains(mark)
                && area.contains(&mark.center())
                && mark.size.height < px(60.)
                && mark.size.width > px(4.)
        });
        self.visual.simulate_keystrokes("escape");
        settle(self.visual);
        let first = *marks
            .first()
            .unwrap_or_else(|| panic!("{text:?} is marked"));
        marks.iter().fold(first, |all, mark| all.union(mark))
    }

    pub fn selected(&mut self) -> String {
        let reader = self.reader.clone();
        self.visual.update(|_, cx| reader.selected_text(cx))
    }
}

/// Find, a double click, a drag and Copy take the characters that are drawn
/// where they mark or press.
#[test]
fn find_and_selection_match_the_drawn_code_in_read() {
    let first = TOWER.split(' ').next().unwrap();
    let last = TOWER.split(' ').nth(1).unwrap();
    let code = format!("{first} {last}** x");
    for body in [
        format!("{WORDS}`{code}` {WORDS}"),
        format!("```rust\n{code}\n```"),
    ] {
        with_read(&body, |read, recorded| {
            let row = last_shaped(recorded, &code);
            let place = |text: &str| {
                let start = code.find(text).unwrap();
                span(&row, &(start..start + text.len()))
            };
            // Find marks the cells of each text, all from one left end.
            let mut origin = None;
            for text in [first, last, "**"] {
                let (mark, cells) = (read.found(1, text), place(text));
                let left = f32::from(mark.left()) - cells.start;
                assert!(
                    (f32::from(mark.size.width) - (cells.end - cells.start)).abs() < 1.5,
                    "{body:?}: {text:?} is marked at {mark:?}, its cells are {cells:?}"
                );
                let (at, _) = *origin.get_or_insert((left, mark.center().y));
                assert!(
                    (at - left).abs() < 1.5,
                    "{body:?}: {text:?}: {at} and {left}"
                );
            }
            let (left, y) = origin.unwrap();
            let middle = |cells: Range<f32>| point(px(left + (cells.start + cells.end) / 2.), y);

            for word in [first, last] {
                read.visual.simulate_event(MouseDownEvent {
                    button: MouseButton::Left,
                    position: middle(place(word)),
                    modifiers: Modifiers::default(),
                    click_count: 2,
                    first_mouse: false,
                });
                read.visual.simulate_event(MouseUpEvent {
                    button: MouseButton::Left,
                    position: middle(place(word)),
                    modifiers: Modifiers::default(),
                    click_count: 2,
                });
                settle(read.visual);
                assert_eq!(read.selected(), word, "{body:?}: a double click");
            }

            // From the right side of the second word to the left of its marks.
            let (word, marks) = (place(last), place("**"));
            let from = point(px(left + word.end - 1.), y);
            let to = point(px(left + marks.start + 1.), y);
            let none = Modifiers::default();
            read.visual
                .simulate_mouse_down(from, MouseButton::Left, none);
            for x in [0.5, 1.] {
                let at = from + (to - from) * x;
                read.visual.simulate_mouse_move(at, MouseButton::Left, none);
                settle(read.visual);
            }
            read.visual.simulate_mouse_up(to, MouseButton::Left, none);
            settle(read.visual);
            let wanted = format!("{last}**");
            assert_eq!(read.selected().trim_end(), wanted, "{body:?}: a drag");
            read.visual.simulate_keystrokes("ctrl-c");
            let copied = read.visual.read_from_clipboard().and_then(|c| c.text());
            let copied = copied.unwrap_or_default();
            assert!(copied.contains(&wanted), "{body:?}: copied {copied:?}");
        });
    }
}

/// In Live Preview the caret of every character is at its cell, and a click on
/// it goes there.
#[test]
fn clicks_match_the_drawn_code_in_live_preview() {
    let code = format!("{TOWER}** x");
    for (body, open) in [
        (format!("{WORDS}`{code}` {WORDS}"), false),
        (format!("```rust\n{code}\n```"), true),
    ] {
        with_live(&body, |note, text, recorded| {
            let start = text.find(&code).unwrap();
            // Outside the paragraph, or in the block, which then stays open.
            let rest = if open { start } else { 0 };
            note.place_caret(rest);
            settle(note.visual);
            let row = last_shaped(recorded, &code);
            // `x` reads from left to right, and the space before it ends there.
            // A click on the first letter goes before the hidden backtick,
            // which is the same place.
            let letters: Vec<_> = code
                .char_indices()
                .filter(|(at, _)| (open || *at > 0) && *at < code.len() - 2)
                .collect();
            let caret = |note: &Note, at: usize| {
                viewport::range_to_bounds(&note.reader, note.visual, &(start + at..start + at))
                    .expect("the code is drawn")
            };
            let first = caret(note, 0);
            let left = f32::from(first.left()) - span(&row, &(0..2)).end;
            for (at, ch) in letters {
                let cell = span(&row, &(at..at + ch.len_utf8()));
                let drawn = f32::from(caret(note, at).left()) - left;
                assert!(
                    (drawn - cell.end).abs() < 1.5,
                    "{body:?}: the caret of {ch:?} at {at} is at {drawn}, its cell is {cell:?}"
                );
                let (from, to) = (caret(note, at), caret(note, at + ch.len_utf8()));
                let x = from.left() - (from.left() - to.left()) / 4.;
                note.visual
                    .simulate_click(point(x, from.center().y), Modifiers::default());
                let input = note
                    .reader
                    .read_with(note.visual, |reader, _| reader.editing_input());
                let selected = input.read_with(note.visual, |input, _| input.selected_range());
                assert_eq!(
                    selected,
                    start + at..start + at,
                    "{body:?}: a click on {ch:?}"
                );
                // A second press here must not count as a double click.
                note.place_caret(rest);
                settle(note.visual);
            }
        });
    }
}
