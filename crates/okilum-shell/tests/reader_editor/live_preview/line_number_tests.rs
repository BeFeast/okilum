//! #4383: line numbers beside a note in Edit.
use super::tests::viewport;
use super::typing_cost_tests::{formatted_note, open_note, real_text_context, spread, Note};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell_editor::line_numbers::{source_rows, NumberedRow};
use okilum_shell_kit::reader_ui_state;
use std::time::Instant;

/// Front matter, a heading, a wrapped line, a line with a break, a quote, a
/// Hebrew paragraph, a nested list, a table, a fence and two empty lines.
fn mixed() -> String {
    format!(
        "---\ntitle: Harbor\ntags: [sea]\n---\n# Harbor\n\n{}\n\nFirst<br>second row\n\n> Quoted\n\n\
         {}\n\n- outer\n  - inner\n\n| A | B |\n| - | - |\n| 1 | 2 |\n| 3 | 4 |\n\n\
         ```text\nroute\n```\n\n\n## Last\nEnd of the note\n",
        "A long line keeps one paragraph going over the bay. ".repeat(12),
        "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} ".repeat(40),
    )
}

fn set(note: &mut Note, on: bool) {
    note.visual
        .update(|_, cx| reader_ui_state::set_note_line_numbers(on, cx));
    draw(note);
}

fn draw(note: &mut Note) {
    for _ in 0..3 {
        note.visual.run_until_parked();
        note.visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
}

/// The numbers the last frame drew.
fn numbers(note: &mut Note, live: bool) -> Vec<NumberedRow> {
    if live {
        let host = note
            .reader
            .read_with(note.visual, |reader, _| reader.editing_live_host());
        return host.read_with(note.visual, |host, _| host.numbered_rows().to_vec());
    }
    if note.visual.debug_bounds("source-line-numbers").is_none() {
        return Vec::new();
    }
    let input = note
        .reader
        .read_with(note.visual, |reader, _| reader.editing_input());
    input.read_with(note.visual, |input, _| source_rows(input, px(100.)))
}

fn line_start(text: &str, line: usize) -> usize {
    text.split_inclusive('\n').take(line).map(str::len).sum()
}

fn drawn_at(note: &mut Note, at: usize) -> Option<Bounds<Pixels>> {
    viewport::range_to_bounds(&note.reader, note.visual, &(at..at))
}

/// Each number is at the first row of its source line, once, and the text is
/// where it was without numbers.
fn numbers_follow_the_source(live: bool, cx: &mut TestAppContext) {
    let text = mixed();
    let mut note = open_note(&text, live, cx);
    // Below the note's blocks, so none of them is open for editing.
    note.place_caret(text.len());
    note.visual.simulate_resize(size(px(1366.), px(1600.)));
    draw(&mut note);
    assert_eq!(numbers(&mut note, live), [], "off by default");
    let places: Vec<usize> = (0..text.len())
        .filter(|at| text.is_char_boundary(*at))
        .collect();
    let before: Vec<_> = places.iter().map(|at| drawn_at(&mut note, *at)).collect();

    set(&mut note, true);
    let rows = numbers(&mut note, live);
    let after: Vec<_> = places.iter().map(|at| drawn_at(&mut note, *at)).collect();
    assert_eq!(before, after, "the text does not move");

    let lines: Vec<usize> = rows.iter().map(|row| row.line).collect();
    let total = text.split('\n').count();
    if live {
        // The table (17 to 20) and the fence (22 to 24) are drawn as blocks:
        // only the line each starts at has a number. Every other line, front
        // matter included, has one.
        let block = [18, 19, 20, 23, 24];
        let shown: Vec<_> = (0..total).filter(|line| !block.contains(line)).collect();
        assert_eq!(lines, shown);
    } else {
        assert_eq!(lines, (0..total).collect::<Vec<_>>());
    }
    for row in &rows {
        let start = line_start(&text, row.line);
        let bounds = drawn_at(&mut note, start).unwrap();
        assert!(
            (bounds.top() - row.top).abs() < px(1.),
            "line {}: number at {:?}, text at {:?}",
            row.line + 1,
            row.top,
            bounds.top()
        );
    }
    assert!(rows.windows(2).all(|pair| pair[0].top < pair[1].top));

    set(&mut note, false);
    assert_eq!(
        numbers(&mut note, live),
        [],
        "an open editor follows the switch"
    );
}

#[gpui::test]
fn live_preview_numbers_follow_the_source(cx: &mut TestAppContext) {
    numbers_follow_the_source(true, cx);
}

#[gpui::test]
fn source_numbers_follow_the_source(cx: &mut TestAppContext) {
    numbers_follow_the_source(false, cx);
}

/// The caret's heading hangs its marks in the margin; its number ends before
/// them, and the other numbers stay in their column.
#[gpui::test]
fn the_number_of_an_open_heading_ends_before_its_marks(cx: &mut TestAppContext) {
    let text = mixed();
    let mut note = open_note(&text, true, cx);
    note.visual.simulate_resize(size(px(1366.), px(1600.)));
    set(&mut note, true);
    let heading = text.find("## Last").unwrap();
    note.place_caret(heading + 5);
    draw(&mut note);
    let line = text[..heading].matches('\n').count();
    let rows = numbers(&mut note, true);
    let row = rows.iter().find(|row| row.line == line).unwrap();
    let other = rows.iter().find(|row| row.line == line + 1).unwrap();
    let marks = drawn_at(&mut note, heading).unwrap();
    assert!(
        marks.left() < other.right,
        "control: the marks reach the column"
    );
    assert!(row.right < marks.left(), "{row:?} beside {marks:?}");
}

/// In a narrow window the numbers have their own room, and a new digit does
/// not move the text.
#[gpui::test]
fn a_new_digit_does_not_move_the_text(cx: &mut TestAppContext) {
    for live in [true, false] {
        let text = "x\n".repeat(998);
        let mut note = open_note(&text, live, cx);
        note.visual.simulate_resize(size(px(620.), px(600.)));
        draw(&mut note);
        let end = text.len();
        note.place_caret(end);
        note.visual.simulate_keystrokes("a");
        draw(&mut note);
        let without = drawn_at(&mut note, end).unwrap().left();
        set(&mut note, true);
        let at_999 = drawn_at(&mut note, end).unwrap().left();
        assert!(at_999 > without, "control: the margin is too narrow alone");
        note.visual.simulate_keystrokes("enter b");
        draw(&mut note);
        let rows = numbers(&mut note, live);
        assert_eq!(rows.last().unwrap().line, 999, "line 1000 is numbered");
        assert_eq!(drawn_at(&mut note, end).unwrap().left(), at_999);
        assert_eq!(drawn_at(&mut note, end + 2).unwrap().left(), at_999);
    }
}

/// A click in the margin places the caret as it does without numbers.
#[gpui::test]
fn a_click_on_a_number_is_a_click_in_the_margin(cx: &mut TestAppContext) {
    for live in [true, false] {
        let text = formatted_note(16);
        let mut note = open_note(&text, live, cx);
        draw(&mut note);
        let row = drawn_at(&mut note, line_start(&text, 7)).unwrap();
        let mut carets = Vec::new();
        for on in [false, true] {
            set(&mut note, on);
            note.place_caret(0);
            let at = point(row.left() - px(20.), row.center().y);
            note.visual.simulate_click(at, Modifiers::default());
            draw(&mut note);
            let input = note
                .reader
                .read_with(note.visual, |reader, _| reader.editing_input());
            carets.push(input.read_with(note.visual, |input, _| input.selected_range()));
        }
        assert_eq!(carets[0], carets[1]);
        // Live Preview takes no click in its margin, Source does.
        assert_eq!(carets[0].start == 0, live, "{carets:?}");
    }
}

/// A letter in a note of 10,000 lines with the numbers off and on, by turns
/// in one editor. Nothing is asserted about time.
#[test]
#[ignore = "a measurement, not a check"]
fn line_numbers_typing_cost() {
    // Plain text: Live Preview draws at most 4,096 marked ranges.
    let text = "The road along the harbor was quiet at noon.\n\n".repeat(5_000);
    for live in [false, true] {
        let mut cx = real_text_context();
        {
            let mut note = open_note(&text, live, &mut cx);
            let at = text.len() / 2;
            let at = at + text[at..].find("the ").unwrap() + 2;
            note.place_caret(at);
            note.visual.simulate_resize(size(px(700.), px(768.)));
            let mut left = [px(0.); 2];
            let mut keys = [Vec::new(), Vec::new()];
            let mut all = [Vec::new(), Vec::new()];
            for round in 0..32 {
                let on = round % 2 == 1;
                set(&mut note, on);
                for key in 0..12 {
                    let started = Instant::now();
                    note.visual.update(|window, cx| {
                        window.dispatch_keystroke(Keystroke::parse("x").unwrap(), cx);
                    });
                    let drawn = started.elapsed().as_secs_f64() * 1000.;
                    note.visual.run_until_parked();
                    if round > 1 && key > 1 {
                        keys[on as usize].push(drawn);
                        all[on as usize].push(started.elapsed().as_secs_f64() * 1000.);
                    }
                }
                left[on as usize] = drawn_at(&mut note, at).unwrap().left();
            }
            assert!(left[0] != left[1], "control: numbers take room at 700 px");
            for on in [0, 1] {
                println!(
                    "NUMBERS live={live} on={on} key {} settled {}",
                    spread(&mut keys[on]),
                    spread(&mut all[on])
                );
            }
        }
        cx.executor().forbid_parking();
        cx.quit();
    }
}
