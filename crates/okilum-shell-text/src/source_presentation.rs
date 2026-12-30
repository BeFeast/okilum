//! App-owned raw classifier bridge: classify off-thread, compose reviewed source mappings.
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Mutex},
};

use okilum_core::{
    source_classifier::{self, Classification, RetainedPresentation, Style},
    source_projection::{Active, Bias, Projection, Snapshot},
    tex,
};
use okilum_shell_editor::projection::{
    ActiveSource, ConcealBias, LineIndent, LineScale, MarkerKind, ProjectedByte, ProjectionBlock,
    ProjectionDecorations, ProjectionMarker, ProjectionProvider, ProjectionStyle, SourceByte,
    SourceProjection, SourceSnapshot,
};

#[path = "source_presentation/code_syntax.rs"]
mod code_syntax;

#[path = "source_presentation/punctuation.rs"]
mod punctuation;

#[path = "source_presentation/display_metadata.rs"]
mod display_metadata;

#[cfg(test)]
#[path = "source_presentation/punctuation_editor_tests.rs"]
mod punctuation_editor_tests;

#[cfg(test)]
#[path = "source_presentation/live_hanging_prefix_hit_tests.rs"]
mod live_hanging_prefix_hit_tests;

#[path = "source_presentation/code_languages.rs"]
pub mod code_languages;

#[allow(dead_code)] // Full authored metadata is separate from display backend selection.
#[path = "source_presentation/navigation_inventory.rs"]
pub mod navigation_inventory;

pub const BODY_FONT: &str = "Noto Sans";
pub const CODE_FONT: &str = "Cascadia Code";

/// App theme colors; they do not participate in parsing or source revisions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectionColors {
    /// H1..H6 (index 0 = H1), as the Reader draws them (#3153).
    pub headings: [gpui::Hsla; 6],
    pub link: gpui::Hsla,
    /// Theme accent text colour, used for inline `#tag` text when no `tag` slot is set (#3487).
    pub accent: gpui::Hsla,
    /// Quiet rows such as reference definitions.
    pub muted: gpui::Hsla,
    /// Theme decoration slots (#3154), the same ones the Reader draws.
    pub decorations: gpui_base::text::TextDecorations,
}

impl ProjectionColors {
    /// The colour of a heading level; levels outside 1-6 are clamped.
    pub fn heading(&self, level: u8) -> gpui::Hsla {
        self.headings[usize::from(level.clamp(1, 6)) - 1]
    }
}

// The standalone projection fixture imports this module without app theme colors.
#[allow(dead_code)]
struct ColoredProvider {
    provider: Arc<CachedProvider>,
    colors: ProjectionColors,
    code_font: String,
    syntax_theme: Option<Arc<gpui_component::highlighter::HighlightTheme>>,
    agent_imports: bool,
}
impl ProjectionProvider for ColoredProvider {
    fn compose(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>> {
        self.provider.compose_document_syntax(
            source,
            active,
            Some(self.colors),
            &self.code_font,
            self.syntax_theme.as_deref(),
            self.agent_imports,
        )
    }
}

pub struct CachedProvider {
    source: SourceSnapshot,
    classified: Classification,
    retained: Mutex<RetainedPresentation>,
    links: Vec<source_classifier::NoteLink>,
    /// Rendered blocks (tables, images) of the classified revision, with their
    /// exact bytes, so a later revision can find them before it is classified
    /// (S7, #936).
    tables: Vec<(Range<usize>, String)>,
    fenced_blocks: HashMap<String, String>,
    /// Import and ignored `@@name` directive lines, in source order.
    document_imports: Vec<okilum_core::agent_imports::Import>,
    syntax: code_syntax::CodeSyntax,
    /// One-line renderings of inline formulas by their TeX, None when the TeX
    /// cannot be drawn (#1645). Filled on first use; bounded.
    formulas: Mutex<HashMap<Box<str>, Option<Arc<tex::Linear>>>>,
    display_metadata: Mutex<Option<display_metadata::Metadata>>,
}

/// Distinct formulas remembered per classification; typing a new formula
/// elsewhere in a note with more simply starts again.
const FORMULA_CACHE: usize = 512;

/// The inline formula holding the caret: its `$…$` source range and TeX.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormulaAt {
    pub range: Range<usize>,
    pub tex: String,
}

impl CachedProvider {
    /// Reuse the classification when the theme changes; never parse on the UI thread.
    // The standalone projection fixture deliberately uses the unthemed provider.
    #[allow(dead_code)]
    pub fn with_colors(self: Arc<Self>, colors: ProjectionColors) -> Arc<dyn ProjectionProvider> {
        self.with_code_font(colors, CODE_FONT.to_owned())
    }
    /// Change presentation without reclassifying or replacing the source buffer.
    pub fn with_code_font(
        self: Arc<Self>,
        colors: ProjectionColors,
        code_font: String,
    ) -> Arc<dyn ProjectionProvider> {
        Arc::new(ColoredProvider {
            provider: self,
            colors,
            code_font,
            syntax_theme: None,
            agent_imports: false,
        })
    }
    /// Reuse worker-produced semantic captures with the active Reader theme.
    #[allow(dead_code)] // Standalone examples use the unthemed provider.
    pub fn with_code_syntax(
        self: Arc<Self>,
        colors: ProjectionColors,
        code_font: String,
        theme: Arc<gpui_component::highlighter::HighlightTheme>,
    ) -> Arc<dyn ProjectionProvider> {
        self.with_document_syntax(colors, code_font, theme, false)
    }
    /// Agent-document decorations are opt-in; ordinary prose and code examples
    /// retain their existing projection. Imports were parsed on the worker.
    pub fn with_document_syntax(
        self: Arc<Self>,
        colors: ProjectionColors,
        code_font: String,
        theme: Arc<gpui_component::highlighter::HighlightTheme>,
        agent_imports: bool,
    ) -> Arc<dyn ProjectionProvider> {
        Arc::new(ColoredProvider {
            provider: self,
            colors,
            code_font,
            syntax_theme: Some(theme),
            agent_imports,
        })
    }
    /// Call only from a background classification task.
    #[allow(dead_code)] // Legacy entry for standalone projection fixtures and tests.
    pub fn classify(source: SourceSnapshot) -> Self {
        let links = if source.text.len() <= source_classifier::MAX_BYTES {
            okilum_core::document_links::parse(&source.text)
                .into_iter()
                .map(|link| source_classifier::NoteLink {
                    label: link.range.clone(),
                    range: link.range,
                    target: link.target,
                    wiki: link.wiki,
                })
                .collect()
        } else {
            Vec::new()
        };
        Self::from_links(source, links)
    }
    /// One authored-link producer for the Brain's actual worker. Reading a
    /// completion here checks its immutable input; UI admission remains separate.
    #[allow(dead_code)] // Standalone projection examples still use classify.
    pub fn classify_navigation(
        request: navigation_inventory::Request,
        input: navigation_inventory::Input,
    ) -> Result<(Self, navigation_inventory::Completion), navigation_inventory::Error> {
        Self::classify_navigation_reusing(request, input, None)
    }
    pub fn classify_navigation_reusing(
        request: navigation_inventory::Request,
        input: navigation_inventory::Input,
        previous: Option<&Self>,
    ) -> Result<(Self, navigation_inventory::Completion), navigation_inventory::Error> {
        let completion = request.compute();
        let links = completion.view(&input)?.legacy_links().to_vec();
        Ok((
            Self::from_links_reusing(input.source, links, previous),
            completion,
        ))
    }
    fn from_links(source: SourceSnapshot, links: Vec<source_classifier::NoteLink>) -> Self {
        Self::from_links_reusing(source, links, None)
    }
    fn from_links_reusing(
        source: SourceSnapshot,
        links: Vec<source_classifier::NoteLink>,
        previous: Option<&Self>,
    ) -> Self {
        // Release the old provider's lock before the background canonical parse.
        let predecessor = previous.and_then(|p| p.retained.lock().ok().map(|r| r.clone()));
        let snapshot = core_snapshot(&source).with_edit(
            predecessor
                .as_ref()
                .and_then(|p| source.text.edit_since(p.snapshot().text().id()))
                .map(|e| okilum_core::source_projection::revision::Edit {
                    previous: e.previous,
                    old: e.old,
                    inserted: e.inserted,
                }),
        );
        let classified = source_classifier::classify_reusing(&snapshot, predecessor.as_ref());
        let document_imports = if source.text.len() <= source_classifier::MAX_BYTES {
            // Ignored `@@name` lines (#2939) are drawn through the same
            // decoration renderer, which shows them as text with a hint.
            let mut lines = okilum_core::agent_imports::parse(&source.text);
            lines.extend(okilum_core::agent_imports::ignored(&source.text));
            lines.sort_by_key(|line| line.line.start);
            lines
        } else {
            Vec::new()
        };
        let tables = classified
            .decorations_for(&snapshot)
            .unwrap_or_default()
            .iter()
            .filter(|m| is_rendered_block(m, &source.text))
            .filter_map(|m| {
                Some((
                    m.range.clone(),
                    source.text.get(m.range.clone())?.to_owned(),
                ))
            })
            .collect();
        let fenced_blocks = classified
            .decorations_for(&snapshot)
            .unwrap_or_default()
            .iter()
            .filter(|m| {
                matches!(
                    m.kind,
                    source_classifier::decorations::Kind::CodeBlock { fenced: true }
                )
            })
            .filter_map(|m| {
                let raw = source.text.get(m.range.clone())?;
                Some((raw.to_owned(), standalone_fenced_source(raw)))
            })
            .collect();
        let syntax = code_syntax::CodeSyntax::new(&source, &classified);
        let provider = Self {
            source,
            syntax,
            fenced_blocks,
            document_imports,
            retained: Mutex::new(RetainedPresentation::new_reusing(
                &classified,
                predecessor.as_ref(),
            )),
            classified,
            links,
            tables,
            formulas: Default::default(),
            display_metadata: Default::default(),
        };
        {
            let retained = provider.retained.lock().expect("new presentation");
            *provider
                .display_metadata
                .lock()
                .expect("new display metadata") =
                Some(display_metadata::Metadata::new(&provider, &retained).reusing(previous));
        }
        provider
    }

    /// The formula a caret at `cursor` reveals (edges included), when the
    /// projection has been composed for exactly this source revision. Looks
    /// at the caret's line only: inline formulas never span lines.
    #[allow(dead_code)] // Standalone projection examples have no preview card.
    pub fn formula_at(
        &self,
        stamp: okilum_shell_editor::projection::SourceStamp,
        cursor: usize,
    ) -> Option<FormulaAt> {
        let retained = self.retained.lock().ok()?;
        let snapshot = retained.snapshot();
        if snapshot.generation() != stamp.generation
            || snapshot.document() != stamp.document.to_string()
        {
            return None;
        }
        let text = snapshot.text();
        let cursor = cursor.min(text.len());
        let line_start = text.line_bounds(cursor).start;
        let styles = retained.styles();
        let first = styles.partition_point(|s| s.range.start < line_start);
        styles[first..]
            .iter()
            .take_while(|s| s.range.start <= cursor + 1)
            .filter(|s| s.style == Style::Math)
            .map(|s| s.range.start - 1..s.range.end + 1)
            .find(|outer| outer.start <= cursor && cursor <= outer.end)
            .and_then(|outer| {
                Some(FormulaAt {
                    tex: text.get(outer.start + 1..outer.end - 1)?.into_owned(),
                    range: outer,
                })
            })
    }

    fn formula(&self, tex: &str) -> Option<Arc<tex::Linear>> {
        let mut formulas = self.formulas.lock().ok()?;
        if let Some(known) = formulas.get(tex) {
            return known.clone();
        }
        if formulas.len() >= FORMULA_CACHE {
            formulas.clear();
        }
        let rendered = tex::linear(tex).ok().map(Arc::new);
        formulas.insert(tex.into(), rendered.clone());
        rendered
    }

    /// Off-thread preparation keeps standalone list continuations from turning
    /// a fence indented by four spaces into literal indented code.
    #[allow(dead_code)] // Standalone projection examples do not render blocks.
    pub fn block_markdown(&self, source: &str) -> Option<&str> {
        self.fenced_blocks.get(source).map(String::as_str)
    }

    // Shared with native_projection216, which only consumes presentation data.
    #[allow(dead_code)]
    pub fn note_links(&self) -> &[source_classifier::NoteLink] {
        &self.links
    }
    // The isolated native example has no limit-status control.
    #[allow(dead_code)]
    pub fn limited(&self) -> bool {
        self.classified.reasons().iter().any(|reason| {
            matches!(
                reason,
                source_classifier::SourceReason::InputLimit
                    | source_classifier::SourceReason::StructureLimit
            )
        })
    }
    pub fn source(&self) -> &SourceSnapshot {
        &self.source
    }
    /// The text of `range` without Markdown markers, from the projection kept
    /// for this revision: nothing is parsed (#4555).
    #[allow(dead_code)] // The standalone examples include this file alone.
    pub fn visible_text(&self, range: Range<usize>) -> Option<String> {
        let retained = self.retained.lock().ok()?;
        let projection = retained.base_projection()?;
        let snapshot = projection.snapshot();
        let markers = self.classified.decorations_for(snapshot).ok()?;
        let d_start = projection.source_to_display(snapshot, range.start).ok()?;
        let d_end = projection.source_to_display(snapshot, range.end).ok()?;
        if d_start >= d_end {
            return Some(String::new());
        }
        let display = projection.display();
        let mut hidden: Vec<Range<usize>> = markers
            .iter()
            .filter(|marker| {
                matches!(
                    marker.kind,
                    source_classifier::decorations::Kind::Unordered { .. }
                        | source_classifier::decorations::Kind::Quote { .. }
                        | source_classifier::decorations::Kind::Task { .. }
                )
            })
            .filter_map(|marker| {
                let s = projection
                    .source_to_display(snapshot, marker.range.start)
                    .ok()?;
                let e = projection
                    .source_to_display(snapshot, marker.range.end)
                    .ok()?;
                let clamped = s.max(d_start)..e.min(d_end);
                (clamped.start < clamped.end).then_some(clamped)
            })
            .collect();
        if hidden.is_empty() {
            return display.get(d_start..d_end).map(str::to_owned);
        }
        hidden.sort_by_key(|r| (r.start, r.end));
        let mut out = String::with_capacity(d_end - d_start);
        let mut cursor = d_start;
        for skip in hidden {
            if skip.start > cursor {
                if let Some(chunk) = display.get(cursor..skip.start) {
                    out.push_str(chunk);
                }
            }
            cursor = cursor.max(skip.end);
        }
        if cursor < d_end {
            if let Some(chunk) = display.get(cursor..d_end) {
                out.push_str(chunk);
            }
        }
        Some(out)
    }
    // Used by the isolated native evidence fixture.
    #[allow(dead_code)]
    pub fn reasons(&self) -> String {
        format!("{:?}", self.classified.reasons())
    }
}

fn core_snapshot(source: &SourceSnapshot) -> Snapshot {
    if !source.text.is_native() {
        return Snapshot::new(
            source.stamp.document.to_string(),
            source.stamp.generation,
            source.text.as_ref(),
        );
    }
    Snapshot::from_rope(
        source.stamp.document.to_string(),
        source.stamp.generation,
        okilum_core::source_projection::revision::Text::from_identified_rope(
            source.text.rope().clone(),
            source.text.id(),
        ),
        None,
    )
}
fn raw_range(range: &Range<SourceByte>) -> Range<usize> {
    range.start.0..range.end.0
}

impl ProjectionProvider for CachedProvider {
    fn compose(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>> {
        self.compose_colored(source, active, None, CODE_FONT)
    }
}
impl CachedProvider {
    fn compose_colored(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
        colors: Option<ProjectionColors>,
        code_font: &str,
    ) -> Option<Arc<dyn SourceProjection>> {
        self.compose_with_syntax(source, active, colors, code_font, None)
    }
    fn compose_with_syntax(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
        colors: Option<ProjectionColors>,
        code_font: &str,
        syntax_theme: Option<&gpui_component::highlighter::HighlightTheme>,
    ) -> Option<Arc<dyn SourceProjection>> {
        self.compose_document_syntax(source, active, colors, code_font, syntax_theme, false)
    }
    fn compose_document_syntax(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
        colors: Option<ProjectionColors>,
        code_font: &str,
        syntax_theme: Option<&gpui_component::highlighter::HighlightTheme>,
        agent_imports: bool,
    ) -> Option<Arc<dyn SourceProjection>> {
        // #214's stricter cap is a presentation limit, not a buffer limit.
        if source.text.len() > source_classifier::MAX_BYTES {
            return None;
        }
        let mut retained = self.retained.lock().ok()?;
        let current = core_snapshot(source).with_edit(
            source
                .text
                .edit_since(retained.snapshot().text().id())
                .map(|e| okilum_core::source_projection::revision::Edit {
                    previous: e.previous,
                    old: e.old,
                    inserted: e.inserted,
                }),
        );
        if retained.snapshot() != &current {
            // An edit no reparse can prove keeps the blocks above it and
            // draws only the edited block and the rest below as source,
            // never the whole note (#1621).
            *retained = retained
                .remap(&current)
                .or_else(|| retained.remap_raw_tail(&current))?;
        }
        let selection = active.anchor.0.min(active.head.0)..active.anchor.0.max(active.head.0);
        let mut reveal = Active {
            selection: Some(selection),
            composition: active.composition.as_ref().map(raw_range),
        };
        // Independently validate exact native ranges before taking their union.
        // An enclosing union must never hide an invalid/subgrapheme endpoint.
        retained.validate_active(&reveal).ok()?;
        if let Some(replacement) = active.replacement.as_ref().map(raw_range) {
            retained
                .validate_active(&Active {
                    selection: Some(replacement.clone()),
                    composition: None,
                })
                .ok()?;
            reveal.composition = Some(match reveal.composition {
                Some(composition) => {
                    composition.start.min(replacement.start)..composition.end.max(replacement.end)
                }
                None => replacement,
            });
        }
        let reveal_snapshot = retained.prepare_reveal(&reveal).ok()?;
        let projection = reveal_snapshot.projection().clone();
        let mut styles = projected_styles(&projection, retained.styles(), colors, code_font)?;
        if let Some(theme) = syntax_theme {
            // Native StyleCursor accepts unsorted ranges and retains provider
            // order: later semantic colors override broad Markdown captures.
            self.syntax
                .project_retained(source, &projection, theme, &mut styles, Some(&retained));
        }
        let line_scales = heading_line_scales(&projection, retained.styles());
        let heading_rules = || heading_rule_lines(&projection, retained.styles());
        let mut metadata = self.display_metadata.lock().ok()?;
        let metadata = metadata.as_mut()?;
        metadata.advance(
            self,
            &retained,
            source.text.edit_since(metadata.snapshot_id()).map(|e| {
                okilum_core::source_projection::revision::Edit {
                    previous: e.previous,
                    old: e.old,
                    inserted: e.inserted,
                }
            }),
        );
        let math = metadata.overlay(&projection, &reveal_snapshot);
        if let Some(math) = &math {
            styles = math.restyle(styles);
        }
        // Core display lines, moved past any line break the overlay draws.
        let line = |core: usize| math.as_ref().map_or(core, |m| m.line(core));
        let line_scales = line_scales
            .into_iter()
            .flat_map(|scale| {
                // A heading split by `<br>` keeps its size on every piece.
                (line(scale.line)..line(scale.line + 1)).map(move |at| LineScale {
                    line: at,
                    hang: if at == line(scale.line) {
                        scale.hang
                    } else {
                        0
                    },
                    ..scale
                })
            })
            .collect();
        let decorations = projection_decorations(
            colors,
            &styles,
            || {
                heading_rules()
                    .into_iter()
                    .map(|at| line(at + 1) - 1)
                    .collect()
            },
            || {
                checked_task_ranges(retained.styles(), |source, bias| {
                    projection
                        .map_source(source)
                        .map(|offset| math.as_ref().map_or(offset, |m| m.forward(offset, bias)))
                })
            },
            || {
                tag_ranges(retained.styles(), |source, bias| {
                    projection
                        .map_source(source)
                        .map(|offset| math.as_ref().map_or(offset, |m| m.forward(offset, bias)))
                })
            },
        );
        let mut line_indents = metadata.indents(&projection);
        for indent in &mut line_indents {
            indent.line = line(indent.line);
        }
        let mut blocks = metadata.blocks(&projection, active);
        // A different revision must wait for its worker classification. Never
        // apply old directive offsets to a newer draft, even if lengths match.
        if agent_imports && source.stamp == self.source.stamp && source.text == self.source.text {
            let ranges = self
                .document_imports
                .iter()
                .map(|import| import.line.clone())
                .collect();
            let active_ranges = [
                Some(active.anchor.0.min(active.head.0)..active.anchor.0.max(active.head.0)),
                active.composition.as_ref().map(raw_range),
                active.replacement.as_ref().map(raw_range),
            ];
            blocks.extend(table_blocks_indexed(
                &source.text,
                ranges,
                active_ranges.into_iter().flatten(),
                |at| projection.source_line_at(at),
            ));
            blocks.sort_by_key(|block| block.source.start.0);
        }
        for block in &mut blocks {
            block.lines = line(block.lines.start)..line(block.lines.end);
        }
        Some(Arc::new(MappedProjection {
            source: source.clone(),
            // Retained with the styles, so a revision not yet classified keeps
            // its quote bars, bullets and task boxes (#1295).
            markers: projection_markers(retained.decorations(), colors),
            reveal: reveal_snapshot,
            styles,
            line_scales,
            line_indents,
            blocks,
            math,
            decorations,
        }))
    }
}

/// Core display text with inline formulas (#1645), smart punctuation (#1644),
/// character references and mid-row `<br>` (#3259) replaced by their
/// rendering. Only a `<br>` draws a line break; [`MathOverlay::line`] moves
/// core display lines (blocks, heading scales and rules, indents) past it.
/// Positions inside replacements snap to their edges with bias.
#[derive(Clone)]
struct MathOverlay {
    core: okilum_core::source_projection::revision::Text,
    text: okilum_core::source_projection::revision::Text,
    /// Sorted, disjoint: the formula's core display range, the range drawn in
    /// its place, and its glyph runs relative to that range.
    segments: Vec<MathSegment>,
    /// Core display lines holding drawn line breaks, sorted, with the number
    /// of breaks drawn up to and including that segment.
    breaks: Vec<(usize, usize)>,
}

#[derive(Clone)]
struct MathSegment {
    rendered: Arc<tex::Linear>,
    core: Range<usize>,
    shown: Range<usize>,
}

impl MathOverlay {
    #[cfg(test)]
    fn new(display: &str, formulas: Vec<(Range<usize>, Arc<tex::Linear>)>) -> Self {
        Self::new_persistent(
            &okilum_core::source_projection::revision::Text::from(Arc::<str>::from(display)),
            formulas,
            None,
        )
    }
    fn new_persistent(
        display: &okilum_core::source_projection::revision::Text,
        formulas: Vec<(Range<usize>, Arc<tex::Linear>)>,
        previous: Option<&Self>,
    ) -> Self {
        let mut segments = Vec::with_capacity(formulas.len());
        let mut core_at = 0;
        let mut shown_at = 0;
        for (core, rendered) in formulas {
            shown_at += core.start - core_at;
            let shown = shown_at..shown_at + rendered.text.len();
            core_at = core.end;
            shown_at = shown.end;
            segments.push(MathSegment {
                core,
                shown,
                rendered,
            });
        }
        let text = if let Some((old, edit)) =
            previous.and_then(|old| display.edit_since(old.core.id()).map(|edit| (old, edit)))
        {
            let mut start = edit.old.start;
            let mut end = edit.old.end;
            let mut dirty = !edit.old.is_empty() || edit.inserted != 0;
            let moved = |r: &Range<usize>| {
                if r.end <= edit.old.start {
                    Some(r.clone())
                } else if r.start >= edit.old.end {
                    Some(edit.forward(r.start)..edit.forward(r.end))
                } else {
                    None
                }
            };
            let mut include = |range: Range<usize>| {
                if dirty {
                    start = start.min(range.start);
                    end = end.max(range.end);
                } else {
                    start = range.start;
                    end = range.end;
                    dirty = true;
                }
            };
            // Both segment slices are strictly sorted and disjoint by `core`,
            // and `moved` preserves strict ordering on surviving segments.
            let (mut old_ix, mut new_ix) = (0, 0);
            while old_ix < old.segments.len() && new_ix < segments.len() {
                let old_item = &old.segments[old_ix];
                let Some(mapped) = moved(&old_item.core) else {
                    include(old_item.core.clone());
                    old_ix += 1;
                    continue;
                };
                let new_item = &segments[new_ix];
                if mapped == new_item.core {
                    if old_item.rendered.text != new_item.rendered.text {
                        include(old_item.core.clone());
                        include(
                            edit.backward(new_item.core.start)..edit.backward(new_item.core.end),
                        );
                    }
                    old_ix += 1;
                    new_ix += 1;
                } else if (mapped.start, mapped.end) < (new_item.core.start, new_item.core.end) {
                    include(old_item.core.clone());
                    old_ix += 1;
                } else {
                    include(edit.backward(new_item.core.start)..edit.backward(new_item.core.end));
                    new_ix += 1;
                }
            }
            for old_item in &old.segments[old_ix..] {
                include(old_item.core.clone());
            }
            for new_item in &segments[new_ix..] {
                include(edit.backward(new_item.core.start)..edit.backward(new_item.core.end));
            }
            let seam_start = old.segments.partition_point(|s| s.core.end <= start);
            if let Some(item) = old.segments.get(seam_start) {
                if item.core.start < start && start < item.core.end {
                    start = item.core.start;
                }
            }
            let seam_end = old.segments.partition_point(|s| s.core.end <= end);
            if let Some(item) = old.segments.get(seam_end) {
                if item.core.start < end && end < item.core.end {
                    end = item.core.end;
                }
            }
            let new_end = edit.forward(end);
            let mut fragment = String::new();
            let mut at = start;
            let first = segments.partition_point(|s| s.core.start < start);
            for item in &segments[first..] {
                if item.core.start > new_end {
                    break;
                }
                if item.core.end <= new_end {
                    fragment.push_str(&display.slice(at..item.core.start));
                    fragment.push_str(&item.rendered.text);
                    at = item.core.end;
                }
            }
            fragment.push_str(&display.slice(at..new_end));
            let range = old.forward(start, ConcealBias::Left)..old.forward(end, ConcealBias::Right);
            if range.is_empty() && fragment.is_empty() {
                old.text.clone()
            } else {
                old.text.replace(range, &fragment)
            }
        } else if segments.is_empty() {
            display.clone()
        } else {
            let mut rope = display.rope().clone();
            for item in segments.iter().rev() {
                rope.remove(item.core.clone());
                rope.insert(item.core.start, &item.rendered.text);
            }
            okilum_core::source_projection::revision::Text::from_rope(rope)
        };
        let mut drawn = 0;
        let breaks = segments
            .iter()
            .filter_map(|segment| {
                let count = segment.rendered.text.matches('\n').count();
                drawn += count;
                (count > 0).then(|| (display.line_at(segment.core.start), drawn))
            })
            .collect();
        Self {
            core: display.clone(),
            text,
            segments,
            breaks,
        }
    }

    /// The drawn line where core display line `core` starts.
    fn line(&self, core: usize) -> usize {
        let before = self.breaks.partition_point(|&(line, _)| line < core);
        core + before.checked_sub(1).map_or(0, |i| self.breaks[i].1)
    }

    fn forward(&self, core: usize, bias: ConcealBias) -> usize {
        let index = self.segments.partition_point(|s| s.core.end <= core);
        match self.segments.get(index) {
            Some(s) if s.core.start < core => match bias {
                ConcealBias::Left => s.shown.start,
                ConcealBias::Right => s.shown.end,
            },
            _ => index.checked_sub(1).map_or(core, |i| {
                let s = &self.segments[i];
                core - s.core.end + s.shown.end
            }),
        }
    }

    fn back(&self, shown: usize, bias: ConcealBias) -> usize {
        let index = self.segments.partition_point(|s| s.shown.end <= shown);
        match self.segments.get(index) {
            Some(s) if s.shown.start < shown => match bias {
                ConcealBias::Left => s.core.start,
                ConcealBias::Right => s.core.end,
            },
            _ => index.checked_sub(1).map_or(shown, |i| {
                let s = &self.segments[i];
                shown - s.shown.end + s.core.end
            }),
        }
    }

    /// Move core-display style runs onto the drawn text and give each drawn
    /// formula its own runs: letters italic, the surrounding style kept.
    fn restyle(&self, runs: Vec<ProjectionStyle>) -> Vec<ProjectionStyle> {
        if self.segments.is_empty() {
            return runs;
        }
        let mut out = Vec::with_capacity(runs.len() + self.segments.len());
        let mut covering: Vec<Option<ProjectionStyle>> = vec![None; self.segments.len()];
        for mut run in runs {
            let start = self.forward(run.range.start.0, ConcealBias::Left);
            let end = self.forward(run.range.end.0, ConcealBias::Right);
            let first = self.segments.partition_point(|s| s.shown.end <= start);
            let mut at = start;
            for (index, segment) in self.segments.iter().enumerate().skip(first) {
                if segment.shown.start >= end {
                    break;
                }
                if at < segment.shown.start {
                    run.range = ProjectedByte(at)..ProjectedByte(segment.shown.start);
                    out.push(run.clone());
                }
                if covering[index].is_none() {
                    covering[index] = Some(run.clone());
                }
                at = segment.shown.end;
            }
            if at < end {
                run.range = ProjectedByte(at)..ProjectedByte(end);
                out.push(run);
            }
        }
        for (segment, base) in self.segments.iter().zip(covering) {
            let base = base.unwrap_or(ProjectionStyle {
                range: ProjectedByte(0)..ProjectedByte(0),
                font_family: None,
                color: None,
                bold: false,
                italic: false,
                strikethrough: false,
            });
            let plain = base.font_family.is_none()
                && base.color.is_none()
                && !base.bold
                && !base.italic
                && !base.strikethrough;
            let offset = segment.shown.start;
            let mut at = offset;
            let piece = |range: Range<usize>, italic: bool, bold: bool, out: &mut Vec<_>| {
                if range.is_empty() || (plain && !italic && !bold) {
                    return;
                }
                out.push(ProjectionStyle {
                    range: ProjectedByte(range.start)..ProjectedByte(range.end),
                    italic: base.italic || italic,
                    bold: base.bold || bold,
                    ..base.clone()
                });
            };
            for run in &segment.rendered.runs {
                piece(at..offset + run.range.start, false, false, &mut out);
                piece(
                    offset + run.range.start..offset + run.range.end,
                    run.italic,
                    run.bold,
                    &mut out,
                );
                at = offset + run.range.end;
            }
            piece(at..segment.shown.end, false, false, &mut out);
        }
        out
    }
}

fn projection_markers(
    decorations: &[source_classifier::decorations::Marker],
    colors: Option<ProjectionColors>,
) -> Vec<ProjectionMarker> {
    use source_classifier::decorations::Kind;
    let slots = colors.map(|colors| colors.decorations).unwrap_or_default();
    decorations
        .iter()
        .filter(|m| !is_block(&m.kind))
        .filter_map(|m| {
            let kind = match m.kind {
                Kind::Unordered { depth } => MarkerKind::Bullet { depth },
                Kind::Quote { depth } => MarkerKind::Quote { depth },
                Kind::ThematicBreak => MarkerKind::Rule,
                Kind::CodeBlock { .. } => MarkerKind::CodeBlock,
                Kind::Task { checked } => MarkerKind::Task { checked },
                Kind::HeadingMark => MarkerKind::FormattingMark {
                    color: slots.formatting_mark?,
                },
                Kind::OrderedMark => MarkerKind::FormattingMark {
                    color: slots.list_marker.unwrap_or(slots.formatting_mark?),
                },
                Kind::Table | Kind::Image | Kind::Callout | Kind::Math => unreachable!("filtered"),
            };
            Some(ProjectionMarker {
                range: SourceByte(m.range.start)..SourceByte(m.range.end),
                scope: SourceByte(m.scope.start)..SourceByte(m.scope.end),
                kind,
            })
        })
        .collect()
}

/// Decorations Live Preview draws as rendered blocks: tables, images and
/// callouts.
fn is_block(kind: &source_classifier::decorations::Kind) -> bool {
    matches!(
        kind,
        source_classifier::decorations::Kind::Table
            | source_classifier::decorations::Kind::Image
            | source_classifier::decorations::Kind::Callout
            | source_classifier::decorations::Kind::Math
    )
}

/// Unfocused code uses the same Reader block surface as tables/images/callouts:
/// language and Copy stay available without showing authored fence lines.
/// The shared active-range guard reveals the exact source for editing.
fn is_rendered_block(marker: &source_classifier::decorations::Marker, _: &str) -> bool {
    is_block(&marker.kind)
        || matches!(
            marker.kind,
            source_classifier::decorations::Kind::CodeBlock { .. }
        )
}

/// Remove inherited indentation from an AST-proven fenced fragment. Quote
/// delimiters and same-line list markers stay intact; content indentation and
/// original line endings remain. Indented literal backticks never call this.
fn standalone_fenced_source(source: &str) -> String {
    let mut prefix = source.lines().next().unwrap_or_default();
    let mut groups = Vec::new();
    loop {
        let spaces = prefix.len() - prefix.trim_start_matches(' ').len();
        prefix = &prefix[spaces..];
        let quote = prefix.starts_with('>');
        groups.push((spaces, quote));
        if !quote {
            break;
        }
        prefix = &prefix[1..];
        if let Some(rest) = prefix.strip_prefix(' ') {
            prefix = rest;
        }
    }
    source
        .split_inclusive('\n')
        .map(|line| {
            let mut rest = line;
            let mut result = String::new();
            for &(spaces, quote) in &groups {
                let remove = rest.bytes().take(spaces).take_while(|b| *b == b' ').count();
                rest = &rest[remove..];
                if quote {
                    let Some(after) = rest.strip_prefix('>') else {
                        break;
                    };
                    result.push('>');
                    rest = after;
                    if let Some(after) = rest.strip_prefix(' ') {
                        result.push(' ');
                        rest = after;
                    }
                }
            }
            result.push_str(rest);
            result
        })
        .collect()
}

impl CachedProvider {
    /// The ranges drawn as rendered blocks in `source` when the caret and
    /// selection do not touch them: tables, images, callouts and code (#1642).
    #[allow(dead_code)] // The bidi and marker examples include this file without the editor.
    pub fn rendered_blocks(&self, source: &SourceSnapshot) -> Vec<Range<usize>> {
        if source.text.len() > source_classifier::MAX_BYTES {
            return Vec::new();
        }
        if source.text.is_native() {
            return self
                .display_metadata
                .lock()
                .ok()
                .and_then(|metadata| metadata.as_ref().map(|m| m.ranges_for(source)))
                .unwrap_or_default();
        }
        self.current_tables(&core_snapshot(source), &source.text)
    }

    /// Rendered block ranges (tables, images) in `text`, the current revision. The classified revision
    /// gives them exactly; a newer one, not yet classified, finds each table
    /// by its exact bytes nearest its old place, so tables stay rendered while
    /// typing elsewhere. A table that changed is not found and shows raw.
    fn current_tables(&self, current: &Snapshot, text: &str) -> Vec<Range<usize>> {
        if let Ok(markers) = self.classified.decorations_for(current) {
            return markers
                .iter()
                .filter(|m| is_rendered_block(m, text))
                .map(|m| m.range.clone())
                .collect();
        }
        let line_start = |at: usize| at == 0 || text.as_bytes()[at - 1] == b'\n';
        let line_end = |at: usize| at == text.len() || matches!(text.as_bytes()[at], b'\n' | b'\r');
        let mut found: Vec<Range<usize>> = self
            .tables
            .iter()
            .filter_map(|(old, bytes)| {
                text.match_indices(bytes.as_str())
                    .map(|(at, _)| at..at + bytes.len())
                    .filter(|range| line_start(range.start) && line_end(range.end))
                    .min_by_key(|range| range.start.abs_diff(old.start))
            })
            .collect();
        found.sort_by_key(|range| range.start);
        found.dedup_by(|later, earlier| later.start < earlier.end);
        found
    }
}

/// Rendered blocks: every table or image not touched by the caret, selection,
/// composition or replacement (edges included), by whole projected lines.
fn table_blocks_indexed(
    text: &str,
    tables: Vec<Range<usize>>,
    active: impl Iterator<Item = Range<usize>> + Clone,
    line_of: impl Fn(usize) -> usize,
) -> Vec<ProjectionBlock> {
    use std::hash::{Hash, Hasher};
    tables
        .into_iter()
        .filter(|table| {
            !active
                .clone()
                .any(|range| range.start <= table.end && table.start <= range.end)
        })
        .filter_map(|table| {
            let bytes = text.get(table.clone())?;
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut hasher);
            Some(ProjectionBlock {
                lines: line_of(table.start)..line_of(table.end) + 1,
                source: SourceByte(table.start)..SourceByte(table.end),
                key: hasher.finish(),
            })
        })
        .collect()
}

/// Where a press on rendered table cell (`row`, `column`) lands in the table's
/// Markdown `source`: the start of the cell's text (#1067). Row 0 is the header
/// row; body rows follow the delimiter row. Cells split on unescaped `|`, as in
/// GFM (also inside code spans). None when the cell is not written out.
#[allow(dead_code)] // The bidi and marker examples include this file without the editor.
pub fn table_cell_offset(source: &str, row: usize, column: usize) -> Option<usize> {
    let line_ix = if row == 0 { 0 } else { row + 1 };
    let mut start = 0;
    let mut line = None;
    for (ix, text) in source.split_inclusive('\n').enumerate() {
        if ix == line_ix {
            line = Some(text.trim_end_matches(['\n', '\r']));
            break;
        }
        start += text.len();
    }
    let line = line?;
    // Unescaped pipes split the row; a leading and a trailing one are borders.
    let bytes = line.as_bytes();
    let mut pipes = Vec::new();
    let mut escaped = false;
    for (at, &b) in bytes.iter().enumerate() {
        match b {
            b'\\' => escaped = !escaped,
            b'|' if !escaped => pipes.push(at),
            _ => escaped = false,
        }
        if b != b'\\' {
            escaped = false;
        }
    }
    let content_start = line.len() - line.trim_start().len();
    let content_end = line.trim_end().len();
    let mut bounds = vec![content_start];
    for &pipe in &pipes {
        bounds.push(pipe);
    }
    bounds.push(content_end);
    let mut cells: Vec<std::ops::Range<usize>> = bounds
        .windows(2)
        .map(|pair| {
            let from = if pair[0] == content_start && pipes.first() != Some(&pair[0]) {
                pair[0]
            } else {
                pair[0] + 1
            };
            from..pair[1].max(from)
        })
        .collect();
    if pipes.first() == Some(&content_start) {
        cells.remove(0);
    }
    if pipes.last().is_some_and(|&pipe| pipe + 1 == content_end) {
        cells.pop();
    }
    let cell = cells.get(column)?;
    let text = &line[cell.clone()];
    let lead = text.len() - text.trim_start().len();
    let at = if text.trim().is_empty() {
        cell.start + text.len().min(1)
    } else {
        cell.start + lead
    };
    Some(start + at)
}

/// Heading sizes in units of the body font size, shared by the Reader and Live
/// Preview so a note reads the same in both (#1076). docs/design/reader.md:
/// 15.5 body -> H1 30, H2 21, H3 17, H4-H6 body size.
pub fn heading_scale(level: u8) -> f32 {
    const BODY: f32 = 15.5;
    match level {
        1 => 30. / BODY,
        2 => 21. / BODY,
        3 => 17. / BODY,
        _ => 1.,
    }
}

// Shared conversion consumes a checked read view, not mutable parser authority.
trait PresentationMap {
    fn display_text(&self) -> &str;
    fn display_slice(&self, range: Range<usize>) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(&self.display_text()[range])
    }
    fn map_source(&self, offset: usize) -> Option<usize>;
    fn display_line_at(&self, byte: usize) -> usize {
        self.display_text().as_bytes()[..byte]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
    }
    fn display_line_start(&self, line: usize) -> Option<usize> {
        if line == 0 {
            return Some(0);
        }
        self.display_text()
            .match_indices('\n')
            .nth(line - 1)
            .map(|(at, _)| at + 1)
    }
}
impl PresentationMap for Projection {
    fn display_slice(&self, range: Range<usize>) -> std::borrow::Cow<'_, str> {
        self.persistent_display().slice(range)
    }
    fn display_line_at(&self, byte: usize) -> usize {
        self.display_line_at(byte)
    }
    fn display_line_start(&self, line: usize) -> Option<usize> {
        self.display_line_start(line)
    }
    fn display_text(&self) -> &str {
        self.display()
    }
    fn map_source(&self, offset: usize) -> Option<usize> {
        self.source_to_display(self.snapshot(), offset).ok()
    }
}
impl<T: PresentationMap> PresentationMap for Arc<T> {
    fn display_slice(&self, range: Range<usize>) -> std::borrow::Cow<'_, str> {
        self.as_ref().display_slice(range)
    }
    fn display_line_at(&self, byte: usize) -> usize {
        self.as_ref().display_line_at(byte)
    }
    fn display_line_start(&self, line: usize) -> Option<usize> {
        self.as_ref().display_line_start(line)
    }
    fn display_text(&self) -> &str {
        self.as_ref().display_text()
    }
    fn map_source(&self, offset: usize) -> Option<usize> {
        self.as_ref().map_source(offset)
    }
}

/// One entry per projected heading line: its scale, and the revealed marker
/// (`## `) that hangs in the margin so the heading text does not move when the
/// caret reveals it.
fn heading_line_scales(
    projection: &impl PresentationMap,
    styles: &[source_classifier::StyleSpan],
) -> Vec<LineScale> {
    let mut scales: Vec<LineScale> = styles
        .iter()
        .filter_map(|style| match style.style {
            Style::Heading(level) => {
                let start = projection.map_source(style.range.start)?;
                let line = projection.display_line_at(start);
                let line_start = projection.display_line_start(line)?;
                let scale = heading_scale(level);
                // Only a bare revealed marker hangs: a quote or list prefix
                // before it stays in the text so per-row markers keep aligning.
                let prefix = projection.display_slice(line_start..start);
                let marker = prefix.trim_end_matches([' ', '\t']);
                let bare = (1..=6).contains(&marker.len())
                    && marker.bytes().all(|b| b == b'#')
                    && marker.len() < prefix.len();
                let hang = if bare { prefix.len() } else { 0 };
                (scale > 1. || hang > 0).then_some(LineScale { line, scale, hang })
            }
            _ => None,
        })
        .collect();
    scales.sort_by_key(|scale| scale.line);
    scales.dedup_by_key(|scale| scale.line);
    scales
}

/// The theme decorations Live Preview may draw with the note font `family`
/// (#3154). Live Preview colours body bold as one run (the editor repaints its
/// letters), which adds no font-run split only when bold resolves to its own
/// face. A family without one (bold and regular resolve to the same font, as
/// the platform falls back to the closest face) keeps bold solid: the bold
/// slot is dropped, so no gradient colour or span is produced.
// Standalone projection examples include this module without app fonts.
#[allow(dead_code)]
pub fn live_preview_decorations(
    mut decorations: gpui_base::text::TextDecorations,
    family: &str,
    font_id: impl Fn(&gpui::Font) -> gpui::FontId,
) -> gpui_base::text::TextDecorations {
    if decorations.bold.is_some() {
        let face = |weight, style| {
            font_id(&gpui::Font {
                weight,
                style,
                ..gpui::font(family.to_owned())
            })
        };
        let own_face = [gpui::FontStyle::Normal, gpui::FontStyle::Italic]
            .into_iter()
            .all(|style| {
                face(gpui::FontWeight::BOLD, style) != face(gpui::FontWeight::NORMAL, style)
            });
        if !own_face {
            decorations.bold = None;
        }
    }
    decorations
}

/// Projected lines of H2-H6 headings, for the heading rule slot (#3154): the
/// line where each heading ends, so a setext underline carries the rule.
fn heading_rule_lines(
    projection: &impl PresentationMap,
    styles: &[source_classifier::StyleSpan],
) -> Vec<usize> {
    let mut lines: Vec<usize> = styles
        .iter()
        .filter_map(|style| match style.style {
            Style::Heading(level) if level >= 2 => {
                let end = projection.map_source(style.range.end)?;
                Some(projection.display_line_at(end))
            }
            _ => None,
        })
        .collect();
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn checked_task_ranges(
    styles: &[source_classifier::StyleSpan],
    map: impl Fn(usize, ConcealBias) -> Option<usize>,
) -> Vec<Range<ProjectedByte>> {
    style_ranges(styles, Style::CheckedTask, map)
}

fn tag_ranges(
    styles: &[source_classifier::StyleSpan],
    map: impl Fn(usize, ConcealBias) -> Option<usize>,
) -> Vec<Range<ProjectedByte>> {
    style_ranges(styles, Style::Tag, map)
}

fn style_ranges(
    styles: &[source_classifier::StyleSpan],
    kind: Style,
    map: impl Fn(usize, ConcealBias) -> Option<usize>,
) -> Vec<Range<ProjectedByte>> {
    gpui_base::text::merge_touching(
        styles
            .iter()
            .filter(|style| style.style == kind)
            .filter_map(|style| {
                let start = map(style.range.start, ConcealBias::Left)?;
                let end = map(style.range.end, ConcealBias::Right)?;
                (start < end).then_some(start..end)
            }),
    )
    .into_iter()
    .map(|range| ProjectedByte(range.start)..ProjectedByte(range.end))
    .collect()
}

/// The theme decorations of one composition (#3154), read from its final
/// styles so math and smart punctuation offsets already apply. None when the
/// theme fills no slot: the editor then paints exactly as before.
fn projection_decorations(
    colors: Option<ProjectionColors>,
    styles: &[ProjectionStyle],
    heading_lines: impl FnOnce() -> Vec<usize>,
    checked_tasks: impl FnOnce() -> Vec<Range<ProjectedByte>>,
    tags: impl FnOnce() -> Vec<Range<ProjectedByte>>,
) -> Option<ProjectionDecorations> {
    let colors = colors?;
    let slots = colors.decorations;
    if slots.is_empty() {
        return None;
    }
    let spans = |keep: &dyn Fn(&ProjectionStyle) -> bool| {
        let mut ranges: Vec<Range<usize>> = styles
            .iter()
            .filter(|style| keep(style))
            .map(|style| style.range.start.0..style.range.end.0)
            .collect();
        ranges.sort_unstable_by_key(|range| range.start);
        gpui_base::text::merge_touching(ranges)
            .into_iter()
            .map(|range| ProjectedByte(range.start)..ProjectedByte(range.end))
            .collect::<Vec<_>>()
    };
    let gradient = gpui_base::text::gradient_run_color();
    let checked_tasks = if slots.task_box.is_some() {
        checked_tasks()
    } else {
        Vec::new()
    };
    let mut bold = if slots.bold.is_some() {
        spans(&|style| style.color == Some(gradient))
    } else {
        Vec::new()
    };
    bold.retain(|span| {
        let first = checked_tasks.partition_point(|range| range.end.0 <= span.start.0);
        checked_tasks
            .get(first)
            .is_none_or(|range| range.start.0 >= span.end.0)
    });
    Some(ProjectionDecorations {
        slots,
        heading_rule_lines: if slots.heading_rule.is_some() {
            heading_lines()
        } else {
            Vec::new()
        },
        links: if slots.link_marker.is_some() {
            spans(&|style| style.color == Some(colors.link) && style.font_family.is_none())
        } else {
            Vec::new()
        },
        bold,
        checked_tasks,
        tags: if slots.tag.is_some_and(|tag| tag.background.is_some()) {
            tags()
        } else {
            Vec::new()
        },
    })
}

/// Bytes of `line` before its text: indentation, `>` delimiters, list
/// markers (`-`, `+`, `*`, `1.`, `1)`) and a task box after a list marker.
/// 0 when nothing follows the prefix: such a line has no text to wrap.
fn container_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let blank = |at: usize| matches!(bytes.get(at), Some(b' ' | b'\t'));
    let mut at = 0;
    let mut after_list = false;
    loop {
        while blank(at) {
            at += 1;
        }
        let digits = bytes[at..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let next = match bytes.get(at) {
            Some(b'>') => at + 1,
            Some(b'-' | b'+' | b'*') if blank(at + 1) => at + 1,
            Some(b'0'..=b'9')
                if digits <= 9
                    && matches!(bytes.get(at + digits), Some(b'.' | b')'))
                    && blank(at + digits + 1) =>
            {
                at + digits + 1
            }
            Some(b'[')
                if after_list
                    && matches!(bytes.get(at + 1), Some(b' ' | b'x' | b'X'))
                    && bytes.get(at + 2) == Some(&b']')
                    && blank(at + 3) =>
            {
                at + 3
            }
            _ => break,
        };
        after_list = !matches!(bytes.get(at), Some(b'>' | b'['));
        at = next;
    }
    if at < bytes.len() {
        at
    } else {
        0
    }
}

struct MappedProjection {
    markers: Vec<ProjectionMarker>,
    source: SourceSnapshot,
    reveal: source_classifier::RevealSnapshot,
    styles: Vec<ProjectionStyle>,
    line_scales: Vec<LineScale>,
    line_indents: Vec<LineIndent>,
    blocks: Vec<ProjectionBlock>,
    math: Option<MathOverlay>,
    decorations: Option<ProjectionDecorations>,
}
impl SourceProjection for MappedProjection {
    fn decorations(&self) -> Option<&ProjectionDecorations> {
        self.decorations.as_ref()
    }
    fn source_boundary(&self, current: &SourceSnapshot, offset: SourceByte) -> Option<bool> {
        if self.source.stamp != current.stamp
            || (!self.source.text.same(&current.text) && self.source.text != current.text)
        {
            return None;
        }
        // Remap/reveal already validated this immutable source index. A mapping
        // query checks it without rebuilding a second whole-source index for
        // marker painting. Source boundaries do not depend on active/reveal.
        let projection = self.reveal.projection();
        match projection.source_to_display(projection.snapshot(), offset.0) {
            Ok(_) => Some(true),
            Err(okilum_core::source_projection::MapError::InvalidBoundary) => Some(false),
            Err(_) => None,
        }
    }

    fn blocks(&self) -> &[ProjectionBlock] {
        &self.blocks
    }
    fn markers(&self) -> &[ProjectionMarker] {
        &self.markers
    }
    fn line_scales(&self) -> &[LineScale] {
        &self.line_scales
    }
    fn line_indents(&self) -> &[LineIndent] {
        &self.line_indents
    }
    fn marker_scope_is_raw(&self, scope: &Range<SourceByte>) -> bool {
        self.reveal
            .is_raw(self.reveal.projection().snapshot(), &raw_range(scope))
    }

    fn source(&self) -> &SourceSnapshot {
        &self.source
    }
    fn text(&self) -> &str {
        match &self.math {
            Some(math) => &math.text,
            None => self.reveal.projection().display(),
        }
    }
    fn display_rope(&self) -> Option<&gpui_component::Rope> {
        Some(
            self.math
                .as_ref()
                .map_or(self.reveal.projection().persistent_display(), |m| &m.text)
                .rope(),
        )
    }
    fn display_revision(&self) -> Option<u64> {
        Some(
            self.math
                .as_ref()
                .map_or(self.reveal.projection().persistent_display(), |m| &m.text)
                .id(),
        )
    }
    fn display_edit(&self, previous: u64) -> Option<okilum_shell_editor::projection::EditDelta> {
        let edit = self
            .math
            .as_ref()
            .map_or(self.reveal.projection().persistent_display(), |m| &m.text)
            .edit_since(previous)?;
        Some(okilum_shell_editor::projection::EditDelta {
            previous: edit.previous,
            old: edit.old,
            inserted: edit.inserted,
        })
    }
    fn styles(&self) -> &[ProjectionStyle] {
        &self.styles
    }
    fn to_projected(&self, source: SourceByte, bias: ConcealBias) -> Option<ProjectedByte> {
        let core = self
            .reveal
            .projection()
            .source_to_display(self.reveal.projection().snapshot(), source.0)
            .ok()?;
        Some(ProjectedByte(match &self.math {
            Some(math) => math.forward(core, bias),
            None => core,
        }))
    }
    fn to_source(&self, projected: ProjectedByte, bias: ConcealBias) -> Option<SourceByte> {
        let projected = match &self.math {
            Some(math) => ProjectedByte(math.back(projected.0, bias)),
            None => projected,
        };
        let bias = match bias {
            ConcealBias::Left => Bias::Left,
            ConcealBias::Right => Bias::Right,
        };
        self.reveal
            .projection()
            .display_to_source(self.reveal.projection().snapshot(), projected.0, bias)
            .ok()
            .map(SourceByte)
    }
}

/// Sweep canonical nested style intervals into disjoint projected metric runs.
fn projected_styles(
    projection: &impl PresentationMap,
    styles: &[source_classifier::StyleSpan],
    colors: Option<ProjectionColors>,
    code_font: &str,
) -> Option<Vec<ProjectionStyle>> {
    let mut events = Vec::with_capacity(styles.len() * 2);
    for style in styles {
        // Headings never nest, so the level of the open heading is enough.
        let mut level = 0;
        let slot = match style.style {
            Style::Strong => 0,
            Style::Heading(heading) => {
                level = heading;
                4
            }
            Style::Emphasis => 1,
            Style::Strike => 2,
            Style::Code | Style::CodeBlock => 3,
            Style::Link | Style::WikiLink => 5,
            Style::Definition => 6,
            Style::Tag => 7,
            // Math is replaced by an overlay. Checked text is decorated on shaped rows.
            Style::Math | Style::CheckedTask => continue,
        };
        let start = projection.map_source(style.range.start)?;
        let end = projection.map_source(style.range.end)?;
        if start < end {
            events.extend([(start, slot, 1i32, level), (end, slot, -1, level)]);
        }
    }
    events.sort_unstable();
    let mut counts = [0i32; 8];
    let mut heading_level = 1;
    let mut runs = Vec::with_capacity(styles.len());
    let mut index = 0;
    while index < events.len() {
        let start = events[index].0;
        while index < events.len() && events[index].0 == start {
            let (_, slot, delta, level) = events[index];
            counts[slot] += delta;
            if slot == 4 && delta > 0 {
                heading_level = level;
            }
            index += 1;
        }
        if counts.iter().any(|&n| n < 0) {
            return None;
        }
        let Some(&(end, _, _, _)) = events.get(index) else {
            break;
        };
        if start < end && counts.iter().any(|&n| n != 0) {
            runs.push(ProjectionStyle {
                range: ProjectedByte(start)..ProjectedByte(end),
                font_family: (counts[3] > 0).then(|| code_font.to_owned()),
                color: colors.and_then(|colors| {
                    // Links retain their affordance inside bold headings.
                    if counts[5] > 0 {
                        Some(colors.link)
                    } else if counts[7] > 0 && counts[3] == 0 {
                        Some(colors.decorations.tag.map_or(colors.accent, |t| t.color))
                    } else if counts[0] > 0
                        && counts[2] == 0
                        && counts[3] == 0
                        && counts[4] == 0
                        && colors.decorations.bold.is_some()
                    {
                        // Bold gradient slot (#3154): the editor paints these
                        // letters itself. Body bold is its own font run, so
                        // one colour adds no font-run split and the shaping
                        // and line-layout cache key stay. Headings are drawn
                        // bold throughout: a colour there would split their
                        // run, so bold inside a heading stays solid.
                        Some(gpui_base::text::gradient_run_color())
                    } else if let Some(italic) = colors
                        .decorations
                        .italic
                        .filter(|_| counts[1] > 0 && counts[0] == 0 && counts[3] == 0)
                    {
                        // Italic colour slot (#3151), as the Reader: plain
                        // italic only; bold italic and italic code keep
                        // theirs. Italic is its own font run, so the colour
                        // adds no font-run split.
                        Some(italic)
                    } else if counts[4] > 0 {
                        Some(colors.heading(heading_level))
                    } else if counts[6] > 0 {
                        Some(colors.muted)
                    } else {
                        None
                    }
                }),
                bold: counts[0] > 0 || counts[4] > 0,
                italic: counts[1] > 0,
                strikethrough: counts[2] > 0,
            });
        }
    }
    Some(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use okilum_shell_editor::projection::SourceStamp;
    fn source(text: &str) -> SourceSnapshot {
        SourceSnapshot {
            stamp: SourceStamp {
                document: 5,
                generation: 9,
            },
            text: okilum_shell_editor::projection::SourceText::from(text),
        }
    }
    fn inactive(source: &SourceSnapshot) -> ActiveSource {
        ActiveSource {
            anchor: SourceByte(source.text.len()),
            head: SourceByte(source.text.len()),
            ..ActiveSource::default()
        }
    }

    #[test]
    fn issue1588_import_blocks_are_opt_in_revision_bound_and_editable_at_caret() {
        let original = source("@rules.md\n\n```text\n@excluded.md\n```\n\nend");
        let provider = CachedProvider::classify(original.clone());
        let compose = |snapshot: &SourceSnapshot, active: &ActiveSource, enabled| {
            provider
                .compose_document_syntax(snapshot, active, None, CODE_FONT, None, enabled)
                .unwrap()
        };
        let has_import = |projection: &Arc<dyn SourceProjection>| {
            projection
                .blocks()
                .iter()
                .any(|block| block.source == (SourceByte(0)..SourceByte(9)))
        };
        let decorated = compose(&original, &inactive(&original), true);
        assert!(
            has_import(&decorated),
            "positive control: directive is a rendered document block"
        );
        assert!(
            !decorated
                .blocks()
                .iter()
                .any(|block| block.source.start.0 == 19),
            "fenced examples are not imports"
        );
        assert!(
            !has_import(&compose(&original, &inactive(&original), false)),
            "ordinary documents retain stock projection"
        );
        assert!(
            !has_import(&compose(&original, &ActiveSource::default(), true)),
            "caret exposes exact editable source"
        );
        let changed = SourceSnapshot {
            stamp: SourceStamp {
                generation: original.stamp.generation + 1,
                ..original.stamp
            },
            text: original
                .text
                .as_ref()
                .replace("@rules.md", "@other.md")
                .into(),
        };
        assert!(
            !has_import(&compose(&changed, &inactive(&changed), true)),
            "unclassified same-length edits cannot reuse directive ranges"
        );
    }

    #[test]
    fn large_prose_punctuation_uses_retained_canonical_boundaries() {
        for bytes in [130 * 1024, source_classifier::MAX_BYTES] {
            let line = format!(
                "Prose **bold** \"Hello\" ... e\u{301} {}\r\n\r\n",
                "a".repeat(2048)
            );
            let mut text = line.repeat(bytes / line.len());
            text.push_str(&"z".repeat(bytes - text.len()));
            let note = source(&text);
            punctuation::INDEXED_BYTES.with(|n| n.set(0));
            let cold = punctuation::replacements(&text, |_| true);
            assert!(
                !cold.is_empty(),
                "positive control: quotes and ellipses are decorated"
            );
            assert_eq!(
                punctuation::INDEXED_BYTES.with(|n| n.get()),
                bytes,
                "positive control: standalone punctuation builds a whole-note boundary index"
            );
            let provider = CachedProvider::classify(note.clone());
            punctuation::INDEXED_BYTES.with(|n| n.set(0));
            let initial = provider.compose(&note, &inactive(&note)).unwrap();
            assert!(initial.text().contains("“Hello” …"));
            let edited = SourceSnapshot {
                stamp: SourceStamp {
                    generation: note.stamp.generation + 1,
                    ..note.stamp
                },
                text: text.replacen("Prose", "qrose", 1).into(),
            };
            let frame = provider.compose(&edited, &inactive(&edited)).unwrap();
            assert!(frame.text().contains("“Hello” …"));
            assert_eq!(
                punctuation::INDEXED_BYTES.with(|n| n.get()),
                0,
                "compose must use the retained source index, including after an edit"
            );
        }
    }

    #[test]
    fn breaks_and_references_draw_while_inactive_and_reveal_exact_source() {
        // #3259: mid-row <br> draws a line break, references their character,
        // a <br> row and a backslash break conceal; code keeps its bytes.
        let raw = "# Head<br>more\n\nEcho<br>Foxtrot<br />Golf\n\nPapa&nbsp;Q &amp; &#38; `&amp;<br>`\n\n<br>\n\nC\\\nD\n\nend";
        let source = source(raw);
        let provider = Arc::new(CachedProvider::classify(source.clone()));
        let frame = provider.compose(&source, &inactive(&source)).unwrap();
        assert_eq!(
            frame.text(),
            "Head\nmore\n\nEcho\nFoxtrot\nGolf\n\nPapa\u{a0}Q & & &amp;<br>\n\n\n\nC\nD\n\nend"
        );
        assert_eq!(
            frame.source().text,
            source.text,
            "source bytes stay authored"
        );
        // The heading keeps its size on both pieces; lines below move down.
        assert_eq!(
            frame
                .line_scales()
                .iter()
                .map(|s| s.line)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        let tag = raw.find("<br>Foxtrot").unwrap();
        let shown = frame.text().find("\nFoxtrot").unwrap();
        assert_eq!(
            frame.to_projected(SourceByte(tag), ConcealBias::Left),
            Some(ProjectedByte(shown))
        );
        assert_eq!(
            frame.to_projected(SourceByte(tag + 4), ConcealBias::Right),
            Some(ProjectedByte(shown + 1))
        );
        assert_eq!(
            frame.to_source(ProjectedByte(shown + 1), ConcealBias::Right),
            Some(SourceByte(tag + 4))
        );
        let cursor = SourceByte(raw.find("Foxtrot").unwrap());
        let active = ActiveSource {
            anchor: cursor,
            head: cursor,
            ..ActiveSource::default()
        };
        let revealed = provider.compose(&source, &active).unwrap();
        assert!(
            revealed.text().contains("Echo<br>Foxtrot<br />Golf"),
            "the caret's paragraph shows its source: {:?}",
            revealed.text()
        );
        assert!(
            revealed.text().contains("Papa\u{a0}Q"),
            "other blocks stay drawn"
        );
    }

    #[test]
    fn smart_punctuation_maps_rendered_glyphs_and_reveals_exact_source() {
        let source = source("\"Привет\" -- ... `\"code\" -- ...`\n\nend");
        let provider = Arc::new(CachedProvider::classify(source.clone()));
        let frame = provider.compose(&source, &inactive(&source)).unwrap();
        assert_eq!(frame.text(), "«Привет» — … \"code\" -- ...\n\nend");
        assert_eq!(
            frame.source().text,
            source.text,
            "clipboard/save authority stays ASCII"
        );
        for (raw, glyph, width) in [("--", "—", 2), ("...", "…", 3), ("\"", "«", 1)] {
            let start = source.text.find(raw).unwrap();
            let shown = frame.text().find(glyph).unwrap();
            for bias in [ConcealBias::Left, ConcealBias::Right] {
                assert_eq!(
                    frame.to_projected(SourceByte(start), bias),
                    Some(ProjectedByte(shown))
                );
                assert_eq!(
                    frame.to_projected(SourceByte(start + width), bias),
                    Some(ProjectedByte(shown + glyph.len()))
                );
                assert_eq!(
                    frame.to_source(ProjectedByte(shown), bias),
                    Some(SourceByte(start))
                );
                assert_eq!(
                    frame.to_source(ProjectedByte(shown + glyph.len()), bias),
                    Some(SourceByte(start + width))
                );
            }
            if width > 1 {
                assert_eq!(
                    frame.to_projected(SourceByte(start + 1), ConcealBias::Left),
                    Some(ProjectedByte(shown))
                );
                assert_eq!(
                    frame.to_projected(SourceByte(start + 1), ConcealBias::Right),
                    Some(ProjectedByte(shown + glyph.len()))
                );
            }
        }
        let cursor = SourceByte(source.text.find("--").unwrap() + 1);
        let active = ActiveSource {
            anchor: cursor,
            head: cursor,
            ..ActiveSource::default()
        };
        let revealed = provider.compose(&source, &active).unwrap();
        assert_eq!(revealed.text(), "\"Привет\" -- ... \"code\" -- ...\n\nend");
        assert_eq!(
            revealed.source().text,
            source.text,
            "source bytes remain canonical"
        );
        assert_eq!(
            frame.text(),
            "«Привет» — … \"code\" -- ...\n\nend",
            "old frame retains its own mapping"
        );
    }

    #[test]
    fn punctuation_overlay_copy_ranges_follow_logical_bytes() {
        for (raw, expected, count) in [
            (
                "עברית \"\u{2066}Hello\u{2069}\" -- ... שלום\r\n",
                "עברית “\u{2066}Hello\u{2069}” — … שלום\r\n",
                4,
            ),
            (
                "cafe\u{301}'s isn't שָׁלוֹם's...",
                "cafe\u{301}’s isn’t שָׁלוֹם’s…",
                4,
            ),
            ("'a'\u{301} ... 'ok'", "'a'\u{301} … ‘ok’", 3),
        ] {
            let replacements = punctuation::replacements(raw, |_| true);
            assert_eq!(replacements.len(), count);
            let overlay = MathOverlay::new(
                raw,
                replacements
                    .iter()
                    .map(|(range, glyph)| {
                        (
                            range.clone(),
                            Arc::new(tex::Linear {
                                text: glyph.to_string(),
                                runs: Vec::new(),
                            }),
                        )
                    })
                    .collect(),
            );
            assert_eq!(overlay.text, expected);
            for (range, glyph) in &replacements {
                let shown = overlay.forward(range.start, ConcealBias::Left);
                let end = shown + glyph.len();
                for bias in [ConcealBias::Left, ConcealBias::Right] {
                    assert_eq!(overlay.forward(range.start, bias), shown);
                    assert_eq!(overlay.forward(range.end, bias), end);
                    assert_eq!(overlay.back(shown, bias), range.start);
                    assert_eq!(overlay.back(end, bias), range.end);
                }
                for at in range.start + 1..range.end {
                    assert_eq!(overlay.forward(at, ConcealBias::Left), shown);
                    assert_eq!(overlay.forward(at, ConcealBias::Right), end);
                }
                // Native hit testing may report a byte inside the drawn UTF-8 glyph.
                for at in shown + 1..end {
                    assert_eq!(overlay.back(at, ConcealBias::Left), range.start);
                    assert_eq!(overlay.back(at, ConcealBias::Right), range.end);
                }
            }
            // Every glyph-aligned selection copies its exact contiguous authored range.
            for (i, (start, _)) in replacements.iter().enumerate() {
                for (end, _) in &replacements[i..] {
                    let left = overlay.forward(start.start, ConcealBias::Left);
                    let right = overlay.forward(end.end, ConcealBias::Right);
                    let from = overlay.back(left, ConcealBias::Left);
                    let to = overlay.back(right, ConcealBias::Right);
                    assert_eq!(&raw[from..to], &raw[start.start..end.end]);
                }
            }
            assert_eq!(
                overlay.back(overlay.text.len(), ConcealBias::Right),
                raw.len()
            );
        }
    }

    #[test]
    fn mixed_direction_punctuation_copy_and_reveal_use_current_block_ranges() {
        let raw = "עברית \"\u{2066}Hello\u{2069}\" -- ... שלום\r\n\r\n\"Привет\" -- ...\r\n\r\nend";
        let note = source(raw);
        let provider = CachedProvider::classify(note.clone());
        let idle = provider.compose(&note, &inactive(&note)).unwrap();
        assert_eq!(
            idle.text(),
            "עברית “\u{2066}Hello\u{2069}” — … שלום\r\n\r\n«Привет» — …\r\n\r\nend"
        );
        let first_start = raw.find('"').unwrap();
        let first_end = raw.find("...").unwrap() + 3;
        let shown_start = idle.text().find('“').unwrap();
        let shown_end = idle.text().find('…').unwrap() + '…'.len_utf8();
        for bias in [ConcealBias::Left, ConcealBias::Right] {
            let start = idle.to_source(ProjectedByte(shown_start), bias).unwrap();
            let end = idle.to_source(ProjectedByte(shown_end), bias).unwrap();
            assert_eq!(start, SourceByte(first_start));
            assert_eq!(end, SourceByte(first_end));
            assert_eq!(
                &idle.source().text[start.0..end.0],
                &raw[first_start..first_end]
            );
        }
        let start = SourceByte(raw.find("Привет").unwrap());
        let end = SourceByte(start.0 + "Привет".len());
        for active in [
            ActiveSource {
                anchor: start,
                head: start,
                ..inactive(&note)
            },
            ActiveSource {
                anchor: start,
                head: end,
                ..inactive(&note)
            },
            ActiveSource {
                anchor: end,
                head: start,
                ..inactive(&note)
            },
            ActiveSource {
                composition: Some(start..end),
                ..inactive(&note)
            },
            ActiveSource {
                replacement: Some(start..end),
                ..inactive(&note)
            },
        ] {
            let current = provider.compose(&note, &active).unwrap();
            assert_eq!(
                current.text(),
                "עברית “\u{2066}Hello\u{2069}” — … שלום\r\n\r\n\"Привет\" -- ...\r\n\r\nend"
            );
            assert_eq!(current.source().text.as_ref(), raw);
            // An earlier painted frame retains its offsets after current-block reveal.
            assert_eq!(
                idle.to_source(ProjectedByte(shown_end), ConcealBias::Right),
                Some(SourceByte(first_end))
            );
        }
        assert_eq!(
            provider.compose(&note, &inactive(&note)).unwrap().text(),
            idle.text()
        );
    }

    #[test]
    fn smart_punctuation_keeps_styles_math_and_native_active_ranges() {
        let original = source("**\"Hello\" -- ...** $x^2$\n\nend");
        let provider = CachedProvider::classify(original.clone());
        let frame = provider.compose(&original, &inactive(&original)).unwrap();
        assert!(frame.text().starts_with("“Hello” — … "));
        let dash = frame.text().find('—').unwrap();
        assert!(frame
            .styles()
            .iter()
            .any(|s| s.bold && s.range.start.0 <= dash && dash < s.range.end.0));
        let start = SourceByte(original.text.find("--").unwrap());
        let end = SourceByte(start.0 + 2);
        for active in [
            ActiveSource {
                anchor: start,
                head: end,
                ..inactive(&original)
            },
            ActiveSource {
                composition: Some(start..end),
                ..inactive(&original)
            },
            ActiveSource {
                replacement: Some(start..end),
                ..inactive(&original)
            },
        ] {
            assert_eq!(
                provider.compose(&original, &active).unwrap().text(),
                "**\"Hello\" -- ...** x²\n\nend",
                "punctuation reveals while the untouched formula retains its policy"
            );
        }
        assert_eq!(original.text.as_ref(), "**\"Hello\" -- ...** $x^2$\n\nend");
    }

    #[test]
    fn boundary_reuse_preserves_exact_ranges_across_reveal_and_unpainted_edits() {
        use unicode_segmentation::UnicodeSegmentation;

        let original = source("prefix **e\u{301}** 🧠\r\n- [ ] task\n> quote\n");
        let provider = CachedProvider::classify(original.clone());
        let pinned = provider.compose(&original, &inactive(&original)).unwrap();
        let old_display = pinned.text().to_owned();
        let old_markers = format!("{:?}", pinned.markers());
        let mut current = original.clone();
        // No layout/paint between successive revisions: each remap must retain
        // the previous revision's exact semantic ranges, never its boundary lease.
        for prefix in ["x", "xx"] {
            current.stamp.generation += 1;
            current.text = okilum_shell_editor::projection::SourceText::from(format!(
                "{prefix}{}",
                original.text
            ));
            let fresh = CachedProvider::classify(current.clone());
            let hidden = provider.compose(&current, &inactive(&current)).unwrap();
            let at = current.text.find("e\u{301}").unwrap();
            let active = ActiveSource {
                anchor: SourceByte(at),
                head: SourceByte(at),
                composition: Some(SourceByte(at)..SourceByte(at + "e\u{301}".len())),
                ..ActiveSource::default()
            };
            let revealed = provider.compose(&current, &active).unwrap();
            assert_ne!(
                hidden.text(),
                revealed.text(),
                "active reveal positive control"
            );
            let boundaries: Vec<_> = current
                .text
                .grapheme_indices(true)
                .map(|(i, _)| i)
                .chain(std::iter::once(current.text.len()))
                .collect();
            for (actual, state) in [(&hidden, inactive(&current)), (&revealed, active)] {
                let expected = fresh.compose(&current, &state).unwrap();
                assert_eq!(actual.text(), expected.text());
                assert_eq!(
                    format!("{:?}", actual.markers()),
                    format!("{:?}", expected.markers())
                );
                for offset in 0..=current.text.len() + 1 {
                    let valid = boundaries.contains(&offset);
                    assert_eq!(
                        actual.source_boundary(&current, SourceByte(offset)),
                        Some(valid)
                    );
                    for bias in [ConcealBias::Left, ConcealBias::Right] {
                        assert_eq!(
                            actual.to_projected(SourceByte(offset), bias),
                            expected.to_projected(SourceByte(offset), bias)
                        );
                    }
                }
                for offset in 0..=actual.text().len() + 1 {
                    for bias in [ConcealBias::Left, ConcealBias::Right] {
                        assert_eq!(
                            actual.to_source(ProjectedByte(offset), bias),
                            expected.to_source(ProjectedByte(offset), bias)
                        );
                    }
                }
                for foreign in [
                    SourceSnapshot {
                        stamp: okilum_shell_editor::projection::SourceStamp {
                            document: current.stamp.document + 1,
                            ..current.stamp
                        },
                        ..current.clone()
                    },
                    SourceSnapshot {
                        stamp: okilum_shell_editor::projection::SourceStamp {
                            generation: current.stamp.generation + 1,
                            ..current.stamp
                        },
                        ..current.clone()
                    },
                    SourceSnapshot {
                        text: okilum_shell_editor::projection::SourceText::from("different bytes"),
                        ..current.clone()
                    },
                ] {
                    assert_eq!(actual.source_boundary(&foreign, SourceByte(0)), None);
                }
                assert_eq!(pinned.source_boundary(&current, SourceByte(0)), None);
            }
            // Retained paint data and its boundary authority remain immutable.
            assert_eq!(pinned.text(), old_display);
            assert_eq!(format!("{:?}", pinned.markers()), old_markers);
            assert_eq!(pinned.source_boundary(&original, SourceByte(0)), Some(true));
            let emoji = original.text.find('🧠').unwrap();
            assert_eq!(
                pinned.source_boundary(&original, SourceByte(emoji + 1)),
                Some(false)
            );
        }
    }
    #[test]
    fn decoration_inventory_follows_edits_and_stays_pinned() {
        let source = source("- list\n\n> quote\n\n***\n\nend");
        let provider = CachedProvider::classify(source.clone());
        let idle = inactive(&source);
        let projection = provider.compose(&source, &idle).unwrap();
        assert_eq!(projection.markers().len(), 3);
        assert_eq!(projection.text(), source.text.as_ref());
        let old_ranges: Vec<_> = projection
            .markers()
            .iter()
            .map(|m| m.range.clone())
            .collect();
        for (step, text) in [
            "- list\n\n> quote\n\n***\n\nend",
            "- list\n\n> quote\n\n***\n\nended",
            "- listing\n\n> quote\n\n***\n\nended",
        ]
        .into_iter()
        .enumerate()
        {
            // Each step is one edit on top of the previous revision.
            let mut current = source.clone();
            current.stamp.generation += 1 + step as u64;
            current.text = okilum_shell_editor::projection::SourceText::from(text);
            // An unclassified revision draws the markers a fresh parse would.
            let updated = provider.compose(&current, &inactive(&current)).unwrap();
            let fresh = CachedProvider::classify(current.clone());
            let expected = fresh.compose(&current, &inactive(&current)).unwrap();
            let ranges = |p: &Arc<dyn SourceProjection>| {
                p.markers()
                    .iter()
                    .map(|m| (m.range.clone(), m.scope.clone(), format!("{:?}", m.kind)))
                    .collect::<Vec<_>>()
            };
            assert_eq!(ranges(&updated), ranges(&expected), "{text:?}");
            // The pinned earlier projection never changes.
            assert_eq!(
                projection
                    .markers()
                    .iter()
                    .map(|m| m.range.clone())
                    .collect::<Vec<_>>(),
                old_ranges
            );
        }
    }

    /// #1295: every keystroke in a list drew one frame with the quote above it
    /// and the list as raw Markdown, until the background parse came back.
    /// Replay the Hedva sequence frame by frame without adoption: each frame
    /// keeps the markers a fresh parse of that revision would draw.
    #[test]
    fn list_edits_keep_neighbouring_markers_on_every_frame_before_adoption() {
        let quote: String = (0..5)
            .map(|i| format!("> Quote line {i} with some words.\n"))
            .collect();
        let base = format!(
            "# Title\n\nParagraph before.\n\n{quote}\n- List item one at depth one\n  - Nested item at depth two\n    - Deep item at depth three\n    - [ ] A task at depth three\n  - Back at depth two\n- Last item at depth one\n\nClosing line.\n"
        );
        let anchor = "  - Nested item at depth two";
        let at = base.find(anchor).unwrap() + anchor.len();
        // Enter keeps the line's indent, then `**x**`, Backspace twice.
        let mut texts = vec![base.clone()];
        let mut text = base.clone();
        text.insert_str(at, "\n  ");
        texts.push(text.clone());
        let mut caret = at + 3;
        for c in ["*", "*", "x", "*", "*"] {
            text.insert_str(caret, c);
            caret += 1;
            texts.push(text.clone());
        }
        for _ in 0..2 {
            caret -= 1;
            text.remove(caret);
            texts.push(text.clone());
        }
        // Undo back to the original, then Redo forward again.
        let undo: Vec<_> = texts.iter().rev().skip(1).cloned().collect();
        let redo: Vec<_> = texts.iter().skip(1).cloned().collect();
        let frames: Vec<_> = texts.iter().cloned().chain(undo).chain(redo).collect();
        let original = source(&frames[0]);
        let provider = CachedProvider::classify(original.clone());
        let markers = |p: &Arc<dyn SourceProjection>| {
            p.markers()
                .iter()
                .map(|m| (m.range.clone(), m.kind.clone()))
                .collect::<Vec<_>>()
        };
        // Positive control: the classified revision draws quote and list markers.
        let first = markers(&provider.compose(&original, &inactive(&original)).unwrap());
        assert!(first
            .iter()
            .any(|(_, k)| matches!(k, MarkerKind::Quote { .. })));
        assert!(first
            .iter()
            .any(|(_, k)| matches!(k, MarkerKind::Bullet { .. })));
        assert!(first
            .iter()
            .any(|(_, k)| matches!(k, MarkerKind::Task { .. })));
        for (step, text) in frames.iter().enumerate().skip(1) {
            let current = SourceSnapshot {
                stamp: SourceStamp {
                    generation: original.stamp.generation + step as u64,
                    ..original.stamp
                },
                text: okilum_shell_editor::projection::SourceText::from(text.as_str()),
            };
            let frame = provider.compose(&current, &inactive(&current)).unwrap();
            let fresh = CachedProvider::classify(current.clone());
            let expected = fresh.compose(&current, &inactive(&current)).unwrap();
            let debug = |m: Vec<(Range<SourceByte>, MarkerKind)>| format!("{m:?}");
            assert_eq!(
                debug(markers(&frame)),
                debug(markers(&expected)),
                "frame {step}: {text:?}"
            );
        }
    }

    /// #1266: Enter at the end of a list's last item fell back to a full
    /// reclassification and drew the whole note raw for a frame: under a
    /// nested item (the new line keeps its indent) and on a task list right
    /// under an ordered one. Each frame before adoption must project, with
    /// the markers of a fresh parse of that revision and its text on every
    /// line but the one being typed (its own syntax waits for the parse).
    #[test]
    fn enter_at_the_end_of_a_list_projects_every_frame_before_adoption() {
        let base = include_str!("../../okilum-shell/examples/decoration784/fixture.md");
        for (item, indent) in [
            ("    - Third level", "    "),
            ("- [ ] Task stays unchanged", ""),
        ] {
            let at = base.find(item).unwrap() + item.len();
            let mut texts = vec![base.to_string()];
            let mut text = base.to_string();
            text.insert_str(at, &format!("\n{indent}"));
            texts.push(text.clone());
            let mut caret = at + 1 + indent.len();
            for c in ["*", "*", "x", "*", "*"] {
                text.insert_str(caret, c);
                caret += 1;
                texts.push(text.clone());
            }
            for _ in 0..2 {
                caret -= 1;
                text.remove(caret);
                texts.push(text.clone());
            }
            let undo: Vec<_> = texts.iter().rev().skip(1).cloned().collect();
            let frames: Vec<_> = texts.iter().cloned().chain(undo).collect();
            let original = source(&frames[0]);
            let provider = CachedProvider::classify(original.clone());
            // Projection keeps every source line, so line numbers match.
            let edited = base[..at].matches('\n').count() + 1;
            let shown = |p: &Arc<dyn SourceProjection>| {
                let markers: Vec<_> = p
                    .markers()
                    .iter()
                    .map(|m| (m.range.clone(), m.kind.clone()))
                    .collect();
                let lines: Vec<_> = p
                    .text()
                    .split('\n')
                    .enumerate()
                    .filter(|(line, _)| *line != edited)
                    .map(|(_, text)| text)
                    .collect();
                format!("{lines:?}\n{markers:?}")
            };
            for (step, text) in frames.iter().enumerate().skip(1) {
                let current = SourceSnapshot {
                    stamp: SourceStamp {
                        generation: original.stamp.generation + step as u64,
                        ..original.stamp
                    },
                    text: okilum_shell_editor::projection::SourceText::from(text.as_str()),
                };
                let frame = provider
                    .compose(&current, &inactive(&current))
                    .unwrap_or_else(|| panic!("{item:?} frame {step} drew raw: {text:?}"));
                let fresh = CachedProvider::classify(current.clone());
                let expected = fresh.compose(&current, &inactive(&current)).unwrap();
                assert_eq!(shown(&frame), shown(&expected), "{item:?} frame {step}");
            }
        }
    }

    /// #1323 (stable gate, muninn): a heading, a quote and a list ending the
    /// note. Typing after the last item, Enter, more text and Undo drew the
    /// whole note raw for a frame: the edit lay past the last block's end.
    #[test]
    fn typing_after_the_last_item_at_the_note_end_projects_every_frame() {
        let base = "# Quote and list\n\n> A quote before the list.\n\n- first item\n- last item";
        for trailing in ["", "\n"] {
            let mut text = format!("{base}{trailing}");
            let mut caret = base.len();
            let mut texts = vec![text.clone()];
            for typed in [" typed", "\n", "new", "\n", "next"] {
                for c in typed.chars() {
                    text.insert(caret, c);
                    caret += c.len_utf8();
                    texts.push(text.clone());
                }
            }
            let undo: Vec<_> = texts.iter().rev().skip(1).cloned().collect();
            let frames: Vec<_> = texts.iter().cloned().chain(undo).collect();
            let original = source(&frames[0]);
            let provider = CachedProvider::classify(original.clone());
            for (step, text) in frames.iter().enumerate().skip(1) {
                let current = SourceSnapshot {
                    stamp: SourceStamp {
                        generation: original.stamp.generation + step as u64,
                        ..original.stamp
                    },
                    text: okilum_shell_editor::projection::SourceText::from(text.as_str()),
                };
                let frame = provider
                    .compose(&current, &inactive(&current))
                    .unwrap_or_else(|| panic!("frame {step} drew raw: {text:?}"));
                // Heading, quote and first item keep their presentation.
                let fresh = CachedProvider::classify(current.clone());
                let expected = fresh.compose(&current, &inactive(&current)).unwrap();
                let head = |p: &Arc<dyn SourceProjection>| {
                    let lines: Vec<_> = p.text().split('\n').take(5).map(str::to_owned).collect();
                    let markers: Vec<_> = p
                        .markers()
                        .iter()
                        .filter(|m| m.range.start.0 < base.find("- last").unwrap())
                        .map(|m| (m.range.clone(), m.kind.clone()))
                        .collect();
                    format!("{lines:?}\n{markers:?}")
                };
                assert_eq!(head(&frame), head(&expected), "frame {step}: {text:?}");
            }
        }
    }

    /// #1332 (night QA, muninn): a heading, a paragraph, a quote, a list and
    /// another block after the list. Typing after the last item, Enter and
    /// Undo drew the whole note raw for a frame. Undo replays the coalesced
    /// groups (the Enter, then the typed run) as well as single steps.
    #[test]
    fn enter_and_undo_after_a_list_followed_by_a_block_project_every_frame() {
        for after in ["\n\n[[linked]]\n", "\n\nplain after\n"] {
            let base = format!("# Heading\n\npara\n\n> quote\n\n- one\n- two{after}");
            let at = base.find("- two").unwrap() + "- two".len();
            let mut text = base.clone();
            let mut typed = vec![text.clone()];
            for (i, c) in " EDIT\n".chars().enumerate() {
                text.insert(at + i, c);
                typed.push(text.clone());
            }
            let single: Vec<_> = typed.iter().rev().skip(1).cloned().collect();
            let grouped = vec![typed[typed.len() - 2].clone(), base.clone()];
            for undo in [single, grouped] {
                let frames: Vec<_> = typed.iter().cloned().chain(undo).collect();
                let original = source(&frames[0]);
                let provider = CachedProvider::classify(original.clone());
                for (step, text) in frames.iter().enumerate().skip(1) {
                    let current = SourceSnapshot {
                        stamp: SourceStamp {
                            generation: original.stamp.generation + step as u64,
                            ..original.stamp
                        },
                        text: okilum_shell_editor::projection::SourceText::from(text.as_str()),
                    };
                    let frame = provider
                        .compose(&current, &inactive(&current))
                        .unwrap_or_else(|| panic!("{after:?} frame {step} drew raw: {text:?}"));
                    // Everything above the list item keeps its presentation.
                    let fresh = CachedProvider::classify(current.clone());
                    let expected = fresh.compose(&current, &inactive(&current)).unwrap();
                    let head = |p: &Arc<dyn SourceProjection>| {
                        let lines: Vec<_> =
                            p.text().split('\n').take(7).map(str::to_owned).collect();
                        let markers: Vec<_> = p
                            .markers()
                            .iter()
                            .filter(|m| m.range.start.0 < at - "- two".len())
                            .map(|m| (m.range.clone(), m.kind.clone()))
                            .collect();
                        format!("{lines:?}\n{markers:?}")
                    };
                    assert_eq!(
                        head(&frame),
                        head(&expected),
                        "{after:?} frame {step}: {text:?}"
                    );
                }
            }
        }
    }

    /// #1334 (Windows gate, VM 150): the full parse after a fallback ran for
    /// several frames on a slow host, so every fallback showed. Composing
    /// without ever adopting a parse stands in for an arbitrarily slow one.
    /// The gate's recipe in a note ending with a wiki link paragraph: type
    /// at the end, Enter, Undo, Redo, then Enter before the link.
    #[test]
    fn wiki_link_paragraph_edits_project_every_frame_however_slow_the_parse() {
        let base = "# Heading preview\n\n> Quote neighbour stays rendered.\n\n- First item\n- Last item\n\n[[Linked1]] tail";
        let mut text = base.to_string();
        let mut frames = vec![text.clone()];
        for c in " typed12815".chars() {
            text.push(c);
            frames.push(text.clone());
        }
        let typed = text.clone();
        text.push('\n');
        frames.extend([text.clone(), typed, text.clone()]);
        text.insert(text.find("[[Linked1]]").unwrap(), '\n');
        frames.push(text);
        let original = source(&frames[0]);
        let provider = CachedProvider::classify(original.clone());
        let list = base.find("- Last item").unwrap();
        for (step, text) in frames.iter().enumerate().skip(1) {
            let current = SourceSnapshot {
                stamp: SourceStamp {
                    generation: original.stamp.generation + step as u64,
                    ..original.stamp
                },
                text: okilum_shell_editor::projection::SourceText::from(text.as_str()),
            };
            let frame = provider
                .compose(&current, &inactive(&current))
                .unwrap_or_else(|| panic!("frame {step} drew raw: {text:?}"));
            // Heading, quote and list keep their presentation.
            let fresh = CachedProvider::classify(current.clone());
            let expected = fresh.compose(&current, &inactive(&current)).unwrap();
            let head = |p: &Arc<dyn SourceProjection>| {
                let lines: Vec<_> = p.text().split('\n').take(6).map(str::to_owned).collect();
                let markers: Vec<_> = p
                    .markers()
                    .iter()
                    .filter(|m| m.range.start.0 <= list)
                    .map(|m| (m.range.clone(), m.kind.clone()))
                    .collect();
                format!("{lines:?}\n{markers:?}")
            };
            assert_eq!(head(&frame), head(&expected), "frame {step}: {text:?}");
        }
    }

    #[test]
    fn quote_markers_reveal_as_their_own_element_not_the_whole_quote() {
        use okilum_shell_editor::projection::{LayoutStamp, MarkerKind, PinnedProjection};
        let source = source("> first **line**\n> second line\n");
        let provider = CachedProvider::classify(source.clone());
        let stamp = LayoutStamp {
            source: source.stamp,
            presentation: 1,
        };
        let raw_quotes = |caret: usize| {
            let active = ActiveSource {
                anchor: SourceByte(caret),
                head: SourceByte(caret),
                ..ActiveSource::default()
            };
            let pin = PinnedProjection {
                stamp,
                projection: provider.compose(&source, &active).unwrap(),
            };
            pin.projection
                .markers()
                .iter()
                .filter(|m| matches!(m.kind, MarkerKind::Quote { .. }))
                .map(|m| pin.marker_scope_is_raw(stamp, &source, &m.scope, &active))
                .collect::<Vec<_>>()
        };
        let second = source.text.find("> second").unwrap();
        // A caret inside quote text reveals no delimiter, even in a long quote.
        assert_eq!(raw_quotes(second + 6), [false, false]);
        // At its own `> ` element only that delimiter is revealed.
        assert_eq!(raw_quotes(second), [false, true]);
        assert_eq!(raw_quotes(second + 2), [false, true]);
        assert_eq!(raw_quotes(0), [true, false]);
    }

    #[test]
    fn pinned_marker_policy_uses_its_projection_and_only_allows_raw_safety_override() {
        use okilum_shell_editor::projection::{LayoutStamp, PinnedProjection};
        let source = source("[label](destination) tail e\u{301}");
        let provider = CachedProvider::classify(source.clone());
        let idle = inactive(&source);
        let stamp = LayoutStamp {
            source: source.stamp,
            presentation: 17,
        };
        let pin = PinnedProjection {
            stamp,
            projection: provider.compose(&source, &idle).unwrap(),
        };
        let scope = SourceByte(0)..SourceByte(20);
        let text = pin.projection.text().to_owned();
        assert!(!pin.marker_scope_is_raw(stamp, &source, &scope, &idle));
        let active = ActiveSource {
            anchor: SourceByte(2),
            head: SourceByte(3),
            ..idle.clone()
        };
        assert!(pin.marker_scope_is_raw(stamp, &source, &scope, &active));
        for safety in [
            ActiveSource {
                composition: Some(SourceByte(2)..SourceByte(3)),
                ..idle.clone()
            },
            ActiveSource {
                replacement: Some(SourceByte(2)..SourceByte(3)),
                ..idle.clone()
            },
            ActiveSource {
                composition: Some(SourceByte(usize::MAX)..SourceByte(usize::MAX)),
                ..idle.clone()
            },
        ] {
            assert!(pin.marker_scope_is_raw(stamp, &source, &scope, &safety));
        }
        let next = provider.compose(&source, &active).unwrap();
        assert_ne!(next.text(), text);
        // Adoption elsewhere cannot replace this frame's policy or hit map.
        assert_eq!(pin.projection.text(), text);
        assert!(!pin.marker_scope_is_raw(stamp, &source, &scope, &idle));
        assert!(pin.marker_scope_is_raw(
            LayoutStamp {
                presentation: 18,
                ..stamp
            },
            &source,
            &scope,
            &idle
        ));
        let mut stale = source.clone();
        stale.text =
            okilum_shell_editor::projection::SourceText::from("same stamp but wrong source");
        assert!(pin.marker_scope_is_raw(stamp, &stale, &scope, &idle));
        stale = source.clone();
        stale.stamp.generation += 1;
        assert!(pin.marker_scope_is_raw(stamp, &stale, &scope, &idle));
        let inside_grapheme = SourceByte(source.text.len() - 2)..SourceByte(source.text.len());
        assert!(pin.marker_scope_is_raw(stamp, &source, &inside_grapheme, &idle));
    }

    #[test]
    fn cached_projection_maps_raw_source_and_nested_styles() {
        let source = source("***nested*** and `code`\n\nend");
        let provider = CachedProvider::classify(source.clone());
        let projection = provider.compose(&source, &inactive(&source)).unwrap();
        assert_eq!(projection.text(), "nested and code\n\nend");
        assert_eq!(
            projection.styles()[0].range,
            ProjectedByte(0)..ProjectedByte(6)
        );
        assert!(projection.styles()[0].bold && projection.styles()[0].italic);
        assert_eq!(
            projection.styles()[1].font_family.as_deref(),
            Some(CODE_FONT)
        );
        assert_eq!(
            projection.to_source(ProjectedByte(0), ConcealBias::Left),
            Some(SourceByte(0))
        );
        assert_eq!(
            projection.to_source(ProjectedByte(0), ConcealBias::Right),
            Some(SourceByte(3))
        );
    }
    #[test]
    fn themed_links_and_headings_preserve_exact_mapping_and_nested_weight() {
        let source = source("# [Heading](https://example.com)\n\n**[web](https://example.com)** and [[Note|wiki]]\n\nend");
        let provider = Arc::new(CachedProvider::classify(source.clone()));
        let active = inactive(&source);
        let plain = provider.compose(&source, &active).unwrap();
        for colors in [
            ProjectionColors {
                headings: [gpui::rgb(0x18202a).into(); 6],
                link: gpui::rgb(0x005ca8).into(),
                accent: gpui::rgb(0x005ca8).into(),
                muted: gpui::rgb(0x6b7280).into(),
                decorations: Default::default(),
            },
            ProjectionColors {
                headings: [gpui::rgb(0xf2f4f8).into(); 6],
                link: gpui::rgb(0x8dc8ff).into(),
                accent: gpui::rgb(0x8dc8ff).into(),
                muted: gpui::rgb(0x6b7280).into(),
                decorations: Default::default(),
            },
        ] {
            let projection = provider
                .clone()
                .with_colors(colors)
                .compose(&source, &active)
                .unwrap();
            assert_eq!(projection.text(), plain.text());
            assert_eq!(projection.source().text.as_ref(), source.text.as_ref());
            for label in ["Heading", "web", "wiki"] {
                let offset = projection.text().find(label).unwrap();
                let style = projection
                    .styles()
                    .iter()
                    .find(|style| style.range.start.0 <= offset && offset < style.range.end.0)
                    .unwrap();
                assert_eq!(style.color, Some(colors.link));
                if label != "wiki" {
                    assert!(style.bold);
                }
            }
            for (offset, _) in projection.text().char_indices() {
                for bias in [ConcealBias::Left, ConcealBias::Right] {
                    assert_eq!(
                        projection.to_source(ProjectedByte(offset), bias),
                        plain.to_source(ProjectedByte(offset), bias)
                    );
                }
            }
        }
        let source = self::source("# Plain heading\n\nend");
        let colors = ProjectionColors {
            headings: [gpui::rgb(0x18202a).into(); 6],
            link: gpui::rgb(0x005ca8).into(),
            accent: gpui::rgb(0x005ca8).into(),
            muted: gpui::rgb(0x6b7280).into(),
            decorations: Default::default(),
        };
        let projection = Arc::new(CachedProvider::classify(source.clone()))
            .with_colors(colors)
            .compose(&source, &inactive(&source))
            .unwrap();
        assert!(projection
            .styles()
            .iter()
            .any(|style| style.bold && style.color == Some(colors.heading(1))));
    }

    #[test]
    fn issue3153_each_heading_level_takes_its_own_colour() {
        let text = "# One\n\n## Two [link](https://example.com)\n\n###### Six\n\nbody\n";
        let source = source(text);
        let colors = ProjectionColors {
            headings: [0x0fb6d6, 0xcbdbe5, 0x111111, 0x222222, 0x333333, 0x666666]
                .map(|c| gpui::rgb(c).into()),
            link: gpui::rgb(0x7aa2f7).into(),
            accent: gpui::rgb(0x0fb6d6).into(),
            muted: gpui::rgb(0x6b7280).into(),
            decorations: Default::default(),
        };
        let projection = Arc::new(CachedProvider::classify(source.clone()))
            .with_colors(colors)
            .compose(&source, &inactive(&source))
            .unwrap();
        let style_at = |label: &str| {
            let offset = projection.text().find(label).unwrap();
            projection
                .styles()
                .iter()
                .find(|style| style.range.start.0 <= offset && offset < style.range.end.0)
                .cloned()
        };
        assert_eq!(style_at("One").unwrap().color, Some(colors.headings[0]));
        assert_eq!(style_at("Two").unwrap().color, Some(colors.headings[1]));
        assert_eq!(style_at("Six").unwrap().color, Some(colors.headings[5]));
        // A link inside a heading keeps the link colour.
        assert_eq!(style_at("link").unwrap().color, Some(colors.link));
        assert!(style_at("body").is_none_or(|style| style.color.is_none()));
    }

    #[test]
    fn issue3151_italic_slot_colours_plain_italic_in_live_preview() {
        use gpui_base::text::TextDecorations;
        let text = "plain *soft* and ***both*** and *`code`* and *[link](https://x.test)*\n";
        let source = self::source(text);
        let provider = Arc::new(CachedProvider::classify(source.clone()));
        let purple: gpui::Hsla = gpui::rgb(0xbb9af7).into();
        let base = ProjectionColors {
            headings: [gpui::rgb(0x18202a).into(); 6],
            link: gpui::rgb(0x005ca8).into(),
            accent: gpui::rgb(0x005ca8).into(),
            muted: gpui::rgb(0x6b7280).into(),
            decorations: Default::default(),
        };
        let themed = ProjectionColors {
            decorations: TextDecorations {
                italic: Some(purple),
                ..Default::default()
            },
            ..base
        };
        let compose = |colors| {
            provider
                .clone()
                .with_colors(colors)
                .compose(&source, &inactive(&source))
                .unwrap()
        };
        let (plain, themed) = (compose(base), compose(themed));
        let color_at = |p: &dyn SourceProjection, label: &str| {
            let offset = p.text().find(label).unwrap();
            p.styles()
                .iter()
                .find(|s| s.range.start.0 <= offset && offset < s.range.end.0)
                .and_then(|s| s.color)
        };
        // Control: without the slot plain italic has no colour of its own.
        assert_eq!(color_at(plain.as_ref(), "soft"), None);
        assert_eq!(color_at(themed.as_ref(), "soft"), Some(purple));
        assert_ne!(color_at(themed.as_ref(), "both"), Some(purple));
        assert_ne!(color_at(themed.as_ref(), "code"), Some(purple));
        assert_eq!(color_at(themed.as_ref(), "link"), Some(base.link));
        // Paint-only: same text and font runs.
        assert_eq!(plain.text(), themed.text());
        let runs = |p: &dyn SourceProjection| {
            p.styles()
                .iter()
                .map(|s| (s.range.clone(), s.font_family.clone(), s.bold, s.italic))
                .collect::<Vec<_>>()
        };
        assert_eq!(runs(plain.as_ref()), runs(themed.as_ref()));
    }

    #[test]
    fn issue3154_decoration_slots_reach_live_preview_without_changing_layout() {
        use gpui_base::text::{Gradient, GradientBar, LinkMarker, TextDecorations};
        let text =
            "# One\n\nplain **bold words** and [link](https://example.com)\n## Two\n\n### Three\n";
        let source = self::source(text);
        let provider = Arc::new(CachedProvider::classify(source.clone()));
        let base = ProjectionColors {
            headings: [gpui::rgb(0x18202a).into(); 6],
            link: gpui::rgb(0x005ca8).into(),
            accent: gpui::rgb(0x005ca8).into(),
            muted: gpui::rgb(0x6b7280).into(),
            decorations: Default::default(),
        };
        let gradient = Gradient::horizontal(gpui::rgb(0x87c2fd).into(), gpui::rgb(0xdcb9fc).into());
        let themed = ProjectionColors {
            decorations: TextDecorations {
                heading_rule: Some(GradientBar {
                    gradient,
                    length: 0.35,
                    thickness: gpui::px(1.),
                }),
                link_marker: Some(LinkMarker {
                    fill: gradient,
                    height: 0.2,
                    bottom: 0.94,
                }),
                bold: Some(gradient),
                ..Default::default()
            },
            ..base
        };
        let plain = provider
            .clone()
            .with_colors(base)
            .compose(&source, &inactive(&source))
            .unwrap();
        let decorated = provider
            .with_colors(themed)
            .compose(&source, &inactive(&source))
            .unwrap();
        // A theme without slots composes exactly as before.
        assert!(plain.decorations().is_none());
        assert!(!plain
            .styles()
            .iter()
            .any(|style| style.color == Some(gpui_base::text::gradient_run_color())));
        // Slots are paint-only: same text, rows and runs apart from colour.
        assert_eq!(plain.text(), decorated.text());
        assert_eq!(plain.line_scales(), decorated.line_scales());
        let runs = |p: &dyn SourceProjection| {
            p.styles()
                .iter()
                .map(|s| {
                    (
                        s.range.clone(),
                        s.font_family.clone(),
                        s.bold,
                        s.italic,
                        s.strikethrough,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(runs(plain.as_ref()), runs(decorated.as_ref()));

        let d = decorated.decorations().expect("theme slots");
        let display = decorated.text();
        let bold = display.find("bold words").unwrap();
        assert_eq!(
            d.bold,
            vec![ProjectedByte(bold)..ProjectedByte(bold + "bold words".len())]
        );
        assert!(decorated.styles().iter().any(|style| {
            style.range.start == ProjectedByte(bold)
                && style.color == Some(gpui_base::text::gradient_run_color())
        }));
        let link = display.find("link").unwrap();
        assert_eq!(d.links.len(), 1);
        assert_eq!(d.links[0].start, ProjectedByte(link));
        // Bold inside a heading (already bold) keeps the heading colour: a
        // gradient colour there would split the heading's font run.
        let heading_bold = self::source("# Left **middle** right\n");
        let projection = Arc::new(CachedProvider::classify(heading_bold.clone()))
            .with_colors(themed)
            .compose(&heading_bold, &inactive(&heading_bold))
            .unwrap();
        assert!(projection
            .styles()
            .iter()
            .all(|style| style.color != Some(gpui_base::text::gradient_run_color())));
        assert!(projection.decorations().unwrap().bold.is_empty());
        // A note font whose bold resolves to the regular face: a gradient
        // colour would split `left **middle** right` into three font runs.
        // The slot is dropped, so the runs (and the shaping key) are exactly
        // the undecorated ones.
        let one_face = live_preview_decorations(themed.decorations, "Single", |_| gpui::FontId(7));
        assert!(one_face.bold.is_none());
        assert!(one_face.heading_rule.is_some(), "other slots stay");
        let two_faces = live_preview_decorations(themed.decorations, "Pair", |font| {
            gpui::FontId(if font.weight >= gpui::FontWeight::BOLD {
                2
            } else {
                1
            })
        });
        assert_eq!(two_faces.bold, themed.decorations.bold, "positive control");
        let body = self::source("left **middle** right\n");
        let compose = |decorations| {
            Arc::new(CachedProvider::classify(body.clone()))
                .with_colors(ProjectionColors {
                    decorations,
                    ..themed
                })
                .compose(&body, &inactive(&body))
                .unwrap()
        };
        let undecorated = compose(Default::default());
        let single = compose(one_face);
        assert_eq!(single.styles(), undecorated.styles());
        assert!(single.decorations().unwrap().bold.is_empty());
        let paired = compose(two_faces);
        assert!(paired
            .styles()
            .iter()
            .any(|style| style.color == Some(gpui_base::text::gradient_run_color())));
        // H2-H6 carry the rule; H1 does not.
        let line_of = |needle: &str| {
            display[..display.find(needle).unwrap()]
                .matches('\n')
                .count()
        };
        assert_eq!(d.heading_rule_lines, vec![line_of("Two"), line_of("Three")]);
    }

    #[test]
    fn heading_lines_scale_like_the_reader_and_follow_reveal() {
        let text = "# One\n\nbody\n## Two\n### Three\n#### Four\n##### Five\n###### Six\n";
        let source = source(text);
        let provider = CachedProvider::classify(source.clone());
        let expected = [1u8, 2, 3].map(heading_scale);
        let expected = [(0, expected[0]), (3, expected[1]), (4, expected[2])];
        let scales = |projection: &dyn SourceProjection| {
            projection
                .line_scales()
                .iter()
                .filter(|s| s.scale > 1.)
                .map(|s| (s.line, s.scale))
                .collect::<Vec<_>>()
        };
        let hangs = |projection: &dyn SourceProjection| {
            projection
                .line_scales()
                .iter()
                .filter(|s| s.hang > 0)
                .map(|s| (s.line, s.hang))
                .collect::<Vec<_>>()
        };
        // Concealed markers: the same lines, at the Reader's sizes.
        let idle = provider.compose(&source, &inactive(&source)).unwrap();
        assert_ne!(idle.text(), text, "markers are concealed");
        assert_eq!(scales(idle.as_ref()), expected);
        assert!(
            hangs(idle.as_ref()).is_empty(),
            "a concealed marker has nothing to hang"
        );
        // Revealing `## ` on the caret line keeps every line where it was.
        let caret = SourceByte(text.find("Two").unwrap());
        let revealed = provider
            .compose(
                &source,
                &ActiveSource {
                    anchor: caret,
                    head: caret,
                    ..ActiveSource::default()
                },
            )
            .unwrap();
        assert!(revealed.text().contains("## Two"));
        assert_eq!(scales(revealed.as_ref()), expected);
        // The revealed `## ` hangs in the margin; nothing else does.
        assert_eq!(hangs(revealed.as_ref()), [(3, "## ".len())]);
    }

    #[test]
    fn reference_definitions_keep_their_rows_and_render_muted() {
        let source = source("- see [docs][Id]\n\n[Id]: https://example.com\n");
        let colors = ProjectionColors {
            headings: [gpui::rgb(0x18202a).into(); 6],
            link: gpui::rgb(0x005ca8).into(),
            accent: gpui::rgb(0x005ca8).into(),
            muted: gpui::rgb(0x6b7280).into(),
            decorations: Default::default(),
        };
        let projection = Arc::new(CachedProvider::classify(source.clone()))
            .with_colors(colors)
            .compose(&source, &inactive(&source))
            .unwrap();
        assert_eq!(
            projection.text(),
            "- see docs\n\n[Id]: https://example.com\n"
        );
        let color_at = |label: &str| {
            let offset = projection.text().find(label).unwrap();
            projection
                .styles()
                .iter()
                .find(|style| style.range.start.0 <= offset && offset < style.range.end.0)
                .and_then(|style| style.color)
        };
        assert_eq!(color_at("docs"), Some(colors.link));
        assert_eq!(color_at("[Id]:"), Some(colors.muted));
    }

    #[test]
    fn themed_native_fixture_projects_without_fallback() {
        let source = source(
            r###"# A quiet place to write

Okilum keeps **the exact Markdown** while showing *readable formatting*.

## Links and code

Visit [[Target|another note]] or [the project](https://github.com/BeFeast/okilum).
Keep `inline code`, ~~finished thoughts~~ and Unicode: Привет 🧠 é.

## Plain files, safe edits

Selection, copy and Undo use your original text. Source is one click away.

[This intentionally long link label stays blue while wrapping across the editor width, so the second line must preserve the same color and selection behavior](https://example.com). Ordinary text follows.

---

This paragraph remains ordinary Markdown.
"###,
        );
        let provider = Arc::new(CachedProvider::classify(source.clone()));
        let projection = provider
            .with_colors(ProjectionColors {
                headings: [gpui::black(); 6],
                link: gpui::rgb(0x005ca8).into(),
                accent: gpui::rgb(0x005ca8).into(),
                muted: gpui::rgb(0x6b7280).into(),
                decorations: Default::default(),
            })
            .compose(&source, &inactive(&source))
            .expect("native fixture must project");
        assert!(!projection.text().contains("[[Target|"));
        assert!(!projection.text().contains("**the exact Markdown**"));
    }

    #[test]
    fn foreign_or_inconsistent_identity_falls_back() {
        let source = source("**bold**\n\nend");
        let provider = CachedProvider::classify(source.clone());
        for changed in [
            SourceSnapshot {
                stamp: SourceStamp {
                    document: 6,
                    ..source.stamp
                },
                ..source.clone()
            },
            SourceSnapshot {
                stamp: SourceStamp {
                    generation: 8,
                    ..source.stamp
                },
                ..source.clone()
            },
            SourceSnapshot {
                text: okilum_shell_editor::projection::SourceText::from("**other**\n\nend"),
                ..source.clone()
            },
        ] {
            assert!(provider.compose(&changed, &inactive(&changed)).is_none());
        }
    }
    #[test]
    fn edits_keep_unchanged_projection_until_background_adoption() {
        let original = source("TOP text\n\n**bold** [label](destination)\n\nend");
        let provider = CachedProvider::classify(original.clone());
        for step in 1..=100 {
            let changed = SourceSnapshot {
                stamp: SourceStamp {
                    generation: original.stamp.generation + step,
                    ..original.stamp
                },
                text: okilum_shell_editor::projection::SourceText::from(
                    original
                        .text
                        .replace("TOP text", &format!("TOP текст{step}")),
                ),
            };
            let projection = provider.compose(&changed, &inactive(&changed)).unwrap();
            assert!(projection.text().contains("bold label"));
            assert_eq!(projection.source().stamp, changed.stamp);
            assert_eq!(projection.source().text, changed.text);
            let fresh = CachedProvider::classify(changed.clone());
            assert_eq!(
                projection.text(),
                fresh.compose(&changed, &inactive(&changed)).unwrap().text()
            );
        }
    }

    /// #1621: an edit the background classification has not seen never
    /// draws the whole note as source. Blocks above the edited one keep their
    /// rendered form, so their rows keep their height.
    #[test]
    fn unclassified_edits_keep_rendered_blocks_above_the_edit() {
        let note = "# Days Gone\n\n![[cover.png]]\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n\
            - item\n\n```css\n.x { color: red; }\n\n[hidden] { display: none; }\n```\n\n";
        let original = source(note);
        let provider = CachedProvider::classify(original.clone());
        let table = note.find("| a |").unwrap();
        let fence_end = note.rfind("```").unwrap() + 3;
        let list_end = note.find("- item").unwrap() + "- item".len();
        // Enter after the fence, on its closing line, after the list, and at
        // the end of the table's last row.
        for (step, at) in [
            note.len(),
            fence_end,
            list_end,
            note.find("| 1 | 2 |").unwrap() + 9,
        ]
        .into_iter()
        .enumerate()
        {
            let mut text = note.to_owned();
            text.insert(at, '\n');
            let changed = SourceSnapshot {
                stamp: SourceStamp {
                    generation: original.stamp.generation + 1 + step as u64,
                    ..original.stamp
                },
                text: okilum_shell_editor::projection::SourceText::from(text.as_str()),
            };
            let caret = ActiveSource {
                anchor: SourceByte(at + 1),
                head: SourceByte(at + 1),
                ..ActiveSource::default()
            };
            let projection = provider
                .compose(&changed, &caret)
                .unwrap_or_else(|| panic!("Enter at {at} drew the whole note raw"));
            assert!(projection.text().starts_with("Days Gone\n"), "{at}");
            assert!(
                projection
                    .line_scales()
                    .iter()
                    .any(|s| s.line == 0 && s.scale > 1.),
                "{at}: the heading keeps its size"
            );
            let rendered: Vec<_> = projection
                .blocks()
                .iter()
                .map(|b| b.source.start.0)
                .collect();
            if at > table + 30 {
                assert!(rendered.contains(&table), "{at}: the table stays rendered");
            }
        }
    }

    #[test]
    fn code_is_rendered_and_active_source_reveals_only_that_block() {
        let note = source("# Diagrams\n\n```mermaid\nflowchart TD\nA-->B\n```\n\n```rust\nfn main() {}\n```\n\nend\n");
        let provider = CachedProvider::classify(note.clone());
        let projected = provider.compose(&note, &inactive(&note)).unwrap();
        assert_eq!(
            projected.blocks().len(),
            2,
            "ordinary code and Mermaid share active-source reveal"
        );
        let block = &projected.blocks()[0];
        assert_eq!(
            &note.text[block.source.start.0..block.source.end.0],
            "```mermaid\nflowchart TD\nA-->B\n```"
        );
        let at = SourceByte(block.source.start.0 + 15);
        let active = ActiveSource {
            anchor: at,
            head: at,
            ..Default::default()
        };
        let focused = provider.compose(&note, &active).unwrap();
        assert_eq!(focused.blocks().len(), 1);
        assert!(note.text[focused.blocks()[0].source.start.0..].starts_with("```rust"));
        let composition = ActiveSource {
            composition: Some(at..SourceByte(at.0 + 1)),
            ..inactive(&note)
        };
        assert_eq!(
            provider
                .compose(&note, &composition)
                .unwrap()
                .blocks()
                .len(),
            1
        );
    }

    #[test]
    fn standalone_fences_keep_container_content_and_line_endings() {
        for (source, expected) in [
            (
                "    ```c\r\n      int x;\r\n    ```",
                "```c\r\n  int x;\r\n```",
            ),
            (
                ">    ```c\n>      int x;\n>    ```",
                "> ```c\n>   int x;\n> ```",
            ),
            (
                "    > ```c\n    > int x;\n    > ```",
                "> ```c\n> int x;\n> ```",
            ),
            ("  - ```c\n    int x;\n    ```", "- ```c\n  int x;\n  ```"),
            ("- ```c\n  int x;\n  ```", "- ```c\n  int x;\n  ```"),
        ] {
            assert_eq!(standalone_fenced_source(source), expected);
        }
        let note = source("    ```c\n    literal\n    ```\n\nend");
        let provider = CachedProvider::classify(note);
        assert!(
            provider
                .block_markdown("    ```c\n    literal\n    ```")
                .is_none(),
            "indented code is not a fence"
        );
    }

    #[test]
    fn ordinary_code_container_reveal_is_presentation_only() {
        for block in [
            "```c\nint x;\n```",
            "- ```c\n  int x;\n  ```",
            "> ```c\n> int x;\n> ```",
            "- item\n\n  ```c\n  int x;\n  ```",
            "> - ```c\n>   int x;\n>   ```",
            "- > ```c\n  > int x;\n  > ```",
        ] {
            let note = source(&format!("{block}\n\ntail\n"));
            let provider = CachedProvider::classify(note.clone());
            let inactive = inactive(&note);
            let rendered = provider.compose(&note, &inactive).unwrap();
            assert_eq!(rendered.blocks().len(), 1, "{block:?}");
            let code = &rendered.blocks()[0];
            let at = SourceByte(note.text.find("int x").unwrap());
            let active = ActiveSource {
                anchor: at,
                head: at,
                ..Default::default()
            };
            let focused = provider.compose(&note, &active).unwrap();
            assert!(
                focused.blocks().is_empty(),
                "caret reveals authored fences: {block:?}"
            );
            assert!(focused.text().contains("```c"));
            assert_eq!(
                provider.compose(&note, &inactive).unwrap().blocks()[0].source,
                code.source
            );
            assert_eq!(&*note.text, format!("{block}\n\ntail\n"));
        }
    }

    #[test]
    fn nested_indented_code_keeps_its_authored_container_context() {
        for text in [
            "- item\n\n      indented\n\nend\n",
            ">     indented\n\nend\n",
        ] {
            let note = source(text);
            let provider = CachedProvider::classify(note.clone());
            let projected = provider.compose(&note, &inactive(&note)).unwrap();
            assert!(
                projected.blocks().is_empty(),
                "no standalone reparse of container indentation"
            );
            assert!(projected.text().contains("    indented"));
            assert_eq!(&*projected.source().text, text);
        }
    }

    #[test]
    fn active_code_uses_the_selected_code_font_without_styling_prose() {
        for language in ["csharp", "c#", "cs", "rust", "python", "javascript"] {
            let note = source(&format!("```{language}\ncode_body\n```\n\nprose\n"));
            let provider = CachedProvider::classify(note.clone());
            let at = note.text.find("code_body").unwrap();
            let active = ActiveSource {
                anchor: SourceByte(at),
                head: SourceByte(at),
                ..Default::default()
            };
            for font in ["Cascadia Code", "Selected code family"] {
                let projection = provider
                    .compose_colored(&note, &active, None, font)
                    .unwrap();
                assert!(
                    projection.blocks().is_empty(),
                    "editing shows authored code"
                );
                assert!(
                    projection.styles().iter().any(|style| {
                        style.range.start.0 <= at
                            && at < style.range.end.0
                            && style.font_family.as_deref() == Some(font)
                    }),
                    "{language} uses the current Settings code font"
                );
                let prose = projection.text().find("prose").unwrap();
                assert!(!projection.styles().iter().any(|style| {
                    style.range.start.0 <= prose
                        && prose < style.range.end.0
                        && style.font_family.is_some()
                }));
                assert_eq!(&*projection.source().text, &*note.text);
            }
        }
    }

    #[test]
    fn math_2596_display_blocks_reveal_for_all_active_ranges_without_rewriting_bytes() {
        let raw = "Before\n$$\r\n\\frac{a}{b^2}\r\n$$\r\n\r\nAfter";
        let note = source(raw);
        let provider = CachedProvider::classify(note.clone());
        let start = raw.find("$$").unwrap();
        let end = raw.rfind("$$").unwrap() + 2;
        let shown = provider.compose(&note, &inactive(&note)).unwrap();
        assert_eq!(shown.blocks().len(), 1);
        assert_eq!(shown.blocks()[0].source, SourceByte(start)..SourceByte(end));
        for active in [
            ActiveSource {
                anchor: SourceByte(start + 2),
                head: SourceByte(start + 2),
                ..Default::default()
            },
            ActiveSource {
                composition: Some(SourceByte(start)..SourceByte(end)),
                ..inactive(&note)
            },
            ActiveSource {
                replacement: Some(SourceByte(start)..SourceByte(end)),
                ..inactive(&note)
            },
        ] {
            let editing = provider.compose(&note, &active).unwrap();
            assert!(editing.blocks().is_empty());
            assert_eq!(&*editing.source().text, raw);
        }
        for raw in [
            "a $$x$$ b",
            "$$unclosed",
            "`$$x$$`",
            "```tex\n$$x$$\n```",
            "pay $5 and $2$",
        ] {
            let note = source(raw);
            let provider = CachedProvider::classify(note.clone());
            let projection = provider.compose(&note, &inactive(&note)).unwrap();
            assert!(
                !projection
                    .blocks()
                    .iter()
                    .any(|b| note.text[b.source.start.0..b.source.end.0].starts_with("$$")),
                "{raw}"
            );
        }
    }

    #[test]
    fn math_2741_showcase_inline_symbols_reveal_exact_source_and_preserve_unsupported_input() {
        let note = source("Inline $\\N$ and $\\lessgtr$; $\\foo$; `\\N`; pay $2$ now.");
        let provider = CachedProvider::classify(note.clone());
        let projection = provider.compose(&note, &inactive(&note)).unwrap();
        assert_eq!(
            projection.text(),
            "Inline ℕ and ≶; $\\foo$; \\N; pay $2$ now."
        );
        let caret = note.text.find("\\N").unwrap();
        let active = ActiveSource {
            anchor: SourceByte(caret),
            head: SourceByte(caret),
            ..Default::default()
        };
        let editing = provider.compose(&note, &active).unwrap();
        assert!(editing.text().contains("$\\N$"));
        assert!(editing.text().contains('≶'));
        assert_eq!(provider.formula_at(note.stamp, caret).unwrap().tex, "\\N");
        assert_eq!(
            note.text.to_string(),
            "Inline $\\N$ and $\\lessgtr$; $\\foo$; `\\N`; pay $2$ now."
        );
    }

    /// #1645: inline formulas are drawn in place of their TeX with exact
    /// source mapping; the caret on one shows its source and finds it.
    #[test]
    fn inline_math_is_drawn_in_place_and_reveals_its_source_under_the_caret() {
        let note =
            source("# **Area** $\\alpha_1$\n\nwith $x^2$ and $\\foo$, pay $5 and $2$ *now* ok");
        let provider = CachedProvider::classify(note.clone());
        let projection = provider.compose(&note, &inactive(&note)).unwrap();
        let text = projection.text();
        assert_eq!(
            text,
            "Area α₁\n\nwith x² and $\\foo$, pay $5 and $2$ now ok"
        );
        // Heading scale and line structure are the core display's.
        assert_eq!(projection.line_scales()[0].line, 0);
        // The drawn formula is atomic: its inside maps to its source edges.
        let x = note.text.find("$x^2$").unwrap();
        let drawn = text.find("x²").unwrap();
        for (offset, bias, expected) in [
            (drawn, ConcealBias::Left, x),
            (drawn + 1, ConcealBias::Left, x),
            (drawn + 1, ConcealBias::Right, x + 5),
            (drawn + "x²".len(), ConcealBias::Right, x + 5),
        ] {
            let source = projection.to_source(ProjectedByte(offset), bias).unwrap().0;
            assert!(
                source == expected || source == expected + 1 || source + 1 == expected,
                "{offset} {bias:?} -> {source}, expected near {expected}"
            );
        }
        let after = note.text.find(" and $\\foo").unwrap();
        let shown_after = projection
            .to_projected(SourceByte(after), ConcealBias::Right)
            .unwrap()
            .0;
        assert_eq!(&text[shown_after..shown_after + 4], " and");
        assert_eq!(
            projection.to_source(ProjectedByte(shown_after), ConcealBias::Right),
            Some(SourceByte(after))
        );
        // Letters are italic; the heading keeps its bold around α.
        let italic = |at: usize| {
            projection
                .styles()
                .iter()
                .find(|s| s.range.start.0 <= at && at < s.range.end.0)
                .map(|s| (s.italic, s.bold))
        };
        assert_eq!(italic(drawn), Some((true, false)));
        assert_eq!(italic(text.find('α').unwrap()), Some((true, true)));
        assert_eq!(italic(text.find('₁').unwrap()), Some((false, true)));
        let now = text.find("now").unwrap();
        assert_eq!(
            italic(now),
            Some((true, false)),
            "emphasis after money renders"
        );
        assert!(provider.formula_at(note.stamp, 0).is_none());

        // The caret on the formula shows its source and only its source.
        let caret = x + 2;
        let active = ActiveSource {
            anchor: SourceByte(caret),
            head: SourceByte(caret),
            ..Default::default()
        };
        let editing = provider.compose(&note, &active).unwrap();
        assert_eq!(
            editing.text(),
            "Area α₁\n\nwith $x^2$ and $\\foo$, pay $5 and $2$ now ok"
        );
        assert_eq!(
            provider.formula_at(note.stamp, caret),
            Some(FormulaAt {
                range: x..x + 5,
                tex: "x^2".into()
            })
        );
        assert_eq!(
            provider.formula_at(note.stamp, x + 5).map(|f| f.range),
            Some(x..x + 5),
            "the closing edge still holds the formula"
        );
        let money = note.text.find("$2$").unwrap() + 1;
        assert!(provider.formula_at(note.stamp, money).is_none());
        // A different revision is not answered from a stale classification.
        let stale = SourceStamp {
            generation: note.stamp.generation + 1,
            ..note.stamp
        };
        assert!(provider.formula_at(stale, caret).is_none());
    }

    #[test]
    fn explicit_replacement_reveals_without_changing_selection() {
        let source = source("**first**\n\n**second**\n\nend");
        let provider = CachedProvider::classify(source.clone());
        let active = ActiveSource {
            replacement: Some(SourceByte(3)..SourceByte(4)),
            ..inactive(&source)
        };
        let projection = provider.compose(&source, &active).unwrap();
        assert_eq!(projection.text(), "**first**\n\nsecond\n\nend");
        assert_eq!(active.anchor, SourceByte(source.text.len()));
    }
    #[test]
    fn subgrapheme_composition_cannot_be_hidden_by_replacement_union() {
        let source = source("**e\u{301}**\n\nend");
        let provider = CachedProvider::classify(source.clone());
        let active = ActiveSource {
            composition: Some(SourceByte(3)..SourceByte(5)),
            replacement: Some(SourceByte(0)..SourceByte(7)),
            ..inactive(&source)
        };
        assert!(provider.compose(&source, &active).is_none());
    }
    #[test]
    fn larger_input_is_full_source_fallback() {
        let source = source(&"x".repeat(source_classifier::MAX_BYTES + 1));
        let provider = CachedProvider::classify(source.clone());
        assert!(provider.compose(&source, &inactive(&source)).is_none());
        assert_eq!(source.text.len(), source_classifier::MAX_BYTES + 1);
    }

    #[test]
    fn a_table_cell_press_lands_at_the_start_of_that_cells_text() {
        let table = "| Name | Value |\n| --- | ---: |\n| alpha | `a\\|b` |\n|  | last |\n";
        let at = |row, column| table_cell_offset(table, row, column).map(|at| &table[at..]);
        assert!(at(0, 0).unwrap().starts_with("Name |"));
        assert!(at(0, 1).unwrap().starts_with("Value |"));
        assert!(at(1, 0).unwrap().starts_with("alpha |"));
        // An escaped pipe stays inside its cell.
        assert!(at(1, 1).unwrap().starts_with("`a\\|b` |"));
        // An empty cell lands inside it, after the first space.
        let empty = table_cell_offset(table, 2, 0).unwrap();
        assert_eq!(&table[empty - 2..empty], "| ");
        assert_eq!(&table[empty..empty + 3], " | ");
        assert!(at(2, 1).unwrap().starts_with("last |"));
        assert_eq!(table_cell_offset(table, 2, 2), None, "no third column");
        assert_eq!(table_cell_offset(table, 3, 0), None, "no fourth row");
        // Without border pipes.
        let bare = "a | b\n--|--\nc | d\n";
        assert!(bare[table_cell_offset(bare, 1, 1).unwrap()..].starts_with("d\n"));
        assert!(bare[table_cell_offset(bare, 0, 0).unwrap()..].starts_with("a |"));
    }

    #[test]
    fn shared_navigation_worker_keeps_normal_factory_output_with_one_authored_producer() {
        use super::navigation_inventory as nav;
        for text in [
            "# Heading\n\n[**label**](target.md 'title') [[note|alias]]\n\n- item\n\nend\n",
            "[r]: /u\npara [a](x.md) [b](y.md)\n",
            "| a | b |\n| - | - |\n| [[note|alias]] | [literal](path \"[[not|wiki]]\") |\n\nend\n",
        ] {
            let source = source(text);
            let owner = nav::Owner::new(gpui::EntityId::from(1_u64));
            let input = nav::Input {
                binding: nav::Binding {
                    owner: owner.clone(),
                    workspace: serde_json::json!({"brain_id":"test","root":"/isolated"}),
                    path: "note.md".into(),
                },
                source: source.clone(),
            };
            let mut session = nav::Session::new(owner);
            let request = session.begin(Some(input.clone())).unwrap();
            let ((provider, completion), report) = okilum_core::open_diagnostics::capture(|| {
                CachedProvider::classify_navigation(request, input.clone()).unwrap()
            });
            let (legacy, baseline_work) =
                okilum_core::open_diagnostics::capture(|| CachedProvider::classify(source.clone()));
            assert_eq!(report.counts["link_parse_bytes"], text.len() as u64);
            assert_eq!(report.counts, baseline_work.counts);
            assert_eq!(
                report.phases["parse"].calls,
                baseline_work.phases["parse"].calls
            );
            assert!(report.phases["parse"].calls > 0);
            assert_eq!(
                completion.view(&input).unwrap().parsed_links(),
                okilum_core::document_links::parse(text)
            );
            assert_eq!(provider.note_links(), legacy.note_links());
            assert_eq!(provider.limited(), legacy.limited());
            let active = inactive(&source);
            let actual = provider.compose(&source, &active).unwrap();
            let expected = legacy.compose(&source, &active).unwrap();
            assert_eq!(actual.text(), expected.text());
            assert_eq!(actual.styles(), expected.styles());
            assert_eq!(actual.line_scales(), expected.line_scales());
            assert_eq!(actual.blocks(), expected.blocks());
            assert_eq!(
                format!("{:?}", actual.markers()),
                format!("{:?}", expected.markers())
            );
        }
    }

    /// #1641: the gutter of each block marker, in bytes before the item text.
    #[test]
    fn container_prefixes_cover_bullets_numbers_tasks_and_quotes() {
        for (line, prefix) in [
            ("- item", 2),
            ("* item", 2),
            ("+  item", 3),
            ("1. item", 3),
            ("10) item", 4),
            ("- [ ] task", 6),
            ("- [x] done", 6),
            ("1. [X] done", 7),
            ("> quote", 2),
            (">quote", 1),
            ("> > nested", 4),
            ("> - quoted item", 4),
            ("- > item quote", 4),
            ("  - nested", 4),
            ("    - [ ] deep task", 10),
            ("  lazy continuation", 2),
            ("\t- tabbed", 3),
            ("- ## heading in a list", 2),
            // No text after the prefix: nothing to wrap.
            ("- ", 0),
            ("> ", 0),
            ("- [ ] ", 0),
            // Not container syntax.
            ("plain text", 0),
            ("-1 degrees", 0),
            ("*emphasis*", 0),
            ("**bold**", 0),
            ("1.5 litres", 0),
            ("1234567890. too long", 0),
            ("[ ] not a task without a list", 0),
            ("# heading", 0),
        ] {
            assert_eq!(container_prefix(line), prefix, "{line:?}");
        }
        let source = source("# Title\r\n- item\r\ntext\n> quote\n");
        let projection = CachedProvider::classify(source.clone())
            .compose(&source, &inactive(&source))
            .unwrap();
        assert_eq!(
            projection.line_indents(),
            [
                LineIndent { line: 1, prefix: 2 },
                LineIndent { line: 3, prefix: 2 }
            ]
        );
    }

    /// #1641: entering or leaving a list, task or quote line never moves its
    /// text. The bytes before the item text, their styles and the wrap gutter
    /// are the same with the caret anywhere on the line as with it elsewhere,
    /// so the text and its wrapped rows lay out at the same x.
    #[test]
    fn caret_reveal_keeps_block_marker_gutters_and_text_in_place() {
        let text = "# Notes\n\n- first **bold** item\n  - nested item\n1. ordered item\n2) second\n- [ ] open task\n- [x] done task\n\n> quoted line\n> > nested quote\n> - quoted item\n\nend\n";
        let source = source(text);
        let provider = CachedProvider::classify(source.clone());
        let idle = provider.compose(&source, &inactive(&source)).unwrap();
        let mut revealed_markers = 0;
        let mut line_start = 0;
        for (line, body) in text.split('\n').enumerate() {
            let prefix = container_prefix(body);
            if prefix == 0 {
                line_start += body.len() + 1;
                continue;
            }
            // The display keeps every source line and its container syntax.
            let shown = |p: &Arc<dyn SourceProjection>| {
                let display = p.text().split('\n').nth(line).unwrap().to_owned();
                let styles: Vec<_> = p
                    .styles()
                    .iter()
                    .filter(|style| {
                        let start = p
                            .text()
                            .split('\n')
                            .take(line)
                            .map(|l| l.len() + 1)
                            .sum::<usize>();
                        style.range.start.0 < start + prefix && style.range.end.0 > start
                    })
                    .map(|style| format!("{style:?}"))
                    .collect();
                let indent = okilum_shell_editor::projection::line_indent(p.line_indents(), line);
                (display[..prefix].to_owned(), styles, indent)
            };
            let expected = shown(&idle);
            assert_eq!(expected.2, prefix, "line {line}: {body:?} hangs");
            for caret in line_start..=line_start + body.len() {
                let active = ActiveSource {
                    anchor: SourceByte(caret),
                    head: SourceByte(caret),
                    ..ActiveSource::default()
                };
                let revealed = provider.compose(&source, &active).unwrap();
                assert_eq!(shown(&revealed), expected, "line {line}, caret {caret}");
                revealed_markers += revealed
                    .markers()
                    .iter()
                    .filter(|m| {
                        (line_start..line_start + body.len()).contains(&m.range.start.0)
                            && revealed.marker_scope_is_raw(&m.scope)
                            && !idle.marker_scope_is_raw(&m.scope)
                    })
                    .count();
            }
            line_start += body.len() + 1;
        }
        // Positive control: the caret really revealed markers on these lines.
        assert!(revealed_markers > 0);
    }
}

#[cfg(test)]
mod rope_revision_tests {
    use super::*;
    use gpui_component::Rope;
    use okilum_core::source_projection::revision::{reset_work, take_work};
    use okilum_shell_editor::projection::{SourceStamp, SourceText};
    use std::io::Write as _;

    #[test]
    fn native_receipts_bound_compose_and_old_discovery_controls_at_all_sizes() {
        for row in [
            format!(
                "# Heading **bold**\r\n\r\nParagraph isn't changed.\r\n\r\n| A | B |\r\n|---|---|\r\n| one | two |\r\n\r\n```text\r\n{}```\r\n\r\n",
                "Ordinary short source lines remain unchanged in this code block.\r\n".repeat(300)
            ),
            format!("Ordinary prose and a contraction isn't changed. {}\r\n", "ordinary prose ".repeat(48)),
            format!("Paragraph {} end.\r\n\r\n", "ordinary prose ".repeat(200)),
        ] {
            let line_bytes = row.lines().map(str::len).max().unwrap() + 2;
            let mut scanned = Vec::new();
            for bytes in [25 * 1024, 130 * 1024, 1024 * 1024] {
                let mut authored = row.repeat(bytes / row.len());
                // Keep the tail within the same logical-line bound as the
                // fixture, rather than appending a note-dependent long line.
                while authored.len() < bytes {
                    let width = (bytes - authored.len()).min(line_bytes);
                    if width > 2 {
                        authored.push_str(&"z".repeat(width - 2));
                        authored.push_str("\r\n");
                    } else {
                        authored.push_str(&"z".repeat(width));
                    }
                }
                let source = SourceSnapshot {
                    stamp: SourceStamp {
                        document: 2403,
                        generation: 1,
                    },
                    text: SourceText::from_rope(Rope::from_str(&authored)),
                };
                reset_work();
                let provider = CachedProvider::classify(source.clone());
                let cold = take_work();
                assert!(!provider.limited(), "fixture must stay within independent structure limits: {}", provider.reasons());
                assert!(
                    cold.display_builds > 0 && cold.flattened_bytes >= bytes,
                    "cold controls: {cold:?}"
                );
                // Edit the same column of a complete logical line at every size.
                let at = (bytes / row.len() / 2) * row.len() + 4;
                let active = ActiveSource {
                    anchor: SourceByte(at),
                    head: SourceByte(at),
                    ..Default::default()
                };
                let before = provider.compose(&source, &active).unwrap();
                if row.starts_with('#') {
                    assert!(
                        !before.styles().is_empty() && !before.blocks().is_empty(),
                        "the rich fixture must remain classified at every size"
                    );
                }
                let mut rope = source.text.rope().clone();
                rope.remove(at..at + 1);
                rope.insert(at, "q");
                let edited = SourceSnapshot {
                    stamp: SourceStamp {
                        generation: 2,
                        ..source.stamp
                    },
                    text: source.text.edited(rope, at..at + 1, 1),
                };
                reset_work();
                okilum_shell_editor::projection::take_flattened_bytes();
                let frame = provider
                    .compose(&edited, &active)
                    .expect("retained receipt");
                let work = take_work();
                writeln!(std::io::stdout().lock(),
                    "RECEIPT_KEY_WORK line_bytes={} note_bytes={bytes} work={work:?}", line_bytes).unwrap();
                scanned.push(work.scanned_bytes);
                assert_eq!(work.flattened_bytes, 0, "{bytes}: {work:?}");
                assert_eq!(work.display_builds, 0, "{bytes}: {work:?}");
                assert!(
                    work.scanned_bytes < line_bytes * 16 + 4096
                        && work.display_bytes < line_bytes * 2 + 4096,
                    "{bytes}: {work:?}"
                );
                assert_eq!(okilum_shell_editor::projection::take_flattened_bytes(), 0);
                assert!(
                    frame
                        .display_edit(before.display_revision().unwrap())
                        .is_some(),
                    "native cache must receive a display receipt"
                );
                if row.starts_with('#') {
                    // A key can change reveal policy before mutating source.
                    // An unchanged-source receipt at EOF is a sentinel, not a
                    // dirty interval stretching from this heading to note end.
                    let caret = at + 10;
                    let reveal = ActiveSource { anchor: SourceByte(caret), head: SourceByte(caret), ..Default::default() };
                    reset_work();
                    let revealed = provider.compose(&edited, &reveal).unwrap();
                    let reveal_work = take_work();
                    writeln!(std::io::stdout().lock(), "REVEAL_KEY_WORK note_bytes={bytes} work={reveal_work:?}").unwrap();
                    assert_eq!(reveal_work.flattened_bytes, 0);
                    assert_eq!(reveal_work.display_builds, 0);
                    assert!(reveal_work.scanned_bytes < line_bytes * 16 + 4096, "{reveal_work:?}");
                    assert_ne!(frame.text(), revealed.text(), "positive control: reveal changed the actual display");
                    assert_eq!(revealed.source().stamp, edited.stamp);
                    assert!(revealed.display_edit(frame.display_revision().unwrap()).is_some());
                }
                // Compare the real incremental output to an independent cold parse.
                let oracle = CachedProvider::classify(edited.clone())
                    .compose(&edited, &active)
                    .unwrap();
                assert_eq!(frame.text(), oracle.text());
                assert_eq!(frame.line_indents(), oracle.line_indents());
                assert_eq!(frame.styles(), oracle.styles());
                // Independent old-style text has no native edit receipt. Running
                // that compatibility path must exceed the SAME byte-scan budget.
                let legacy_provider = CachedProvider::classify(source.clone());
                let legacy = SourceSnapshot {
                    stamp: SourceStamp {
                        generation: 3,
                        ..source.stamp
                    },
                    // The exact same single key, supplied without its receipt.
                    // Keep this independent from the provider already advanced
                    // by the native path, so no second/nonlocal edit is added.
                    text: SourceText::from(edited.text.as_ref()),
                };
                reset_work();
                let _old = legacy_provider.compose(&legacy, &active).unwrap();
                let old = take_work();
                writeln!(std::io::stdout().lock(), "OLD_PATH_KEY_WORK line_bytes={line_bytes} note_bytes={bytes} work={old:?}").unwrap();
                assert!(
                    old.scanned_bytes >= bytes,
                    "old-path scan positive control: {old:?}"
                );
            }
            assert!(
                scanned.iter().max().unwrap() - scanned.iter().min().unwrap() < 1024,
                "work must stay flat across note sizes: {scanned:?}"
            );
        }
    }
}
