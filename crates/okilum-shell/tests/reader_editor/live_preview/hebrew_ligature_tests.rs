//! #4408: in Source every character of a right-to-left row is drawn in its own
//! place. The code font draws `**` and `//` as one wide glyph made for left to
//! right, which covered the letter beside it. Shaped with the platform's fonts,
//! and what is checked is the ink of the glyphs the shaper returned.
use super::tests::viewport;
use super::typing_cost_tests::{open_note, Note};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell_kit::brand::MONO_FONT;
use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, Mutex};

/// "a small harbor on the coast " and "a tall lighthouse" in Hebrew.
pub(super) const WORDS: &str =
    "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3} ";
pub(super) const TOWER: &str =
    "\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8} \u{5d2}\u{5d1}\u{5d5}\u{5d4}";
/// Glyphs are drawn this much larger to measure their ink.
const ZOOM: f32 = 8.;

/// A glyph of a shaped row, in pixels from the left end of the row.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Glyph {
    /// Its first byte in the row.
    pub index: usize,
    pub left: f32,
    /// `None` when it draws nothing.
    pub ink: Option<(f32, f32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shaped {
    pub text: String,
    /// All of it is in Okilum's code font.
    pub code: bool,
    pub width: f32,
    pub glyphs: Vec<Glyph>,
}

/// The platform's text system, which also keeps every line it shapes.
struct Recorder {
    shaper: Arc<dyn PlatformTextSystem>,
    code_fonts: Mutex<HashSet<FontId>>,
    lines: Arc<Mutex<Vec<Shaped>>>,
}

impl Recorder {
    fn ink(&self, font_id: FontId, glyph: &ShapedGlyph, font_size: Pixels) -> Option<(f32, f32)> {
        let bounds = self
            .shaper
            .glyph_raster_bounds(&RenderGlyphParams {
                font_id,
                glyph_id: glyph.id,
                font_size,
                subpixel_variant: point(0, 0),
                scale_factor: ZOOM,
                is_emoji: glyph.is_emoji,
                subpixel_rendering: false,
                dilation: 0,
            })
            .unwrap();
        let x = f32::from(glyph.position.x);
        let (left, right) = (bounds.left().0 as f32, bounds.right().0 as f32);
        (bounds.size.width.0 > 0).then_some((x + left / ZOOM, x + right / ZOOM))
    }
}

impl PlatformTextSystem for Recorder {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> anyhow::Result<()> {
        self.shaper.add_fonts(fonts)
    }
    fn all_font_names(&self) -> Vec<String> {
        self.shaper.all_font_names()
    }
    fn font_id(&self, descriptor: &Font) -> anyhow::Result<FontId> {
        let id = self.shaper.font_id(descriptor)?;
        if descriptor.family == MONO_FONT {
            self.code_fonts.lock().unwrap().insert(id);
        }
        Ok(id)
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.shaper.font_metrics(font_id)
    }
    fn typographic_bounds(&self, font_id: FontId, id: GlyphId) -> anyhow::Result<Bounds<f32>> {
        self.shaper.typographic_bounds(font_id, id)
    }
    fn advance(&self, font_id: FontId, id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.shaper.advance(font_id, id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.shaper.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        self.shaper.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.shaper.rasterize_glyph(params, bounds)
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let layout = self.shaper.layout_line(text, font_size, runs);
        let mut glyphs = Vec::new();
        for run in &layout.runs {
            glyphs.extend(run.glyphs.iter().map(|glyph| Glyph {
                index: glyph.index,
                left: glyph.position.x.into(),
                ink: self.ink(run.font_id, glyph, font_size),
            }));
        }
        glyphs.sort_by(|a, b| a.left.total_cmp(&b.left));
        let code_fonts = self.code_fonts.lock().unwrap();
        self.lines.lock().unwrap().push(Shaped {
            text: text.to_owned(),
            code: runs.iter().all(|run| code_fonts.contains(&run.font_id)),
            width: layout.width.into(),
            glyphs,
        });
        layout
    }
    fn recommended_rendering_mode(&self, font_id: FontId, size: Pixels) -> TextRenderingMode {
        self.shaper.recommended_rendering_mode(font_id, size)
    }
}

/// An app with the platform's fonts and Okilum's, and the lines it shapes.
pub(super) fn recording_context() -> (TestAppContext, Arc<Mutex<Vec<Shaped>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::new(Recorder {
        shaper: gpui_platform::current_platform(true).text_system(),
        code_fonts: Mutex::default(),
        lines: lines.clone(),
    });
    let cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, recorder);
    cx.update(|cx| okilum_shell_kit::brand::load_fonts(cx).unwrap());
    (cx, lines)
}

/// A drawn row of the paragraph.
struct Row {
    /// Its bytes in the note.
    range: Range<usize>,
    /// Where its first character starts.
    start: Point<Pixels>,
    height: Pixels,
    shaped: Shaped,
}

/// The rows of `lines` in Source, and the note they are in.
fn with_rows(lines: &[String], check: impl FnOnce(&mut Note, &str, &[Row])) {
    let (mut cx, recorded) = recording_context();
    let head = "The first line\n\n";
    let body = lines.join("\n");
    let text = format!("{head}{body}\n\nThe last line\n");
    {
        let mut note = open_note(&text, false, &mut cx);
        let mut starts: Vec<(usize, Bounds<Pixels>)> = Vec::new();
        let end = head.len() + body.len();
        for offset in (head.len()..end).filter(|at| text.is_char_boundary(*at)) {
            let caret = viewport::range_to_bounds(&note.reader, note.visual, &(offset..offset))
                .unwrap_or_else(|| panic!("byte {offset} is drawn"));
            if starts
                .last()
                .is_none_or(|(_, row)| caret.top() - row.top() > px(8.))
            {
                starts.push((offset, caret));
            }
        }
        let ends = starts.iter().skip(1).map(|(at, _)| *at).chain([end]);
        let recorded = recorded.lock().unwrap().clone();
        let rows: Vec<Row> = starts
            .iter()
            .zip(ends)
            .map(|((start, caret), end)| {
                let shown = text[*start..end].trim_end_matches('\n');
                let shaped = recorded.iter().rfind(|line| line.text == shown);
                Row {
                    range: *start..*start + shown.len(),
                    start: caret.origin,
                    height: caret.size.height,
                    shaped: shaped
                        .unwrap_or_else(|| panic!("the row {shown:?} is shaped"))
                        .clone(),
                }
            })
            .collect();
        check(&mut note, &text, &rows);
    }
    cx.executor().forbid_parking();
    cx.quit();
}

/// Each character but a space has a glyph that draws something, and no two of
/// them draw in the same place.
pub(super) fn unreadable(row: &Shaped) -> Option<String> {
    let glyph = |at: usize| row.glyphs.iter().find(|glyph| glyph.index == at);
    for (at, ch) in row.text.char_indices().filter(|(_, ch)| *ch != ' ') {
        if glyph(at).is_none_or(|glyph| glyph.ink.is_none()) {
            return Some(format!("{ch:?} at {at} of {:?} has no ink", row.text));
        }
    }
    let inked: Vec<_> = row.glyphs.iter().filter(|g| g.ink.is_some()).collect();
    for (ix, one) in inked.iter().enumerate() {
        for other in &inked[ix + 1..] {
            let (a, b) = (one.ink.unwrap(), other.ink.unwrap());
            let shared = a.1.min(b.1) - a.0.max(b.0);
            if shared > 1.5 {
                return Some(format!(
                    "{one:?} and {other:?} of {:?} share {shared} px",
                    row.text
                ));
            }
        }
    }
    None
}

fn check_readable(lines: &[String]) -> Vec<String> {
    let mut texts = Vec::new();
    with_rows(lines, |_, _, rows| {
        assert!(rows.len() >= lines.len());
        let faults: Vec<_> = rows.iter().filter_map(|r| unreadable(&r.shaped)).collect();
        assert!(faults.is_empty(), "{faults:#?}");
        texts.extend(rows.iter().map(|row| row.shaped.text.clone()));
    });
    texts
}

#[test]
fn the_marks_of_bold_hebrew_are_beside_its_letters_in_source() {
    check_readable(&[
        format!("{WORDS}**{TOWER}** {WORDS}"),
        format!("{WORDS}**{TOWER}**"),
        format!("{WORDS} **{TOWER} \u{5d0}** {WORDS}"),
    ]);
}

#[test]
fn a_link_that_breaks_across_rows_of_hebrew_is_readable_in_source() {
    // The width decides where a row ends, so the link starts at each of several
    // places, and in some lines the row ends after its slashes.
    let lines: Vec<_> = (0..10)
        .map(|letters| {
            let before = format!("{}{}", WORDS.repeat(3), "\u{5d0}".repeat(letters));
            format!("{before} [{TOWER}](https://example.com) {WORDS}")
        })
        .collect();
    let rows = check_readable(&lines);
    assert!(
        rows.iter().any(|row| row.ends_with("://")),
        "a row ends inside the address: {rows:#?}"
    );
}

#[test]
fn other_marks_in_hebrew_are_readable_in_source() {
    let marked = [
        format!("*{TOWER}*"),
        format!("***{TOWER}***"),
        format!("~~{TOWER}~~"),
        format!("`{TOWER}`"),
        format!("``{TOWER}``"),
        "`code == one`".to_owned(),
        format!("[[{TOWER}]]"),
        format!("{TOWER} -> {TOWER}"),
        format!("{TOWER} // {TOWER}"),
        format!("{TOWER} != {TOWER}"),
    ];
    check_readable(&marked.map(|marked| format!("{WORDS}{marked} {WORDS}")));
}

#[test]
fn a_line_of_hebrew_and_latin_is_readable_in_source() {
    check_readable(&[
        format!("{WORDS}abc 123 **bold** **{TOWER}** a != b {WORDS}"),
        format!("abc **{TOWER}** https://example.com {WORDS}xyz"),
    ]);
}

/// Control: a Latin line keeps its ligatures, which leave one of two marks
/// without ink of its own.
#[test]
fn a_latin_line_keeps_its_ligatures_in_source() {
    let line = "A **tall** lighthouse https://example.com".to_owned();
    with_rows(&[line], |_, _, rows| {
        assert_eq!(rows.len(), 1);
        let fault = unreadable(&rows[0].shaped).expect("the code font joins marks");
        assert!(fault.contains("has no ink"), "{fault}");
    });
}

fn selected(note: &Note) -> Range<usize> {
    let input = note
        .reader
        .read_with(note.visual, |reader, _| reader.editing_input());
    input.read_with(note.visual, |input, _| input.selected_range())
}

/// A click on a character puts the caret at it, and a drag over the bold words
/// selects and copies them with their marks.
#[test]
fn clicks_and_copies_match_the_drawn_marks_in_source() {
    let bold = format!("**{TOWER}**");
    with_rows(&[format!("{WORDS}{bold} {WORDS}")], |note, text, rows| {
        let [row] = rows else {
            panic!("one row");
        };
        // The row runs from right to left, so its first character ends it.
        let left = row.start.x - px(row.shaped.width);
        let glyphs = &row.shaped.glyphs;
        // The half of a character where it starts.
        let place = |at: usize| {
            let ix = glyphs.iter().position(|g| g.index == at).unwrap();
            let end = glyphs.get(ix + 1).map_or(row.shaped.width, |g| g.left);
            let x = end - (end - glyphs[ix].left) / 4.;
            let (from, to) = glyphs[ix].ink.unwrap_or((glyphs[ix].left, end));
            assert!((from..to + 2.).contains(&x), "{at}: {x} is on {from}..{to}");
            point(left + px(x), row.start.y + row.height / 2.)
        };
        for (at, _) in row.shaped.text.char_indices() {
            note.visual.simulate_click(place(at), Modifiers::default());
            let at = row.range.start + at;
            assert_eq!(selected(note), at..at, "a click on byte {at}");
            // A second press here must not count as a double click.
            note.place_caret(0);
        }

        let start = row.shaped.text.find(&bold).unwrap();
        let (from, to) = (place(start), place(start + bold.len()));
        let none = Modifiers::default();
        note.visual
            .simulate_mouse_down(from, MouseButton::Left, none);
        note.visual.simulate_mouse_move(to, MouseButton::Left, none);
        note.visual.simulate_mouse_up(to, MouseButton::Left, none);
        let start = row.range.start + start;
        assert_eq!(selected(note), start..start + bold.len());
        assert_eq!(&text[selected(note)], bold);
        note.visual.simulate_keystrokes("ctrl-c");
        let copied = note.visual.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied.as_deref(), Some(bold.as_str()));
    });
}
