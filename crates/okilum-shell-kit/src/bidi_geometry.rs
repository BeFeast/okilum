//! Visual caret geometry over platform-shaped glyphs; source bytes remain logical.
use std::{collections::BTreeMap, ops::Range};

use gpui::{Pixels, ShapedLine};
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation;

/// Whether a paragraph is right-to-left: its first strong character is R or
/// AL (Unicode bidi rules P2/P3, without isolates). A paragraph with no strong
/// character is left-to-right. The editor uses this (S6c, #1034).
// Okilum's bidi examples compile this file by `#[path]` without the editor.
#[allow(dead_code)]
pub fn paragraph_is_rtl(text: &str) -> bool {
    paragraph_is_rtl_chars(text.chars())
}

/// Read only through the first strong character, including on chunked source.
pub fn paragraph_is_rtl_chars(chars: impl Iterator<Item = char>) -> bool {
    use unicode_bidi::BidiClass::{AL, L, R};
    chars
        .map(unicode_bidi::bidi_class)
        .find(|class| matches!(class, L | R | AL))
        .is_some_and(|class| matches!(class, R | AL))
}

/// Which neighboring logical grapheme owns the caret. This is independent of
/// soft-wrap affinity; one boolean cannot encode both choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Affinity {
    #[default]
    Before,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    pub index: usize,
    pub affinity: Affinity,
}

#[derive(Debug)]
pub struct Cell {
    pub source: Range<usize>,
    pub left: Pixels,
    pub right: Pixels,
    pub rtl: bool,
}

impl Cell {
    pub fn leading(&self) -> Pixels {
        if self.rtl {
            self.right
        } else {
            self.left
        }
    }

    pub fn trailing(&self) -> Pixels {
        if self.rtl {
            self.left
        } else {
            self.right
        }
    }
}

#[derive(Debug)]
pub struct Geometry {
    pub cells: Vec<Cell>,
}

impl Geometry {
    pub fn new(line: &ShapedLine) -> Self {
        Self::from_layout(line.text.as_ref(), line)
    }

    pub fn from_layout(text: &str, line: &gpui::LineLayout) -> Self {
        let bidi = BidiInfo::new(text, None);
        let boundaries: Vec<_> = text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        // Neither source nor X ordering of platform glyph collections is guaranteed.
        // Coalesce fallback glyphs/combining marks to their grapheme before sorting.
        let mut clusters = BTreeMap::<usize, Pixels>::new();
        for glyph in line.runs.iter().flat_map(|run| &run.glyphs) {
            let slot = boundaries
                .partition_point(|&i| i <= glyph.index)
                .saturating_sub(1);
            let start = boundaries[slot];
            clusters
                .entry(start)
                .and_modify(|x| *x = (*x).min(glyph.position.x))
                .or_insert(glyph.position.x);
        }
        let starts: Vec<_> = clusters.keys().copied().chain([text.len()]).collect();
        let mut visual: Vec<_> = clusters.into_iter().collect();
        visual.sort_by_key(|(_, x)| *x);
        let mut cells = Vec::new();
        for (n, &(start, left)) in visual.iter().enumerate() {
            let right = visual.get(n + 1).map_or(line.width, |(_, x)| *x);
            let end = starts[starts.binary_search(&start).unwrap() + 1];
            // Boundaries are sorted and unique. Borrow exactly the same inclusive
            // range as the previous filter, without scanning/allocating per cluster.
            #[cfg(test)]
            boundary_work::cluster();
            let first = boundaries.partition_point(|&i| {
                #[cfg(test)]
                boundary_work::comparison();
                i < start
            });
            let last = boundaries.partition_point(|&i| {
                #[cfg(test)]
                boundary_work::comparison();
                i <= end
            });
            let graphemes = &boundaries[first..last];
            let rtl = bidi.levels[start].is_rtl();
            let count = graphemes.len() - 1;
            // A ligature cluster can span several graphemes. Equal subdivision is
            // provisional: native ligature caret evidence is required before shipping.
            for (i, pair) in graphemes.windows(2).enumerate() {
                let visual_i = if rtl { count - i - 1 } else { i };
                let width = (right - left) / count as f32;
                cells.push(Cell {
                    source: pair[0]..pair[1],
                    left: left + width * visual_i as f32,
                    right: left + width * (visual_i + 1) as f32,
                    rtl,
                });
            }
        }
        cells.sort_by_key(|cell| cell.left);
        Self { cells }
    }

    pub fn position(&self, caret: Caret) -> Option<Pixels> {
        self.cells.iter().find_map(|cell| match caret.affinity {
            Affinity::Before if cell.source.start == caret.index => Some(cell.leading()),
            Affinity::After if cell.source.end == caret.index => Some(cell.trailing()),
            _ => None,
        })
    }

    /// Select the visual cell first, so an equal-X edge in another directional
    /// run cannot steal its logical index. Preserve ownership at the boundary.
    pub fn hit(&self, x: Pixels) -> Option<Caret> {
        let cell = self.cells.iter().min_by_key(|cell| {
            if x < cell.left {
                cell.left - x
            } else if x > cell.right {
                x - cell.right
            } else {
                gpui::px(0.)
            }
        })?;
        if (cell.leading() - x).abs() <= (cell.trailing() - x).abs() {
            Some(Caret {
                index: cell.source.start,
                affinity: Affinity::Before,
            })
        } else {
            Some(Caret {
                index: cell.source.end,
                affinity: Affinity::After,
            })
        }
    }

    /// Every caret at the edge nearest `x`, with the cell that owns it. Where
    /// two directional runs meet, one X is the edge of two cells with
    /// different offsets.
    pub fn edge_carets(&self, x: Pixels) -> Vec<(Caret, Range<usize>)> {
        let Some(edge) = self.hit(x).and_then(|hit| self.position(hit)) else {
            return Vec::new();
        };
        self.cells
            .iter()
            .filter_map(|cell| {
                let caret = if cell.leading() == edge {
                    Caret {
                        index: cell.source.start,
                        affinity: Affinity::Before,
                    }
                } else if cell.trailing() == edge {
                    Caret {
                        index: cell.source.end,
                        affinity: Affinity::After,
                    }
                } else {
                    return None;
                };
                Some((caret, cell.source.clone()))
            })
            .collect()
    }

    /// Hit-test the moving end of a selection whose fixed end is `anchor`,
    /// so the highlight reaches the pointer at a run boundary (#879). The
    /// anchor is relative to this row and may lie before or after it.
    pub fn hit_extending(&self, x: Pixels, anchor: isize) -> Option<Caret> {
        let hit = self.hit(x)?;
        let carets = self.edge_carets(x);
        if carets.iter().all(|(caret, _)| caret.index == hit.index) {
            return Some(hit);
        }
        // The pointer is still on the anchor's own edge: nothing is covered yet.
        if let Some((caret, _)) = carets
            .iter()
            .find(|(caret, _)| caret.index as isize == anchor)
        {
            return Some(*caret);
        }
        let anchor = anchor.max(0) as usize;
        covering(
            carets
                .into_iter()
                .map(|(caret, cell)| (caret, caret.index, cell)),
            anchor,
        )
        .or(Some(hit))
    }

    /// Move in visual X order, retaining the selected edge's logical ownership.
    /// At row limits the caller decides paragraph/wrap traversal.
    pub fn step(&self, caret: Caret, right: bool) -> Option<Caret> {
        let x = self.position(caret)?;
        // Choose the cell crossed by the arrow, not an arbitrary equal-X
        // neighbor. Shift+Left across the final Hebrew letter must select that
        // letter, not the LTR prefix that shares its trailing coordinate.
        let cell = self
            .cells
            .iter()
            .filter(|cell| if right { cell.right > x } else { cell.left < x })
            .min_by_key(|cell| {
                if right {
                    (cell.right - x).abs()
                } else {
                    (cell.left - x).abs()
                }
            })?;
        let leading = right == cell.rtl;
        Some(if leading {
            Caret {
                index: cell.source.start,
                affinity: Affinity::Before,
            }
        } else {
            Caret {
                index: cell.source.end,
                affinity: Affinity::After,
            }
        })
    }

    pub fn selection(&self, range: Range<usize>) -> Vec<Range<Pixels>> {
        let mut spans: Vec<Range<Pixels>> = Vec::new();
        for cell in &self.cells {
            if cell.source.start >= range.end || cell.source.end <= range.start {
                continue;
            }
            if let Some(previous) = spans.last_mut() {
                if previous.end == cell.left {
                    previous.end = cell.right;
                    continue;
                }
            }
            spans.push(cell.left..cell.right);
        }
        spans
    }
}

/// Of the carets at one X, the one whose own cell lies between it and the
/// other selection end, nearest that end. `None` when no cell would be covered.
pub fn covering<T>(
    candidates: impl IntoIterator<Item = (T, usize, Range<usize>)>,
    other_end: usize,
) -> Option<T> {
    candidates
        .into_iter()
        .filter(|(_, index, cell)| {
            other_end.min(*index) <= cell.start && cell.end <= other_end.max(*index)
        })
        .min_by_key(|(_, index, _)| index.abs_diff(other_end))
        .map(|(candidate, _, _)| candidate)
}

#[cfg(test)]
mod tests {
    #[test]
    fn paragraph_direction_iterator_preserves_first_strong_semantics() {
        use unicode_bidi::BidiClass::{AL, L, R};
        let cases = [
            "",
            "123 - !\r\n",
            "שלום world",
            "مرحبا hello",
            "hello שלום",
            "\u{301}🙂 123 «שלום»",
            "\u{202b}abc",
            "\u{2067}a\u{2069}א",
            "\u{200f}abc",
            "\u{200e}א",
            "\t\u{2028}א",
            "\u{feff}ع",
        ];
        for text in cases {
            let expected = text
                .chars()
                .map(unicode_bidi::bidi_class)
                .find(|class| matches!(class, L | R | AL))
                .is_some_and(|class| matches!(class, R | AL));
            for split in text.char_indices().map(|(at, _)| at).chain([text.len()]) {
                let chars = text[..split].chars().chain(text[split..].chars());
                assert_eq!(
                    super::paragraph_is_rtl_chars(chars),
                    expected,
                    "{text:?} at {split}"
                );
            }
        }
        let unread = std::iter::from_fn(|| panic!("read past first strong character"));
        assert!(super::paragraph_is_rtl_chars(
            std::iter::once('א').chain(unread)
        ));
    }

    #[test]
    fn paragraph_direction_follows_the_first_strong_character() {
        use super::paragraph_is_rtl;
        assert!(paragraph_is_rtl("שלום world"));
        assert!(
            paragraph_is_rtl("123 - «שלום» abc"),
            "digits and punctuation are not strong"
        );
        assert!(paragraph_is_rtl("مرحبا"), "Arabic letters are AL");
        assert!(!paragraph_is_rtl("hello שלום"));
        assert!(
            !paragraph_is_rtl("## 42 !"),
            "no strong character: left-to-right"
        );
        assert!(!paragraph_is_rtl(""));
    }

    use super::*;
    use gpui::px;

    fn mixed() -> Geometry {
        // Platform-independent geometry of "a אב z"; two Hebrew cells are visual-reversed.
        Geometry {
            cells: [
                (0..1, 0., 10., false),
                (1..2, 10., 15., false),
                (4..6, 15., 25., true),
                (2..4, 25., 35., true),
                (6..7, 35., 40., false),
                (7..8, 40., 50., false),
            ]
            .into_iter()
            .map(|(source, left, right, rtl)| Cell {
                source,
                left: px(left),
                right: px(right),
                rtl,
            })
            .collect(),
        }
    }

    #[test]
    fn bidi_boundary_has_two_positions_without_changing_source_offset() {
        let map = mixed();
        assert_eq!(
            map.position(Caret {
                index: 2,
                affinity: Affinity::Before
            }),
            Some(px(35.))
        );
        assert_eq!(
            map.position(Caret {
                index: 2,
                affinity: Affinity::After
            }),
            Some(px(15.))
        );
    }

    #[test]
    fn hit_and_shift_movement_keep_crossed_hebrew_cell_ownership() {
        let map = mixed();
        let right_edge = map.hit(px(24.)).unwrap();
        assert_eq!(
            right_edge,
            Caret {
                index: 4,
                affinity: Affinity::Before
            }
        );
        let left_edge = map.step(right_edge, false).unwrap();
        assert_eq!(
            left_edge,
            Caret {
                index: 6,
                affinity: Affinity::After
            }
        );
        assert_eq!(map.hit(px(16.)), Some(left_edge));
        assert_eq!(
            map.selection(right_edge.index..left_edge.index),
            vec![px(15.)..px(25.)]
        );
    }

    #[test]
    fn mixed_selection_has_disjoint_spans_and_ascii_control_is_contiguous() {
        let map = mixed();
        assert_eq!(map.selection(0..4), vec![px(0.)..px(15.), px(25.)..px(35.)]);
        assert_eq!(map.selection(0..2), vec![px(0.)..px(15.)]);
        assert_eq!(map.selection(0..8), vec![px(0.)..px(50.)]);
    }
}

#[cfg(test)]
mod boundary_extension_tests {
    use super::*;

    #[test]
    fn drag_end_at_a_run_boundary_keeps_the_cell_on_the_anchor_side() {
        let map = Geometry {
            cells: [
                (5..6, true),
                (2..3, false),
                (3..4, false),
                (4..5, false),
                (1..2, true),
                (0..1, true),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (source, rtl))| Cell {
                source,
                rtl,
                left: gpui::px(i as f32 * 10.),
                right: gpui::px((i + 1) as f32 * 10.),
            })
            .collect(),
        };
        let x = gpui::px(40.5);
        let rtl_trailing = Caret {
            index: 2,
            affinity: Affinity::After,
        };
        assert_eq!(map.hit(x), Some(rtl_trailing));
        assert_eq!(
            map.hit_extending(x, 3),
            Some(Caret {
                index: 5,
                affinity: Affinity::After,
            })
        );
        assert_eq!(map.hit_extending(x, 0), Some(rtl_trailing));
        assert_eq!(
            map.edge_carets(x),
            vec![
                (
                    Caret {
                        index: 5,
                        affinity: Affinity::After,
                    },
                    4..5
                ),
                (rtl_trailing, 1..2),
            ]
        );
        assert_eq!(map.hit_extending(gpui::px(40.6), 2), Some(rtl_trailing));
        assert_eq!(map.hit_extending(gpui::px(39.6), 2), Some(rtl_trailing));
        assert_eq!(map.hit_extending(x, -3), Some(rtl_trailing));
        assert_eq!(map.hit_extending(gpui::px(25.), 0), map.hit(gpui::px(25.)));
    }

    #[test]
    fn shift_entry_anchors_to_the_crossed_cluster() {
        let map = Geometry {
            cells: [
                (0..1, false),
                (1..2, false),
                (2..3, false),
                (3..4, false),
                (10..12, true),
                (8..10, true),
                (6..8, true),
                (4..6, true),
                (12..13, false),
                (13..14, false),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (source, rtl))| Cell {
                source,
                rtl,
                left: gpui::px(i as f32 * 10.),
                right: gpui::px((i + 1) as f32 * 10.),
            })
            .collect(),
        };
        for (caret, right, expected) in [
            (
                Caret {
                    index: 4,
                    affinity: Affinity::After,
                },
                true,
                10..12,
            ),
            (
                Caret {
                    index: 12,
                    affinity: Affinity::Before,
                },
                false,
                4..6,
            ),
        ] {
            let head = map.step(caret, right).unwrap();
            let anchor = map.step(head, !right).unwrap();
            assert_eq!(
                anchor.index.min(head.index)..anchor.index.max(head.index),
                expected
            );
            assert_eq!(map.position(anchor), map.position(caret));
        }
    }
}

#[cfg(test)]
mod boundary_work {
    use std::cell::Cell;
    thread_local! {
        static WORK: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }
    pub(super) fn cluster() {
        WORK.with(|w| {
            let (c, p) = w.get();
            w.set((c + 1, p));
        });
    }
    pub(super) fn comparison() {
        WORK.with(|w| {
            let (c, p) = w.get();
            w.set((c, p + 1));
        });
    }
    pub(super) fn take() -> (usize, usize) {
        WORK.with(|w| w.replace((0, 0)))
    }
}

#[cfg(test)]
mod boundary_search_tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{point, px, FontId, GlyphId, LineLayout, ShapedGlyph, ShapedRun};

    fn reference_from_layout(text: &str, line: &gpui::LineLayout) -> Geometry {
        let bidi = BidiInfo::new(text, None);
        let boundaries: Vec<_> = text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        let mut clusters = BTreeMap::<usize, Pixels>::new();
        for glyph in line.runs.iter().flat_map(|run| &run.glyphs) {
            let slot = boundaries
                .partition_point(|&i| i <= glyph.index)
                .saturating_sub(1);
            let start = boundaries[slot];
            clusters
                .entry(start)
                .and_modify(|x| *x = (*x).min(glyph.position.x))
                .or_insert(glyph.position.x);
        }
        let starts: Vec<_> = clusters.keys().copied().chain([text.len()]).collect();
        let mut visual: Vec<_> = clusters.into_iter().collect();
        visual.sort_by_key(|(_, x)| *x);
        let mut cells = Vec::new();
        for (n, &(start, left)) in visual.iter().enumerate() {
            let right = visual.get(n + 1).map_or(line.width, |(_, x)| *x);
            let end = starts[starts.binary_search(&start).unwrap() + 1];
            let graphemes: Vec<_> = boundaries
                .iter()
                .copied()
                .filter(|&i| start <= i && i <= end)
                .collect();
            let rtl = bidi.levels[start].is_rtl();
            let count = graphemes.len() - 1;
            for (i, pair) in graphemes.windows(2).enumerate() {
                let visual_i = if rtl { count - i - 1 } else { i };
                let width = (right - left) / count as f32;
                cells.push(Cell {
                    source: pair[0]..pair[1],
                    left: left + width * visual_i as f32,
                    right: left + width * (visual_i + 1) as f32,
                    rtl,
                });
            }
        }
        cells.sort_by_key(|cell| cell.left);
        Geometry { cells }
    }

    fn layout(text: &str, ligatures: bool) -> LineLayout {
        let starts: Vec<_> = text.grapheme_indices(true).map(|(i, _)| i).collect();
        let mut glyphs = Vec::new();
        for (n, &index) in starts.iter().enumerate() {
            if ligatures && n % 3 != 0 {
                continue;
            }
            let slot = if n % 2 == 0 {
                n / 2
            } else {
                starts.len() - 1 - n / 2
            };
            let glyph = ShapedGlyph {
                id: GlyphId(1),
                position: point(px(slot as f32 * 10.), px(0.)),
                index,
                is_emoji: false,
            };
            glyphs.push(glyph);
            if let Some((offset, _)) = text[index..starts.get(n + 1).copied().unwrap_or(text.len())]
                .char_indices()
                .nth(1)
            {
                glyphs.push(ShapedGlyph {
                    index: index + offset,
                    ..glyph
                });
            }
        }
        let second = glyphs.split_off(glyphs.len() / 2);
        glyphs.reverse();
        LineLayout {
            width: px((starts.len() + 1) as f32 * 10.),
            len: text.len(),
            runs: vec![
                ShapedRun {
                    font_id: FontId(0),
                    glyphs: glyphs.into_iter().collect(),
                },
                ShapedRun {
                    font_id: FontId(1),
                    glyphs: second.into_iter().collect(),
                },
            ],
            ..Default::default()
        }
    }

    fn assert_geometry(actual: &Geometry, old: &Geometry, text: &str, layout: &LineLayout) {
        assert_eq!(actual.cells.len(), old.cells.len());
        for (a, b) in actual.cells.iter().zip(&old.cells) {
            assert_eq!(
                (&a.source, a.left, a.right, a.rtl),
                (&b.source, b.left, b.right, b.rtl)
            );
        }
        let boundaries: Vec<_> = text
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        for &index in &boundaries {
            for affinity in [Affinity::Before, Affinity::After] {
                let caret = Caret { index, affinity };
                assert_eq!(actual.position(caret), old.position(caret));
                for right in [false, true] {
                    assert_eq!(actual.step(caret, right), old.step(caret, right));
                }
            }
            for &end in &boundaries {
                assert_eq!(
                    actual.selection(index.min(end)..index.max(end)),
                    old.selection(index.min(end)..index.max(end))
                );
            }
        }
        for n in -2..=(f32::from(layout.width) * 2.) as i32 + 2 {
            let x = px(n as f32 / 2.);
            assert_eq!(actual.hit(x), old.hit(x));
            assert_eq!(actual.edge_carets(x), old.edge_carets(x));
            for &anchor in &boundaries {
                assert_eq!(
                    actual.hit_extending(x, anchor as isize),
                    old.hit_extending(x, anchor as isize)
                );
            }
        }
    }

    #[test]
    fn edit2803_boundary_search_preserves_full_filter_geometry() {
        for text in [
            "",
            "a אב z",
            "مرحبا abc",
            "אב a\u{301} 👩\u{200d}💻 z",
            "abc\tאב\r\n",
            "\u{2067}אב\u{2069} xyz",
            "office אב ffi",
        ] {
            for ligatures in [false, true] {
                let line = layout(text, ligatures);
                let old = reference_from_layout(text, &line);
                let actual = Geometry::from_layout(text, &line);
                assert_geometry(&actual, &old, text, &line);
            }
        }
    }

    #[test]
    fn edit2803_boundary_search_work_is_logarithmic_per_cluster() {
        let text = format!("{}שלום🙂", "x".repeat(4096));
        let line = layout(&text, false);
        boundary_work::take();
        let geometry = Geometry::from_layout(&text, &line);
        let (clusters, comparisons) = boundary_work::take();
        let boundary_count = text.graphemes(true).count() + 1;
        assert_eq!(clusters, boundary_count - 1, "real cluster loop must fire");
        assert_eq!(
            geometry.cells.len(),
            clusters,
            "complete geometry must be retained"
        );
        assert!(
            comparisons >= clusters * 2,
            "both actual searches must fire"
        );
        let ceil_log2 = usize::BITS - (boundary_count - 1).leading_zeros();
        let bound = clusters * 2 * (ceil_log2 as usize + 1);
        assert!(
            comparisons <= bound,
            "boundary search visited {comparisons} entries for {clusters} clusters; bound {bound}"
        );
    }
}
