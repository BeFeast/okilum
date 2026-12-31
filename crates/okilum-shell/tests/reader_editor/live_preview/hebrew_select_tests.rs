//! #4413: in Read, a drag selects the text under the pointer in right-to-left
//! paragraphs too. Shaped with the platform's fonts: the test shaper has no
//! visual order. Where a letter is comes from shaping the text here, not from
//! the geometry the selection itself reads.
use super::typing_cost_tests::real_text_context;
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_live_preview_fixture as harness;
use okilum_shell::reader_read_menu_fixture::{ReadMenuReader, BODY_FONT_SIZE};
use std::ops::Range;
use unicode_bidi::BidiInfo;

/// "a small harbor on the coast", "and a tall lighthouse" and "that lights the
/// sea at night" in Hebrew.
const HARBOR: &str =
    "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3}";
const TOWER: &str =
    "\u{5d5}\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8} \u{5d2}\u{5d1}\u{5d5}\u{5d4}";
const SEA: &str = "\u{5e9}\u{5de}\u{5d0}\u{5d9}\u{5e8} \u{5d0}\u{5ea} \u{5d4}\u{5d9}\u{5dd}";
const LINK: &str = "okilum-link-target";
/// The height of a row of body text.
const ROW: Pixels = px(28.);

struct Page<'a> {
    reader: ReadMenuReader,
    visual: &'a mut VisualTestContext,
    /// Each paragraph as it reads, without its markup.
    shown: Vec<String>,
    bold: Vec<Range<usize>>,
    /// Shown byte offsets where an external-link arrow (`ROW * 0.55`) stands.
    arrows: Vec<Vec<usize>>,
    /// The letters of each paragraph that `letters` does not place: code has its
    /// own font and margins, which also move what follows it on its row.
    unplaced: Vec<Range<usize>>,
    failures: Vec<String>,
    _files: tempfile::TempDir,
}

/// A letter and the box it takes up in its row.
#[derive(Clone, Debug)]
struct Letter {
    /// Its bytes in the paragraph.
    at: Range<usize>,
    cell: Bounds<Pixels>,
    row: usize,
    rtl: bool,
}

/// A place in the note: a paragraph and bytes of its shown text.
type Place = (usize, Range<usize>);

fn logical(bounds: Bounds<ScaledPixels>, scale: f32) -> Bounds<Pixels> {
    bounds.map(|value| px(value.0 / scale))
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Page<'_> {
    fn draw(&mut self) {
        for _ in 0..2 {
            self.visual.run_until_parked();
            self.visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
    }

    /// The first and last lines of the note are around the paragraphs.
    fn paragraph(&mut self, block: usize) -> Bounds<Pixels> {
        let reader = self.reader.clone();
        self.visual
            .update(|_, cx| reader.content_item_bounds(block + 1, cx))
            .unwrap_or_else(|| panic!("paragraph {block} is drawn"))
    }

    /// The letters of a paragraph in text order. The text is shaped here, row
    /// by row, and placed in the note's column the way its direction reads.
    fn letters(&mut self, block: usize) -> Vec<Letter> {
        let area = self.paragraph(block);
        let (text, bold, arrows) = (
            self.shown[block].clone(),
            self.bold[block].clone(),
            self.arrows[block].clone(),
        );
        let base = BidiInfo::new(&text, None).paragraphs[0].level;
        self.visual.update(|window, cx| {
            let size = px(BODY_FONT_SIZE);
            let mut font = font(okilum_shell_text::reader_fonts::note(cx));
            font.fallbacks = window.text_style().font_fallbacks;
            let run = |len: usize, weight| TextRun {
                len,
                font: Font {
                    weight,
                    ..font.clone()
                },
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = |range: Range<usize>| -> Vec<_> {
                let inside = |at: usize| at.clamp(range.start, range.end) - range.start;
                let (from, to) = (inside(bold.start), inside(bold.end));
                [
                    run(from, FontWeight::NORMAL),
                    run(to - from, FontWeight::BOLD),
                    run(range.len() - to, FontWeight::NORMAL),
                ]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect()
            };
            let system = window.text_system();
            // The platform reads a line by its first letter. An invisible mark
            // makes that the direction of the paragraph on every row.
            let mark = if base.is_rtl() { "\u{200f}" } else { "" };
            let shape = |range: Range<usize>| {
                let line = format!("{mark}{}", &text[range.clone()]);
                let mut runs = runs(range);
                if let Some(first) = runs.first_mut() {
                    first.len += mark.len();
                }
                system.shape_line(line.into(), size, &runs, None)
            };
            let mut rows = Vec::new();
            let mut start = 0;
            if BidiInfo::new(&text, None).has_rtl() {
                // As many whole words on a row as fit, in each line of the text.
                for line in text.split('\n') {
                    let line_end = start + line.len();
                    let spaces = line.match_indices(' ').map(|(at, _)| start + at);
                    let ends: Vec<_> = spaces.chain([line_end]).collect();
                    while start < line_end {
                        let fits = |end: &usize| {
                            *end <= start || shape(start..*end).width() <= area.size.width
                        };
                        let end = ends.iter().copied().take_while(fits).last();
                        let end = end.filter(|end| *end > start).expect("a word fits");
                        rows.push(start..end);
                        start = end + 1;
                    }
                }
            } else {
                // GPUI breaks the rows of other text.
                let all = runs(0..text.len());
                let lines = system
                    .shape_text(text.clone().into(), size, &all, Some(area.size.width), None)
                    .unwrap();
                for wrap in lines[0].wrap_boundaries() {
                    let glyph = &lines[0].runs()[wrap.run_ix].glyphs[wrap.glyph_ix];
                    rows.push(start..start + text[start..glyph.index].trim_end().len());
                    start = glyph.index;
                }
                rows.push(start..text.len());
            }
            let mut letters = Vec::new();
            for (row, range) in rows.into_iter().enumerate() {
                let line = shape(range.clone());
                let left = if base.is_rtl() {
                    area.right() - line.width()
                } else {
                    area.left()
                };
                let bidi = BidiInfo::new(&text[range.clone()], Some(base));
                let mut glyphs: Vec<_> = line
                    .runs
                    .iter()
                    .flat_map(|run| &run.glyphs)
                    .filter(|glyph| glyph.index >= mark.len())
                    .map(|glyph| (glyph.position.x, glyph.index - mark.len()))
                    .collect();
                glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                for (ix, (x, at)) in glyphs.iter().enumerate() {
                    let letter = text[range.start + at..].chars().next().unwrap();
                    if letter.is_whitespace() {
                        continue;
                    }
                    let end = glyphs.get(ix + 1).map_or(line.width(), |next| next.0);
                    let at = range.start + at;
                    let arrow_count = arrows
                        .iter()
                        .filter(|&&arrow| range.contains(&arrow) && at >= arrow)
                        .count() as f32;
                    let shift = if base.is_rtl() { -1. } else { 1. } * ROW * 0.55 * arrow_count;
                    letters.push(Letter {
                        at: at..at + letter.len_utf8(),
                        cell: Bounds::from_corners(
                            point(left + *x + shift, area.top() + ROW * row as f32),
                            point(left + end + shift, area.top() + ROW * (row + 1) as f32),
                        ),
                        row,
                        rtl: bidi.levels[at - range.start].is_rtl(),
                    });
                }
            }
            letters.sort_by_key(|letter| letter.at.start);
            letters
        })
    }

    /// Just inside the side of a letter where reading enters or leaves it.
    fn side(&mut self, block: usize, offset: usize, leading: bool) -> Point<Pixels> {
        let letters = self.letters(block);
        let letter = letters
            .iter()
            .find(|letter| letter.at.contains(&offset))
            .unwrap_or_else(|| panic!("byte {offset} of paragraph {block} is a letter"));
        let inset = letter.cell.size.width * 0.15;
        let x = if leading == letter.rtl {
            letter.cell.right() - inset
        } else {
            letter.cell.left() + inset
        };
        point(x, letter.cell.center().y)
    }

    fn quads(&mut self) -> Vec<Bounds<Pixels>> {
        self.visual.update(|window, _| {
            let scale = window.scale_factor();
            let quads = window.painted_quads().into_iter();
            quads.map(|quad| logical(quad.bounds, scale)).collect()
        })
    }

    fn press(&mut self, at: Point<Pixels>, clicks: usize) {
        for click_count in 1..=clicks {
            self.visual.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            if click_count < clicks {
                self.release(at, click_count);
            }
        }
    }

    fn release(&mut self, at: Point<Pixels>, click_count: usize) {
        self.visual.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count,
        });
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>, clicks: usize) {
        self.press(from, clicks);
        self.draw();
        for step in 1..=4 {
            let at = from + (to - from) * (step as f32 / 4.);
            self.visual
                .simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
            self.draw();
        }
        self.release(to, clicks);
        self.leave();
    }

    /// Move the pointer off the text, so that no link shows its card.
    fn leave(&mut self) {
        let below = self.below();
        self.visual
            .simulate_mouse_move(below, None, Modifiers::default());
        self.draw();
    }

    fn below(&mut self) -> Point<Pixels> {
        point(
            px(700.),
            self.paragraph(self.shown.len() - 1).bottom() + px(120.),
        )
    }

    fn deselect(&mut self) {
        let reader = self.reader.clone();
        self.visual.update(|_, cx| reader.clear_selection(cx));
        let below = self.below();
        self.visual.simulate_click(below, Modifiers::default());
        self.draw();
    }

    /// Compare what is selected, copied and highlighted with `expected`, given
    /// as the bytes of each paragraph it takes in.
    fn expect(&mut self, name: &str, before: &[Bounds<Pixels>], expected: &[Place]) {
        let wanted = expected
            .iter()
            .map(|(block, range)| self.shown[*block][range.clone()].to_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let reader = self.reader.clone();
        let selected = self.visual.update(|_, cx| reader.selected_text(cx));
        self.visual
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("nothing".into())));
        self.visual.simulate_keystrokes("ctrl-c");
        self.draw();
        let copied = self
            .visual
            .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .unwrap_or_default();
        let marks: Vec<_> = self
            .quads()
            .into_iter()
            .filter(|quad| !before.contains(quad))
            .collect();
        let mut wrong = Vec::new();
        for block in 0..self.shown.len() {
            for letter in self.letters(block) {
                if self.unplaced[block].contains(&letter.at.start) {
                    continue;
                }
                let taken = expected
                    .iter()
                    .any(|(at, range)| *at == block && range.contains(&letter.at.start));
                let marked = marks
                    .iter()
                    .any(|mark| mark.contains(&letter.cell.center()));
                if taken != marked {
                    wrong.push(self.shown[block][letter.at.clone()].to_owned());
                }
            }
        }
        let text_ok = words(&selected) == words(&wanted);
        // A copy across styles has the Markdown of the link or bold text.
        let copied = copied
            .replace("**", "")
            .replace(&format!("]({LINK})"), "")
            .replace(['`', '\\'], "");
        let copy_ok = words(&copied.replace('[', "")) == words(&wanted);
        let result = format!(
            "{name}: text {text_ok}, copy {copy_ok}, highlight {}; wanted {wanted:?}, \
             selected {selected:?}, copied {copied:?}, wrong highlight at {wrong:?}",
            wrong.is_empty()
        );
        println!("CASE {result}");
        if !(text_ok && copy_ok && wrong.is_empty()) {
            self.failures.push(result);
        }
    }

    fn find(&self, block: usize, text: &str) -> Range<usize> {
        let start = self.shown[block]
            .find(text)
            .unwrap_or_else(|| panic!("{text:?} is in paragraph {block}"));
        start..start + text.len()
    }

    /// Drag over `text`, forwards and backwards.
    fn over(&mut self, name: &str, block: usize, text: &str) {
        let range = self.find(block, text);
        self.between(name, (block, range.start), (block, range.end));
    }

    /// Drag from before the letter at `from` to after the letter ending at `to`.
    fn between(&mut self, name: &str, from: (usize, usize), to: (usize, usize)) {
        let last = self.shown[to.0][..to.1].char_indices().last().unwrap().0;
        let start = self.side(from.0, from.1, true);
        let end = self.side(to.0, last, false);
        let expected: Vec<Place> = (from.0..=to.0)
            .map(|block| {
                let start = if block == from.0 { from.1 } else { 0 };
                let end = if block == to.0 {
                    to.1
                } else {
                    self.shown[block].len()
                };
                (block, start..end)
            })
            .collect();
        for (direction, a, b) in [("forward", start, end), ("backward", end, start)] {
            self.deselect();
            let before = self.quads();
            self.drag(a, b, 1);
            self.expect(&format!("{name}, {direction}"), &before, &expected);
        }
    }

    /// Press `count` times on the letter at `on`, drag to the letter at `to` and
    /// release: `expected` is selected.
    fn click_drag(
        &mut self,
        name: &str,
        (block, on): (usize, usize),
        count: usize,
        (to_block, to): (usize, usize),
        expected: &[Place],
    ) {
        let from = self.middle(block, on);
        let to = self.middle(to_block, to);
        self.points(name, from, count, to, expected);
    }

    fn points(
        &mut self,
        name: &str,
        from: Point<Pixels>,
        count: usize,
        to: Point<Pixels>,
        expected: &[Place],
    ) {
        self.deselect();
        let before = self.quads();
        self.drag(from, to, count);
        self.expect(name, &before, expected);
    }

    /// Just inside the left or the right end of a word as it is drawn.
    fn end_of(&mut self, block: usize, word: &Range<usize>, left: bool) -> Point<Pixels> {
        let mut letters = self.letters(block);
        letters.retain(|letter| word.contains(&letter.at.start));
        let cells = letters.iter().map(|letter| letter.cell);
        let cell = if left {
            cells.min_by(|a, b| a.left().partial_cmp(&b.left()).unwrap())
        } else {
            cells.max_by(|a, b| a.left().partial_cmp(&b.left()).unwrap())
        }
        .unwrap();
        let inset = cell.size.width * 0.15;
        let x = if left {
            cell.left() + inset
        } else {
            cell.right() - inset
        };
        point(x, cell.center().y)
    }

    /// About where inline `code` is on a row of a right-to-left paragraph when
    /// it ends, on the right, at `right`: exact enough to point at its words.
    fn code_box(&mut self, block: usize, row: usize, code: &str, right: Pixels) -> Bounds<Pixels> {
        let top = self.paragraph(block).top() + ROW * row as f32;
        let width = self.visual.update(|window, cx| {
            let run = TextRun {
                len: code.len(),
                font: font(okilum_shell_text::reader_fonts::code(cx)),
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let size = px(BODY_FONT_SIZE * 0.9);
            let system = window.text_system();
            let line = system.shape_line(code.to_owned().into(), size, &[run], None);
            line.width()
        });
        let right = right - px(4.);
        Bounds::from_corners(point(right - width, top), point(right, top + ROW))
    }

    fn middle(&mut self, block: usize, offset: usize) -> Point<Pixels> {
        let letters = self.letters(block);
        let letter = letters.iter().find(|letter| letter.at.contains(&offset));
        letter.expect("a letter").cell.center()
    }

    /// Where the letters of a row start and end in the paragraph.
    fn row(&mut self, block: usize, row: usize) -> Range<usize> {
        let mut letters = self.letters(block);
        letters.retain(|letter| letter.row == row);
        letters[0].at.start..letters.last().unwrap().at.end
    }

    /// Two or three clicks on the first letter of `on` select `expected`.
    fn clicks(&mut self, name: &str, block: usize, on: &str, count: usize, expected: &str) {
        self.deselect();
        let before = self.quads();
        let at = self.side(block, self.find(block, on).start, true);
        self.press(at, count);
        self.release(at, count);
        self.leave();
        let range = self.find(block, expected);
        self.expect(name, &before, &[(block, range)]);
    }
}

/// `note` open in Read, whose paragraphs read as `shown`.
fn with_page(note: &[String], shown: &[&str], check: impl FnOnce(&mut Page)) {
    let mut cx = real_text_context();
    let failures = {
        let files = tempfile::tempdir().unwrap();
        let vault = files.path().join("notes");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(
            vault.join("Note.md"),
            format!("First words\n\n{}\n\nLast words\n", note.join("\n\n")),
        )
        .unwrap();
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
        let mut page = Page {
            reader,
            visual,
            shown: shown.iter().map(|text| text.to_string()).collect(),
            bold: note
                .iter()
                .map(|text| match (text.find("**"), text.rfind("**")) {
                    (Some(from), Some(to)) => from..to - 2,
                    _ => 0..0,
                })
                .collect(),
            arrows: vec![Vec::new(); note.len()],
            unplaced: note
                .iter()
                .map(|text| text.find('`').unwrap_or(usize::MAX)..usize::MAX)
                .collect(),
            failures: Vec::new(),
            _files: files,
        };
        page.draw();
        check(&mut page);
        page.failures
    };
    cx.executor().forbid_parking();
    cx.quit();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn plain(paragraphs: &[&str], check: impl FnOnce(&mut Page)) {
    let note: Vec<_> = paragraphs.iter().map(|text| text.to_string()).collect();
    with_page(&note, paragraphs, check);
}

/// Paragraphs with `middle` as a link and in bold.
fn styled(before: &str, middle: &str, after: &str, check: impl Fn(&mut Page)) {
    let shown = format!("{before} {middle} {after}");
    let note = [
        format!("{before} [{middle}]({LINK}) {after}"),
        format!("{before} **{middle}** {after}"),
    ];
    with_page(&note, &[&shown, &shown], check);
}

fn long() -> String {
    format!("{HARBOR} {TOWER} {SEA} ")
        .repeat(4)
        .trim()
        .to_owned()
}

#[test]
fn drags_and_clicks_select_hebrew_words() {
    let text = format!("{HARBOR} {TOWER} {SEA}");
    let part = &TOWER[2..8];
    plain(&[&text], |page| {
        page.over("hebrew, words", 0, TOWER);
        page.over("hebrew, part of a word", 0, part);
        page.over("hebrew, whole paragraph", 0, &text);
        page.clicks(
            "hebrew, double click",
            0,
            &TOWER[4..],
            2,
            TOWER.split(' ').next().unwrap(),
        );
        page.clicks("hebrew, triple click", 0, TOWER, 3, &text);
    });
}

#[test]
fn drags_select_hebrew_across_rows_and_paragraphs() {
    let text = long();
    plain(&[&text, &text], |page| {
        let rows = page.letters(0).last().unwrap().row;
        assert!(rows > 0, "the paragraph has rows");
        let second = page
            .letters(0)
            .iter()
            .find(|l| l.row == 1)
            .unwrap()
            .at
            .start;
        let from = page.find(0, TOWER).start;
        let to = second + text[second..].find(TOWER).unwrap() + TOWER.len();
        page.between("hebrew, two rows", (0, from), (0, to));
        page.between(
            "hebrew, two paragraphs",
            (0, second),
            (1, from + TOWER.len()),
        );
        page.clicks("hebrew rows, triple click", 0, TOWER, 3, &text);
    });
}

#[test]
fn drags_select_hebrew_links_and_bold_text() {
    styled(HARBOR, TOWER, SEA, |page| {
        for (block, kind) in ["link", "bold"].into_iter().enumerate() {
            page.over(&format!("hebrew, {kind}"), block, TOWER);
            page.over(&format!("hebrew, part of {kind}"), block, &TOWER[2..8]);
            page.over(&format!("hebrew, before {kind}"), block, &HARBOR[7..]);
            page.over(&format!("hebrew, after {kind}"), block, SEA);
            let from = page.find(block, &HARBOR[7..]).start;
            let to = page.find(block, SEA).start + 4;
            page.between(
                &format!("hebrew, across {kind}"),
                (block, from),
                (block, to),
            );
            let word = TOWER.split(' ').next().unwrap();
            page.clicks(
                &format!("hebrew {kind}, double click"),
                block,
                word,
                2,
                word,
            );
            let all = page.shown[block].clone();
            page.clicks(
                &format!("hebrew {kind}, triple click"),
                block,
                HARBOR,
                3,
                &all,
            );
        }
    });
}

#[test]
fn drags_select_in_mixed_paragraphs() {
    let hebrew_first = format!("{HARBOR} harbor 123 {TOWER}");
    let latin_first = format!("The old {HARBOR} by the bay");
    plain(&[&hebrew_first, &latin_first], |page| {
        page.over("latin word in hebrew", 0, "harbor");
        page.over("hebrew before latin", 0, HARBOR);
        page.over("hebrew after latin", 0, TOWER);
        page.over("hebrew paragraph with latin", 0, &hebrew_first);
        page.over("hebrew words in latin", 1, HARBOR);
        page.over("latin before hebrew", 1, "The old");
        page.over("latin after hebrew", 1, "by the bay");
        page.over("latin paragraph with hebrew", 1, &latin_first);
        page.clicks(
            "latin word in hebrew, double click",
            0,
            "harbor",
            2,
            "harbor",
        );
        page.clicks(
            "hebrew word in latin, double click",
            1,
            HARBOR,
            2,
            &HARBOR[..6],
        );
    });
}

/// #4429: a row of a Hebrew paragraph that starts in Latin is read from the
/// right as the rows around it, and a drag along it takes what it covers.
#[test]
fn drags_select_rows_that_start_in_latin() {
    let starts = [
        "harbor light",
        "2026 harbor",
        "(harbor)",
        "harbor light,",
        "harbor...",
    ];
    for start in starts {
        let row = format!("{start} {HARBOR}");
        let text = format!("{HARBOR}\n{row}\n{TOWER}");
        let note = format!("{HARBOR}\\\n{row}\\\n{TOWER}");
        with_page(&[note.clone(), note], &[&text, &text], |page| {
            let hebrew = page.find(0, &row).start + start.len() + 1;
            let next = hebrew + HARBOR.find(' ').unwrap() + 1;
            let at = hebrew - start.len() - 1;
            let below = page.find(0, TOWER).start + 6;
            // The row starts at the leading side of its first character, or
            // beside the right edge of the column.
            let first = page.side(0, at, true);
            let right_margin = point(page.paragraph(0).right() + px(2.), first.y);
            for (name, to, end) in [
                ("the row", (0, at + row.len() - 2), at + row.len()),
                ("two words", (0, next - 3), next - 1),
                ("to below", (0, below - 2), below),
            ] {
                let to = page.side(to.0, to.1, false);
                let name = format!("{start}: {name}");
                page.points(&name, first, 1, to, &[(0, at..end)]);
                page.points(&format!("{name}, back"), to, 1, first, &[(0, at..end)]);
                page.points(
                    &format!("{name}, margin"),
                    right_margin,
                    1,
                    to,
                    &[(0, at..end)],
                );
            }
            page.between(&format!("{start}: from above"), (0, 7), (0, next - 1));
            page.between(&format!("{start}: paragraphs"), (0, next), (1, next - 1));
            let word = at + start.find("harbor").unwrap();
            page.click_drag(
                &format!("{start}: double click, on"),
                (0, word + 2),
                2,
                (0, hebrew + 2),
                &[(0, word..next - 1)],
            );
            page.click_drag(
                &format!("{start}: double click, back"),
                (0, hebrew + 2),
                2,
                (0, word + 2),
                &[(0, word..next - 1)],
            );
        });
    }
}

#[test]
fn drags_select_links_in_mixed_paragraphs() {
    for (name, before, middle, after) in [
        ("latin link in hebrew", HARBOR, "old harbor", TOWER),
        ("hebrew link in latin", "The old", HARBOR, "by the bay"),
    ] {
        styled(before, middle, after, |page| {
            for block in 0..2 {
                page.over(&format!("{name} {block}"), block, middle);
                page.over(&format!("{name} {block}, before"), block, before);
                page.over(&format!("{name} {block}, after"), block, after);
                let all = page.shown[block].clone();
                page.over(&format!("{name} {block}, all"), block, &all);
            }
        });
    }
}

/// Control: a word that breaks across two rows can end left of its start.
#[test]
fn a_drag_from_a_latin_word_on_two_rows_extends_it() {
    let word = "lighthouse".repeat(6);
    let text = format!("harbor.ledger.coast.tower.quiet.bay.{word} by the quiet bay");
    let other = "A small harbor on the coast";
    plain(&[&text, other], |page| {
        let word = page.find(0, &word);
        let letters = page.letters(0);
        let at = |offset: usize| letters.iter().find(|l| l.at.start == offset).unwrap();
        let (first, last) = (at(word.start), at(word.end - 1));
        assert!(first.row < last.row && first.cell.left() > last.cell.right() + px(40.));
        let quiet = page.find(0, "quiet bay").start..page.find(0, "quiet bay").start + 5;
        for (place, on) in [("first", word.start + 2), ("second", word.end - 2)] {
            page.click_drag(
                &format!("latin word, from its {place} row right"),
                (0, on),
                2,
                (0, quiet.start + 2),
                &[(0, word.start..quiet.end)],
            );
            page.click_drag(
                &format!("latin word, from its {place} row down"),
                (0, on),
                2,
                (1, 3),
                &[(0, word.start..text.len()), (1, 0..7)],
            );
            page.click_drag(
                &format!("latin word, from its {place} row left"),
                (0, on),
                2,
                (0, 9),
                &[(0, 7..word.end)],
            );
        }
    });
}

#[test]
fn drags_from_clicks_extend_hebrew_by_words_and_rows() {
    let text = long();
    plain(&[&text, &text, &text], |page| {
        // The second row of the middle paragraph, by words.
        let row = page.row(1, 1);
        let words: Vec<_> = text[row.clone()]
            .split(' ')
            .scan(row.start, |at, word| {
                let start = *at;
                *at += word.len() + 1;
                Some(start..start + word.len())
            })
            .collect();
        let (before, word, after) = (&words[1], &words[3], &words[5]);
        for (name, to, expected) in [
            ("on", after.start + 2, word.start..after.end),
            ("back", before.start + 2, before.start..word.end),
        ] {
            page.click_drag(
                &format!("hebrew double click, {name}"),
                (1, word.start + 2),
                2,
                (1, to),
                &[(1, expected)],
            );
        }
        page.click_drag(
            "hebrew double click, down",
            (1, word.start + 2),
            2,
            (2, words[3].start + 2),
            &[(1, word.start..text.len()), (2, 0..word.end)],
        );
        page.click_drag(
            "hebrew double click, up",
            (1, word.start + 2),
            2,
            (0, words[3].start + 2),
            &[(0, word.start..text.len()), (1, 0..word.end)],
        );
        // A triple click takes the paragraph, and a drag from it whole rows.
        page.click_drag(
            "hebrew triple click, down",
            (1, word.start + 2),
            3,
            (2, word.start + 2),
            &[(1, 0..text.len()), (2, 0..row.end)],
        );
        page.click_drag(
            "hebrew triple click, up",
            (1, word.start + 2),
            3,
            (0, word.start + 2),
            &[(0, row.start..text.len()), (1, 0..text.len())],
        );
        for to in [words[0].start, words[5].start] {
            page.click_drag(
                "hebrew triple click, inside",
                (1, word.start + 2),
                3,
                (1, to),
                &[(1, 0..text.len())],
            );
        }
    });
}

#[test]
fn drags_from_clicks_keep_a_word_of_the_other_direction() {
    let hebrew_first = format!("{HARBOR} old harbor {TOWER}");
    let latin_first = format!("The old {HARBOR} by the bay");
    plain(&[&hebrew_first, &latin_first], |page| {
        for (block, phrase) in [(0, "old harbor"), (1, HARBOR)] {
            let phrase = page.find(block, phrase);
            let text = page.shown[block].clone();
            let first = text[phrase.clone()].split(' ').next().unwrap().len();
            let last = text[phrase.clone()].rsplit(' ').next().unwrap().len();
            for word in [
                phrase.start..phrase.start + first,
                phrase.end - last..phrase.end,
            ] {
                let end = text.len();
                for (to, expected) in [(end - 1, word.start..end), (0, 0..word.end)] {
                    let name = format!("mixed {block}, {:?} to {to}", &text[word.clone()]);
                    let expected = [(block, expected)];
                    page.click_drag(&name, (block, word.start), 2, (block, to), &expected);
                }
            }
        }
    });
}

/// The words of `text` from byte `start` on.
fn words_of(text: &str, start: usize) -> Vec<Range<usize>> {
    let starts = text.split(' ').scan(start, |at, word| {
        let from = *at;
        *at += word.len() + 1;
        Some(from..from + word.len())
    });
    starts.collect()
}

/// One, two and three clicks on a row of Hebrew, of Latin and of both, in a
/// right-to-left and in a left-to-right paragraph, then a drag to each side.
#[test]
fn drags_from_one_two_and_three_clicks_in_every_direction() {
    let hebrew = "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5d2}\u{5d1}\u{5d5}\u{5d4}";
    let h: Vec<_> = hebrew.split(' ').collect();
    let latin = "cat dog pig";
    for rtl in [true, false] {
        let rows = if rtl {
            [
                hebrew.into(),
                latin.into(),
                format!("{} dog {}", h[0], h[2]),
            ]
        } else {
            [latin.into(), hebrew.into(), format!("cat {} pig", h[1])]
        };
        let side = if rtl { hebrew } else { latin };
        let shown = rows.join("\n");
        let note = [side.into(), rows.join("\\\n"), side.into()];
        with_page(&note, &[side, &shown, side], |page| {
            let near = words_of(side, 0)[1].clone();
            let mut start = 0;
            for (ix, row) in rows.iter().enumerate() {
                let words = words_of(row, start);
                let row = start..start + row.len();
                start = row.end + 1;
                let kind = if ix == 2 {
                    "mixed"
                } else if rtl == (ix == 0) {
                    "hebrew"
                } else {
                    "latin"
                };
                // Whether the word after the middle one is drawn right of it.
                let next_is_right = match kind {
                    "hebrew" => false,
                    "latin" => true,
                    _ => !rtl,
                };
                // Whether `word` itself is right-to-left: `words[1]` is "dog"
                // in both `"latin"` and `"mixed"` when `rtl` is true, and
                // Hebrew in both `"hebrew"` and `"mixed"` when `rtl` is false.
                let word_rtl = match kind {
                    "hebrew" => true,
                    "latin" => false,
                    _ => !rtl,
                };
                let word = &words[1];
                for count in 1..=3 {
                    for way in ["right", "left", "up", "down"] {
                        let dir = if rtl { "rtl" } else { "ltr" };
                        let name = format!("cell {dir} {kind} x{count} {way}");
                        let across = way == "right" || way == "left";
                        let onward = (way == "right") == next_is_right;
                        let next = &words[if onward { 2 } else { 0 }];
                        let expected = match way {
                            _ if across && count == 3 => vec![(1, 0..shown.len())],
                            _ if across && onward => vec![(1, word.start..next.end)],
                            _ if across => vec![(1, next.start..word.end)],
                            "down" => {
                                let (from, to) = if count == 3 {
                                    (0, side.len())
                                } else {
                                    (word.start, near.end)
                                };
                                vec![(1, from..shown.len()), (2, 0..to)]
                            }
                            _ => {
                                let (from, to) = if count == 3 {
                                    (0, shown.len())
                                } else {
                                    (near.start, word.end)
                                };
                                vec![(0, from..side.len()), (1, 0..to)]
                            }
                        };
                        // One click takes the word when the drag starts at its
                        // logical leading edge (onward/down) or logical
                        // trailing edge (backward/up).
                        let extends_forward = if across { onward } else { way == "down" };
                        let from_left = if extends_forward { !word_rtl } else { word_rtl };
                        let from = if count == 1 {
                            page.end_of(1, word, from_left)
                        } else {
                            page.middle(1, word.start)
                        };
                        let to = match way {
                            "right" | "left" => page.end_of(1, next, way == "left"),
                            "down" => page.end_of(2, &near, rtl),
                            _ => page.end_of(0, &near, !rtl),
                        };
                        page.points(&name, from, count, to, &expected);
                    }
                }
            }
        });
    }
}

/// Pieces of a right-to-left paragraph with no right-to-left letter.
#[test]
fn drags_keep_a_latin_word_of_code_a_link_or_a_number_in_hebrew() {
    let word = |text: &str, ix: usize| text.split(' ').nth(ix).unwrap().to_owned();
    let side = format!("{} {}", word(HARBOR, 0), word(HARBOR, 1));
    let rows = [&side, "cat dog", "old harbor", "123 456", &side];
    let shown = rows.join("\n");
    let line = format!("{} cat dog {}", word(HARBOR, 0), word(HARBOR, 1));
    let note = [
        side.clone(),
        format!("{side}\\\n`cat dog`\\\n[old harbor]({LINK})\\\n**123 456**\\\n{side}"),
        side.clone(),
        line.replace("cat dog", "`cat dog`"),
        side.clone(),
    ];
    with_page(&note, &[&side, &shown, &side, &line, &side], |page| {
        page.bold[1] = page.find(1, "123 456");
        page.unplaced[1] = page.find(1, "cat dog");
        let near = words_of(&side, 0);
        for (block, row, text) in [
            (1, 1, "cat dog"),
            (1, 2, "old harbor"),
            (1, 3, "123 456"),
            (3, 0, "cat dog"),
        ] {
            let piece = page.find(block, text);
            let end = page.shown[block].len();
            let at = if text == "cat dog" {
                let right = if row == 0 {
                    page.end_of(block, &(0..word(HARBOR, 0).len()), true).x - px(4.)
                } else {
                    page.paragraph(block).right()
                };
                let code = page.code_box(block, row, text, right);
                let at = |part| point(code.left() + code.size.width * part, code.center().y);
                [at(0.22), at(0.78)]
            } else {
                let words = words_of(text, piece.start);
                [
                    page.middle(block, words[0].start),
                    page.middle(block, words[1].start),
                ]
            };
            for (ix, from) in at.into_iter().enumerate() {
                let name = format!("{block}, {:?} ", word(text, ix));
                let above = page.middle(block - 1, near[1].start);
                let below = page.middle(block + 1, near[0].start);
                let taken = words_of(text, piece.start)[ix].clone();
                let up = [(block - 1, near[1].clone()), (block, 0..taken.end)];
                let down = [(block, taken.start..end), (block + 1, near[0].clone())];
                page.points(&(name.clone() + "up"), from, 2, above, &up);
                page.points(&(name.clone() + "down"), from, 2, below, &down);
                page.points(
                    &(name.clone() + "to its neighbor"),
                    from,
                    2,
                    at[1 - ix],
                    &[(block, piece.clone())],
                );
                // From the text above to this word.
                page.points(&(name.clone() + "from above"), above, 2, from, &up);
                if block == 3 {
                    let first = page.middle(3, 0);
                    let last = point(at[0].x - px(45.), first.y);
                    page.points(
                        &(name.clone() + "right"),
                        from,
                        2,
                        first,
                        &[(3, 0..taken.end)],
                    );
                    page.points(&(name + "left"), from, 2, last, &[(3, taken.start..end)]);
                }
            }
        }
    });
}

/// Control: the same drags in Latin paragraphs.
#[test]
fn drags_select_latin_text() {
    let text = "A small harbor on the coast and a tall tower by the bay. ".repeat(4);
    let text = text.trim();
    plain(&[text, text], |page| {
        page.over("latin, words", 0, "small harbor");
        page.over("latin, part of a word", 0, "arbo");
        page.clicks("latin, double click", 0, "harbor", 2, "harbor");
        page.clicks("latin, triple click", 0, "harbor", 3, text);
        let second = page
            .letters(0)
            .iter()
            .find(|l| l.row == 1)
            .unwrap()
            .at
            .start;
        let to = second + text[second..].find("the").unwrap() + 3;
        page.between("latin, two rows", (0, 2), (0, to));
        page.between("latin, two paragraphs", (0, second), (1, 14));
    });
    styled("A small harbor", "on the coast", "by the bay", |page| {
        for block in 0..2 {
            page.over(
                &format!("latin link or bold {block}"),
                block,
                "on the coast",
            );
            page.over(
                &format!("latin across {block}"),
                block,
                "harbor on the coast by",
            );
        }
    });
    with_page(
        &["A small `harbor on` the coast".into()],
        &["A small harbor on the coast"],
        |page| {
            // Past the end of the row.
            let from = page.find(0, "small").start;
            let start = page.side(0, from, true);
            let end = point(page.paragraph(0).right() - px(4.), start.y);
            let taken = [(0, from..page.shown[0].len())];
            for (name, a, b) in [("forward", start, end), ("backward", end, start)] {
                page.deselect();
                let before = page.quads();
                page.drag(a, b, 1);
                page.expect(&format!("latin across code, {name}"), &before, &taken);
            }
        },
    );
}

#[test]
fn pointer_finds_hebrew_links() {
    styled(HARBOR, TOWER, SEA, |page| {
        let link = page.find(0, TOWER);
        for letter in page.letters(0) {
            let at = letter.cell.center();
            page.visual
                .simulate_mouse_move(at, None, Modifiers::default());
            page.draw();
            let reader = page.reader.clone();
            let found = page
                .visual
                .update(|_, cx| reader.pointer_link_contains(LINK, cx));
            if found != link.contains(&letter.at.start) {
                page.failures.push(format!(
                    "byte {} of the link line: {found}",
                    letter.at.start
                ));
            }
        }
        println!("CASE link pointer: {:?}", page.failures);
    });
}

#[test]
fn find_marks_the_hebrew_it_found() {
    let text = format!("{HARBOR} {TOWER} {SEA}");
    let note = [text.clone(), format!("{HARBOR} [{TOWER}]({LINK}) {SEA}")];
    with_page(&note, &[&text, &text], |page| {
        page.deselect();
        let before = page.quads();
        page.visual.simulate_keystrokes("ctrl-f");
        page.draw();
        page.visual.simulate_input(TOWER);
        page.draw();
        let marks = page.quads();
        for block in 0..2 {
            let found = page.find(block, TOWER);
            let area = page.paragraph(block);
            let marks: Vec<_> = marks
                .iter()
                .filter(|mark| !before.contains(mark) && area.contains(&mark.center()))
                .filter(|mark| mark.size.height < px(60.))
                .collect();
            for letter in page.letters(block) {
                let marked = marks
                    .iter()
                    .any(|mark| mark.contains(&letter.cell.center()));
                if marked != found.contains(&letter.at.start) {
                    page.failures.push(format!(
                        "find, paragraph {block}, byte {}: {marked}",
                        letter.at.start
                    ));
                }
            }
        }
        println!("CASE find marks: {:?}", page.failures);
    });
}

/// #4580: in a Hebrew line with Latin links and bold text, a mouse selection
/// across pieces follows the pointer inside the first and last Latin piece
/// using the browser rule (each Latin piece starts at its left edge and ends at
/// its right edge; the selection is the single logical range between the anchor
/// and cursor offsets), copies exact plain and Markdown text to the clipboard,
/// and leaves LTR lines without Hebrew unchanged.
#[test]
fn drags_follow_pointer_inside_latin_words_in_hebrew_line() {
    let hebrew_note = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} [world](https://example.com) \u{5d6}\u{5d4} [[note|internal link]] \u{5e2}\u{5dd} **bold text** \u{5d5}\u{5d2}\u{5dd}";
    let hebrew_shown = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} world \u{5d6}\u{5d4} internal link \u{5e2}\u{5dd} bold text \u{5d5}\u{5d2}\u{5dd}";
    let hebrew_internal_note = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} [world](Note.md) \u{5d6}\u{5d4} [[note|internal link]] \u{5e2}\u{5dd} **bold text** \u{5d5}\u{5d2}\u{5dd}";
    let ltr_note =
        "Hello [world](https://example.com) this is [[note|internal link]] with **bold text** too";
    let ltr_shown = "Hello world this is internal link with bold text too";

    with_page(
        &[
            hebrew_note.to_owned(),
            hebrew_internal_note.to_owned(),
            ltr_note.to_owned(),
        ],
        &[hebrew_shown, hebrew_shown, ltr_shown],
        |page| {
            for block in 0..3 {
                page.bold[block] = page.find(block, "bold text");
            }
            page.arrows[0] = vec![page.find(0, "world").end];
            page.arrows[2] = vec![page.find(2, "world").end];

            // Positive control: our independent letter positions hit the exact
            // external and internal links on both the Hebrew and LTR lines.
            for (block, label) in [(0, "hebrew"), (2, "ltr")] {
                let world = page.find(block, "world");
                let internal = page.find(block, "internal link");
                for (offset, target) in [
                    (world.start, "https://example.com"),
                    (world.end - 1, "https://example.com"),
                    (internal.start, "Note.md"),
                    (internal.end - 1, "Note.md"),
                ] {
                    let at = page.middle(block, offset);
                    page.visual
                        .simulate_mouse_move(at, None, Modifiers::default());
                    page.draw();
                    let reader = page.reader.clone();
                    let hit = page
                        .visual
                        .update(|_, cx| reader.pointer_link_contains(target, cx));
                    if !hit {
                        page.failures.push(format!(
                            "{label} block {block} byte {offset} at {at:?} did not hit {target}"
                        ));
                    }
                }
                page.leave();
            }

            let check_clipboard = |page: &mut Page,
                                   name: &str,
                                   want_plain: &str,
                                   want_markdown: Option<&str>| {
                page.visual.update(|_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
                });
                page.visual.simulate_keystrokes("ctrl-c");
                page.draw();
                let plain = page
                    .visual
                    .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                    .unwrap_or_default();
                if plain != want_plain {
                    page.failures.push(format!(
                        "{name}: plain clipboard wanted {want_plain:?}, got {plain:?}"
                    ));
                }
                if let Some(want_md) = want_markdown {
                    page.visual.update(|_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
                    });
                    page.visual.simulate_keystrokes("secondary-shift-c");
                    page.draw();
                    let md = page
                        .visual
                        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                        .unwrap_or_default();
                    println!(
                        "CLIP {name}: plain={plain:?} (want {want_plain:?}), md={md:?} (want {want_md:?})"
                    );
                    if md != want_md {
                        page.failures.push(format!(
                            "{name}: markdown clipboard wanted {want_md:?}, got {md:?}"
                        ));
                    }
                } else {
                    println!("CLIP {name}: plain={plain:?} (want {want_plain:?})");
                }
            };

            // Inside one piece: exact edges and plain clipboard copy on both RTL and LTR lines.
            for (block, label) in [(0, "hebrew-ext"), (1, "hebrew-int"), (2, "ltr")] {
                for piece in ["wo", "ld", "bold", "text"] {
                    let range = page.find(block, piece);
                    let start = page.side(block, range.start, true);
                    let end = page.side(block, range.end - 1, false);
                    page.deselect();
                    let before = page.quads();
                    page.drag(start, end, 1);
                    page.expect(
                        &format!("{label} single piece {piece:?}"),
                        &before,
                        &[(block, range)],
                    );
                    check_clipboard(
                        page,
                        &format!("{label} single piece {piece:?}"),
                        piece,
                        None,
                    );
                }
            }

            // Pure LTR control line: cross-piece drags from left/middle/right of `world`
            // to left/middle/right of `bold text`, plus exact clipboard verification.
            {
                let world = page.find(2, "world");
                let bold = page.find(2, "bold text");
                for (case, from_byte, to_byte, want_plain, want_md) in [
                    (
                        "ltr left-of-world to right-of-text",
                        world.start,
                        bold.end,
                        "world this is internal link with bold text",
                        "[world](https://example.com) this is [internal link](okilum://open/Note.md) with **bold text**",
                    ),
                    (
                        "ltr mid-world to mid-bold-text",
                        world.start + 2,
                        bold.start + 4,
                        "rld this is internal link with bold",
                        "[rld](https://example.com) this is [internal link](okilum://open/Note.md) with **bold**",
                    ),
                    (
                        "ltr right-of-world to left-of-bold",
                        world.end,
                        bold.start,
                        "this is internal link with",
                        " this is [internal link](okilum://open/Note.md) with ",
                    ),
                ] {
                    let a = if from_byte == world.end {
                        page.side(2, world.end - 1, false)
                    } else {
                        page.side(2, from_byte, true)
                    };
                    let b = if to_byte == bold.start {
                        page.side(2, bold.start, true)
                    } else {
                        page.side(2, to_byte - 1, false)
                    };
                    for (dir, p1, p2) in [("forward", a, b), ("backward", b, a)] {
                        page.deselect();
                        let before = page.quads();
                        page.drag(p1, p2, 1);
                        page.expect(
                            &format!("{case} ({dir})"),
                            &before,
                            &[(2, from_byte..to_byte)],
                        );
                        check_clipboard(
                            page,
                            &format!("{case} ({dir})"),
                            want_plain,
                            Some(want_md),
                        );
                    }
                }
            }

            // Hebrew lines (#4580): both multi-piece (external link arrow) and single-piece.
            for (block, label, link_target) in [
                (0, "hebrew-ext", "https://example.com"),
                (1, "hebrew-int", "okilum://open/Note.md"),
            ] {
                let world = page.find(block, "world");
                let bold = page.find(block, "bold text");

                // 1) Left edge of `world` (its logical start) to right edge of `text`
                //    (its logical end): both `world` and `bold text` are selected whole.
                // 2) Middle of `world` (`rld`) to middle of `bold text` (`bold`):
                //    follows the pointer inside both Latin pieces (`rld ... bold`).
                // 3) Right edge of `world` (after `d`) to left edge of `bold` (before `b`):
                //    selects only the text logically between them (` זה internal link עם `).
                let md_all = format!(
                    "[world]({link_target}) \u{5d6}\u{5d4} [internal link](okilum://open/Note.md) \u{5e2}\u{5dd} **bold text**"
                );
                let md_mid = format!(
                    "[rld]({link_target}) \u{5d6}\u{5d4} [internal link](okilum://open/Note.md) \u{5e2}\u{5dd} **bold**"
                );
                let md_inner =
                    " \u{5d6}\u{5d4} [internal link](okilum://open/Note.md) \u{5e2}\u{5dd} "
                        .to_owned();
                for (case, from_byte, to_byte, want_plain, want_md) in [
                    (
                        "left-of-world to right-of-text",
                        world.start,
                        bold.end,
                        "world \u{5d6}\u{5d4} internal link \u{5e2}\u{5dd} bold text",
                        md_all,
                    ),
                    (
                        "mid-world to mid-bold-text",
                        world.start + 2,
                        bold.start + 4,
                        "rld \u{5d6}\u{5d4} internal link \u{5e2}\u{5dd} bold",
                        md_mid,
                    ),
                    (
                        "right-of-world to left-of-bold",
                        world.end,
                        bold.start,
                        "\u{5d6}\u{5d4} internal link \u{5e2}\u{5dd}",
                        md_inner,
                    ),
                ] {
                    let a = if from_byte == world.end {
                        page.side(block, world.end - 1, false)
                    } else {
                        page.side(block, from_byte, true)
                    };
                    let b = if to_byte == bold.start {
                        page.side(block, bold.start, true)
                    } else {
                        page.side(block, to_byte - 1, false)
                    };
                    for (dir, p1, p2) in [("forward", a, b), ("backward", b, a)] {
                        let name = format!("{label} {case} ({dir})");
                        page.deselect();
                        let before = page.quads();
                        page.drag(p1, p2, 1);
                        page.expect(&name, &before, &[(block, from_byte..to_byte)]);
                        check_clipboard(page, &name, want_plain, Some(&want_md));
                    }
                }

                // 4) Step-by-step pointer sweep across every letter of `world`
                //    and every letter of `bold text`.
                let anchor_in_bold = page.side(block, bold.start + 3, false); // after "bold"
                for step in 0..=5 {
                    let from_byte = world.start + step;
                    let p = if step == 5 {
                        page.side(block, world.end - 1, false)
                    } else {
                        page.side(block, from_byte, true)
                    };
                    let name = format!("{label} sweep world step {step}");
                    page.deselect();
                    let before = page.quads();
                    page.drag(p, anchor_in_bold, 1);
                    page.expect(&name, &before, &[(block, from_byte..bold.start + 4)]);
                    let plain_start = if step == 5 { from_byte + 1 } else { from_byte };
                    check_clipboard(
                        page,
                        &name,
                        &hebrew_shown[plain_start..bold.start + 4],
                        None,
                    );
                }

                let anchor_in_world = page.side(block, world.start + 2, true); // before "rld"
                for step in [0usize, 1, 2, 3, 4, 6, 7, 8, 9] {
                    let to_byte = bold.start + step;
                    let p = if step == 0 {
                        page.side(block, bold.start, true)
                    } else {
                        page.side(block, to_byte - 1, false)
                    };
                    let name = format!("{label} sweep bold-text step {step}");
                    page.deselect();
                    let before = page.quads();
                    page.drag(anchor_in_world, p, 1);
                    page.expect(&name, &before, &[(block, world.start + 2..to_byte)]);
                    let plain_end = if step == 0 { to_byte - 1 } else { to_byte };
                    check_clipboard(page, &name, &hebrew_shown[world.start + 2..plain_end], None);
                }
            }

            // Multi-paragraph clipboard check verifying exact `\n` / `\n\n` line endings without trimming.
            {
                let bold1 = page.find(1, "bold text");
                let world2 = page.find(2, "world");
                let from = page.side(1, bold1.start + 5, true); // before "text" in block 1
                let to = page.side(2, world2.end - 1, false); // after "world" in block 2
                page.deselect();
                let before = page.quads();
                page.drag(from, to, 1);
                page.expect(
                    "multi-paragraph line endings",
                    &before,
                    &[(1, bold1.start + 5..hebrew_shown.len()), (2, 0..world2.end)],
                );
                check_clipboard(
                    page,
                    "multi-paragraph line endings",
                    "text \u{5d5}\u{5d2}\u{5dd}\nHello world",
                    Some("**text** \u{5d5}\u{5d2}\u{5dd}\n\nHello [world](https://example.com)"),
                );
            }
        },
    );
}

/// Inline code in a Hebrew line is shaped in its own BiDi context (`abc אבג !?`
/// has an LTR base), so dragging inside the Hebrew run of the code span follows
/// each letter's true visual direction without misfiring on trailing neutrals.
#[test]
fn inline_code_with_mixed_bidi_in_hebrew_row_keeps_its_own_ltr_shaping_base() {
    let code = "abc \u{5d0}\u{5d1}\u{5d2} !?";
    let note = format!("\u{5d0}\u{5d1} `{code}` \u{5d2}\u{5d3}");
    let shown = format!("\u{5d0}\u{5d1} {code} \u{5d2}\u{5d3}");
    with_page(&[note], &[&shown], |page| {
        let code_offset = page.find(0, code).start;
        page.unplaced[0] = code_offset..code_offset + code.len();
        let area = page.paragraph(0);

        let code_quad = page
            .quads()
            .into_iter()
            .find(|q| area.contains(&q.center()) && q.size.width > px(40.) && q.size.height <= ROW)
            .expect("painted inline code box");

        // Compute the exact glyph cells of `code` inside its painted box using the real font system.
        let code_cells: Vec<(Range<usize>, Pixels, Pixels)> = page.visual.update(|window, cx| {
            let mono = gpui_base::Theme::global(cx).tokens.typography.mono.clone();
            let mut code_font = font(mono);
            code_font.fallbacks = window.text_style().font_fallbacks;
            code_font.features = FontFeatures(vec![("calt".into(), 0)].into());
            let code_run = TextRun {
                len: code.len(),
                font: code_font,
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window.text_system().shape_line(
                code.to_owned().into(),
                px(BODY_FONT_SIZE * 0.875),
                &[code_run],
                None,
            );
            assert!(
                (code_quad.size.width - (line.width() + px(8.))).abs() < px(1.),
                "shaped code width {:?} + 8px padding must match painted code box {:?}",
                line.width(),
                code_quad.size.width
            );
            let code_left = code_quad.left() + (code_quad.size.width - line.width()) * 0.5;
            let mut glyphs: Vec<_> = line
                .runs
                .iter()
                .flat_map(|run| &run.glyphs)
                .map(|g| (g.position.x, g.index))
                .collect();
            glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
            glyphs
                .iter()
                .enumerate()
                .map(|(ix, &(x, at))| {
                    let ch = code[at..].chars().next().unwrap();
                    let next_x = glyphs.get(ix + 1).map_or(line.width(), |next| next.0);
                    (
                        code_offset + at..code_offset + at + ch.len_utf8(),
                        code_left + x,
                        code_left + next_x,
                    )
                })
                .collect()
        });

        let y = area.top() + ROW * 0.5;
        let cell_of = |byte: usize| {
            code_cells
                .iter()
                .find(|(r, _, _)| r.start == byte)
                .unwrap_or_else(|| panic!("code cell at byte {byte}"))
        };
        let right_half = |byte: usize| {
            let (_, left, right) = cell_of(byte);
            point(*right - (*right - *left) * 0.2, y)
        };
        let left_half = |byte: usize| {
            let (_, left, right) = cell_of(byte);
            point(*left + (*right - *left) * 0.2, y)
        };

        let alef = code_offset + code.find('\u{5d0}').unwrap();
        let bet = code_offset + code.find('\u{5d1}').unwrap();
        let gimel = code_offset + code.find('\u{5d2}').unwrap();
        let bang = code_offset + code.find('!').unwrap();
        let qmark = code_offset + code.find('?').unwrap();

        // Reviewer regression case: dragging from the right half of `ב` to the
        // right half of neighboring `א` inside inline code selects `א` (not `ב`).
        let assert_copied =
            |page: &mut Page, label: &str, a: Point<Pixels>, b: Point<Pixels>, want: &str| {
                for (dir, p1, p2) in [("forward", a, b), ("backward", b, a)] {
                    page.deselect();
                    page.drag(p1, p2, 1);
                    let reader = page.reader.clone();
                    let selected = page.visual.update(|_, cx| reader.selected_text(cx));
                    let want_selected = format!("{want}\n");
                    if selected != want_selected {
                        page.failures.push(format!(
                            "{label} ({dir}): selected wanted {want_selected:?}, got {selected:?}"
                        ));
                    }
                    page.visual.update(|_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
                    });
                    page.visual.simulate_keystrokes("ctrl-c");
                    page.draw();
                    let copied = page
                        .visual
                        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                        .unwrap_or_default();
                    if copied != want {
                        page.failures.push(format!(
                            "{label} ({dir}): clipboard wanted {want:?}, got {copied:?}"
                        ));
                    }
                }
            };

        assert_copied(
            page,
            "right-of-bet to right-of-alef",
            right_half(bet),
            right_half(alef),
            "\u{5d0}",
        );
        assert_copied(
            page,
            "right-of-gimel to right-of-bet",
            right_half(gimel),
            right_half(bet),
            "\u{5d1}",
        );
        assert_copied(
            page,
            "left-of-gimel to right-of-gimel",
            left_half(gimel),
            right_half(gimel),
            "\u{5d2}",
        );
        assert_copied(
            page,
            "trailing punctuation !?",
            left_half(bang),
            right_half(qmark),
            "!?",
        );
    });
}

/// Inline code horizontal padding (`4 px` on each side) must not widen the
/// first or last glyph cell and shift its hit-test midpoint outward by `2 px`.
#[test]
fn inline_code_outer_letters_keep_exact_midpoints_in_hebrew_row() {
    let ltr_code = "abc";
    let rtl_code = "\u{5d2}\u{5d3}\u{5d4}";
    let notes = [
        format!("\u{5d0}\u{5d1} `{ltr_code}` \u{5d2}\u{5d3}"),
        format!("\u{5d0}\u{5d1} `{rtl_code}` \u{5d5}\u{5d6}"),
    ];
    let shown = [
        format!("\u{5d0}\u{5d1} {ltr_code} \u{5d2}\u{5d3}"),
        format!("\u{5d0}\u{5d1} {rtl_code} \u{5d5}\u{5d6}"),
    ];
    with_page(&notes, &[&shown[0], &shown[1]], |page| {
        for (block, code) in [(0, ltr_code), (1, rtl_code)] {
            let code_offset = page.find(block, code).start;
            page.unplaced[block] = code_offset..code_offset + code.len();
        }

        let measure_code_cells = |page: &mut Page,
                                  block: usize,
                                  code: &str|
         -> (Bounds<Pixels>, Vec<(char, Pixels, Pixels)>) {
            let area = page.paragraph(block);
            let code_quad = page
                .quads()
                .into_iter()
                .find(|q| {
                    area.contains(&q.center()) && q.size.width > px(12.) && q.size.height <= ROW
                })
                .unwrap_or_else(|| panic!("painted inline code box in block {block}"));
            let cells = page.visual.update(|window, cx| {
                let mono = gpui_base::Theme::global(cx).tokens.typography.mono.clone();
                let mut code_font = font(mono);
                code_font.fallbacks = window.text_style().font_fallbacks;
                let code_run = TextRun {
                    len: code.len(),
                    font: code_font,
                    color: black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    code.to_owned().into(),
                    px(BODY_FONT_SIZE * 0.875),
                    &[code_run],
                    None,
                );
                assert!(
                    (code_quad.size.width - (line.width() + px(8.))).abs() < px(1.),
                    "shaped code width {:?} + 8px padding must match painted code box {:?}",
                    line.width(),
                    code_quad.size.width
                );
                let code_left = code_quad.left() + (code_quad.size.width - line.width()) * 0.5;
                let mut glyphs: Vec<_> = line
                    .runs
                    .iter()
                    .flat_map(|run| &run.glyphs)
                    .map(|g| (g.position.x, g.index))
                    .collect();
                glyphs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                glyphs
                    .iter()
                    .enumerate()
                    .map(|(ix, &(x, at))| {
                        let ch = code[at..].chars().next().unwrap();
                        let next_x = glyphs.get(ix + 1).map_or(line.width(), |next| next.0);
                        (ch, code_left + x, code_left + next_x)
                    })
                    .collect()
            });
            (code_quad, cells)
        };

        let assert_copied =
            |page: &mut Page, label: &str, a: Point<Pixels>, b: Point<Pixels>, want: &str| {
                for (dir, p1, p2) in [("forward", a, b), ("backward", b, a)] {
                    page.deselect();
                    page.drag(p1, p2, 1);
                    let reader = page.reader.clone();
                    let selected = page.visual.update(|_, cx| reader.selected_text(cx));
                    let want_selected = format!("{want}\n");
                    if selected != want_selected {
                        page.failures.push(format!(
                            "{label} ({dir}): selected wanted {want_selected:?}, got {selected:?}"
                        ));
                    }
                    page.visual.update(|_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
                    });
                    page.visual.simulate_keystrokes("ctrl-c");
                    page.draw();
                    let copied = page
                        .visual
                        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
                        .unwrap_or_default();
                    if copied != want {
                        page.failures.push(format!(
                            "{label} ({dir}): clipboard wanted {want:?}, got {copied:?}"
                        ));
                    }
                }
            };

        // Block 0: `אב `abc` גד` — LTR outer letters `a` (left) and `c` (right).
        let (ltr_quad, ltr_cells) = measure_code_cells(page, 0, ltr_code);
        let y0 = page.paragraph(0).top() + ROW * 0.5;
        let ltr_at = |target: char, frac_from_left: f32| {
            let &(_, left, right) = ltr_cells
                .iter()
                .find(|&&(ch, _, _)| ch == target)
                .unwrap_or_else(|| panic!("glyph {target:?}"));
            point(left + (right - left) * frac_from_left, y0)
        };

        assert_copied(
            page,
            "ltr code: 40% of `a` to end of `b`",
            ltr_at('a', 0.4),
            ltr_at('b', 0.8),
            "ab",
        );
        assert_copied(
            page,
            "ltr code: 60% of `a` to end of `b`",
            ltr_at('a', 0.6),
            ltr_at('b', 0.8),
            "b",
        );
        assert_copied(
            page,
            "ltr code: start of `b` to 60% of `c` (40% from right edge)",
            ltr_at('b', 0.2),
            ltr_at('c', 0.6),
            "bc",
        );
        assert_copied(
            page,
            "ltr code: start of `b` to 40% of `c` (60% from right edge)",
            ltr_at('b', 0.2),
            ltr_at('c', 0.4),
            "b",
        );
        assert_copied(
            page,
            "ltr code: left 4px padding to end of `b`",
            point(ltr_quad.left() + px(1.), y0),
            ltr_at('b', 0.8),
            "ab",
        );
        assert_copied(
            page,
            "ltr code: start of `b` to right 4px padding",
            ltr_at('b', 0.2),
            point(ltr_quad.right() - px(1.), y0),
            "bc",
        );

        // Block 1: `אב `גדה` וז` — RTL outer letters `ה` (leftmost) and `ג` (rightmost).
        let (rtl_quad, rtl_cells) = measure_code_cells(page, 1, rtl_code);
        let y1 = page.paragraph(1).top() + ROW * 0.5;
        let rtl_at = |target: char, frac_from_left: f32| {
            let &(_, left, right) = rtl_cells
                .iter()
                .find(|&&(ch, _, _)| ch == target)
                .unwrap_or_else(|| panic!("glyph {target:?}"));
            point(left + (right - left) * frac_from_left, y1)
        };

        assert_copied(
            page,
            "rtl code: 40% inward from right edge of `ג` to trailing side of `ד`",
            rtl_at('\u{5d2}', 0.6),
            rtl_at('\u{5d3}', 0.2),
            "\u{5d2}\u{5d3}",
        );
        assert_copied(
            page,
            "rtl code: 60% inward from right edge of `ג` to trailing side of `ד`",
            rtl_at('\u{5d2}', 0.4),
            rtl_at('\u{5d3}', 0.2),
            "\u{5d3}",
        );
        assert_copied(
            page,
            "rtl code: leading side of `ד` to 40% inward from left edge of `ה`",
            rtl_at('\u{5d3}', 0.8),
            rtl_at('\u{5d4}', 0.4),
            "\u{5d3}\u{5d4}",
        );
        assert_copied(
            page,
            "rtl code: leading side of `ד` to 60% inward from left edge of `ה`",
            rtl_at('\u{5d3}', 0.8),
            rtl_at('\u{5d4}', 0.6),
            "\u{5d3}",
        );
        assert_copied(
            page,
            "rtl code: right 4px padding to trailing side of `ד`",
            point(rtl_quad.right() - px(1.), y1),
            rtl_at('\u{5d3}', 0.2),
            "\u{5d2}\u{5d3}",
        );
        assert_copied(
            page,
            "rtl code: leading side of `ד` to left 4px padding",
            rtl_at('\u{5d3}', 0.8),
            point(rtl_quad.left() + px(1.), y1),
            "\u{5d3}\u{5d4}",
        );
    });
}

/// Touch selection handles sit at the logical start and logical end of the
/// selected range (`"אב cat dog גד"`, selecting from `"ca|t"` to `"|ד"` places
/// the start handle after `"ca"`, not after `"dog"`).
#[test]
fn touch_handles_sit_at_logical_endpoints_in_mixed_hebrew_line() {
    let shown = "\u{5d0}\u{5d1} cat dog \u{5d2}\u{5d3}";
    let notes = [
        shown.to_owned(),
        "\u{5d0}\u{5d1} **cat dog** \u{5d2}\u{5d3}".to_owned(),
    ];
    with_page(&notes, &[shown, shown], |page| {
        page.bold[1] = page.find(1, "cat dog");
        for (block, label) in [(0, "plain"), (1, "bold")] {
            let letters = page.letters(block);
            let cell_at = |byte: usize| {
                letters
                    .iter()
                    .find(|l| l.at.contains(&byte))
                    .unwrap_or_else(|| panic!("letter at byte {byte}"))
                    .cell
            };
            let t_byte = shown.find('t').unwrap();
            let g_byte = shown.find('g').unwrap();
            let gimel_byte = shown.find('\u{5d2}').unwrap();
            let t_cell = cell_at(t_byte);
            let g_cell = cell_at(g_byte);
            let gimel_cell = cell_at(gimel_byte);

            page.deselect();
            let tap = t_cell.center();
            for phase in [TouchPhase::Started, TouchPhase::Ended] {
                page.visual.simulate_event(LongPressEvent {
                    phase,
                    start_position: tap,
                    position: tap,
                });
                page.draw();
            }
            let start_handle = page
                .visual
                .update(|window, cx| gpui_base::TextSelection::touch_selection(window, cx))
                .expect("touch selection after long press")
                .start();
            page.visual.update(|window, cx| {
                gpui_base::TextSelection::begin_edge_drag(
                    gpui_base::SelectionEdge::Start,
                    start_handle.origin,
                    window,
                    cx,
                );
                gpui_base::TextSelection::update_edge_drag(
                    point(t_cell.left() + px(0.5), start_handle.origin.y),
                    window,
                    cx,
                );
                gpui_base::TextSelection::end_edge_drag(window, cx);
            });
            page.draw();

            let end_handle = page
                .visual
                .update(|window, cx| gpui_base::TextSelection::touch_selection(window, cx))
                .expect("touch selection after start drag")
                .end();
            page.visual.update(|window, cx| {
                gpui_base::TextSelection::begin_edge_drag(
                    gpui_base::SelectionEdge::End,
                    end_handle.origin,
                    window,
                    cx,
                );
                gpui_base::TextSelection::update_edge_drag(
                    point(gimel_cell.left() + px(0.5), end_handle.origin.y),
                    window,
                    cx,
                );
                gpui_base::TextSelection::end_edge_drag(window, cx);
            });
            page.draw();

            let reader = page.reader.clone();
            let selected = page.visual.update(|_, cx| reader.selected_text(cx));
            if selected != "t dog \u{5d2}\n" {
                page.failures.push(format!(
                    "{label}: selected wanted \"t dog \\u{{5d2}}\\n\", got {selected:?}"
                ));
            }
            let snapshot = page
                .visual
                .update(|window, cx| gpui_base::TextSelection::touch_selection(window, cx))
                .expect("touch selection handles active");
            if (snapshot.start().left() - t_cell.left()).abs() > px(1.5) {
                page.failures.push(format!(
                    "{label}: start handle wanted ca|t ({:?}), got {:?} (after dog is {:?})",
                    t_cell.left(),
                    snapshot.start().left(),
                    g_cell.right()
                ));
            }
            if (snapshot.end().left() - gimel_cell.left()).abs() > px(1.5) {
                page.failures.push(format!(
                    "{label}: end handle wanted |ד ({:?}), got {:?}",
                    gimel_cell.left(),
                    snapshot.end().left()
                ));
            }
        }
    });
}

/// A long paragraph with hundreds of styled Latin pieces and one Hebrew word at
/// the end keeps pure-Latin rows on the fast path while still selecting
/// accurately on the Latin rows, on the trailing Hebrew row, and across them.
#[test]
fn long_mixed_paragraph_with_trailing_hebrew_selects_and_measures_mouse_move() {
    // 140 clauses × 3 styled pieces (`plain `, `[linkN](Note.md)`, ` **boldN** `) ≈ 420 pieces,
    // followed by one Hebrew phrase at the end.
    let mut md = String::new();
    let mut shown = String::new();
    for i in 0..140 {
        md.push_str(&format!(
            "alpha{i:03} [link{i:03}](Note.md) **bold{i:03}** "
        ));
        shown.push_str(&format!("alpha{i:03} link{i:03} bold{i:03} "));
    }
    md.push_str("\u{5e9}\u{5dc}\u{5d5}\u{5dd} [world](Note.md) \u{5e2}\u{5d5}\u{5dc}\u{5dd}");
    shown.push_str("\u{5e9}\u{5dc}\u{5d5}\u{5dd} world \u{5e2}\u{5d5}\u{5dc}\u{5dd}");

    with_page(&[md], &[&shown], |page| {
        let area = page.paragraph(0);
        let top_y = area.top() + ROW * 0.5;
        let bottom_y = area.bottom() - ROW * 0.5;

        // Warm up mouse down on the first (pure-Latin) row, then time 40 single
        // mouse-move + frame-draw updates across the pure-Latin rows and 40
        // updates ending on the trailing Hebrew row.
        let down = point(area.left() + px(24.), top_y);
        page.press(down, 1);
        page.draw();

        let measure_moves = |page: &mut Page, y: Pixels| -> (std::time::Duration, Vec<u128>) {
            let mut samples_us = Vec::with_capacity(40);
            let total_start = std::time::Instant::now();
            for step in 1..=40 {
                let x = area.left() + px(30. + step as f32 * 8.);
                let t0 = std::time::Instant::now();
                page.visual.simulate_mouse_move(
                    point(x, y),
                    MouseButton::Left,
                    Modifiers::default(),
                );
                page.visual.run_until_parked();
                page.visual.update(|window, cx| {
                    window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                });
                samples_us.push(t0.elapsed().as_micros());
            }
            let total = total_start.elapsed();
            samples_us.sort_unstable();
            (total, samples_us)
        };

        let (latin_total, latin_us) = measure_moves(page, top_y + ROW * 3.);
        let (bidi_total, bidi_us) = measure_moves(page, bottom_y);
        page.release(point(area.left() + px(350.), bottom_y), 1);

        let reader = page.reader.clone();
        let selected = page.visual.update(|_, cx| reader.selected_text(cx));
        if !selected.contains("link001") || !selected.contains("\u{5e9}\u{5dc}\u{5d5}\u{5dd}") {
            page.failures.push(format!(
                "cross-row selection in 420-piece paragraph missed expected content: len={}",
                selected.len()
            ));
        }

        println!(
            "TIMING_4580_MIXED_TAIL latin_row_move: n=40 mean_us={} median_us={} p95_us={} total_ms={:.2}; \
             trailing_bidi_row_move: n=40 mean_us={} median_us={} p95_us={} total_ms={:.2}",
            latin_total.as_micros() / 40,
            latin_us[20],
            latin_us[38],
            latin_total.as_secs_f64() * 1000.0,
            bidi_total.as_micros() / 40,
            bidi_us[20],
            bidi_us[38],
            bidi_total.as_secs_f64() * 1000.0,
        );
    });

    // Also measure a 420-piece paragraph where every row mixes Hebrew and Latin pieces,
    // exercising once-per-move endpoint resolution vs once-per-piece.
    let mut all_bidi_md = String::new();
    let mut all_bidi_shown = String::new();
    for i in 0..140 {
        all_bidi_md.push_str(&format!(
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd} [link{i:03}](Note.md) **bold{i:03}** "
        ));
        all_bidi_shown.push_str(&format!(
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd} link{i:03} bold{i:03} "
        ));
    }
    with_page(&[all_bidi_md], &[all_bidi_shown.trim_end()], |page| {
        let area = page.paragraph(0);
        let top_y = area.top() + ROW * 0.5;
        let mid_y = area.top() + ROW * 10.5;
        let down = point(area.right() - px(30.), top_y);
        page.press(down, 1);
        page.draw();

        let mut samples_us = Vec::with_capacity(40);
        let total_start = std::time::Instant::now();
        for step in 1..=40 {
            let x = area.right() - px(30. + step as f32 * 8.);
            let t0 = std::time::Instant::now();
            page.visual.simulate_mouse_move(
                point(x, mid_y),
                MouseButton::Left,
                Modifiers::default(),
            );
            page.visual.run_until_parked();
            page.visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            samples_us.push(t0.elapsed().as_micros());
        }
        let total = total_start.elapsed();
        samples_us.sort_unstable();
        page.release(point(area.right() - px(350.), mid_y), 1);

        println!(
            "TIMING_4580_ALL_BIDI bidi_420_pieces_move: n=40 mean_us={} median_us={} p95_us={} total_ms={:.2}",
            total.as_micros() / 40,
            samples_us[20],
            samples_us[38],
            total.as_secs_f64() * 1000.0,
        );
    });
}
