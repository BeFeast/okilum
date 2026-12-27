//! #4422: the indent of a line of code opened in Live Preview takes the room it
//! is drawn in. It was measured in the note's font, so the wider code font
//! wrapped inside its column: four spaces took four rows.
use super::tests::viewport;
use super::typing_cost_tests::{open_note, real_text_context, Note};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell_kit::reader_ui_state;
use std::ops::Range;

#[cfg(target_os = "macos")]
mod keys {
    pub const COPY: &str = "cmd-c";
    pub const LINE_START: &str = "cmd-left";
}
#[cfg(not(target_os = "macos"))]
mod keys {
    pub const COPY: &str = "ctrl-c";
    pub const LINE_START: &str = "home";
}

const NESTED: &str =
    "Harbor\n\n```rust\nfn main() {\n    if tide {\n        sail();\n    }\n}\n```\n\nLast\n";
/// A note and, in it, a word of the code to put the caret in.
const NOTES: [(&str, &str); 9] = [
    (NESTED, "sail"),
    ("```\na\n b\n  c\n    d\n            e\n```\n\nLast\n", "d"),
    ("```\na\n\tb\n\t\tc\n  \td\n\t  e\n```\n\nLast\n", "c"),
    (
        "```rust\nlet a = \"x\n    y\n  z\"; /* b\n    c */\n```\n\nLast\n",
        "y",
    ),
    (
        "- item\n\n  ```rust\n  fn a() {\n      b();\n  }\n  ```\n\nLast\n",
        "b()",
    ),
    (
        "> ```rust\n> fn a() {\n>     b();\n> }\n> ```\n\nLast\n",
        "b()",
    ),
    (
        "> - item\n>\n>   ```\n>   a\n>       b\n>   ```\n\nLast\n",
        "b\n",
    ),
    ("Harbor\n\n    a\n        b\n    c\n\nLast\n", "b\n"),
    ("```\n    \n        a\n  \n```\n\nLast\n", "a\n"),
];

fn lines(text: &str) -> Vec<Range<usize>> {
    let mut start = 0;
    text.split('\n')
        .map(|line| {
            let range = start..start + line.len();
            start = range.end + 1;
            range
        })
        .collect()
}

/// The bytes before the text of a line of code, a quote's marks included.
fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t', '>']).len()
}

impl Note<'_> {
    fn settle(&mut self) {
        for _ in 0..3 {
            self.visual.run_until_parked();
            self.visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    fn at(&self, at: usize) -> Bounds<Pixels> {
        viewport::range_to_bounds(&self.reader, self.visual, &(at..at))
            .unwrap_or_else(|| panic!("byte {at} is painted"))
    }

    fn caret_left(&mut self, at: usize) -> Pixels {
        self.place_caret(at);
        self.settle();
        let host = self
            .reader
            .read_with(self.visual, |reader, _| reader.editing_live_host());
        host.read_with(self.visual, |host, cx| host.caret_bounds(cx))
            .expect("the caret is painted")
            .left()
    }

    fn selected(&self) -> Range<usize> {
        self.reader.read_with(self.visual, |reader, cx| {
            reader.editing_input().read(cx).selected_range()
        })
    }

    fn open_at(&mut self, word: &str) -> String {
        let text = self.text();
        self.place_caret(text.find(word).unwrap());
        self.settle();
        text
    }

    /// What is wrong with the rows of `text`, all lines of which fit theirs.
    fn faults(&self, text: &str) -> Vec<String> {
        let lines = lines(text);
        let mut faults = Vec::new();
        for (ix, two) in lines.windows(2).enumerate() {
            let (line, row) = (two[0].clone(), self.at(two[0].start));
            let rows = (self.at(two[1].start).top() - row.top()) / row.size.height;
            if rows > 1.5 {
                faults.push(format!("line {ix} takes {rows:.1} rows"));
            }
            let mut left = row.left();
            for at in line.start + 1..=line.start + indent(&text[line.clone()]) {
                let next = self.at(at);
                if next.left() <= left || (next.top() - row.top()).abs() > px(2.) {
                    faults.push(format!("line {ix}: {at} at {next:?} after {left:?}"));
                }
                left = next.left();
            }
        }
        faults
    }
}

fn load_fonts(cx: &mut TestAppContext) {
    cx.update(|cx| okilum_shell_kit::brand::load_fonts(cx).unwrap());
}

/// Runs `check` with the test's text shaper, then with the platform's.
fn with_note(cx: &mut TestAppContext, text: &str, check: &dyn Fn(&mut Note)) {
    check(&mut open_note(text, true, cx));
    if cfg!(target_os = "linux") {
        let mut cx = real_text_context();
        load_fonts(&mut cx);
        check(&mut open_note(text, true, &mut cx));
        cx.executor().forbid_parking();
        cx.quit();
    }
}

#[gpui::test]
fn an_indent_takes_one_row_at_every_size(cx: &mut TestAppContext) {
    for (text, word) in NOTES {
        with_note(cx, text, &|note| {
            let text = note.open_at(word);
            assert_eq!(note.faults(&text), Vec::<String>::new(), "{text}");
        });
    }
    with_note(cx, NESTED, &|note| {
        let text = note.open_at("sail");
        let mut widths = Vec::new();
        for (text_zoom, ui_scale) in [(1., 1.), (1.3, 1.), (0.8, 1.), (1., 1.25), (1.1, 0.85)] {
            note.visual.update(|window, cx| {
                reader_ui_state::set_text_zoom(text_zoom, cx);
                window.set_ui_scale(ui_scale);
                window.refresh();
            });
            note.settle();
            let faults = note.faults(&text);
            assert_eq!(faults, Vec::<String>::new(), "{text_zoom} {ui_scale}");
            let line = text.find("        sail").unwrap();
            widths.push(note.at(line + 8).left() - note.at(line).left());
        }
        // Control: the text really changed its size.
        assert!(widths[1] > widths[0] * 1.1, "{widths:?}");
        assert!(widths[2] < widths[0] * 0.9, "{widths:?}");
    });
}

/// Each step of the indent is as wide as its spaces, also where a colour or
/// bold covers a part of it.
#[gpui::test]
fn deeper_code_starts_further_right_by_its_spaces(cx: &mut TestAppContext) {
    with_note(
        cx,
        "```\n  a\n    b\n            c\n```\n\nLast\n",
        &|note| {
            let text = note.open_at("a\n");
            let left = |word: &str| note.at(text.find(word).unwrap()).left();
            let (two, ten) = (left("b\n") - left("a\n"), left("c\n") - left("a\n"));
            assert!(two > px(4.));
            assert!((ten - two * 5.).abs() < px(2.), "{two:?} {ten:?}");
        },
    );
    // A string over several lines colours the indent of its second line.
    with_note(
        cx,
        "```rust\nlet a = \"x\n    y\";\n    let b;\n```\n\nLast\n",
        &|note| {
            let text = note.open_at("let b");
            let left = |word: &str| note.at(text.find(word).unwrap()).left();
            assert!((left("y\"") - left("let b")).abs() < px(1.));
        },
    );
}

/// #4425: a character in column N is at one x on every line of the block. The
/// indent had a box of its own, whose padding moved the code after it. Only the
/// test's shaper is sure to draw code in a font of one width.
#[gpui::test]
fn code_keeps_its_columns_with_and_without_an_indent(cx: &mut TestAppContext) {
    let mut faults = Vec::new();
    // A block, its first line of code, and the columns its container takes.
    for (text, first, inset) in [
        (
            "```\n0123456789abcdef\n 1x\n  2x\n    4x\n            cx\n```\n\nLast\n",
            "0123",
            0,
        ),
        (
            "```rust\nfn main() { if a {} }\n    let b = \"x\n    y\"; // z\n        c();\n```\n\nLast\n",
            "fn main",
            0,
        ),
        (
            "> ```\n> 0123456789\n>     4x\n>       6x\n> ```\n\nLast\n",
            "0123",
            2,
        ),
        (
            "- item\n\n  ```\n  0123456789\n      4x\n        6x\n  ```\n\nLast\n",
            "0123",
            2,
        ),
    ] {
        let mut note = open_note(text, true, cx);
            let text = note.open_at(first);
            let mut code = lines(&text)
                .into_iter()
                .skip_while(|line| !text[line.clone()].contains(first))
                .take_while(|line| !text[line.clone()].ends_with("```"));
            let columns: Vec<_> = code
                .next()
                .unwrap()
                .take(13)
                .map(|at| note.caret_left(at))
                .collect();
            let mut checked = 0;
            for line in code {
                for (at, left) in line.clone().zip(&columns).skip(inset) {
                    let off = note.caret_left(at) - *left;
                    if off.abs() > px(1.) {
                        let (line, column) = (&text[line.clone()], at - line.start);
                        faults.push(format!("{line:?}, {column}: {off:?}"));
                    }
                    checked += 1;
                }
            }
            assert!(checked > 10, "{text}");
    }
    assert_eq!(faults, Vec::<String>::new());
}

#[gpui::test]
fn wrapped_code_hangs_under_its_indent(cx: &mut TestAppContext) {
    let words = "harbor tower tide ".repeat(14);
    let narrow_indent = " ".repeat(48);
    let text = format!("```\n    {words}end\n{narrow_indent}deep\n```\n\nLast\n");
    with_note(cx, &text, &|note| {
        for width in [1366., 620.] {
            note.visual.simulate_resize(size(px(width), px(768.)));
            let text = note.open_at("harbor");
            let start = text.find("harbor").unwrap();
            let end = text.find("end\n").unwrap();
            let first = note.at(start);
            let mut rows = 1;
            let mut top = first.top();
            for at in start..end {
                let place = note.at(at);
                assert!(place.left() >= first.left() - px(1.), "{width}: {at}");
                if place.top() > top + first.size.height / 2. {
                    rows += 1;
                    top = place.top();
                    let shift = place.left() - first.left();
                    assert!(shift.abs() <= px(6.), "{width}: {at} {shift:?}");
                }
            }
            assert!(rows > 1, "control: it wraps");
            // The indent itself is one row, here wider than half the column.
            let deep = lines(&text)[2].clone();
            let height = note.at(deep.end + 1).top() - note.at(deep.start).top();
            assert!(height < first.size.height * 1.5, "{width}: {height:?}");
            assert_eq!(note.at(deep.end).top(), note.at(deep.start).top());
        }
    });
}

#[gpui::test]
fn the_caret_and_keys_reach_the_bytes_of_an_indent(cx: &mut TestAppContext) {
    with_note(cx, NESTED, &|note| {
        let text = note.open_at("sail");
        let line = text.find("        sail").unwrap();
        for at in line..line + 12 {
            let place = note.at(at);
            let place = point(place.left() + px(1.), place.center().y);
            note.visual.simulate_click(place, Modifiers::default());
            note.settle();
            assert_eq!(note.selected(), at..at);
        }
        // Copy from inside one indent to inside the next.
        let to = text.find("    }\n}").unwrap() + 2;
        for (at, modifiers) in [(line + 3, Modifiers::default()), (to, Modifiers::shift())] {
            let place = note.at(at);
            let place = point(place.left() + px(1.), place.center().y);
            note.visual.simulate_click(place, modifiers);
            note.settle();
        }
        note.visual.simulate_keystrokes(keys::COPY);
        note.visual.run_until_parked();
        note.visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(&text[line + 3..to])
            );
        });
        // The start of the line, then a letter in the middle of the indent.
        note.place_caret(line + 10);
        note.visual.simulate_keystrokes(keys::LINE_START);
        note.settle();
        assert_eq!(note.selected(), line..line);
        note.place_caret(line + 4);
        note.visual.simulate_input("x");
        note.settle();
        let typed = format!("{}x{}", &text[..line + 4], &text[line + 4..]);
        assert_eq!(note.text(), typed);
        assert_eq!(note.faults(&typed), Vec::<String>::new());
        note.visual.simulate_keystrokes("backspace");
        note.settle();
        assert_eq!(note.text(), text);

        // Tab and Shift+Tab move the text, and the row keeps up.
        let left = |note: &Note| {
            let text = note.text();
            note.at(text.find("sail").unwrap()).left()
        };
        let before = left(note);
        note.place_caret(line + 8);
        note.visual.simulate_keystrokes("tab");
        note.settle();
        let deeper = text.replace("        sail", "            sail");
        assert_eq!(note.text(), deeper);
        assert_eq!(note.faults(&deeper), Vec::<String>::new());
        assert!(left(note) > before + px(10.));
        note.visual.simulate_keystrokes("shift-tab");
        note.settle();
        assert_eq!(note.text(), text);
        assert_eq!(left(note), before);
        assert_eq!(note.faults(&text), Vec::<String>::new());
    });
}

/// The prefix of a list or a quote keeps the width it had: that of its text in
/// the note's font and a pixel to spare.
#[gpui::test]
fn list_and_quote_text_stays_where_it_was(cx: &mut TestAppContext) {
    let text = "- **bold** item\n  - a [link](Other.md) here\n1. ordered\n- [ ] task\n\n> quoted\n> > twice\n\nLast\n";
    let prefixes = [(0, 2), (1, 4), (2, 3), (5, 2), (6, 4)];
    with_note(cx, text, &|note| {
        let text = note.open_at("Last");
        let lines = lines(&text);
        for (line, prefix) in prefixes {
            let start = lines[line].start;
            let drawn = note.at(start + prefix).left() - note.at(start).left();
            let shown = text[start..start + prefix].to_owned();
            let expected = note.visual.update(|window, cx| {
                let size = px(okilum_shell::reader_read_menu_fixture::BODY_FONT_SIZE);
                let mut style = window.text_style();
                style.font_family = okilum_shell_text::reader_fonts::note(cx);
                let run = style.to_run(shown.len());
                window
                    .text_system()
                    .layout_line(&shown, size, &[run], None)
                    .width
                    + px(1.)
            });
            assert!(
                (drawn - expected).abs() <= px(0.51),
                "{shown:?}: {drawn:?} {expected:?}"
            );
        }
    });
}
