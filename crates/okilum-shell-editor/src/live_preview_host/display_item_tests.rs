//! #3564: display items are rebuilt on every keystroke, so a line may look
//! only at the ranges on it, and must draw what the full scan drew.
use super::*;
use crate::line_hits::probe;
use crate::projection::{LineIndent, ProjectionMarker, ProjectionStyle};

/// Source shown as is, with the given presentation.
struct Shown {
    source: SourceSnapshot,
    styles: Vec<ProjectionStyle>,
    markers: Vec<ProjectionMarker>,
    indents: Vec<LineIndent>,
    scales: Vec<crate::projection::LineScale>,
    decorations: ProjectionDecorations,
}
impl SourceProjection for Shown {
    fn source(&self) -> &SourceSnapshot {
        &self.source
    }
    fn text(&self) -> &str {
        &self.source.text
    }
    fn styles(&self) -> &[ProjectionStyle] {
        &self.styles
    }
    fn markers(&self) -> &[ProjectionMarker] {
        &self.markers
    }
    fn line_scales(&self) -> &[crate::projection::LineScale] {
        &self.scales
    }
    fn line_indents(&self) -> &[LineIndent] {
        &self.indents
    }
    fn decorations(&self) -> Option<&ProjectionDecorations> {
        Some(&self.decorations)
    }
    fn marker_scope_is_raw(&self, _: &Range<SourceByte>) -> bool {
        false
    }
    fn to_projected(&self, at: SourceByte, _: ConcealBias) -> Option<ProjectedByte> {
        Some(ProjectedByte(at.0))
    }
    fn to_source(&self, at: ProjectedByte, _: ConcealBias) -> Option<SourceByte> {
        Some(SourceByte(at.0))
    }
}

/// Only checked task text has this colour.
const CHECKED: Hsla = Hsla {
    h: 0.4,
    s: 0.3,
    l: 0.2,
    a: 1.,
};
const LINE: &str = "> - [x] some **bold** text with #tag, a [link] and wrods";

/// `lines` list lines with every kind of range on each, styles listed last
/// line first, and one style and one mark across the whole note.
fn shown(lines: usize) -> (Shown, Vec<Range<usize>>) {
    let text = vec![LINE; lines].join("\n");
    let starts = || (0..lines).map(|line| line * (LINE.len() + 1));
    let on_lines = |part: &str| -> Vec<Range<usize>> {
        let at = LINE.find(part).unwrap();
        starts()
            .map(|start| start + at..start + at + part.len())
            .collect()
    };
    let projected = |part: &str| -> Vec<Range<ProjectedByte>> {
        on_lines(part)
            .into_iter()
            .map(|r| ProjectedByte(r.start)..ProjectedByte(r.end))
            .collect()
    };
    let style = |range: Range<ProjectedByte>, bold, color| ProjectionStyle {
        range,
        font_family: None,
        color,
        bold,
        italic: !bold,
        strikethrough: false,
    };
    let mut styles: Vec<_> = projected("bold")
        .into_iter()
        .chain(projected("[link]"))
        .rev()
        .map(|range| style(range, true, Some(gpui::red())))
        .collect();
    let whole = ProjectedByte(0)..ProjectedByte(text.len());
    styles.push(style(whole, false, Some(gpui::blue())));

    let marker = |range: Range<usize>, kind| ProjectionMarker {
        scope: SourceByte(range.start)..SourceByte(range.end),
        range: SourceByte(range.start)..SourceByte(range.end),
        kind,
    };
    let mut markers = vec![marker(
        0..text.len(),
        MarkerKind::FormattingMark {
            color: gpui::green(),
        },
    )];
    for (part, kind) in [
        ("> ", MarkerKind::Quote { depth: 1 }),
        ("- [x]", MarkerKind::Task { checked: true }),
        ("**", MarkerKind::FormattingMark { color: gpui::red() }),
    ] {
        markers.extend(on_lines(part).into_iter().map(|r| marker(r, kind.clone())));
    }

    let mut decorations = ProjectionDecorations {
        tags: projected("#tag"),
        links: projected("[link]"),
        checked_tasks: projected("some"),
        heading_rule_lines: vec![1],
        ..Default::default()
    };
    decorations.slots.task_box = Some(gpui_base::text::TaskBox {
        size: px(16.),
        radius: px(4.),
        border: gpui::black(),
        border_width: px(1.),
        checked_fill: gpui::black(),
        checked_text: CHECKED,
    });
    let shown = Shown {
        source: SourceSnapshot {
            stamp: SourceStamp {
                document: 1,
                generation: 1,
            },
            text: SourceText::from(text),
        },
        styles,
        markers,
        indents: (0..lines)
            .map(|line| LineIndent { line, prefix: 8 })
            .collect(),
        scales: Vec::new(),
        decorations,
    };
    (shown, on_lines("wrods"))
}

/// Everything a leaf draws, its hanging prefix included.
fn drawn(leaf: &ProjectedLeaf) -> String {
    let overlays: Vec<_> = leaf
        .overlay_markers
        .iter()
        .map(|m| {
            (
                (m.leaf_key, m.body_key, m.is_first_quote_line),
                (&m.leaf_range, &m.source_range, &m.kind),
            )
        })
        .collect();
    format!(
        "{:?}\n{:?}\n{:?}\n{overlays:?}\n{:?}\n{}",
        (leaf.key, &leaf.block, &leaf.markers),
        (leaf.scale, leaf.hang_bytes),
        (&leaf.tag_ranges, &leaf.link_ranges, &leaf.spelling_ranges),
        (&leaf.hang_prefix, leaf.heading_rule, &leaf.column_text),
        leaf.prefix.as_deref().map(drawn).unwrap_or_default(),
    )
}

fn display(lines: usize) -> DisplayLines {
    let (shown, spelling) = shown(lines);
    let rope = shown.source.text.rope().clone();
    DisplayLines::new(
        &rope,
        Some(Arc::new(shown)),
        false,
        gpui::white(),
        &spelling,
    )
}

/// The drawn leaves of a note of `lines` lines and the ranges looked at.
fn build(lines: usize, scan_all: bool) -> (Vec<String>, usize) {
    probe::measure(scan_all, || {
        let display = display(lines);
        (0..lines).map(|ix| drawn(&display.leaf(ix))).collect()
    })
}

#[test]
fn lines_draw_what_a_scan_of_every_range_draws() {
    let (leaves, _) = build(12, false);
    let (reference, _) = build(12, true);
    assert_eq!(leaves.len(), 12);
    // Positive control: every kind of range reached the leaves.
    let display = display(12);
    for leaf in (0..12).map(|ix| display.leaf(ix)) {
        let prefix = leaf.prefix.as_deref().expect("a hanging prefix");
        assert_eq!(prefix.overlay_markers.len(), 2);
        assert!(leaf.markers.iter().any(|(_, color)| *color == CHECKED));
        // #4525: the text of a finished task is struck through, nothing else is.
        let drawn = format!("{:?}", leaf.block);
        assert_eq!(drawn.matches("strikethrough: true").count(), 1, "{drawn}");
        assert_eq!(leaf.tag_ranges.len(), 1);
        assert_eq!(leaf.link_ranges.len(), 1);
        assert_eq!(leaf.spelling_ranges.len(), 1);
    }
    assert_eq!(leaves, reference);
}

/// The range of a finished task of two quoted lines runs over the `> ` of the
/// second one, which stays hidden and is not struck (#4525).
#[test]
fn a_finished_task_leaves_the_prefix_of_its_next_line_alone() {
    let (mut shown, spelling) = shown(2);
    let text = LINE.find("some").unwrap();
    shown.decorations.checked_tasks = vec![ProjectedByte(text)..ProjectedByte(2 * LINE.len() + 1)];
    let rope = shown.source.text.rope().clone();
    let display = DisplayLines::new(
        &rope,
        Some(Arc::new(shown)),
        false,
        gpui::white(),
        &spelling,
    );
    let second = display.leaf(1);
    let finished = |leaf: &ProjectedLeaf| {
        (
            leaf.markers.iter().any(|(_, color)| *color == CHECKED),
            format!("{:?}", leaf.block).contains("strikethrough: true"),
        )
    };
    assert_eq!(finished(&second), (true, true), "control: its text");
    let prefix = second.prefix.as_deref().expect("a hanging prefix");
    assert_eq!(finished(prefix), (false, false));
}

#[test]
fn ranges_looked_at_per_line_do_not_grow_with_the_note() {
    let (_, short) = build(20, false);
    let (_, long) = build(200, false);
    assert!(short > 0, "positive control: the probe counts");
    // Only the first line has no line before it whose quote marks it reads.
    assert!(long.abs_diff(short * 10) <= 20, "{short} -> {long}");
    // Control: the scan of every range grows with the square of the lines.
    let (_, short_scan) = build(20, true);
    let (_, long_scan) = build(200, true);
    assert!(long_scan > short_scan * 50, "{short_scan} -> {long_scan}");
    assert!(long * 50 < long_scan, "{long} against {long_scan}");
}

/// A row keeps its height only while nothing that moves its glyphs changes.
#[test]
fn a_shape_follows_the_fonts_of_a_line_not_its_place_or_colours() {
    let shapes = |change: &dyn Fn(&mut Shown)| {
        let (mut shown, _) = shown(3);
        change(&mut shown);
        let rope = shown.source.text.rope().clone();
        let lines = DisplayLines::new(&rope, Some(Arc::new(shown)), false, gpui::white(), &[]);
        [lines.shape(0), lines.shape(1), lines.shape(2)]
    };
    let plain = shapes(&|_| {});
    assert_eq!(plain[0], plain[1], "equal lines share a shape");
    assert_eq!(plain[1], plain[2]);
    let recoloured = shapes(&|shown| {
        for style in &mut shown.styles {
            style.color = Some(gpui::green());
        }
    });
    assert_eq!(plain, recoloured);
    // Each change is of the middle line alone; `styles` lists the links last
    // line first, then the bold words.
    type Change<'a> = &'a dyn Fn(&mut Shown);
    let changes: [(&str, Change); 7] = [
        ("bold", &|shown| shown.styles[1].bold = false),
        ("italic", &|shown| shown.styles[1].italic = true),
        ("strike", &|shown| shown.styles[1].strikethrough = true),
        ("code", &|shown| {
            shown.styles[1].font_family = Some("Mono".into())
        }),
        ("range", &|shown| shown.styles[1].range.end.0 -= 1),
        ("prefix", &|shown| shown.indents[1].prefix = 2),
        ("scale", &|shown| {
            shown.scales = vec![crate::projection::LineScale {
                line: 1,
                scale: 1.5,
                hang: 0,
            }]
        }),
    ];
    for (name, change) in changes {
        let changed = shapes(change);
        assert_ne!(changed[1], plain[1], "{name}");
        assert_eq!((changed[0], changed[2]), (plain[0], plain[2]), "{name}");
    }
}

#[test]
fn crlf_is_found_across_chunks() {
    for (chunks, found) in [
        (&["a\r\nb"][..], true),
        (&["a\r", "\nb"], true),
        (&["a\r", "", "\nb"], true),
        (&["a\r", "b\n"], false),
        (&["a\n", "\rb"], false),
        (&[], false),
    ] {
        assert_eq!(has_crlf(chunks.iter().copied()), found, "{chunks:?}");
        assert_eq!(chunks.concat().contains("\r\n"), found);
    }
}

/// Bytes of a line, and whether they are bold, italic, struck and code.
type Piece = (Range<usize>, [bool; 4]);

const PLAIN: [bool; 4] = [false; 4];
const BOLD: [bool; 4] = [true, false, false, false];
const ITALIC: [bool; 4] = [false, true, false, false];
const STRUCK: [bool; 4] = [false, false, true, false];
const CODE: [bool; 4] = [false, false, false, true];

/// The leaf of `text`, one line, with these styles in this order. The colour of
/// each style is a lightness: the first is 0, the next 0.01.
fn styled_leaf(text: &str, styles: &[Piece]) -> Box<ProjectedLeaf> {
    let (mut shown, _) = shown(1);
    shown.source.text = SourceText::from(text);
    shown.markers.clear();
    shown.indents.clear();
    shown.decorations = ProjectionDecorations::default();
    shown.styles = styles
        .iter()
        .enumerate()
        .map(
            |(index, (range, [bold, italic, strikethrough, code]))| ProjectionStyle {
                range: ProjectedByte(range.start)..ProjectedByte(range.end),
                font_family: code.then(|| "Mono".to_owned()),
                color: Some(gpui::hsla(0., 0., index as f32 / 100., 1.)),
                bold: *bold,
                italic: *italic,
                strikethrough: *strikethrough,
            },
        )
        .collect();
    let rope = shown.source.text.rope().clone();
    DisplayLines::new(&rope, Some(Arc::new(shown)), false, gpui::white(), &[]).leaf(0)
}

/// The leaf's paragraph built from these pieces.
fn paragraph(text: &str, pieces: &[Piece]) -> String {
    let mut paragraph = Paragraph::default();
    for (range, flags) in pieces {
        let node = InlineNode::new(text[range.clone()].to_owned());
        let [bold, italic, strikethrough, code] = *flags;
        let mark = TextMark {
            bold,
            italic,
            strikethrough,
            code,
            ..Default::default()
        };
        paragraph.push(if *flags == PLAIN {
            node
        } else {
            node.marks(vec![(0..range.len(), mark)])
        });
    }
    format!("{:?}", BlockNode::Paragraph(paragraph.with_leaf_key(1)))
}

/// #4419: styles over each other drew their text once per style.
#[test]
fn a_line_is_drawn_once_with_all_its_styles() {
    let text = "let name = \"tower\"; // \u{5de}\u{5d2}";
    let end = text.len();
    let both = |a: [bool; 4], b: [bool; 4]| ::core::array::from_fn(|at| a[at] || b[at]);
    let code_bold = both(CODE, BOLD);
    let code_italic = both(CODE, ITALIC);
    let cases: [(&str, Vec<Piece>, Vec<Piece>); 9] = [
        (
            "apart: as they are listed",
            vec![(0..3, BOLD), (3..8, BOLD), (11..18, ITALIC)],
            vec![
                (0..3, BOLD),
                (3..8, BOLD),
                (8..11, PLAIN),
                (11..18, ITALIC),
                (18..end, PLAIN),
            ],
        ),
        (
            "syntax over code",
            vec![
                (0..end, CODE),
                (0..3, BOLD),
                (4..8, PLAIN),
                (20..end, ITALIC),
            ],
            vec![(0..3, code_bold), (3..20, CODE), (20..end, code_italic)],
        ),
        (
            "colours only over code",
            vec![(0..end, CODE), (0..3, PLAIN), (4..8, PLAIN)],
            vec![(0..end, CODE)],
        ),
        (
            "equal",
            vec![(4..8, CODE), (4..8, BOLD), (4..8, STRUCK)],
            vec![
                (0..4, PLAIN),
                (4..8, both(code_bold, STRUCK)),
                (8..end, PLAIN),
            ],
        ),
        (
            "nested, the inner first",
            vec![(4..8, BOLD), (0..18, ITALIC)],
            vec![
                (0..4, ITALIC),
                (4..8, both(BOLD, ITALIC)),
                (8..18, ITALIC),
                (18..end, PLAIN),
            ],
        ),
        (
            "nested three deep",
            vec![(0..end, CODE), (4..18, BOLD), (11..17, ITALIC)],
            vec![
                (0..4, CODE),
                (4..11, code_bold),
                (11..17, both(code_bold, ITALIC)),
                (17..18, code_bold),
                (18..end, CODE),
            ],
        ),
        (
            "half over each other",
            vec![(0..8, BOLD), (4..11, STRUCK)],
            vec![
                (0..4, BOLD),
                (4..8, both(BOLD, STRUCK)),
                (8..11, STRUCK),
                (11..end, PLAIN),
            ],
        ),
        (
            "half over each other, the last first",
            vec![(4..11, STRUCK), (0..8, BOLD)],
            vec![
                (0..4, BOLD),
                (4..8, both(BOLD, STRUCK)),
                (8..11, STRUCK),
                (11..end, PLAIN),
            ],
        ),
        (
            "apart but unsorted, as a formula",
            vec![(11..18, BOLD), (4..8, ITALIC)],
            vec![
                (0..4, PLAIN),
                (4..8, ITALIC),
                (8..11, PLAIN),
                (11..18, BOLD),
                (18..end, PLAIN),
            ],
        ),
    ];
    for (name, styles, pieces) in cases {
        let leaf = styled_leaf(text, &styles);
        assert_eq!(
            format!("{:?}", leaf.block),
            paragraph(text, &pieces),
            "{name}"
        );
        // The colours keep the order of the styles: a later one wins.
        let colours: Vec<_> = leaf.markers.iter().map(|(r, c)| (r.clone(), c.l)).collect();
        let listed: Vec<_> = styles
            .iter()
            .enumerate()
            .map(|(index, (range, _))| (range.clone(), index as f32 / 100.))
            .collect();
        assert_eq!(colours, listed, "{name}");
    }
}

/// Every three ranges of a short line, in every order.
#[test]
fn any_three_styles_draw_each_letter_once_with_its_marks() {
    let text = "abcd";
    let ranges: Vec<_> = (0..text.len())
        .flat_map(|start| (start + 1..=text.len()).map(move |end| start..end))
        .collect();
    for a in &ranges {
        for b in &ranges {
            for c in &ranges {
                let styles = [(a.clone(), CODE), (b.clone(), BOLD), (c.clone(), ITALIC)];
                let block = format!("{:?}", styled_leaf(text, &styles).block);
                let mut drawn = Vec::new();
                for node in block.split("InlineNode { text: \"").skip(1) {
                    let shown = &node[..node.find('"').unwrap()];
                    let has = |mark: &str| node.contains(&format!("{mark}: true"));
                    let marks = [has("code"), has("bold"), has("italic")];
                    drawn.extend(shown.chars().map(|letter| (letter, marks)));
                }
                let expected: Vec<_> = text
                    .char_indices()
                    .map(|(at, letter)| (letter, [a, b, c].map(|range| range.contains(&at))))
                    .collect();
                assert_eq!(drawn, expected, "{a:?} {b:?} {c:?}");
            }
        }
    }
}
