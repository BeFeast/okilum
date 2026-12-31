use super::*;
use ::core::prelude::v1::test;
use gpui::{font, point, px, FontId, FontRun, GlyphId, LineLayout, Pixels, ShapedGlyph, ShapedRun};
use okilum_shell_kit::bidi_geometry::{Affinity, Caret, Geometry};
use std::ops::Range;
use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};

const SPACE_ADV: f32 = 4.;
const CHAR_ADV: f32 = 8.;

fn advance_of(c: char) -> f32 {
    if c == ' ' {
        SPACE_ADV
    } else {
        CHAR_ADV
    }
}

/// Build a visual-order `LineLayout` matching CoreText's behavior for RTL lines
/// with trailing whitespace:
/// - `negative_trailing = true`: trailing spaces sit at negative x (`-T..0`),
///   visible glyphs start at `0`, and `width = visible + T`.
/// - `negative_trailing = false`: visible glyphs start at `0`, and trailing
///   spaces sit on the right edge (`width - T..width`).
fn coretext_layout(text: &str, negative_trailing: bool) -> LineLayout {
    let bidi = BidiInfo::new(text, None);
    let rtl_base = bidi.paragraphs.first().is_some_and(|p| p.level.is_rtl());
    let trimmed = text
        .trim_end_matches(|c: char| {
            matches!(bidi_class(c), BidiClass::WS | BidiClass::S | BidiClass::B)
        })
        .len();

    let mut visual_indices: Vec<(usize, char)> = Vec::new();
    for paragraph in &bidi.paragraphs {
        let (levels, runs) = bidi.visual_runs(paragraph, paragraph.range.clone());
        for run in runs {
            let mut chars: Vec<(usize, char)> = text[run.clone()]
                .char_indices()
                .map(|(off, c)| (run.start + off, c))
                .collect();
            if levels.get(run.start).is_some_and(|l| l.is_rtl()) {
                chars.reverse();
            }
            visual_indices.extend(chars);
        }
    }

    let total_width: f32 = visual_indices.iter().map(|&(_, c)| advance_of(c)).sum();
    let trailing_width: f32 = text[trimmed..].chars().map(advance_of).sum();

    let mut glyphs = Vec::with_capacity(visual_indices.len());
    if rtl_base && trailing_width > 0. {
        if negative_trailing {
            // CoreText places trailing whitespace at [-T, 0) and visible glyphs at [0, width - T).
            let mut pen = -trailing_width;
            for (index, c) in visual_indices {
                glyphs.push(ShapedGlyph {
                    id: GlyphId(c as u32),
                    position: point(px(pen), px(0.)),
                    index,
                    is_emoji: false,
                });
                pen += advance_of(c);
            }
        } else {
            // Defensive variant: visible glyphs at [0, width - T), trailing whitespace at [width - T, width).
            let mut pen = 0.;
            let (trailing, visible): (Vec<_>, Vec<_>) =
                visual_indices.into_iter().partition(|&(i, _)| i >= trimmed);
            for (index, c) in visible.into_iter().chain(trailing) {
                glyphs.push(ShapedGlyph {
                    id: GlyphId(c as u32),
                    position: point(px(pen), px(0.)),
                    index,
                    is_emoji: false,
                });
                pen += advance_of(c);
            }
        }
    } else {
        let mut pen = 0.;
        for (index, c) in visual_indices {
            glyphs.push(ShapedGlyph {
                id: GlyphId(c as u32),
                position: point(px(pen), px(0.)),
                index,
                is_emoji: false,
            });
            pen += advance_of(c);
        }
    }

    LineLayout {
        font_size: px(16.),
        width: px(total_width),
        ascent: px(12.),
        descent: px(4.),
        runs: vec![ShapedRun {
            font_id: FontId(0),
            glyphs: glyphs.into_iter().collect(),
        }],
        len: text.len(),
    }
}

/// A positioned character cell on a composed row, in global row coordinates.
#[derive(Debug)]
struct PlacedCell {
    byte: Range<usize>,
    left: f32,
    right: f32,
}

/// Split `row` by bidi levels (as `InlineFlow::layout_measured_flow` + `row_pieces`
/// does when a row has inline code or an external link object), shape each piece
/// with `shape_piece`, place pieces in UAX #9 L2 visual order, and return every
/// character cell in row coordinates `[0, row_width]`.
fn compose_row(
    row: &str,
    rtl_paragraph: bool,
    split_pieces: bool,
    shape_piece: &dyn Fn(&str) -> LineLayout,
) -> (Vec<PlacedCell>, f32) {
    let base = if rtl_paragraph {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let bidi = BidiInfo::new(row, Some(base));
    let mut levels = bidi.levels.clone();
    // UAX #9 L1 for trailing whitespace of the row.
    for (i, c) in row.char_indices().rev() {
        if !matches!(bidi_class(c), BidiClass::WS | BidiClass::S | BidiClass::B) {
            break;
        }
        levels[i..i + c.len_utf8()].fill(base);
    }

    let pieces: Vec<Range<usize>> = if split_pieces {
        let mut out = Vec::new();
        let mut start = 0;
        while start < row.len() {
            let level = levels[start];
            let end = start + levels[start..].iter().take_while(|l| **l == level).count();
            out.push(start..end);
            start = end;
        }
        out
    } else {
        std::iter::once(0..row.len()).collect()
    };

    let shaped: Vec<LineLayout> = pieces
        .iter()
        .map(|r| shape_piece(&row[r.clone()]))
        .collect();
    let piece_levels: Vec<Level> = pieces.iter().map(|r| levels[r.start]).collect();
    let visual_order = BidiInfo::reorder_visual(&piece_levels);

    let mut piece_x = vec![0f32; pieces.len()];
    let mut x = 0f32;
    for &idx in &visual_order {
        piece_x[idx] = x;
        x += f32::from(shaped[idx].width);
    }
    let row_width = x;

    let mut cells = Vec::new();
    for (idx, range) in pieces.iter().enumerate() {
        let geom = Geometry::from_layout(&row[range.clone()], &shaped[idx]);
        let ox = piece_x[idx];
        for cell in geom.cells {
            cells.push(PlacedCell {
                byte: range.start + cell.source.start..range.start + cell.source.end,
                left: ox + f32::from(cell.left),
                right: ox + f32::from(cell.right),
            });
        }
    }
    (cells, row_width)
}

/// Assert that for every space separating two words in `row`, its visual gap
/// lies strictly between the two words it separates (neither touching with 0 px
/// nor doubled on the other side), and that the first visible character of an
/// RTL row without trailing spaces sits flush at the right edge.
fn assert_every_space_separates_its_words(
    row: &str,
    rtl_paragraph: bool,
    split_pieces: bool,
    shape_piece: &dyn Fn(&str) -> LineLayout,
    label: &str,
) {
    let (cells, row_width) = compose_row(row, rtl_paragraph, split_pieces, shape_piece);
    let cell_of = |byte: usize| -> &PlacedCell {
        cells
            .iter()
            .find(|c| c.byte.start == byte)
            .unwrap_or_else(|| panic!("{label}: missing cell for byte {byte} in {row:?}"))
    };

    // Every character cell must lie inside [0, row_width].
    for cell in &cells {
        assert!(
            cell.left >= -0.05 && cell.right <= row_width + 0.05,
            "{label}: cell {:?} ({:?}) outside [0, {row_width}] for {row:?}",
            &row[cell.byte.clone()],
            (cell.left, cell.right),
        );
    }

    // Check every internal space:
    // 1. No two non-space words touch with 0 gap, and no single space becomes
    //    a double-width gap.
    // 2. For every adjacent pair of same-level words, the space lies strictly
    //    between them; for every adjacent pair of opposite-level phrases
    //    (e.g. "זה" and "internal link"), the space lies strictly between the
    //    two phrases.
    let trimmed_end = row.trim_end_matches(' ').len();
    let base = if rtl_paragraph {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let bidi_levels = BidiInfo::new(row, Some(base)).levels;
    let words: Vec<Range<usize>> = {
        let mut out = Vec::new();
        let mut start = None;
        for (i, c) in row.char_indices() {
            if c == ' ' {
                if let Some(s) = start.take() {
                    out.push(s..i);
                }
            } else {
                start.get_or_insert(i);
            }
        }
        if let Some(s) = start {
            out.push(s..row.len());
        }
        out
    };
    let span_of = |range: &Range<usize>| -> (f32, f32) {
        let mut min_l = f32::INFINITY;
        let mut max_r = f32::NEG_INFINITY;
        for cell in cells
            .iter()
            .filter(|c| c.byte.start >= range.start && c.byte.end <= range.end)
        {
            min_l = min_l.min(cell.left);
            max_r = max_r.max(cell.right);
        }
        (min_l, max_r)
    };
    let check_space = |space_byte: usize, a: &Range<usize>, b: &Range<usize>| {
        assert_eq!(row.as_bytes()[space_byte], b' ');
        let sp = cell_of(space_byte);
        let sp_w = sp.right - sp.left;
        assert!(
            sp_w > 0.5,
            "{label}: space at {space_byte} has zero/tiny width {sp_w} in {row:?}"
        );
        let (a_l, a_r) = span_of(a);
        let (b_l, b_r) = span_of(b);
        let (left_r, right_l) = if a_r <= b_l + 0.1 {
            (a_r, b_l)
        } else if b_r <= a_l + 0.1 {
            (b_r, a_l)
        } else {
            panic!(
                "{label}: {:?} ({a_l:.2}..{a_r:.2}) and {:?} ({b_l:.2}..{b_r:.2}) overlap in {row:?}",
                &row[a.clone()],
                &row[b.clone()]
            );
        };
        let gap = right_l - left_r;
        assert!(
            gap >= sp_w - 0.5,
            "{label}: {:?} and {:?} touch (gap={gap:.2}, space={sp_w:.2}) in {row:?}",
            &row[a.clone()],
            &row[b.clone()]
        );
        assert!(
            gap <= sp_w * 1.6 + 0.5,
            "{label}: double space between {:?} and {:?} (gap={gap:.2}, space={sp_w:.2}) in {row:?}",
            &row[a.clone()],
            &row[b.clone()]
        );
        assert!(
            sp.left >= left_r - 0.5 && sp.right <= right_l + 0.5,
            "{label}: space cell {:?} does not lie between {:?} (r={left_r:.2}) and {:?} (l={right_l:.2}) in {row:?}",
            (sp.left, sp.right),
            &row[a.clone()],
            &row[b.clone()]
        );
    };

    // Group consecutive words that share a non-base bidi level (e.g. "internal link"
    // or "bold text" inside a Hebrew paragraph) into phrases.
    let mut phrases: Vec<Range<usize>> = Vec::new();
    for word in &words {
        let level = bidi_levels[word.start];
        let merge = phrases.last().is_some_and(|last| {
            bidi_levels[last.start] == level && level != base && last.end + 1 == word.start
        });
        if merge {
            let last = phrases.last_mut().unwrap();
            // Check the space inside the multi-word phrase first.
            let prev_word = &words[words.iter().position(|w| w.end == last.end).unwrap()];
            check_space(last.end, prev_word, word);
            last.end = word.end;
        } else {
            phrases.push(word.clone());
        }
    }
    for pair in phrases.windows(2) {
        check_space(pair[0].end, &pair[0], &pair[1]);
    }

    // For an RTL row starting with a strong RTL word and without leading space,
    // the first word must sit flush at the right edge of the row (no phantom
    // trailing-space gap pushed to the right margin).
    if rtl_paragraph && !row.starts_with(' ') && !words.is_empty() {
        let first_is_rtl = row[words[0].clone()]
            .chars()
            .next()
            .is_some_and(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL));
        if first_is_rtl {
            let (_, first_r) = span_of(&words[0]);
            assert!(
                (row_width - first_r).abs() <= 0.5,
                "{label}: first RTL word {:?} right edge {first_r:.2} is not flush with row width {row_width:.2} in {row:?}",
                &row[words[0].clone()]
            );
        }
    }

    // If the RTL row ends with a trailing space (e.g. a wrapped row), that
    // trailing space must sit on the left edge [0, T] so `width_left_of` sees T.
    if rtl_paragraph && trimmed_end < row.len() {
        let trailing = cell_of(trimmed_end);
        assert!(
            trailing.left.abs() <= 0.5 && trailing.right > 0.5,
            "{label}: trailing space cell {:?} is not at left edge 0 in {row:?}",
            (trailing.left, trailing.right)
        );
    }
}

/// Every required test sentence for #4544: (text, rtl_paragraph).
const CASES: &[(&str, bool)] = &[
    // 1. Reported sentence (plain text as laid out in Read with link/bold/code).
    (
        "שלום world זה internal link עם bold text וגם code span בסוף.",
        true,
    ),
    // 2. Hebrew, one Latin word, Hebrew, without styles.
    ("שלום world זה", true),
    // 3. Latin word at the start and at the end of a Hebrew line.
    ("world שלום זה", true),
    ("שלום זה world", true),
    // 4. Two Latin words together.
    ("שלום hello world זה", true),
    // 5. A number.
    ("שלום 2026 זה", true),
    // 6. Punctuation after the Latin word.
    ("שלום world, זה", true),
    ("שלום world. זה", true),
    // 7. Wrapped over two rows (row 1 ends with a trailing space, row 2 continues).
    ("שלום world זה internal link ", true),
    ("עם bold text וגם code span בסוף.", true),
    // 8. Controls: purely Hebrew (including piece ending in space before code),
    //    purely English, and English with Hebrew words.
    (
        "זה משפט בעברית עם קישור לדוגמה וגם טקסט מודגש וגם קוד בשורה בסוף השורה.",
        true,
    ),
    (" וגם טקסט מודגש וגם ", true),
    ("The quick brown fox jumps over the lazy dog.", false),
    (
        "English line with עברית and קישור נוסף then inline code end.",
        false,
    ),
];

fn first_strong_is_rtl(text: &str) -> bool {
    text.chars()
        .map(bidi_class)
        .find(|c| matches!(c, BidiClass::L | BidiClass::R | BidiClass::AL))
        .is_some_and(|c| matches!(c, BidiClass::R | BidiClass::AL))
}

#[test]
fn macos_rtl_trailing_space_repair_places_every_space_between_its_words() {
    let shape = |s: &str| repair(s, coretext_layout(s, true));
    for &(text, rtl) in CASES {
        for split in [false, true] {
            if !split && first_strong_is_rtl(text) != rtl {
                continue;
            }
            let label = format!("coretext-negative-x split={split}");
            assert_every_space_separates_its_words(text, rtl, split, &shape, &label);
        }
    }
}

#[test]
fn macos_repair_keeps_caret_hit_and_selection_aligned_with_glyphs() {
    let text = " זה ";
    let fixed = repair(text, coretext_layout(text, true));
    let geom = Geometry::from_layout(text, &fixed);
    // Visual order from left to right: trailing ' ' (5..6), 'ה' (3..5), 'ז' (1..3), leading ' ' (0..1).
    let sources: Vec<Range<usize>> = geom.cells.iter().map(|c| c.source.clone()).collect();
    assert_eq!(sources, vec![5..6, 3..5, 1..3, 0..1]);
    // Width of each cell matches its character advance (no 0-px or doubled cell).
    let widths: Vec<f32> = geom
        .cells
        .iter()
        .map(|c| f32::from(c.right - c.left))
        .collect();
    assert_eq!(widths, vec![SPACE_ADV, CHAR_ADV, CHAR_ADV, SPACE_ADV]);
    // Hitting the left half of the RTL trailing space (x=1) maps to trailing edge (After 6),
    // and hitting its right half (x=3) maps to leading edge (Before 5).
    assert_eq!(
        geom.hit(px(1.)),
        Some(Caret {
            index: 6,
            affinity: Affinity::After
        })
    );
    assert_eq!(
        geom.hit(px(3.)),
        Some(Caret {
            index: 5,
            affinity: Affinity::Before
        })
    );
    assert_eq!(
        geom.selection(1..5),
        vec![px(SPACE_ADV)..px(SPACE_ADV + 2. * CHAR_ADV)]
    );
}

#[test]
fn macos_repair_leaves_non_rtl_and_no_trailing_space_lines_untouched() {
    for text in [
        "Hello world",
        "Hello world ",
        "English line with עברית ",
        "שלום עולם",
        "שלום\u{00a0}",
    ] {
        let before = coretext_layout(text, true);
        let before_xs: Vec<Pixels> = before
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter())
            .map(|g| g.position.x)
            .collect();
        let after = repair(text, before);
        let after_xs: Vec<Pixels> = after
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter())
            .map(|g| g.position.x)
            .collect();
        assert_eq!(after_xs, before_xs, "{text:?}");
    }
}

/// Native platform shaper test: runs against the real OS shaper wrapped by
/// `text_platform::shaper` (cosmic-text on Linux, CoreText + `macos_bidi` on
/// macOS, DirectWrite + `bidi_layout` on Windows).
#[test]
fn native_shaper_places_every_space_between_its_words() {
    let shaper = super::super::shaped_line_cache::tests::platform_shaper();
    let font_id = shaper.font_id(&font("Noto Sans")).unwrap();
    let shape = |s: &str| {
        shaper.layout_line(
            s,
            px(16.),
            &[FontRun {
                len: s.len(),
                font_id,
            }],
        )
    };
    for &(text, rtl) in CASES {
        for split in [false, true] {
            if !split && first_strong_is_rtl(text) != rtl {
                continue;
            }
            let label = format!("native split={split}");
            assert_every_space_separates_its_words(text, rtl, split, &shape, &label);
        }
    }
}

/// A layout without glyphs left of the origin is right already, whatever the first
/// strong letter says: here it is inside an isolate of a left-to-right line.
#[test]
fn macos_repair_moves_nothing_that_lies_inside_the_line() {
    for text in ["\u{2067}שלום\u{2069} world ", "שלום עולם "] {
        let xs = |layout: &LineLayout| -> Vec<Pixels> {
            let glyphs = layout.runs.iter().flat_map(|run| run.glyphs.iter());
            glyphs.map(|glyph| glyph.position.x).collect()
        };
        let before = coretext_layout(text, false);
        let expected = xs(&before);
        assert_eq!(xs(&repair(text, before)), expected, "{text:?}");
    }
}
