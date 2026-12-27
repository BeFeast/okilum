use super::*;
use ::core::prelude::v1::test;
use gpui::{point, FontId, GlyphId, ShapedGlyph, ShapedRun};

/// What GPUI's DirectWrite path returns: every glyph in text order at a
/// pen that advances by `advance`; marks share the pen of their letter.
fn direct_write(text: &str, advance: f32) -> LineLayout {
    let mut pen = 0.;
    let glyphs = text
        .char_indices()
        .map(|(index, c)| {
            let mark = bidi_class(c) == BidiClass::NSM;
            let glyph = ShapedGlyph {
                id: GlyphId(c as u32),
                position: point(px(if mark { pen - advance + 2. } else { pen }), px(0.)),
                index,
                is_emoji: false,
            };
            if !mark {
                pen += advance;
            }
            glyph
        })
        .collect();
    LineLayout {
        font_size: px(16.),
        width: px(pen),
        ascent: px(12.),
        descent: px(4.),
        runs: vec![ShapedRun {
            font_id: FontId(0),
            glyphs,
        }],
        len: text.len(),
    }
}

/// Characters left to right as painted.
fn painted(text: &str, layout: &LineLayout) -> String {
    let mut glyphs: Vec<_> = layout.runs.iter().flat_map(|r| r.glyphs.iter()).collect();
    glyphs.sort_by(|a, b| a.position.x.partial_cmp(&b.position.x).unwrap());
    glyphs
        .iter()
        .map(|g| text[g.index..].chars().next().unwrap())
        .collect()
}

#[test]
fn hebrew_words_read_right_to_left_inside_a_left_to_right_line() {
    let text = "ab שלום cd";
    let fixed = repair(text, direct_write(text, 10.));
    assert_eq!(painted(text, &fixed), "ab םולש cd");
    assert_eq!(fixed.width, px(100.), "the line keeps its width");
    // Text indices stay logical for caret, selection and search.
    let indices: Vec<_> = fixed.runs[0].glyphs.iter().map(|g| g.index).collect();
    assert_eq!(
        indices,
        text.char_indices().map(|(i, _)| i).collect::<Vec<_>>()
    );
}

#[test]
fn a_line_that_starts_in_hebrew_reads_right_to_left() {
    // The #1121 sample: a right-to-left paragraph, like the browser
    // reference and the Linux and macOS shapers.
    let text = "שלום חברים. Hello friends. Привет друзья.";
    let fixed = repair(text, direct_write(text, 10.));
    let shown = painted(text, &fixed);
    assert!(
        shown.starts_with('.'),
        "the final period goes left: {shown}"
    );
    assert!(
        shown.ends_with('ש'),
        "the first word starts at the right: {shown}"
    );
    assert!(shown.contains("םירבח םולש"), "{shown}");
    assert!(shown.contains("Hello friends. Привет друзья"), "{shown}");
}

#[test]
fn a_markdown_heading_keeps_its_hash_at_the_start_of_the_line() {
    let text = "# שלום עולם";
    let fixed = repair(text, direct_write(text, 10.));
    assert_eq!(painted(text, &fixed), "םלוע םולש #");
}

#[test]
fn marks_stay_on_their_letter() {
    // Shin with a qamats mark, then lamed.
    let text = "\u{5E9}\u{5B8}\u{5DC}";
    let fixed = repair(text, direct_write(text, 10.));
    let x = |i: usize| f32::from(fixed.runs[0].glyphs[i].position.x);
    // Lamed is painted first (left), shin to its right, the mark on shin.
    assert_eq!(x(2), 0.);
    assert_eq!(x(0), 10.);
    assert_eq!(x(1), 12.);
}

#[test]
fn lines_without_right_to_left_text_are_untouched() {
    // Positive control for the fast path.
    let text = "Hello friends. Привет друзья.";
    let before = direct_write(text, 10.);
    let after = repair(text, direct_write(text, 10.));
    let xs = |l: &LineLayout| {
        l.runs[0]
            .glyphs
            .iter()
            .map(|g| g.position.x)
            .collect::<Vec<_>>()
    };
    assert_eq!(xs(&after), xs(&before));
}
