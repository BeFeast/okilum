//! #4419: Live Preview draws the text of a line once, also where styles lie
//! over each other: a code block opened by a click showed its lines again as
//! prose behind the code. Every line here fits its row once and not twice.
use super::tests::viewport;
use super::typing_cost_tests::{open_note, Note};
use ::core::prelude::v1::test;
use gpui::*;
use std::ops::Range;

const CODE: [&str; 5] = [
    "```rust title=\"harbor ledger of the evening tide\"",
    "let harbor = \"a tall lighthouse\"; // lights the sea",
    "fn evening_tide(boats: usize) -> usize { boats + 7 }",
    "return harbor.len() + 1234567 * evening_tide(3);",
    "```",
];
#[cfg(target_os = "macos")]
const COPY: &str = "cmd-c";
#[cfg(not(target_os = "macos"))]
const COPY: &str = "ctrl-c";

fn note() -> String {
    format!("Harbor ledger\n\n{}\n\nLast words\n", CODE.join("\n"))
}

impl Note<'_> {
    fn redraw(&mut self) {
        for _ in 0..3 {
            self.visual.run_until_parked();
            self.visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    fn painted(&self, range: Range<usize>) -> Bounds<Pixels> {
        viewport::range_to_bounds(&self.reader, self.visual, &range)
            .unwrap_or_else(|| panic!("{range:?} is painted"))
    }

    fn cursor(&self) -> usize {
        self.reader.read_with(self.visual, |reader, cx| {
            reader.editing_input().read(cx).cursor()
        })
    }

    /// Just after the leading edge of the character at `at`.
    fn letter(&self, at: usize) -> Point<Pixels> {
        let cell = self.painted(at..at + 1);
        point(cell.left() + px(1.), cell.center().y)
    }

    /// Lines of `text` that take more than one row, by the top of the next.
    fn wrapped(&self, text: &str, lines: Range<usize>) -> Vec<usize> {
        let starts: Vec<_> = ::std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let top = |line: usize| self.painted(starts[line]..starts[line]).top();
        lines
            .filter(|&line| {
                let row = self.painted(starts[line]..starts[line]).size.height;
                top(line + 1) - top(line) > row * 1.5
            })
            .collect()
    }
}

/// The note with its block opened by a click into the rendered block.
fn with_open_block(cx: &mut TestAppContext, check: impl FnOnce(&mut Note, &str)) {
    let text = note();
    let mut note = open_note(&text, true, cx);
    note.place_caret(text.len());
    note.redraw();
    let rendered = "reader-code-copy-0";
    let copy = note
        .visual
        .debug_bounds(rendered)
        .expect("control: a rendered block");
    let body = point(copy.left() - px(120.), copy.center().y);
    note.visual.simulate_click(body, Modifiers::default());
    note.redraw();
    assert!(note.visual.debug_bounds(rendered).is_none(), "it is opened");
    check(&mut note, &text);
}

#[gpui::test]
fn an_opened_code_block_takes_one_row_a_line(cx: &mut TestAppContext) {
    with_open_block(cx, |note, text| {
        assert_eq!(note.wrapped(text, 2..7), Vec::<usize>::new());
    });
}

#[gpui::test]
fn clicks_typing_and_copy_reach_the_code_they_point_at(cx: &mut TestAppContext) {
    with_open_block(cx, |note, text| {
        let line = text.find(CODE[1]).unwrap();
        for at in line..line + CODE[1].len() {
            let place = note.letter(at);
            note.visual.simulate_click(place, Modifiers::default());
            note.redraw();
            assert_eq!(note.cursor(), at);
            let caret = note.painted(at..at);
            assert!((caret.left() - place.x).abs() <= px(1.5), "caret at {at}");
        }
        // Nothing is drawn behind the line: a click below its middle is not a
        // second copy of it but the next line.
        let next = line + CODE[1].len() + 1;
        let first = note.painted(line..line);
        let below = point(
            note.letter(line + 20).x,
            first.center().y + first.size.height,
        );
        note.visual.simulate_click(below, Modifiers::default());
        note.redraw();
        assert!((next..next + CODE[2].len()).contains(&note.cursor()));

        // Copy takes the source between two clicked characters.
        let from = text.find("tall").unwrap();
        let to = text.find("evening_tide(3)").unwrap();
        let (start, end) = (note.letter(from), note.letter(to));
        note.visual.simulate_click(start, Modifiers::default());
        note.redraw();
        note.visual.simulate_click(end, Modifiers::shift());
        note.redraw();
        note.visual.simulate_keystrokes(COPY);
        note.visual.run_until_parked();
        note.visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(&text[from..to])
            );
        });

        // Typing changes the source where the click was.
        note.visual.simulate_click(start, Modifiers::default());
        note.redraw();
        note.visual.simulate_input("very ");
        note.redraw();
        let typed = format!("{}very {}", &text[..from], &text[from..]);
        assert_eq!(note.text(), typed);
        assert_eq!(note.cursor(), from + "very ".len());
        assert_eq!(note.wrapped(&typed, 2..7), Vec::<usize>::new());
    });
}

/// The other styles of a line, each in a line that is not being edited.
#[gpui::test]
fn lines_with_mixed_styles_take_one_row(cx: &mut TestAppContext) {
    let lines = [
        "Harbor ledger",
        "",
        "A formula $x^2$ and **a bold word** and $y$ and *the evening tide*",
        "",
        "## A heading with **bold**, `code` and [the travel notes](Other.md)",
        "",
        "Some `inline code` and ~~an *old* **word**~~ of the harbor ledger",
        "",
        "Here [a `linked` code](Other.md) and more of the evening tide",
        "",
        "Some ***bold italic*** with #harbor and [[Other|the **harbor** notes]]",
        "",
        "Last words",
        "",
    ];
    let text = lines.join("\n");
    let mut note = open_note(&text, true, cx);
    note.place_caret(text.len());
    note.redraw();
    assert_eq!(note.wrapped(&text, 0..12), Vec::<usize>::new());
}
