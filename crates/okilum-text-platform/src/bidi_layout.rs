//! Right-to-left text on Windows (#1121). GPUI's DirectWrite backend places
//! every glyph of a line at a running pen position and ignores each run's bidi
//! level, so Hebrew and Arabic come out in logical order: letters reversed.
//! CoreText (macOS) and cosmic-text (Linux) already return visual positions.
//!
//! `repair` moves glyphs to their visual positions after shaping. Glyph ids,
//! text indices and widths are unchanged, so caret, selection and search keep
//! working from the same logical indices. gpui core stays unpatched: on Windows
//! the platform is wrapped and only `layout_line` goes through here.
use gpui::{px, LineLayout};
use unicode_bidi::{bidi_class, BidiClass, BidiInfo};

/// Whether `text` has right-to-left characters; other lines are left alone.
fn has_rtl(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL))
}

/// One base glyph with the marks drawn on it, in shaping order.
struct Cluster {
    index: usize,
    start: f32,
    width: f32,
    /// (run, glyph, x relative to the cluster start)
    glyphs: Vec<(usize, usize, f32)>,
}

/// Place glyphs in Unicode bidi visual order. The paragraph direction comes
/// from the first strong character, as cosmic-text (Linux) and CoreText do, so
/// a line that starts in Hebrew reads right to left on every platform.
pub fn repair(text: &str, mut layout: LineLayout) -> LineLayout {
    if !has_rtl(text) {
        return layout;
    }
    let mut clusters: Vec<Cluster> = Vec::new();
    for (r, run) in layout.runs.iter().enumerate() {
        for (g, glyph) in run.glyphs.iter().enumerate() {
            let x = f32::from(glyph.position.x);
            let mark = text
                .get(glyph.index..)
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| bidi_class(c) == BidiClass::NSM);
            match clusters.last_mut() {
                Some(cluster) if mark || cluster.index == glyph.index => {
                    cluster.glyphs.push((r, g, x - cluster.start));
                }
                _ => clusters.push(Cluster {
                    index: glyph.index,
                    start: x,
                    width: 0.,
                    glyphs: vec![(r, g, 0.)],
                }),
            }
        }
    }
    // The pen only moves forward, so each cluster's advance is the distance
    // to the next one.
    let line_width = f32::from(layout.width);
    for i in 0..clusters.len() {
        let end = clusters.get(i + 1).map_or(line_width, |next| next.start);
        clusters[i].width = (end - clusters[i].start).max(0.);
    }

    let bidi = BidiInfo::new(text, None);
    let mut order: Vec<usize> = Vec::with_capacity(clusters.len());
    let mut placed = vec![false; clusters.len()];
    for paragraph in &bidi.paragraphs {
        let (levels, runs) = bidi.visual_runs(paragraph, paragraph.range.clone());
        for run in runs {
            let mut members: Vec<usize> = (0..clusters.len())
                .filter(|&c| !placed[c] && run.contains(&clusters[c].index))
                .collect();
            members.sort_by_key(|&c| clusters[c].index);
            if levels.get(run.start).is_some_and(|level| level.is_rtl()) {
                members.reverse();
            }
            for c in members {
                placed[c] = true;
                order.push(c);
            }
        }
    }
    // Anything bidi did not cover keeps its shaping order at the end.
    order.extend((0..clusters.len()).filter(|&c| !placed[c]));

    let mut run_glyphs: Vec<Vec<_>> = layout
        .runs
        .iter_mut()
        .map(|r| std::mem::take(&mut r.glyphs).into_vec())
        .collect();
    let mut pen = 0.;
    for c in order {
        let cluster = &clusters[c];
        for &(r, g, offset) in &cluster.glyphs {
            run_glyphs[r][g].position.x = px(pen + offset);
        }
        pen += cluster.width;
    }
    for (run, glyphs) in layout.runs.iter_mut().zip(run_glyphs) {
        run.glyphs = gpui::ShapedGlyphs::from_vec(glyphs);
    }
    layout
}
