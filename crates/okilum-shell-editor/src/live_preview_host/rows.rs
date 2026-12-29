//! The rows of the Live Preview flow (#3564).
//!
//! The host draws on every keystroke. A row far from the viewport keeps the
//! height it was last laid out with and is neither built nor shaped again:
//! only the rows in view and the edited one cost anything. The height is a
//! function of the row's own text and font runs ([`DisplayLines::shape`]) and
//! of what all rows share ([`RowEnv`]), so an unchanged line keeps it when
//! the lines above it move.
use super::*;
use crate::text_boundary::is_right_to_left;
use gpui::{prelude::FluentBuilder as _, size, AvailableSpace, Style, StyleRefinement};
use gpui_base::text::{LetterGradient, TextViewStyle};
use std::cell::OnceCell;
use std::hash::{Hash as _, Hasher as _};

/// Rows this far outside the viewport are built too.
const OVERSCAN: Pixels = px(200.);
/// Rows built on each side of the caret's wherever it is: an arrow key asks
/// for the neighbour's geometry even when the caret is scrolled out of view.
const CARET_NEIGHBOURS: usize = 3;

/// The source bytes a leaf shows, looked up when first asked for: most
/// leaves of a frame are never asked.
pub(super) struct LeafMap {
    pub key: u64,
    /// `None` for exact source: every byte is its own source byte.
    projection: Option<Arc<dyn SourceProjection>>,
    /// The leaf's projected bytes.
    shown: Range<usize>,
    ends: OnceCell<(usize, usize)>,
    map: OnceCell<Vec<usize>>,
    place: OnceCell<Vec<usize>>,
}

impl LeafMap {
    /// A projected byte inside a multi-byte glyph has no source byte: it
    /// takes the source of the byte before it, never its own projected
    /// offset, which would stretch this leaf over unrelated source.
    fn source(&self, bias: ConcealBias) -> Vec<usize> {
        let _work = phase("live_leaf_map");
        let Some(projection) = &self.projection else {
            return (self.shown.start..=self.shown.end).collect();
        };
        let mut last = None;
        (self.shown.start..=self.shown.end)
            .map(|at| {
                let source = projection
                    .to_source(ProjectedByte(at), bias)
                    .map(|s| s.0)
                    .or(last)
                    .unwrap_or_else(|| {
                        projection
                            .to_source(ProjectedByte(self.shown.start), ConcealBias::Left)
                            .map_or(0, |s| s.0)
                    });
                last = Some(source);
                source
            })
            .collect()
    }

    /// `len == leaf_text_len + 1`: the source byte of each leaf byte offset.
    pub fn map(&self) -> &[usize] {
        self.map.get_or_init(|| self.source(ConcealBias::Left))
    }

    /// The same with concealed source on the right: a glyph that follows
    /// hidden markup maps to its own source byte, not to the markup (#4007).
    pub fn place(&self) -> &[usize] {
        self.place.get_or_init(|| self.source(ConcealBias::Right))
    }

    /// The first and the last byte of [`Self::map`].
    pub fn ends(&self) -> (usize, usize) {
        *self.ends.get_or_init(|| {
            let Some(projection) = &self.projection else {
                return (self.shown.start, self.shown.end);
            };
            let at = |at| projection.to_source(ProjectedByte(at), ConcealBias::Left);
            let first = at(self.shown.start).map_or(0, |s| s.0);
            let last = match at(self.shown.end) {
                Some(last) => last.0,
                None => self.map().last().copied().unwrap_or(first),
            };
            (first, last)
        })
    }
}

/// One entry of the flow.
pub(super) enum Item {
    Line(usize),
    Block(ProjectionBlock),
}

/// The display lines of one frame with the ranges on each, from which a
/// line's leaves are built on demand.
pub(super) struct DisplayLines {
    projection: Option<Arc<dyn SourceProjection>>,
    lines: Vec<String>,
    starts: Vec<usize>,
    pub items: Vec<Item>,
    /// Lines drawn by a rendered block.
    in_block: Vec<bool>,
    background_color: Hsla,
    bold_spans: Vec<Range<usize>>,
    marks: Vec<(Range<usize>, Hsla)>,
    overlays: Vec<(Range<usize>, Range<SourceByte>, MarkerKind)>,
    spelling: Vec<Range<usize>>,
    style_hits: LineHits,
    mark_hits: LineHits,
    overlay_hits: LineHits,
    spelling_hits: LineHits,
    /// Tags, links and checked tasks.
    decoration_hits: Option<(LineHits, LineHits, LineHits)>,
}

impl DisplayLines {
    pub fn new(
        source_text: &Rope,
        projection: Option<Arc<dyn SourceProjection>>,
        render_blocks: bool,
        background_color: Hsla,
        spelling_ranges: &[Range<usize>],
    ) -> Self {
        let lines = match &projection {
            Some(projection) => display_lines(&**projection),
            // Exact source lines when no projection is active yet.
            None => source_text
                .to_string()
                .split('\n')
                .map(str::to_owned)
                .collect(),
        };
        // Each line looks only at the ranges that touch it (#3564).
        let mut next_start = 0usize;
        let starts: Vec<usize> = lines
            .iter()
            .map(|line| {
                let start = next_start;
                next_start += line.len() + 1;
                start
            })
            .collect();
        let (marks, overlays, spelling) = match &projection {
            Some(projection) => projected_ranges(&**projection, spelling_ranges),
            None => (Vec::new(), Vec::new(), spelling_ranges.to_vec()),
        };
        let shown = projection.as_deref();
        let decorations = shown.and_then(|p| p.decorations());
        let projected = |ranges: &[Range<ProjectedByte>]| {
            LineHits::new(&starts, ranges.iter().map(|r| r.start.0..r.end.0))
        };
        let styles = shown.map_or(&[][..], |p| p.styles());
        let style_hits = LineHits::new(
            &starts,
            styles.iter().map(|s| s.range.start.0..s.range.end.0),
        );
        let mark_hits = LineHits::new(&starts, marks.iter().map(|m| m.0.clone()));
        let overlay_hits = LineHits::new(&starts, overlays.iter().map(|o| o.0.clone()));
        let spelling_hits = LineHits::new(&starts, spelling.iter().cloned());
        let decoration_hits = decorations.map(|deco| {
            (
                projected(&deco.tags),
                projected(&deco.links),
                projected(&deco.checked_tasks),
            )
        });
        // Bold gradient (#3154, #4160): the projection gives eligible bold the
        // transparent `gradient_run_color`, so the host colours those letters
        // itself; blended over the canvas they would vanish.
        let bold_spans = decorations
            .map(|deco| deco.bold.iter().map(|r| r.start.0..r.end.0).collect())
            .unwrap_or_default();

        let blocks = shown
            .filter(|_| render_blocks)
            .map_or(&[][..], |p| p.blocks());
        let mut items = Vec::new();
        let mut in_block = vec![false; lines.len()];
        let mut blocks = blocks.iter().peekable();
        for (ix, inside) in in_block.iter_mut().enumerate() {
            while blocks.next_if(|block| block.lines.end <= ix).is_some() {}
            match blocks.peek().filter(|block| block.lines.contains(&ix)) {
                Some(block) => {
                    *inside = true;
                    if ix == block.lines.start {
                        items.push(Item::Block((*block).clone()));
                    }
                }
                None => items.push(Item::Line(ix)),
            }
        }
        Self {
            lines,
            starts,
            items,
            in_block,
            background_color,
            bold_spans,
            marks,
            overlays,
            spelling,
            style_hits,
            mark_hits,
            overlay_hits,
            spelling_hits,
            decoration_hits,
            projection,
        }
    }

    pub fn decorations(&self) -> Option<&ProjectionDecorations> {
        self.projection.as_deref()?.decorations()
    }

    /// The parts of line `ix` laid out as their own leaves, by leaf key: a
    /// line whose wrapped rows hang under its text (a list item, a quote)
    /// lays its prefix out in its own column, so every wrapped row of the
    /// text starts at the same x (#1641, #4007).
    fn parts(&self, ix: usize) -> impl Iterator<Item = (u64, Range<usize>)> {
        let line = &self.lines[ix];
        let prefix = self
            .projection
            .as_deref()
            .map_or(0, |p| line_indent(p.line_indents(), ix));
        let hangs = prefix > 0 && prefix < line.len() && line.is_char_boundary(prefix);
        let row_key = ix as u64 + 1;
        hangs
            .then_some((row_key | PREFIX_LEAF, 0..prefix))
            .into_iter()
            .chain([(row_key, if hangs { prefix } else { 0 }..line.len())])
    }

    /// The source maps of every leaf, in document order.
    pub fn leaf_maps(&self) -> Vec<LeafMap> {
        let mut maps = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let Item::Line(ix) = item else { continue };
            let start = self.starts[*ix];
            maps.extend(self.parts(*ix).map(|(key, part)| LeafMap {
                key,
                projection: self.projection.clone(),
                shown: start + part.start..start + part.end,
                ends: OnceCell::new(),
                map: OnceCell::new(),
                place: OnceCell::new(),
            }));
        }
        maps
    }

    /// The source bytes on both sides of the start of line `ix`: of the
    /// newline drawn before it, if any, and of its first shown glyph.
    fn source_around_start(&self, ix: usize) -> Option<(Option<usize>, usize)> {
        let start = *self.starts.get(ix)?;
        let source = |at, bias| match &self.projection {
            Some(projection) => projection.to_source(ProjectedByte(at), bias).map(|s| s.0),
            None => Some(at),
        };
        let before = start
            .checked_sub(1)
            .and_then(|at| source(at, ConcealBias::Left));
        Some((before, source(start, ConcealBias::Right)?))
    }

    /// Whether line `ix` is drawn as text with a quote mark on it.
    fn is_quote(&self, ix: usize) -> bool {
        let (start, end) = (self.starts[ix], self.starts[ix] + self.lines[ix].len());
        !self.in_block[ix]
            && self.overlay_hits.on(ix).any(|at| {
                let (range, _, kind) = &self.overlays[at];
                matches!(kind, MarkerKind::Quote { .. })
                    && clip_to_line(range, start, end).is_some()
            })
    }

    /// Identifies everything of line `ix` its height can depend on: its text,
    /// where its fonts change, its size and its hanging parts. Colours are
    /// left out: they never move a glyph.
    pub fn shape(&self, ix: usize) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let line = &self.lines[ix];
        line.hash(&mut hasher);
        if let Some(projection) = self.projection.as_deref() {
            line_scale(projection.line_scales(), ix)
                .to_bits()
                .hash(&mut hasher);
            line_hang(projection.line_scales(), ix).hash(&mut hasher);
            line_indent(projection.line_indents(), ix).hash(&mut hasher);
            let (start, styles) = (self.starts[ix], projection.styles());
            for style in self.style_hits.on(ix).map(|at| &styles[at]) {
                let range = style.range.start.0..style.range.end.0;
                if let Some(range) = clip_to_line(&range, start, start + line.len()) {
                    let font = (style.bold, style.italic, style.font_family.is_some());
                    (range, font, style.strikethrough).hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    /// The leaf of line `ix`, holding its prefix leaf if it has one.
    pub fn leaf(&self, ix: usize) -> Box<ProjectedLeaf> {
        let mut prefix = None;
        for (key, part) in self.parts(ix) {
            let leaf = Box::new(self.build_leaf(ix, key, part, prefix.take()));
            if key & PREFIX_LEAF == 0 {
                return leaf;
            }
            prefix = Some(leaf);
        }
        unreachable!("the last part of a line is its text")
    }

    fn build_leaf(
        &self,
        ix: usize,
        key: u64,
        part: Range<usize>,
        prefix: Option<Box<ProjectedLeaf>>,
    ) -> ProjectedLeaf {
        let shown = self.projection.as_deref();
        let styles = shown.map_or(&[][..], |p| p.styles());
        let scales = shown.map_or(&[][..], |p| p.line_scales());
        let decorations = self.decorations();
        let bold_gradient = decorations.and_then(|deco| deco.slots.bold);
        let letters = || match shown.and_then(|p| p.display_rope()) {
            Some(rope) => LetterGradient::from_rope(rope, &self.bold_spans),
            None => LetterGradient::new(shown.map_or("", |p| p.text()), &self.bold_spans),
        };
        let after_quote = ix > 0 && self.is_quote(ix - 1);
        let row_key = ix as u64 + 1;
        let full_line = self.lines[ix].as_str();
        let (lo, hi) = (part.start, part.end);
        let line = &full_line[part];
        let line_start = self.starts[ix] + lo;
        let line_end = line_start + line.len();

        let mut paragraph = Paragraph::default();
        let mut markers = Vec::new();
        let mut marked = Vec::new();
        for style in self.style_hits.on(ix).map(|at| &styles[at]) {
            let range = style.range.start.0..style.range.end.0;
            let Some(rel) = clip_to_line(&range, line_start, line_end) else {
                continue;
            };
            let mut mark = TextMark::default();
            if style.bold {
                mark = mark.bold();
            }
            if style.italic {
                mark = mark.italic();
            }
            if style.strikethrough {
                mark = mark.strikethrough();
            }
            if style.font_family.is_some() {
                mark = mark.code();
            }
            match style.color {
                Some(color) if color == gpui_base::text::gradient_run_color() => {
                    push_gradient_letters(
                        &mut markers,
                        &line[rel.clone()],
                        rel.start,
                        line_start,
                        bold_gradient,
                        &letters(),
                        self.background_color,
                    );
                }
                Some(color) => {
                    markers.push((rel.clone(), opaque_over(self.background_color, color)));
                }
                None => {}
            }
            marked.push((rel, mark));
        }
        // The text of a finished task, where the theme draws the task box. Its
        // range runs over the prefix of every further line, which is no text.
        let mut finished = Vec::new();
        if let (Some(deco), Some((_, _, checked))) = (decorations, &self.decoration_hits) {
            if deco.slots.task_box.is_some() && key & PREFIX_LEAF == 0 {
                for r in checked.on(ix).map(|at| &deco.checked_tasks[at]) {
                    finished.extend(clip_to_line(&(r.start.0..r.end.0), line_start, line_end));
                }
            }
        }
        for rel in &finished {
            marked.push((rel.clone(), TextMark::default().strikethrough()));
        }
        let mut pos = 0usize;
        let has_code = marked.iter().any(|(_, mark)| mark.code);
        let mut code_from = 0usize;
        for (range, mark) in disjoint_marks(marked) {
            if range.start > pos {
                paragraph.push(InlineNode::new(line[pos..range.start].to_owned()));
            }
            if !mark.code {
                code_from = range.end;
            } else if range.start > pos {
                code_from = range.start;
            }
            pos = range.end;
            let run = line[range].to_owned();
            let run_len = run.len();
            paragraph.push(InlineNode::new(run).marks(vec![(0..run_len, mark)]));
        }
        if pos < line.len() {
            paragraph.push(InlineNode::new(line[pos..].to_owned()));
            code_from = line.len();
        }
        if line.is_empty() {
            paragraph.push(InlineNode::new(String::new()));
        }

        // Apply FormattingMark colors after style colors so syntax marks win.
        for (range, color) in self.mark_hits.on(ix).map(|at| &self.marks[at]) {
            if let Some(rel) = clip_to_line(range, line_start, line_end) {
                markers.push((rel, opaque_over(self.background_color, *color)));
            }
        }

        // Before the overlays: what they hide stays hidden.
        if let Some(task_box) = decorations.and_then(|deco| deco.slots.task_box) {
            let muted = opaque_over(self.background_color, task_box.checked_text);
            markers.extend(finished.into_iter().map(|rel| (rel, muted)));
        }

        let mut line_overlays = Vec::new();
        for (range, src_range, kind) in self.overlay_hits.on(ix).map(|at| &self.overlays[at]) {
            if let Some(rel) = clip_to_line(range, line_start, line_end) {
                let is_quote = matches!(kind, MarkerKind::Quote { .. });
                // Hide raw marker glyphs behind painted widget/ornament using opaque background.
                markers.push((rel.clone(), self.background_color));
                line_overlays.push(OverlayMarker {
                    leaf_key: key,
                    leaf_range: rel,
                    source_range: src_range.clone(),
                    kind: kind.clone(),
                    is_first_quote_line: is_quote && !after_quote,
                    body_key: row_key,
                });
            }
        }

        let mut tag_ranges = Vec::new();
        let mut link_ranges = Vec::new();
        let mut heading_rule = false;
        if let (Some(deco), Some((tags, links, _))) = (decorations, &self.decoration_hits) {
            for r in tags.on(ix).map(|at| &deco.tags[at]) {
                if let Some(rel) = clip_to_line(&(r.start.0..r.end.0), line_start, line_end) {
                    tag_ranges.push(rel);
                }
            }
            for r in links.on(ix).map(|at| &deco.links[at]) {
                if let Some(rel) = clip_to_line(&(r.start.0..r.end.0), line_start, line_end) {
                    link_ranges.push(rel);
                }
            }
            heading_rule =
                hi == full_line.len() && deco.heading_rule_lines.binary_search(&ix).is_ok();
        }

        let mut line_spelling = Vec::new();
        for r in self.spelling_hits.on(ix).map(|at| &self.spelling[at]) {
            if let Some(rel) = clip_to_line(r, line_start, line_end) {
                line_spelling.push(rel);
            }
        }

        let scale = line_scale(scales, ix);
        let hang_bytes = if lo == 0 {
            line_hang(scales, ix).min(line.len())
        } else {
            0
        };
        let hang_prefix = if hang_bytes > 0 && line.is_char_boundary(hang_bytes) {
            line[..hang_bytes].to_owned()
        } else {
            String::new()
        };

        // Right-to-left code goes on from its other side.
        let joins_prefix = code_from == 0
            && prefix.as_deref().is_some_and(|prefix| prefix.ends_in_code)
            && !line.chars().any(is_right_to_left);

        ProjectedLeaf {
            key,
            block: BlockNode::Paragraph(paragraph.with_leaf_key(key)),
            markers,
            scale,
            hang_bytes,
            hang_prefix,
            overlay_markers: line_overlays,
            tag_ranges,
            link_ranges,
            spelling_ranges: line_spelling,
            heading_rule,
            prefix,
            column_text: (key & PREFIX_LEAF != 0 && !has_code).then(|| line.to_owned()),
            ends_in_code: code_from < line.len(),
            joins_prefix,
        }
    }
}

/// The marks of a line in text order, no byte in two of them: a leaf draws the
/// text of each. Providers list styles in any order and over each other, as
/// syntax colours over the code font (#4419); where they meet, all their marks
/// apply. Marks that do not meet are returned as they are.
fn disjoint_marks(marks: Vec<(Range<usize>, TextMark)>) -> Vec<(Range<usize>, TextMark)> {
    if marks.windows(2).all(|two| two[0].0.end <= two[1].0.start) {
        return marks;
    }
    let mut edges = Vec::with_capacity(marks.len() * 2);
    for (index, (range, _)) in marks.iter().enumerate() {
        edges.extend([(range.start, index, true), (range.end, index, false)]);
    }
    edges.sort_unstable();
    // How many of the marks open at `pos` are bold, italic, struck and code.
    let mut counts = [0usize; 4];
    let mut open = 0usize;
    let mut pos = 0usize;
    let mut out: Vec<(Range<usize>, TextMark)> = Vec::new();
    for (at, index, starts) in edges {
        if open > 0 && pos < at {
            let [bold, italic, strikethrough, code] = counts.map(|count| count > 0);
            let mark = TextMark {
                bold,
                italic,
                strikethrough,
                code,
                ..TextMark::default()
            };
            match out.last_mut() {
                // A colour alone does not cut the text.
                Some((last, same)) if last.end == pos && *same == mark => last.end = at,
                _ => out.push((pos..at, mark)),
            }
        }
        pos = at;
        let mark = &marks[index].1;
        let flags = [mark.bold, mark.italic, mark.strikethrough, mark.code];
        for (count, on) in counts.iter_mut().zip(flags) {
            if starts {
                *count += usize::from(on);
            } else {
                *count -= usize::from(on);
            }
        }
        if starts {
            open += 1;
        } else {
            open -= 1;
        }
    }
    out
}

type ProjectedRanges = (
    Vec<(Range<usize>, Hsla)>,
    Vec<(Range<usize>, Range<SourceByte>, MarkerKind)>,
    Vec<Range<usize>>,
);

/// Syntax mark colours, overlays and spelling marks by projected bytes.
fn projected_ranges(
    proj: &dyn SourceProjection,
    spelling_ranges: &[Range<usize>],
) -> ProjectedRanges {
    let proj_markers = proj.markers();
    // Pre-map projection markers to projected byte ranges.
    let mut formatting_marks: Vec<(Range<usize>, Hsla)> = Vec::new();
    let mut overlay_defs: Vec<(Range<usize>, Range<SourceByte>, MarkerKind)> = Vec::new();
    for m in proj_markers {
        let Some(p_start) = proj.to_projected(m.range.start, ConcealBias::Left) else {
            continue;
        };
        let Some(p_end) = proj.to_projected(m.range.end, ConcealBias::Right) else {
            continue;
        };
        if p_start.0 >= p_end.0 {
            continue;
        }
        match &m.kind {
            MarkerKind::FormattingMark { color } => {
                formatting_marks.push((p_start.0..p_end.0, *color));
            }
            MarkerKind::Task { .. }
            | MarkerKind::Quote { .. }
            | MarkerKind::Bullet { .. }
            | MarkerKind::Rule => {
                if !proj.marker_scope_is_raw(&m.scope) {
                    overlay_defs.push((p_start.0..p_end.0, m.range.clone(), m.kind.clone()));
                }
            }
            MarkerKind::CodeBlock => {}
        }
    }

    // Pre-map spelling source ranges to projected byte ranges.
    let mut projected_spelling: Vec<Range<usize>> = Vec::new();
    for sr in spelling_ranges {
        if let (Some(ps), Some(pe)) = (
            proj.to_projected(SourceByte(sr.start), ConcealBias::Left),
            proj.to_projected(SourceByte(sr.end), ConcealBias::Right),
        ) {
            if ps.0 < pe.0 {
                projected_spelling.push(ps.0..pe.0);
            }
        }
    }
    (formatting_marks, overlay_defs, projected_spelling)
}

/// What the height of every row depends on besides the row itself. The width
/// is compared where it is known, in prepaint.
#[derive(Clone, PartialEq)]
pub(super) struct RowEnv {
    pub style: TextViewStyle,
    pub font_family: Option<SharedString>,
    pub font_size: Pixels,
    pub text_width: Pixels,
    pub rem_size: Pixels,
    pub scale_factor: f32,
    /// A resized window changes the width in this very frame.
    pub viewport: gpui::Size<Pixels>,
}

/// Row heights by [`DisplayLines::shape`], valid for one [`RowEnv`] and width.
#[derive(Default)]
pub(super) struct RowHeights {
    env: Option<RowEnv>,
    width: Pixels,
    /// `None`: laid out alone, the row took another height than in the flow.
    /// It is always laid out in the flow.
    heights: HashMap<u64, Option<Pixels>>,
}

impl RowHeights {
    pub fn enter(&mut self, env: RowEnv, lines: usize) {
        if self.env.as_ref() != Some(&env) {
            self.heights.clear();
            self.env = Some(env);
        } else if self.heights.len() > 4 * lines + 1024 {
            // Every edit leaves the line's former shape behind.
            self.heights.clear();
        }
    }
    fn get(&self, shape: u64) -> Option<Pixels> {
        self.heights.get(&shape).copied().flatten()
    }
    fn measured(&mut self, shape: u64, height: Pixels) {
        self.heights.entry(shape).or_insert(Some(height));
    }
    /// The height kept for `shape` is wrong, so the others may be as well
    /// (a font was loaded).
    fn wrong(&mut self, shape: u64) {
        self.heights.retain(|_, height| height.is_none());
        self.heights.insert(shape, None);
    }
}

/// What the host paints over the rows built in this frame.
#[derive(Default)]
pub(super) struct RowPaints {
    pub overlays: Vec<OverlayMarker>,
    pub tags: Vec<LeafRangePaint>,
    pub links: Vec<LeafRangePaint>,
    pub spelling: Vec<LeafRangePaint>,
    pub heading_rules: Vec<u64>,
}

impl RowPaints {
    fn add(&mut self, leaf: &ProjectedLeaf) {
        let paints = |ranges: &[Range<usize>]| {
            let leaf_key = leaf.key;
            ranges
                .iter()
                .map(|range| LeafRangePaint {
                    leaf_key,
                    leaf_range: range.clone(),
                })
                .collect::<Vec<_>>()
        };
        self.overlays.extend(leaf.overlay_markers.iter().cloned());
        self.tags.extend(paints(&leaf.tag_ranges));
        self.links.extend(paints(&leaf.link_ranges));
        self.spelling.extend(paints(&leaf.spelling_ranges));
        if leaf.heading_rule {
            self.heading_rules.push(leaf.key);
        }
    }
}

/// One frame's flow of text rows and rendered blocks.
pub(super) struct Flow {
    pub lines: DisplayLines,
    pub host: Entity<LivePreviewHost>,
    pub source: Rope,
    pub rcx: RenderContext,
    pub font_family: Option<SharedString>,
    pub font_size: Pixels,
    pub line_height: Pixels,
    pub text_width: Pixels,
    pub block_renderer: Option<BlockRenderer>,
    pub block_press: BlockPressSlot,
    pub block_geometry: BlockGeometries,
    pub scroll: ScrollHandle,
    pub bottom_room: Pixels,
    pub typewriter: bool,
    pub stamp: SourceStamp,
    pub head: usize,
    pub caret_leaf: Option<(u64, usize)>,
    pub anchor: Option<(ViewAnchor, u64)>,
    /// The line asked to the top of the viewport.
    pub top_line: Option<usize>,
    /// Build every row: a drag may reach any of them.
    pub build_all: bool,
    pub heights: Rc<RefCell<RowHeights>>,
    pub paints: RefCell<RowPaints>,
    /// Where the rows that were not built are, by line.
    pub skipped: SkippedRows,
    /// A text row ending below the viewport top was built: the view anchor.
    pub anchored: Cell<bool>,
    /// A built row does not have the height the flow gave it.
    pub misplaced: Cell<bool>,
    /// Some row is drawn from its kept height.
    pub reused: Cell<bool>,
}

/// The flow's element and the rows measured before it is prepainted.
pub(super) struct FlowElement {
    pub element: AnyElement,
    pub caret_row: Option<CaretRow>,
    pub anchor_row: Option<AnchorRow>,
}

pub(super) fn line_of(key: u64) -> usize {
    (key & !PREFIX_LEAF) as usize - 1
}

impl Flow {
    /// The source line that display line `ix` starts, zero-based. `None` for
    /// a row that continues one: an inline `<br>` breaks the line drawn, not
    /// the line of the file.
    pub fn source_line_at(&self, ix: usize) -> Option<usize> {
        let (before, start) = self.lines.source_around_start(ix)?;
        let row = |at: usize| self.source.offset_to_point(at).row;
        let line = row(start);
        (before.map(row) != Some(line)).then_some(line)
    }

    /// Forgets what an earlier prepaint of this frame collected.
    pub fn begin_prepaint(&self) {
        self.skipped.borrow_mut().clear();
        self.paints.take();
        self.anchored.set(false);
        self.misplaced.set(false);
    }

    /// Rows needed wherever they are: the caret's and its neighbours, the
    /// one the view is anchored to and the one asked to the top.
    fn needed_rows(&self) -> impl Fn(usize) -> bool {
        let items = &self.lines.items;
        let mut needed = Vec::new();
        if let Some((key, _)) = self.caret_leaf {
            let caret = line_of(key);
            let texts = || {
                items.iter().filter_map(|item| match item {
                    Item::Line(ix) => Some(*ix),
                    Item::Block(_) => None,
                })
            };
            if let Some(at) = texts().position(|ix| ix == caret) {
                needed.extend(
                    texts()
                        .skip(at.saturating_sub(CARET_NEIGHBOURS))
                        .take(at.min(CARET_NEIGHBOURS) + 1 + CARET_NEIGHBOURS),
                );
            }
        }
        needed.extend(self.anchor.map(|(_, key)| line_of(key)));
        needed.extend(self.top_line);
        let all = self.build_all;
        move |ix| all || needed.contains(&ix)
    }

    /// The flow; with `reuse`, rows of a known height are built only in view.
    pub fn build(self: &Rc<Self>, reuse: bool, window: &mut Window, cx: &mut App) -> FlowElement {
        self.reused.set(false);
        let caret_layout = Rc::new(Cell::new(None));
        let anchor_layout = Rc::new(Cell::new(None));
        let mut caret_row = None;
        let mut anchor_row = None;
        let needed = self.needed_rows();
        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .pt(VERTICAL_PADDING)
            .pb(VERTICAL_PADDING + self.bottom_room);
        for item in &self.lines.items {
            match item {
                Item::Line(ix) => {
                    let shape = self.lines.shape(*ix);
                    let height = self.heights.borrow().get(shape).filter(|_| reuse);
                    if height.is_some() {
                        self.reused.set(true);
                    }
                    let mut layout = None;
                    match (self.caret_leaf, self.anchor) {
                        (Some((key, index)), _) if self.typewriter && line_of(key) == *ix => {
                            let scale = self.lines.scale(*ix);
                            caret_row = Some(CaretRow {
                                layout: caret_layout.clone(),
                                leaf: Some((key, index)),
                                line_height: self.line_height * scale,
                                key: (self.stamp, self.head),
                            });
                            layout = Some(caret_layout.clone());
                        }
                        (_, Some((anchor, key))) if line_of(key) == *ix => {
                            anchor_row = Some(AnchorRow {
                                anchor,
                                layout: anchor_layout.clone(),
                            });
                            layout = Some(anchor_layout.clone());
                        }
                        _ => {}
                    }
                    content = content.child(TextRow {
                        flow: self.clone(),
                        ix: *ix,
                        shape,
                        height,
                        needed: needed(*ix),
                        layout,
                        built: None,
                    });
                }
                Item::Block(block) => {
                    let start = block.source.start.0.min(self.source.len());
                    let end = block.source.end.0.min(self.source.len());
                    let holds_caret = self.typewriter
                        && self.caret_leaf.is_none()
                        && caret_row.is_none()
                        && start <= self.head
                        && self.head <= end;
                    if holds_caret {
                        caret_row = Some(CaretRow {
                            layout: caret_layout.clone(),
                            leaf: None,
                            line_height: self.line_height,
                            key: (self.stamp, self.head),
                        });
                    }
                    if let Some(child) = self.block(block, start..end, window, cx) {
                        content = content.child(RowProbe {
                            layout: holds_caret.then(|| caret_layout.clone()),
                            block: Some((start..end, self.block_geometry.clone())),
                            child,
                        });
                    }
                }
            }
        }
        FlowElement {
            element: content.into_any_element(),
            caret_row,
            anchor_row,
        }
    }

    fn block(
        &self,
        block: &ProjectionBlock,
        source: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let _work = phase("live_block");
        let renderer = self.block_renderer.as_ref()?;
        // Only the block's own bytes are copied out of the Rope.
        let text = if source.start <= source.end
            && self.source.is_char_boundary(source.start)
            && self.source.is_char_boundary(source.end)
        {
            self.source.slice(source.clone()).to_string()
        } else {
            String::new()
        };
        let element = renderer(block, &text, self.text_width, window, cx);
        let host_entity = self.host.clone();
        let block_start = source.start;
        let block_press = self.block_press.clone();
        let key = block.key;
        Some(
            div()
                .id(ElementId::Name(
                    format!("lp-block-{key}-{block_start}").into(),
                ))
                .w_full()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    let target = block_press
                        .lock()
                        .ok()
                        .and_then(|mut slot| {
                            let press = (*slot)?;
                            if press.position == event.position {
                                *slot = None;
                                Some(press.offset.0)
                            } else {
                                None
                            }
                        })
                        .unwrap_or(block_start);
                    host_entity.update(cx, |this, cx| {
                        this.focus.focus(window, cx);
                        let stamp = this.input.read(cx).source_stamp();
                        cx.emit(SourceClick {
                            stamp,
                            offset: SourceByte(target),
                            event: event.clone(),
                        });
                        this.set_selection_endpoints(target, target, cx);
                    });
                    cx.stop_propagation();
                })
                .child(element)
                .into_any_element(),
        )
    }

    /// The element of text line `ix`, with what the host paints over it.
    fn text_row(
        &self,
        ix: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> (AnyElement, Box<ProjectedLeaf>) {
        let _work = phase("live_row");
        let leaf = self.lines.leaf(ix);
        let scaled_size = self.font_size * leaf.scale;
        let scaled_lh = self.line_height * leaf.scale;
        let mut rcx = self.rcx.clone();
        if (leaf.scale - 1.).abs() > 0.01 {
            rcx = rcx.with_body_font_size(scaled_size);
        }
        for leaf in leaf.prefix.as_deref().into_iter().chain([&*leaf]) {
            if !leaf.markers.is_empty() {
                rcx = rcx.with_foreground_ranges(leaf.key, leaf.markers.clone());
            }
        }
        // The prefix is as wide as it is drawn: its column is laid out from
        // the prefix itself, in its fonts and with the box of its code
        // (#4422). A prefix in the note's font also gets the pixel to spare
        // it always had.
        let least = leaf.prefix.as_deref().and_then(|prefix| {
            let text = prefix.column_text.as_deref()?;
            Some(column_width(
                text,
                self.font_family.as_ref(),
                scaled_size,
                window,
            ))
        });
        // An indent of code and the code after it are drawn as one box: the
        // padding and the corners between them would move the text off the
        // columns of the lines without an indent (#4425).
        let joined = leaf.joins_prefix.then(|| {
            let without = |inner: fn(StyleRefinement) -> StyleRefinement| {
                let style = rcx.style().clone();
                let code = inner(style.inline_code_style().clone());
                rcx.clone().with_style(style.with_inline_code_style(code))
            };
            (
                without(|code| code.pr_0().rounded_r_none()),
                without(|code| code.pl_0().rounded_l_none()),
            )
        });
        let (prefix_rcx, body_rcx) = joined
            .as_ref()
            .map_or((&rcx, &rcx), |(prefix, body)| (prefix, body));
        let mut render_leaf = |leaf: &ProjectedLeaf, rcx: &RenderContext| {
            let single = [&leaf.block];
            let pos = FlowPosition::at(&single, 0, true);
            leaf.block
                .render_with_id(ElementId::Integer(leaf.key), pos, rcx, window, cx)
        };
        let rendered = match leaf.prefix.as_deref() {
            Some(prefix) => {
                let prefix_el = render_leaf(prefix, prefix_rcx);
                let body_el = render_leaf(&leaf, body_rcx);
                // Up to half the text width; deeper nesting hangs left of
                // the text column, as the native editor did (#1641).
                div()
                    .flex()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_end()
                            .max_w(self.text_width / 2.)
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .when_some(least, |column, least| column.min_w(least))
                                    .child(prefix_el),
                            ),
                    )
                    .child(div().flex_1().min_w_0().child(body_el))
                    .into_any_element()
            }
            None => render_leaf(&leaf, &rcx),
        };
        let mut row = div()
            .w_full()
            .min_h(scaled_lh)
            .text_size(scaled_size)
            .line_height(scaled_lh);
        if leaf.hang_bytes > 0 && !leaf.hang_prefix.is_empty() {
            // Shift hanging heading markers (# ) into the left margin so heading text
            // stays aligned with body text.
            let hang_w = scaled_size * (leaf.hang_prefix.chars().count() as f32 * 0.56);
            row = row.ml(-hang_w);
        }
        // The margin needs a parent also when the row is laid out alone.
        let element = div()
            .flex()
            .flex_col()
            .w_full()
            .child(row.child(rendered))
            .into_any_element();
        (element, leaf)
    }
}

/// One text line of the flow.
struct TextRow {
    flow: Rc<Flow>,
    ix: usize,
    shape: u64,
    /// The kept height; without one the row is laid out in the flow.
    height: Option<Pixels>,
    needed: bool,
    layout: Option<Rc<Cell<Option<LayoutId>>>>,
    built: Option<(AnyElement, Box<ProjectedLeaf>)>,
}

impl Element for TextRow {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let id = match self.height {
            Some(height) => {
                let mut style = Style {
                    flex_shrink: 0.,
                    ..Style::default()
                };
                style.size.width = gpui::relative(1.).into();
                style.size.height = height.into();
                window.request_layout(style, None, cx)
            }
            None => {
                let built = self.built.insert(self.flow.text_row(self.ix, window, cx));
                built.0.request_layout(window, cx)
            }
        };
        if let Some(layout) = &self.layout {
            layout.set(Some(id));
        }
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let flow = self.flow.clone();
        let view = flow.scroll.bounds();
        let below_top = bounds.bottom() > view.top();
        if let Some(height) = self.height {
            let near = bounds.bottom() >= view.top() - OVERSCAN
                && bounds.top() <= view.bottom() + OVERSCAN;
            // The first text row below the viewport top anchors the view
            // also when a rendered block fills it.
            let anchors = below_top && !flow.anchored.get();
            if !(near || self.needed || anchors) {
                flow.skipped.borrow_mut().insert(self.ix, bounds);
                return;
            }
            let (element, _) = self.built.insert(flow.text_row(self.ix, window, cx));
            let space = size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::MinContent,
            );
            let alone = element.layout_as_root(space, window, cx).height;
            if (alone - height).abs() > px(0.01) {
                flow.heights.borrow_mut().wrong(self.shape);
                flow.misplaced.set(true);
            }
            element.prepaint_at(bounds.origin, window, cx);
        } else if let Some((element, _)) = &mut self.built {
            flow.heights
                .borrow_mut()
                .measured(self.shape, bounds.size.height);
            element.prepaint(window, cx);
        }
        if below_top {
            flow.anchored.set(true);
        }
        if let Some((_, leaf)) = &self.built {
            let mut paints = flow.paints.borrow_mut();
            leaf.prefix
                .as_deref()
                .into_iter()
                .for_each(|p| paints.add(p));
            paints.add(leaf);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some((element, _)) = &mut self.built {
            element.paint(window, cx);
        }
    }
}

impl DisplayLines {
    fn scale(&self, ix: usize) -> f32 {
        self.projection
            .as_deref()
            .map_or(1., |p| line_scale(p.line_scales(), ix))
    }
}

/// The canvas is `width` wide: heights kept for another width are dropped.
/// Whether this frame's flow used any of them.
pub(super) fn width_changed(flow: &Flow, width: Pixels) -> bool {
    let mut heights = flow.heights.borrow_mut();
    if heights.width == width {
        return false;
    }
    heights.width = width;
    heights.heights.clear();
    flow.reused.get()
}
