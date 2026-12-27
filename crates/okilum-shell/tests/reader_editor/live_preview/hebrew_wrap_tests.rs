//! #4395: right-to-left paragraphs wrap inside the note's column in Edit.
//! Shaped with the platform's fonts: the test shaper has no visual order.
use super::tests::viewport;
use super::typing_cost_tests::{open_note, real_text_context, Note};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell_kit::reader_ui_state;
use std::ops::Range;

/// "a small harbor on the coast " in Hebrew.
const WORDS: &str =
    "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3} ";
const CONTROL: &str = "A long line keeps one paragraph going over the bay. ";

fn long() -> String {
    WORDS.repeat(14).trim_end().to_owned()
}

fn mixed() -> String {
    format!("abc 123 {}xyz end", WORDS.repeat(14))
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

fn at(note: &Note, offset: usize) -> Bounds<Pixels> {
    viewport::range_to_bounds(&note.reader, note.visual, &(offset..offset))
        .unwrap_or_else(|| panic!("byte {offset} is drawn"))
}

fn selected(note: &Note) -> Range<usize> {
    let input = note
        .reader
        .read_with(note.visual, |reader, _| reader.editing_input());
    input.read_with(note.visual, |input, _| input.selected_range())
}

/// Each drawn row of a paragraph: its top and the bytes and carets on it.
struct Row {
    top: Pixels,
    carets: Vec<(usize, Pixels)>,
}

struct Checked<'a> {
    note: Note<'a>,
    column: Range<Pixels>,
    /// Where the paragraph is in the note.
    range: Range<usize>,
    rows: Vec<Row>,
}

/// A Latin line, `paragraph` and a last line, with every caret position of
/// `paragraph` in the column the Latin line has.
fn checked<'a>(paragraph: &str, live: bool, cx: &'a mut TestAppContext) -> Checked<'a> {
    let head = format!("{}\n\n", CONTROL.repeat(6).trim_end());
    let text = format!("{head}{paragraph}\n\nThe last line\n");
    let mut note = open_note(&text, live, cx);
    // Away from the paragraph, so its markup is not opened.
    note.place_caret(text.len() - 2);
    draw(&mut note);
    let pane = viewport::input_bounds(&note.reader, note.visual);
    let latin: Vec<_> = (0..head.len() - 2)
        .map(|offset| at(&note, offset).left())
        .collect();
    let left = latin.iter().copied().reduce(Pixels::min).unwrap();
    let column = left..if live {
        // 48 px of gutter on the left of the column, 30 px on its right.
        pane.right() - (left - pane.left()) + px(18.)
    } else {
        // Source's bounds end at its right margin; it wraps 10 px before.
        pane.right() - px(10.)
    };
    let reach = latin.iter().copied().reduce(Pixels::max).unwrap();
    assert!(
        reach <= column.end && reach > column.end - px(120.),
        "control: the Latin line fills the column {column:?}, reaches {reach:?}"
    );
    let range = head.len()..head.len() + paragraph.len();
    let mut rows: Vec<Row> = Vec::new();
    for offset in range.clone().filter(|at| text.is_char_boundary(*at)) {
        let caret = at(&note, offset);
        assert!(
            caret.left() >= column.start - px(1.) && caret.left() <= column.end + px(1.),
            "live={live}: byte {} of {paragraph:?} is drawn at {:?}, outside {column:?}",
            offset - range.start,
            caret.left()
        );
        match rows.last_mut() {
            Some(row) if (row.top - caret.top()).abs() < px(8.) => {
                row.carets.push((offset, caret.left()))
            }
            last => {
                assert!(
                    last.is_none_or(|row| row.top < caret.top()),
                    "rows follow the text"
                );
                rows.push(Row {
                    top: caret.top(),
                    carets: vec![(offset, caret.left())],
                });
            }
        }
    }
    Checked {
        note,
        column,
        range,
        rows,
    }
}

fn with_real_text(check: impl FnOnce(&mut TestAppContext)) {
    let mut cx = real_text_context();
    check(&mut cx);
    cx.executor().forbid_parking();
    cx.quit();
}

/// All-Hebrew rows end at the right edge, run right to left and fill the
/// column.
fn check_hebrew_rows(checked: &Checked, rows: Range<usize>) {
    assert_eq!(checked.rows.len(), rows.end, "rows of the paragraph");
    for (ix, row) in checked.rows.iter().enumerate().take(rows.end) {
        let first = row.carets[0].1;
        assert!(
            (first - checked.column.end).abs() < px(3.),
            "row {ix} starts at {first:?}, the column ends at {:?}",
            checked.column.end
        );
        assert!(
            row.carets.windows(2).all(|pair| pair[1].1 < pair[0].1),
            "row {ix} runs right to left"
        );
        if ix + 1 < rows.end {
            let last = row.carets.last().unwrap().1;
            assert!(
                last < checked.column.start + px(120.),
                "row {ix} is full: {last:?}"
            );
        }
    }
}

fn long_wraps(live: bool) {
    with_real_text(|cx| {
        let checked = checked(&long(), live, cx);
        let rows = checked.rows.len();
        assert!(rows >= 2, "{rows} rows");
        check_hebrew_rows(&checked, 0..rows);
    });
}

#[test]
fn a_long_hebrew_paragraph_wraps_in_live_preview() {
    long_wraps(true);
}

#[test]
fn a_long_hebrew_paragraph_wraps_in_source() {
    long_wraps(false);
}

fn mixed_wraps(live: bool) {
    with_real_text(|cx| {
        let checked = checked(&mixed(), live, cx);
        assert!(checked.rows.len() >= 2);
        // It starts with Latin text: a left-to-right paragraph.
        let first = checked.rows[0].carets[0].1;
        assert!((first - checked.column.start).abs() < px(1.));
        let last = checked.rows.last().unwrap();
        let end = checked.range.end - "end".len();
        assert!(last.carets.iter().any(|(offset, _)| *offset == end));
    });
}

/// Latin words and numbers inside a paragraph that starts in Hebrew.
fn mixed_from_hebrew_wraps(live: bool) {
    with_real_text(|cx| {
        let text = format!("{0}abc 123 {0}xyz end", WORDS.repeat(7));
        let checked = checked(&text, live, cx);
        assert!(checked.rows.len() >= 2);
        let first = checked.rows[0].carets[0].1;
        assert!((first - checked.column.end).abs() < px(3.));
    });
}

#[test]
fn a_mixed_paragraph_that_starts_in_hebrew_wraps_in_live_preview() {
    mixed_from_hebrew_wraps(true);
}

#[test]
fn a_mixed_paragraph_that_starts_in_hebrew_wraps_in_source() {
    mixed_from_hebrew_wraps(false);
}

#[test]
fn a_long_mixed_paragraph_wraps_in_live_preview() {
    mixed_wraps(true);
}

#[test]
fn a_long_mixed_paragraph_wraps_in_source() {
    mixed_wraps(false);
}

#[test]
fn a_short_hebrew_line_is_inside_the_column_in_source() {
    with_real_text(|cx| {
        let checked = checked(WORDS.trim_end(), false, cx);
        check_hebrew_rows(&checked, 0..1);
    });
}

#[test]
fn a_short_hebrew_line_is_inside_the_column_in_live_preview() {
    with_real_text(|cx| {
        let checked = checked(WORDS.trim_end(), true, cx);
        check_hebrew_rows(&checked, 0..1);
    });
}

/// Marks, links, code, a list item, a quote and a heading.
fn formatted_wraps(live: bool) {
    let (some, more) = (WORDS.repeat(5), WORDS.repeat(7));
    let words = WORDS.trim_end();
    for paragraph in [
        format!("{some}**{}** {more}", WORDS.repeat(3).trim_end()),
        format!("{some}[{words} {words}](https://example.com) {more}"),
        format!("{some}`code one` {more}`code two` {words}"),
        format!("- {}", long()),
        format!("> {}", long()),
        format!("## {}", long()),
    ] {
        with_real_text(|cx| {
            let checked = checked(&paragraph, live, cx);
            assert!(checked.rows.len() >= 2, "{paragraph:?} wraps");
        });
    }
}

#[test]
fn formatted_hebrew_paragraphs_wrap_in_live_preview() {
    formatted_wraps(true);
}

#[test]
fn formatted_hebrew_paragraphs_wrap_in_source() {
    formatted_wraps(false);
}

/// A click, a drag, Home, End, Up and Down land on the letter that is drawn
/// there, with line numbers off and on.
fn carets_match(live: bool) {
    with_real_text(|cx| {
        let mut checked = checked(&long(), live, cx);
        let rows = std::mem::take(&mut checked.rows);
        let note = &mut checked.note;
        let height = rows[1].top - rows[0].top;
        for on in [false, true] {
            note.visual
                .update(|_, cx| reader_ui_state::set_note_line_numbers(on, cx));
            draw(note);
            // Inside the letter, at the half where it starts.
            let letter = |row: &Row, ix: usize| {
                let ((offset, x), (_, next)) = (row.carets[ix], row.carets[ix + 1]);
                (offset, point(x - (x - next) / 4., row.top + height / 2.))
            };
            for row in &rows {
                for ix in (0..row.carets.len() - 1).step_by(5) {
                    let (offset, place) = letter(row, ix);
                    note.visual.simulate_click(place, Modifiers::default());
                    assert_eq!(selected(note), offset..offset, "live={live}: a click");
                    // A second press here must not count as a double click.
                    note.place_caret(0);
                }
            }

            let ((from, start), (to, end)) = (letter(&rows[0], 6), letter(&rows[1], 9));
            note.visual
                .simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            note.visual
                .simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            note.visual
                .simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            assert_eq!(selected(note), from..to, "live={live}: a drag");

            for (key, target) in [("down", 1), ("up", 0)] {
                let (offset, x) = rows[1 - target].carets[10];
                note.place_caret(offset);
                draw(note);
                note.visual.simulate_keystrokes(key);
                draw(note);
                let landed = selected(note).start;
                let found = rows[target].carets.iter().find(|(at, _)| *at == landed);
                let (_, reached) = found.unwrap_or_else(|| panic!("{key} moves one row"));
                assert!(
                    (*reached - x).abs() < px(12.),
                    "live={live}: {key} from {x:?} to {reached:?}"
                );
            }

            // Source moves inside the row, Live Preview inside the line.
            let (offset, _) = rows[1].carets[10];
            let (home, end) = if live {
                (checked.range.start, checked.range.end)
            } else {
                (
                    rows[1].carets[0].0,
                    rows.get(2).map_or(checked.range.end, |row| row.carets[0].0),
                )
            };
            for (key, expected) in [("home", home), ("end", end)] {
                note.place_caret(offset);
                draw(note);
                note.visual.simulate_keystrokes(key);
                assert_eq!(selected(note), expected..expected, "live={live}: {key}");
            }
            note.place_caret(0);
            draw(note);
        }
    });
}

#[test]
fn carets_match_wrapped_hebrew_in_live_preview() {
    carets_match(true);
}

#[test]
fn carets_match_wrapped_hebrew_in_source() {
    carets_match(false);
}

/// #4432: a number that starts a Hebrew line is drawn at its right end, and a
/// click lands on the digit under the pointer.
fn a_number_starts_the_line(live: bool) {
    for number in ["2026", "12:30"] {
        with_real_text(|cx| {
            let text = format!("{number} {}", WORDS.trim_end());
            let mut checked = checked(&text, live, cx);
            assert_eq!(checked.rows.len(), 1);
            let row = checked.rows.remove(0);
            let (range, column) = (checked.range.clone(), checked.column.clone());
            let digits = &row.carets[..number.len()];
            let hebrew = row.carets[number.len() + 2].1;
            for pair in digits.windows(2) {
                let ((offset, left), (_, right)) = (pair[0], pair[1]);
                let place = |x| format!("live={live}: {x:?} of {:?}", row.carets);
                assert!(
                    right > left + px(2.),
                    "a digit has a width, {}",
                    place(offset)
                );
                assert!(left > hebrew && right < column.end, "{}", place(offset));
                let at = point(left + (right - left) / 4., row.top + px(8.));
                checked.note.visual.simulate_click(at, Modifiers::default());
                assert_eq!(selected(&checked.note), offset..offset, "a click");
                checked.note.place_caret(0);
            }
            assert!(
                column.end - digits.last().unwrap().1 < px(16.),
                "at the right end"
            );
            assert_eq!(digits[0].0, range.start);
        });
    }
}

#[test]
fn a_number_starts_a_hebrew_line_in_live_preview() {
    a_number_starts_the_line(true);
}

#[test]
fn a_number_starts_a_hebrew_line_in_source() {
    a_number_starts_the_line(false);
}

/// Measure a full row in this mode's font and replace the next row with
/// two words whose first strong letter would reverse the row in isolation.
fn opposite_start(live: bool, rtl: bool) {
    let (unit, first, second) = if rtl {
        ("נמל ", "lighthouse", "מגדלור")
    } else {
        ("bay ", "מגדלור", "lighthouse")
    };
    let mut count = 0;
    with_real_text(|cx| {
        let sample = checked(&unit.repeat(80), live, cx);
        count = (sample.rows[1].carets[0].0 - sample.range.start) / unit.len();
    });
    with_real_text(|cx| {
        let before = unit.repeat(count);
        let text = format!("{before}{first} {second}");
        let mut page = checked(&text, live, cx);
        let start = page.range.start + before.len();
        let row = &page.rows[1];
        assert_eq!(row.carets[0].0, start, "wrap before {first}");
        let note = &mut page.note;
        let original = note.text();
        assert_eq!(&original[page.range.clone()], text);
        let inside = |word: &str, base| {
            let mut letters = word.char_indices().skip(1);
            let offset = base + letters.next().unwrap().0;
            let x = at(note, offset).left();
            let next = at(note, base + letters.next().unwrap().0).left();
            (offset, point(x + (next - x) / 4., row.top + px(8.)))
        };
        let (a, from) = inside(first, start);
        let (b, to) = inside(second, start + first.len() + 1);
        assert_eq!(
            from.x > to.x,
            rtl,
            "{first} at {from:?}, {second} at {to:?}"
        );
        for (offset, place) in [(a, from), (b, to)] {
            note.visual.simulate_click(place, Modifiers::default());
            assert_eq!(selected(note), offset..offset);
            note.place_caret(0);
        }
        note.visual
            .simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        note.visual
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        note.visual
            .simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        assert_eq!(selected(note), a..b);
        // Traverse the first letter, the intervening space, and the first
        // letter of the other run. On the way back the same x has a different
        // owner at each change of direction.
        note.place_caret(a);
        draw(note);
        let (forward, back) = if rtl {
            ("left", "right")
        } else {
            ("right", "left")
        };
        let space = start + first.len();
        for (key, offsets) in [
            (forward, [start, space + 1, b]),
            (back, [space + 1, space, a]),
        ] {
            for offset in offsets {
                note.visual.simulate_keystrokes(key);
                draw(note);
                assert_eq!(
                    selected(note),
                    offset..offset,
                    "{key} at the change of direction"
                );
            }
        }
        // Shift takes only the cell crossed, even though the starting
        // edge of the space also belongs to the first letter.
        note.visual.simulate_keystrokes(forward);
        draw(note);
        note.visual.simulate_keystrokes(&format!("shift-{forward}"));
        draw(note);
        assert_eq!(selected(note), space..space + 1);
        assert_eq!(note.text(), original);
    });
}

#[test]
fn opposite_start_live_hebrew() {
    opposite_start(true, true);
}
#[test]
fn opposite_start_live_latin() {
    opposite_start(true, false);
}
#[test]
fn opposite_start_source_hebrew() {
    opposite_start(false, true);
}
#[test]
fn opposite_start_source_latin() {
    opposite_start(false, false);
}

/// Walk each glyph in visual order. A soft wrap has two distinct painted
/// positions at one byte, and a hard break takes one press between paragraphs.
fn paragraph_walk(live: bool) {
    with_real_text(|cx| {
        let text = format!("{}אבג\nאבג foo דהו\nbay אבג\n\nend", "מממ ".repeat(26));
        let mut note = open_note(&text, live, cx);
        note.place_caret(0);
        draw(&mut note);
        let input = note.reader.read_with(note.visual, |r, _| r.editing_input());
        let host = note
            .reader
            .read_with(note.visual, |r, _| r.editing_live_host());
        let mut rows = Vec::new();
        let mut base = 0;
        for line in text.split('\n') {
            let rtl = unicode_bidi::get_base_direction(line) == unicode_bidi::Direction::Rtl;
            let mut start = 0;
            for (ix, _) in line.char_indices().skip(1) {
                if (at(&note, base + ix).top() - at(&note, base + start).top()).abs() > px(8.) {
                    rows.push((base + start, base + ix, rtl));
                    start = ix;
                }
            }
            rows.push((base + start, base + line.len(), rtl));
            base += line.len() + 1;
        }
        assert!(rows.len() > 5, "Hebrew wraps");
        for backwards in [false, true] {
            if backwards {
                rows.reverse();
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut visit = |note: &Note, row: usize, key: &str| {
                let pos = if live {
                    host.read_with(note.visual, |host, cx| {
                        host.caret_bounds(cx).unwrap().origin
                    })
                } else {
                    input.read_with(note.visual, |input, _| {
                        input.cursor_layout().unwrap().0.origin
                    })
                };
                assert!(
                    seen.insert((pos.x, pos.y)),
                    "revisited {pos:?} in row {row}, {key}"
                );
            };
            let mut passed = 0;
            for (i, &(start, end, rtl)) in rows.iter().enumerate() {
                let right = rtl == backwards;
                let key = if right { "right" } else { "left" };
                let part = &text[start..end];
                let bidi = unicode_bidi::BidiInfo::new(part, None);
                let letters: Vec<_> = part.char_indices().collect();
                let levels: Vec<_> = letters.iter().map(|(at, _)| bidi.levels[*at]).collect();
                let mut order = unicode_bidi::BidiInfo::reorder_visual(&levels);
                if !right {
                    order.reverse();
                }
                let edge = |ix: usize, after: bool| {
                    let (at, c) = letters[ix];
                    start
                        + at
                        + if (right != levels[ix].is_rtl()) == after {
                            c.len_utf8()
                        } else {
                            0
                        }
                };
                let first = order.first().map_or(start, |&ix| edge(ix, false));
                assert_eq!(selected(&note), first..first, "entry row {i}, {key}");
                visit(&note, i, key);
                for ix in order {
                    let want = edge(ix, true);
                    note.visual.simulate_keystrokes(key);
                    assert_eq!(selected(&note), want..want, "{key} row {i} letter {ix}");
                    visit(&note, i, key);
                    passed += 1;
                }
                if i + 1 < rows.len() {
                    note.visual.simulate_keystrokes(key);
                }
            }
            assert_eq!(passed, text.chars().filter(|c| *c != '\n').count());
            let limit = if backwards { 0 } else { text.len() };
            assert_eq!(selected(&note), limit..limit);
        }
        assert_eq!(note.text(), text);
    });
}

#[test]
fn paragraph_walk_live() {
    paragraph_walk(true);
}
#[test]
fn paragraph_walk_source() {
    paragraph_walk(false);
}

#[test]
fn styled_latin_phrase_live() {
    for markup in ["**harbor**", "[harbor](Tower.md)", "#harbor", "`harbor`"] {
        with_real_text(|cx| {
            let text = format!("נמל {markup} morning נמל");
            let mut page = checked(&text, true, cx);
            let base = page.range.start;
            let note = &mut page.note;
            let original = note.text();
            let inside = |word: &str| {
                let ix = base + text.find(word).unwrap() + 1;
                let pos = at(note, ix);
                (ix, point(pos.left() + px(1.), pos.center().y))
            };
            let (a, from) = inside("harbor");
            let (b, to) = inside("morning");
            assert!(from.x < to.x, "{markup}: {from:?} before {to:?}");
            note.visual
                .simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            assert_eq!(selected(note), a..a, "press {markup}");
            note.visual
                .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            note.visual
                .simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            assert_eq!(selected(note), a..b, "drag {markup}");
            assert_eq!(note.text(), original);
        });
    }
}

fn shift_across_edges(live: bool) {
    with_real_text(|cx| {
        let text = format!("abc\n{}אבג\nend", "מממ ".repeat(26));
        let mut note = open_note(&text, live, cx);
        let start = 4;
        let end = text.rfind('\n').unwrap();
        note.place_caret(start);
        draw(&mut note);
        let wrap = (start..end)
            .filter(|&i| text.is_char_boundary(i))
            .find(|&i| at(&note, i).top() > at(&note, start).top() + px(8.))
            .unwrap();
        for (offset, key, want) in [
            (start, "shift-right", start - 1..start),
            (end, "shift-left", end..end + 1),
            (
                wrap - 1,
                "shift-left shift-left shift-left",
                wrap - 1..wrap + 2,
            ),
            (
                wrap + 2,
                "shift-right shift-right shift-right",
                wrap - 1..wrap + 2,
            ),
        ] {
            note.place_caret(offset);
            draw(&mut note);
            note.visual.simulate_keystrokes(key);
            assert_eq!(selected(&note), want, "{key} at {offset}, wrap {wrap}");
        }
        assert_eq!(note.text(), text);
    });
}

#[test]
fn paragraph_walk_shift_live() {
    shift_across_edges(true);
}
#[test]
fn paragraph_walk_shift_source() {
    shift_across_edges(false);
}
