//! #4420: a long line of a code block with Hebrew letters is broken into rows
//! inside the block, in Read and in Live Preview. The rows are the ones the
//! platform's shaper was given, and Find marks where they are drawn. The kit's
//! own tests check the painted glyphs.
use super::hebrew_code_tests::{code, settle, span, with_live, with_read, Read, Recorded};
use super::hebrew_ligature_tests::{unreadable, Shaped, TOWER, WORDS};
use super::tests::viewport;
use super::typing_cost_tests::Note;
use ::core::prelude::v1::test;
use gpui::*;
use std::ops::Range;

/// The padding and border of a code block.
const INSET: f32 = 15.;

/// Hebrew words of five letters, no two the same.
fn words(from: usize, count: usize) -> Vec<String> {
    let letter = |at: usize| char::from_u32(0x5d0 + (at % 22) as u32).unwrap();
    (from..from + count)
        .map(|ix| [ix, ix * 7 + 3, ix * 5 + 1, ix * 3 + 9, ix / 22].map(letter))
        .map(|word| word.iter().collect())
        .collect()
}

fn latin(from: usize, count: usize) -> Vec<String> {
    (from..from + count)
        .map(|ix| format!("name{ix:02}"))
        .collect()
}

fn block(lines: &[String]) -> String {
    format!("```\n{}\n```", lines.join("\n"))
}

/// The lines of code of these tests, each longer than a row.
fn long_lines() -> Vec<String> {
    vec![
        words(0, 24).join(" "),
        format!("{} {}", words(24, 12).join(" "), latin(0, 14).join(" ")),
        format!("{} {}", latin(20, 4).join(" "), words(40, 24).join(" ")),
    ]
}

/// A row of a line of code.
#[derive(Clone, Debug)]
struct Row {
    /// Its bytes in the line.
    range: Range<usize>,
    shaped: Shaped,
}

/// The rows `line` was cut into: the longest pieces the shaper was given that
/// are not wider than `width`.
fn rows(line: &str, width: f32, recorded: &Recorded) -> Vec<Row> {
    let shaped = code(recorded);
    let mut rows = Vec::new();
    let mut at = 0;
    while at < line.len() {
        let row = shaped
            .iter()
            .filter(|row| !row.text.is_empty() && line[at..].starts_with(&row.text))
            .filter(|row| {
                let shown = row.text.trim_end().len();
                let cells = span(row, &(0..shown));
                cells.end - cells.start <= width
            })
            .max_by_key(|row| row.text.len())
            .unwrap_or_else(|| {
                panic!("no row of at most {width} px was shaped at byte {at} of {line:?}")
            });
        rows.push(Row {
            range: at..at + row.text.len(),
            shaped: row.clone(),
        });
        at += row.text.len();
    }
    rows
}

fn block_bounds(read: &mut Read) -> Bounds<Pixels> {
    let reader = read.reader.clone();
    read.visual
        .update(|_, cx| reader.content_item_bounds(1, cx))
        .expect("the block is drawn")
}

/// Find marks every word inside the block, below or beside the word before it.
fn check_words(line: &str, read: &mut Read) {
    let area = block_bounds(read);
    let mut last: Option<Bounds<Pixels>> = None;
    for word in line.split(' ') {
        let mark = read.found(1, word);
        assert!(
            mark.left() >= area.left() + px(INSET - 1.)
                && mark.right() <= area.right() - px(INSET - 1.)
                && mark.bottom() <= area.bottom(),
            "{word:?} is drawn at {mark:?}, the block is {area:?}"
        );
        if let Some(last) = last {
            assert!(
                mark.top() >= last.top(),
                "{word:?} is on a row above the word before it"
            );
            let hebrew = |word: &str| !word.is_ascii();
            if mark.top() == last.top() && hebrew(line) && line.split(' ').all(hebrew) {
                assert!(mark.right() < last.left(), "a row runs right to left");
            }
        }
        last = Some(mark);
    }
}

#[test]
fn long_lines_of_code_with_hebrew_are_inside_the_block_in_read() {
    for line in long_lines() {
        with_read(&block(std::slice::from_ref(&line)), |read, _| {
            check_words(&line, read)
        });
    }
}

/// Control: so are the words of a long Latin line.
#[test]
fn long_lines_of_latin_code_are_inside_the_block_in_read() {
    let line = latin(0, 30).join(" ");
    with_read(&block(std::slice::from_ref(&line)), |read, _| {
        check_words(&line, read)
    });
}

/// The height of `count` rows of code between two paragraphs.
fn live_height(body: &str) -> f32 {
    let mut height = 0.;
    with_live(body, |note, text, _| height = live_gap(note, text));
    height
}

fn live_gap(note: &mut Note, text: &str) -> f32 {
    let top = |at: usize| {
        viewport::range_to_bounds(&note.reader, note.visual, &(at..at))
            .expect("the paragraph is drawn")
            .top()
    };
    let last = text.find("Last words").unwrap();
    f32::from(top(last) - top(0))
}

/// The block is as high as its rows, and no row is wider than it.
#[test]
fn long_lines_of_code_with_hebrew_are_cut_into_rows_in_live_preview() {
    let one = live_height(&block(&["one".into()]));
    let row = live_height(&block(&["one".into(), "two".into()])) - one;
    let mut cases: Vec<Vec<String>> = long_lines().into_iter().map(|line| vec![line]).collect();
    cases.push(long_lines());
    cases.push(vec![words(0, 24).concat()]);
    for lines in cases {
        with_live(&block(&lines), |note, text, recorded| {
            let pane = viewport::input_bounds(&note.reader, note.visual);
            // 48 px of gutter on the left of the column, 30 px on its right.
            let left = viewport::range_to_bounds(&note.reader, note.visual, &(0..0))
                .expect("the first paragraph is drawn")
                .left();
            let column = pane.right() - (left - pane.left()) + px(18.) - left;
            let width = f32::from(column) - 2. * INSET;
            let count: usize = lines
                .iter()
                .map(|line| rows(line, width, recorded).len())
                .sum();
            assert!(count > lines.len(), "{lines:?} are cut into rows");
            let height = live_gap(note, text);
            assert!(
                (height - one - row * (count - 1) as f32).abs() < 1.5,
                "{count} rows of {lines:?} are {height} high, one is {one}, a row {row}"
            );
        });
    }
}

/// A line chooses its ligatures once: its rows, also one with Latin only, are
/// drawn without them, and a Latin line beside it keeps them.
#[test]
fn every_row_of_a_line_has_one_choice_of_ligatures() {
    let marks = "a != b // c ".repeat(12);
    let line = format!("{TOWER}** {} {}", WORDS.repeat(2), marks.trim_end());
    let lines = [line.clone(), "x != y // z".to_owned()];
    with_read(&block(&lines), |read, recorded| {
        let width = f32::from(block_bounds(read).size.width) - 2. * INSET;
        let rows = rows(&line, width, recorded);
        assert!(
            rows.iter().any(|row| row.shaped.text.is_ascii()),
            "a row is Latin only: {rows:#?}"
        );
        let faults: Vec<_> = rows.iter().filter_map(|r| unreadable(&r.shaped)).collect();
        assert!(faults.is_empty(), "{faults:#?}");
        let shaped = code(recorded);
        let latin = shaped.iter().find(|row| row.text == lines[1]);
        let fault = unreadable(latin.expect("the Latin line is shaped alone"));
        assert!(fault.is_some_and(|fault| fault.contains("has no ink")));
    });
}

fn press(read: &mut Read, at: Point<Pixels>, count: usize) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    read.visual.simulate_event(MouseDownEvent {
        button,
        position: at,
        modifiers,
        click_count: count,
        first_mouse: false,
    });
    read.visual.simulate_event(MouseUpEvent {
        button,
        position: at,
        modifiers,
        click_count: count,
    });
    settle(read.visual);
}

/// A click, a double click, a triple click, a drag over rows and lines, and
/// Copy take the letters that are drawn where they press.
#[test]
fn selection_matches_the_drawn_rows_in_read() {
    for hebrew in long_lines() {
        let lines = [
            hebrew.clone(),
            latin(50, 3).join(" "),
            words(80, 3).join(" "),
        ];
        let whole = lines.join("\n");
        with_read(&block(&lines), |read, recorded| {
            let area = block_bounds(read);
            let width = f32::from(area.size.width) - 2. * INSET;
            // Every row: its bytes in the block, its cells and its place, which
            // the mark of its first whole word gives.
            let mut places = Vec::new();
            let mut start = 0;
            for line in &lines {
                let mut found = 0;
                for row in rows(line, width, recorded) {
                    let text = &line[row.range.clone()];
                    let word = text.split_whitespace().next().unwrap();
                    let at = text.find(word).unwrap();
                    let mark = read.found(1, word);
                    let cells = span(&row.shaped, &(at..at + word.len()));
                    let left = f32::from(mark.left()) - cells.start;
                    places.push((start + row.range.start, row, left, mark.center().y));
                    found += 1;
                }
                assert!(found > 0);
                start += line.len() + 1;
            }
            assert!(places.len() > lines.len(), "the first line wraps");
            for pair in places.windows(2) {
                assert!(pair[1].3 > pair[0].3, "rows are in reading order");
            }

            // A point in the letter `at`, at the half where it starts.
            let letter = |at: usize| {
                let (start, row, left, y) = places
                    .iter()
                    .rfind(|(start, ..)| *start <= at)
                    .expect("a row holds the letter");
                let ch = whole[at..].chars().next().unwrap();
                let from = at - start;
                let cell = span(&row.shaped, &(from..from + ch.len_utf8()));
                let quarter = (cell.end - cell.start) / 4.;
                let x = if ch.is_ascii() {
                    cell.start + quarter
                } else {
                    cell.end - quarter
                };
                point(px(left + x), *y)
            };

            for (start, row, ..) in &places {
                let text = row.shaped.text.trim_end();
                for word in [text.split(' ').next(), text.split(' ').next_back()] {
                    let word = word.unwrap();
                    let at = start + text.find(word).unwrap();
                    let second = whole[at..].char_indices().nth(1).unwrap().0;
                    press(read, letter(at + second), 2);
                    assert_eq!(read.selected(), word, "a double click in {text:?}");
                    press(read, letter(at), 1);
                    assert_eq!(read.selected(), "", "a click");
                }
            }

            // From the third letter of a row to the third of each later one.
            let third = |ix: usize| {
                let text = &places[ix].1.shaped.text;
                places[ix].0 + text.char_indices().nth(2).unwrap().0
            };
            for (from, to) in [(0, 1), (0, places.len() - 1), (1, places.len() - 2)] {
                let (from, to) = (third(from), third(to));
                for (a, b) in [(from, to), (to, from)] {
                    let (a, b) = (letter(a), letter(b));
                    let none = Modifiers::default();
                    read.visual.simulate_mouse_down(a, MouseButton::Left, none);
                    for part in [0.5, 1.] {
                        let at = a + (b - a) * part;
                        read.visual.simulate_mouse_move(at, MouseButton::Left, none);
                        settle(read.visual);
                    }
                    read.visual.simulate_mouse_up(b, MouseButton::Left, none);
                    settle(read.visual);
                    assert_eq!(
                        read.selected().trim_end_matches('\n'),
                        &whole[from..to],
                        "a drag"
                    );
                }
                read.visual.simulate_keystrokes("ctrl-c");
                let copied = read.visual.read_from_clipboard().and_then(|c| c.text());
                assert_eq!(copied.as_deref(), Some(&whole[from..to]), "a copy");
            }

            press(read, letter(third(1)), 3);
            assert_eq!(read.selected().trim_end(), whole, "a triple click");
        });
    }
}

/// The height of a row of code.
const ROW: f32 = 21.;
/// "ab" in Hebrew.
const HEBREW: &str = "\u{5d0}\u{5d1}";

/// A place in the note: a line of the block with whether it is its start, or
/// the paragraph before or after the block.
#[derive(Clone, Copy, Debug)]
enum Place {
    Before,
    /// The outer half of the first letter of a line, or of its last one.
    Line(usize, bool),
    After,
}

/// A drag between two places, and the text it takes.
type Drag<'a> = (Place, Place, &'a str);

/// What is selected and what is copied by each of `drags`, in one window.
fn dragged(lines: &[String], clicks: usize, drags: &[Drag]) -> Vec<(String, Option<String>)> {
    let mut results = Vec::new();
    with_read(&block(lines), |read, recorded| {
        let area = block_bounds(read);
        let item = |read: &mut Read, ix: usize| {
            let reader = read.reader.clone();
            read.visual
                .update(|_, cx| reader.content_item_bounds(ix, cx))
                .expect("the paragraph is drawn")
        };
        let place = |read: &mut Read, place: Place| match place {
            Place::Before => {
                let paragraph = item(read, 0);
                point(paragraph.left() + px(1.), paragraph.bottom() - px(30.))
            }
            Place::After => {
                let paragraph = item(read, 2);
                point(paragraph.left() + px(60.), paragraph.top() + px(14.))
            }
            Place::Line(ix, start) => {
                // Each line takes one row, and a long one the rest of them.
                let total = ((f32::from(area.size.height) - 45.5) / ROW).round() as usize;
                let row: usize = lines[..ix]
                    .iter()
                    .map(|line| match line.len() {
                        0..50 => 1,
                        _ => total + 1 - lines.len(),
                    })
                    .sum();
                let shaped = code(recorded);
                let shaped = shaped.iter().find(|row| row.text == lines[ix]);
                let width = shaped.map_or(0., |row| row.width);
                // On the outer half of the first or the last letter.
                let x = if start == lines[ix].is_ascii() {
                    1.
                } else {
                    width - 1.
                };
                area.origin + point(px(INSET + x), px(INSET + ROW * (row as f32 + 0.5)))
            }
        };
        for (from, to, _) in drags {
            let (from, to) = (place(read, *from), place(read, *to));
            let none = Modifiers::default();
            let (button, first_mouse) = (MouseButton::Left, false);
            // Nothing is left of the drag before.
            press(read, from, 1);
            assert_eq!(read.selected(), "", "control: a click");
            read.visual
                .write_to_clipboard(ClipboardItem::new_string(String::new()));
            for click_count in 1..=clicks {
                read.visual.simulate_event(MouseDownEvent {
                    button,
                    position: from,
                    modifiers: none,
                    click_count,
                    first_mouse,
                });
                if click_count < clicks {
                    read.visual.simulate_event(MouseUpEvent {
                        button,
                        position: from,
                        modifiers: none,
                        click_count,
                    });
                }
                settle(read.visual);
            }
            for part in [0.5, 1.] {
                let at = from + (to - from) * part;
                read.visual.simulate_mouse_move(at, button, none);
                settle(read.visual);
            }
            read.visual.simulate_event(MouseUpEvent {
                button,
                position: to,
                modifiers: none,
                click_count: clicks,
            });
            settle(read.visual);
            let selected = read.selected();
            read.visual.simulate_keystrokes("ctrl-c");
            let copied = read.visual.read_from_clipboard().and_then(|c| c.text());
            results.push((selected, copied.filter(|text| !text.is_empty())));
        }
    });
    results
}

/// Each gesture takes the text given with it from a block with Hebrew, and the
/// same from the block with Latin letters in their place. The note ends what it
/// selects with a newline, and Copy leaves out the ones around it.
fn check_drags(lines: &[&str], clicks: usize, drags: &[Drag]) {
    for letters in ["ab", HEBREW] {
        let lines: Vec<_> = lines
            .iter()
            .map(|line| line.replace(HEBREW, letters))
            .collect();
        let results = dragged(&lines, clicks, drags);
        assert_eq!(results.len(), drags.len());
        for ((from, to, expected), (selected, copied)) in drags.iter().zip(results) {
            let expected = expected.replace(HEBREW, letters);
            let case = format!("{lines:?}: {clicks} clicks, {from:?} to {to:?}");
            assert_eq!(selected, format!("{expected}\n"), "{case}");
            let written = expected.trim_matches('\n');
            let written = (!written.is_empty()).then(|| written.to_owned());
            assert_eq!(copied, written, "{case}: Copy");
        }
    }
}

/// A triple click selects the block, and a drag from it adds the paragraph it
/// goes to: every line of the block stays.
#[test]
fn a_drag_from_a_triple_click_keeps_every_line_in_read() {
    let long = latin(0, 30).join(" ");
    for (lines, hebrew) in [
        (vec![HEBREW, "alpha", "beta"], 0),
        (vec!["alpha", "beta", HEBREW], 2),
        (vec!["alpha", "beta", HEBREW, "gamma", "delta"], 2),
        (vec![HEBREW, "alpha", "beta", ""], 0),
        (vec![HEBREW, ""], 0),
        (vec!["", "alpha", HEBREW], 2),
        (vec![HEBREW, &long], 0),
        (vec![&long, HEBREW], 1),
    ] {
        let code = lines.join("\n");
        let from = Place::Line(hebrew, true);
        let up = format!("First words\n{code}");
        let down = format!("{code}\nLast words");
        let drags = [(from, Place::Before, &*up), (from, Place::After, &*down)];
        check_drags(&lines, 3, &drags);
    }
}

/// A drag that takes no letter of a line takes the newline before it, or after
/// it, as it does between Latin lines.
#[test]
fn a_drag_takes_the_newlines_between_lines_in_read() {
    let lines = ["alpha", HEBREW, "", HEBREW, "beta"];
    let drags = [
        (Place::Before, Place::Line(1, true), "First words\nalpha\n"),
        (Place::Line(0, true), Place::Line(1, true), "alpha\n"),
        (Place::Line(0, false), Place::Line(1, true), "\n"),
        (Place::Line(1, false), Place::Line(3, true), "\n\n"),
        (Place::Line(3, false), Place::Line(4, false), "\nbeta"),
        (
            Place::Line(3, true),
            Place::Line(4, true),
            "\u{5d0}\u{5d1}\n",
        ),
    ];
    let back = drags.map(|(from, to, expected)| (to, from, expected));
    check_drags(&lines, 1, &[drags, back].concat());
}

/// #4426: a double click on either row of a word that breaks across two takes
/// and copies all of it, in a paragraph and in a block of code.
#[test]
fn a_double_click_takes_a_word_on_two_rows_in_read() {
    let word = words(0, 22).concat();
    let paragraph = format!("{WORDS}{word} {TOWER}");
    for (body, code) in [
        (block(std::slice::from_ref(&word)), true),
        (paragraph, false),
    ] {
        with_read(&body, |read, _| {
            let area = block_bounds(read);
            // The word starts on a row of its own in the paragraph.
            let (left, rows) = if code {
                (INSET + 20., [INSET + 10., INSET + ROW + 10.])
            } else {
                (f32::from(area.size.width) - 20., [42., 70.])
            };
            for top in rows {
                press(read, area.origin + point(px(left), px(top)), 1);
                press(read, area.origin + point(px(left), px(top)), 2);
                assert_eq!(read.selected(), word, "code {code}, the row at {top}");
                read.visual.simulate_keystrokes("ctrl-c");
                let copied = read.visual.read_from_clipboard().and_then(|c| c.text());
                assert_eq!(
                    copied.as_ref(),
                    Some(&word),
                    "code {code}, the row at {top}"
                );
            }
        });
    }
}
