//! #3564: display items are rebuilt on every keystroke, so a line may look
//! only at the ranges on it, and must draw what the full scan drew.
use super::*;
use crate::line_hits::probe;
use crate::projection::{LineIndent, ProjectionMarker, ProjectionStyle};
use gpui::TestAppContext;

/// Source shown as is, with the given presentation.
struct Shown {
    source: SourceSnapshot,
    styles: Vec<ProjectionStyle>,
    markers: Vec<ProjectionMarker>,
    indents: Vec<LineIndent>,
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
        (&leaf.map, &leaf.place, leaf.scale, leaf.hang_bytes),
        (&leaf.tag_ranges, &leaf.link_ranges, &leaf.spelling_ranges),
        (&leaf.hang_prefix, leaf.heading_rule, &leaf.column_text),
        leaf.prefix.as_deref().map(drawn).unwrap_or_default(),
    )
}

/// The drawn leaves of a note of `lines` lines and the ranges looked at.
fn build(lines: usize, scan_all: bool, cx: &mut TestAppContext) -> (Vec<String>, usize) {
    let (shown, spelling) = shown(lines);
    let window = cx.add_empty_window();
    let (items, visited) = window.update(|window, cx| {
        probe::measure(scan_all, || {
            build_display_items(
                shown.source.text.rope(),
                Some(&shown),
                None,
                px(600.),
                gpui::white(),
                &spelling,
                window,
                cx,
            )
        })
    });
    let leaves = items
        .iter()
        .map(|item| match item {
            DisplayItem::Leaf(leaf) => drawn(leaf),
            DisplayItem::RenderedBlock { .. } => panic!("no block renderer was given"),
        })
        .collect();
    (leaves, visited)
}

#[gpui::test]
fn lines_draw_what_a_scan_of_every_range_draws(cx: &mut TestAppContext) {
    let (leaves, _) = build(12, false, cx);
    let (reference, _) = build(12, true, cx);
    assert_eq!(leaves.len(), 12);
    // Positive control: every kind of range reached the leaves.
    let (shown, spelling) = shown(12);
    let window = cx.add_empty_window();
    let items = window.update(|window, cx| {
        build_display_items(
            shown.source.text.rope(),
            Some(&shown),
            None,
            px(600.),
            gpui::white(),
            &spelling,
            window,
            cx,
        )
    });
    for item in &items {
        let DisplayItem::Leaf(leaf) = item else {
            panic!("a text leaf")
        };
        let prefix = leaf.prefix.as_deref().expect("a hanging prefix");
        assert_eq!(prefix.overlay_markers.len(), 2);
        assert!(leaf.markers.iter().any(|(_, color)| *color == CHECKED));
        assert_eq!(leaf.tag_ranges.len(), 1);
        assert_eq!(leaf.link_ranges.len(), 1);
        assert_eq!(leaf.spelling_ranges.len(), 1);
    }
    assert_eq!(leaves, reference);
}

#[gpui::test]
fn ranges_looked_at_per_line_do_not_grow_with_the_note(cx: &mut TestAppContext) {
    let (_, short) = build(20, false, cx);
    let (_, long) = build(200, false, cx);
    assert!(short > 0, "positive control: the probe counts");
    assert_eq!(long, short * 10);
    // Control: the scan of every range grows with the square of the lines.
    let (_, short_scan) = build(20, true, cx);
    let (_, long_scan) = build(200, true, cx);
    assert!(long_scan > short_scan * 50, "{short_scan} -> {long_scan}");
    assert!(long * 50 < long_scan, "{long} against {long_scan}");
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
