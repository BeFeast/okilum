//! A number before right-to-left text on Linux (#4432). cosmic-text 0.19.0
//! gives no glyphs to a run read from the left that starts a line read from the
//! right, so `2026` before Hebrew or Arabic was missing from the line and from
//! its width. The library lays the whole run out as the rest of a run that a
//! wrap broke at its start, which is nothing (`ShapeLine::layout_spans`; fixed
//! there by 4fe1195, not released).
//!
//! An invisible right-to-left mark before the number makes the mark the first
//! run. It is taken out of the layout again, so indices are those of the text.
//! Remove this file with the first cosmic-text release that has the fix.
use gpui::{FontRun, LineLayout, Pixels, PlatformTextSystem, ShapedGlyphs};
use unicode_bidi::{bidi_class, BidiClass, BidiInfo};

const MARK: &str = "\u{200f}";

pub fn layout_line(
    shaper: &dyn PlatformTextSystem,
    text: &str,
    font_size: Pixels,
    runs: &[FontRun],
) -> LineLayout {
    let starts = lost_runs(text);
    if starts.is_empty() {
        return shaper.layout_line(text, font_size, runs);
    }
    let mut marked = String::with_capacity(text.len() + starts.len() * MARK.len());
    let mut copied = 0;
    for &start in &starts {
        marked.push_str(&text[copied..start]);
        marked.push_str(MARK);
        copied = start;
    }
    marked.push_str(&text[copied..]);
    let mut run_start = 0;
    let runs: Vec<_> = runs
        .iter()
        .map(|run| {
            let bytes = run_start..run_start + run.len;
            run_start = bytes.end;
            let marks = starts.iter().filter(|start| bytes.contains(start)).count();
            FontRun {
                len: run.len + marks * MARK.len(),
                font_id: run.font_id,
            }
        })
        .collect();

    let mut line = shaper.layout_line(&marked, font_size, &runs);
    // The byte of `text` at a byte of `marked`; `None` for a mark.
    let source = |index: usize| {
        let mut before = 0;
        for &start in &starts {
            let mark = start + before..start + before + MARK.len();
            if mark.contains(&index) {
                return None;
            }
            if index < mark.start {
                break;
            }
            before += MARK.len();
        }
        Some(index - before)
    };
    for run in &mut line.runs {
        let mut glyphs = std::mem::take(&mut run.glyphs).into_vec();
        glyphs.retain_mut(|glyph| match source(glyph.index) {
            Some(index) => {
                glyph.index = index;
                true
            }
            None => false,
        });
        run.glyphs = ShapedGlyphs::from_vec(glyphs);
    }
    line.runs.retain(|run| run.glyphs.iter().next().is_some());
    line.len = text.len();
    line
}

/// Where each paragraph of `text` starts that is read from the right and starts
/// with a run read from the left. The shaper lays each paragraph out alone.
pub fn lost_runs(text: &str) -> Vec<usize> {
    // Every right-to-left letter starts with a byte this high. Latin and
    // Cyrillic text ends here.
    if !text.bytes().any(|byte| byte >= 0xD6) {
        return Vec::new();
    }
    let mut starts = Vec::new();
    let mut start = 0;
    for paragraph in text.split(|c| bidi_class(c) == BidiClass::B) {
        if starts_with_lost_run(paragraph) {
            starts.push(start);
        }
        start += paragraph.len();
        start += text[start..].chars().next().map_or(0, char::len_utf8);
    }
    starts
}

fn starts_with_lost_run(paragraph: &str) -> bool {
    use BidiClass::{AL, L, NSM, ON, R, WS};
    let first = paragraph.chars().next().map(bidi_class);
    // A line that starts with one of these keeps all of its glyphs.
    if matches!(first, None | Some(R | AL | L | WS | ON | NSM)) {
        return false;
    }
    let bidi = BidiInfo::new(paragraph, None);
    bidi.paragraphs[0].level.is_rtl() && bidi.levels[0].is_ltr()
}
