//! Conservative raw Markdown classification for the source projection foundation.
//! No renderer output, decoded AST literal, native buffer, or backend participates.
use std::ops::Range;

use crate::source_projection::boundary_index::Index;
use comrak::{nodes::AstNode, nodes::NodeValue, Arena, Options};

use crate::source_projection::{self, Active, MapError, Plan, Region, Snapshot};

pub mod decorations;
// Deliberately unwired groundwork: Reader admission and its limits stay unchanged.
#[allow(dead_code)]
pub(crate) mod fragment_cache;
// Canonical root authority groundwork; ordinary Reader admission remains unchanged.
pub mod presentation;
mod retained;
#[allow(dead_code)]
pub(crate) mod structural;
pub use retained::{RetainedPresentation, RevealSnapshot};

pub const MAX_BYTES: usize = 1024 * 1024;
pub const MAX_NODES: usize = 4096;
pub const MAX_DEPTH: usize = 32;
pub const MAX_STYLES_AND_REASONS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Heading(u8),
    Strong,
    Emphasis,
    Strike,
    /// Text of a checked Markdown task paragraph, for paint-only decoration.
    CheckedTask,
    Code,
    /// Literal block code remains Source, with code-font metrics.
    CodeBlock,
    Link,
    WikiLink,
    /// A reference definition row: kept at source height and rendered quietly.
    Definition,
    /// The TeX content of an inline `$…$` formula; its `$` delimiters are
    /// concealed markers. Live Preview draws the formula in its place (#1645).
    Math,
    /// An inline Obsidian `#tag` (`#word`, `#nested/tag`) in prose (#3487).
    Tag,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleSpan {
    pub range: Range<usize>,
    pub style: Style,
}

/// An authored link accepted by the same conservative block as its projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteLink {
    pub range: Range<usize>,
    pub label: Range<usize>,
    pub target: String,
    pub wiki: bool,
}

/// A reference link the full parse resolved from a document definition. A local
/// reparse cannot see definitions; it may reuse only these exact labels.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Reference {
    label: String,
    url: String,
    title: String,
}

struct References(Vec<Reference>);

impl comrak::options::BrokenLinkCallback for References {
    fn resolve(
        &self,
        reference: comrak::options::BrokenLinkReference,
    ) -> Option<comrak::ResolvedReference> {
        self.0
            .iter()
            .find(|known| known.label == reference.original)
            .map(|known| comrak::ResolvedReference {
                url: known.url.clone(),
                title: known.title.clone(),
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceReason {
    InputLimit,
    ParserCoordinates,
    StructureLimit,
    UnsupportedOrAmbiguous,
    ProjectionBoundary,
}

#[derive(Clone, Debug)]
struct Heading {
    text: String,
    offset: usize,
    accepted: bool,
}

#[derive(Clone, Debug)]
pub struct Classification {
    snapshot: Snapshot,
    plan: Plan,
    styles: Vec<StyleSpan>,
    marker_scopes: Vec<(Range<usize>, Range<usize>)>,
    /// Top-level list/quote containers, from their first line start. A local
    /// reparse must include the whole container its edited lines belong to.
    contexts: Vec<Range<usize>>,
    references: Vec<Reference>,
    decorations: Vec<decorations::Marker>,
    links: Vec<NoteLink>,
    headings: Vec<Heading>,
    reasons: Vec<SourceReason>,
}

impl Classification {
    /// Paint metadata is valid only for the exact classified source revision.
    pub fn decorations_for(&self, current: &Snapshot) -> Result<&[decorations::Marker], MapError> {
        if &self.snapshot != current {
            return Err(MapError::StaleSnapshot);
        }
        Ok(&self.decorations)
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn styles_for(&self, current: &Snapshot) -> Result<&[StyleSpan], MapError> {
        if &self.snapshot != current {
            return Err(MapError::StaleSnapshot);
        }
        Ok(&self.styles)
    }
    pub fn links_for(&self, current: &Snapshot) -> Result<&[NoteLink], MapError> {
        if &self.snapshot != current {
            return Err(MapError::StaleSnapshot);
        }
        Ok(&self.links)
    }
    /// Exact authored byte offset of one supported top-level ATX heading.
    /// Count unsupported matching headings too: they cannot imply uniqueness.
    pub fn heading_offset(&self, target: &str) -> Result<usize, &'static str> {
        self.heading_offset_with_inventory(
            &crate::document_links::HeadingInventory::new(self.snapshot.source()),
            target,
        )
    }
    /// Reuse the exact source revision's inventory during batch link preparation.
    pub fn heading_offset_with_inventory(
        &self,
        inventory: &crate::document_links::HeadingInventory,
        target: &str,
    ) -> Result<usize, &'static str> {
        if self.snapshot.source().len() > MAX_BYTES {
            return Err("Heading navigation supports saved target notes up to 1 MiB.");
        }
        if target.starts_with('^') {
            return Err(
                "Block navigation is supported in Reader, but not in the managed Source editor.",
            );
        }
        let resolved = inventory
            .locate(target)
            .map_err(crate::document_links::HeadingFailure::reason)?;
        if resolved.setext {
            return Err("Setext heading navigation is supported in Reader, but not in the managed Source editor.");
        }
        let mut matches = self
            .headings
            .iter()
            .filter(|h| crate::render::heading_matches(&h.text, target));
        let heading = matches
            .next()
            .ok_or("The saved note has no matching supported ATX heading.")?;
        if matches.next().is_some() {
            return Err(
                "The saved note has multiple headings with that name. Use a unique heading.",
            );
        }
        if !heading.accepted {
            return Err(
                "That heading uses unsupported source syntax. Open the whole note instead.",
            );
        }
        Ok(heading.offset)
    }
    pub fn reasons(&self) -> &[SourceReason] {
        &self.reasons
    }
}

fn fallback(snapshot: &Snapshot, reason: SourceReason) -> Classification {
    Classification {
        snapshot: snapshot.clone(),
        plan: Plan::new(snapshot, vec![]),
        styles: vec![],
        marker_scopes: vec![],
        contexts: vec![],
        references: vec![],
        decorations: vec![],
        links: vec![],
        headings: vec![],
        reasons: vec![reason],
    }
}

/// Parsing is capped by input size, but comrak has no cancellation/fuel API.
/// AST node/depth caps are post-parse validation, not a parser time bound.
/// A future native caller must schedule this away from the input/paint path.
pub fn classify(snapshot: &Snapshot) -> Classification {
    classify_with(snapshot, &[])
}

/// Background refreshes preserve the predecessor's grapheme/newline indexes.
/// Parsing remains canonical; no old classification or AST offsets are reused.
pub fn classify_reusing(
    snapshot: &Snapshot,
    previous: Option<&RetainedPresentation>,
) -> Classification {
    classify_fragment_reusing(
        snapshot,
        &[],
        true,
        previous.and_then(|p| p.base_projection()),
    )
}

/// `references` resolve uses whose definitions lie outside a local fragment.
pub(crate) fn classify_with(snapshot: &Snapshot, references: &[Reference]) -> Classification {
    classify_fragment(snapshot, references, true)
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_PARSE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The caller establishes the fragment's structural extent and reference context.
/// Frontmatter is a document-start policy, not a property of identical block bytes.
pub(crate) fn classify_fragment(
    snapshot: &Snapshot,
    references: &[Reference],
    allow_frontmatter: bool,
) -> Classification {
    classify_fragment_reusing(snapshot, references, allow_frontmatter, None)
}

fn classify_fragment_reusing(
    snapshot: &Snapshot,
    references: &[Reference],
    allow_frontmatter: bool,
    previous: Option<&source_projection::Projection>,
) -> Classification {
    let source = snapshot.source();
    if source.len() > MAX_BYTES {
        return fallback(snapshot, SourceReason::InputLimit);
    }
    if source.contains('\0')
        || source
            .as_bytes()
            .iter()
            .enumerate()
            .any(|(i, &b)| b == b'\r' && source.as_bytes().get(i + 1) != Some(&b'\n'))
    {
        return fallback(snapshot, SourceReason::ParserCoordinates);
    }
    let context = Context::new_reusing(snapshot, previous);
    let arena = Arena::new();
    let options = canonical_options(source, references, allow_frontmatter);
    #[cfg(test)]
    TEST_PARSE_CALLS.with(|count| count.set(count.get() + 1));
    let root = comrak::parse_document(&arena, source, &options);
    classify_parsed_reusing(snapshot, &context, root, allow_frontmatter, previous)
}

/// A closed configuration shared with structural authority. Arbitrary option or
/// callback pointers are not semantic identities.
fn canonical_options<'a>(
    source: &str,
    references: &[Reference],
    allow_frontmatter: bool,
) -> Options<'a> {
    let mut options = Options::default();
    options.extension.strikethrough = true;
    options.extension.table = true;
    // Task markers are authored container syntax, not paragraph text.
    options.extension.tasklist = true;
    options.extension.wikilinks_title_after_pipe = true;
    // Dollar math is parsed so TeX is never read as emphasis (`$a_i b_j$`);
    // `inline` then keeps only formulas `tex::is_inline_formula` accepts.
    options.extension.math_dollars = true;
    if !references.is_empty() {
        options.parse.broken_link_callback =
            Some(std::sync::Arc::new(References(references.to_vec())));
    }
    let first_line = source.trim_start_matches('\u{feff}').lines().next();
    let delimiter = if first_line == Some("+++") {
        "+++"
    } else {
        "---"
    };
    options.extension.front_matter_delimiter = allow_frontmatter.then(|| delimiter.into());
    options
}

/// Consume the SAME canonical root, never fragments with fresh lookup fuel.
fn classify_parsed<'a>(
    snapshot: &Snapshot,
    context: &Context<'_>,
    root: &'a AstNode<'a>,
    allow_frontmatter: bool,
) -> Classification {
    classify_parsed_reusing(snapshot, context, root, allow_frontmatter, None)
}

fn classify_parsed_reusing<'a>(
    snapshot: &Snapshot,
    context: &Context<'_>,
    root: &'a AstNode<'a>,
    allow_frontmatter: bool,
    previous: Option<&source_projection::Projection>,
) -> Classification {
    let source = snapshot.source();
    let first_line = source.trim_start_matches('\u{feff}').lines().next();
    let delimiter = if first_line == Some("+++") {
        "+++"
    } else {
        "---"
    };
    for (count, node) in root.descendants().enumerate() {
        if count >= MAX_NODES || node.ancestors().take(MAX_DEPTH + 2).count() > MAX_DEPTH + 1 {
            return fallback(snapshot, SourceReason::StructureLimit);
        }
    }
    // An unterminated frontmatter opener must not expose its body as Markdown.
    if allow_frontmatter
        && first_line == Some(delimiter)
        && !root
            .children()
            .any(|n| matches!(n.data.borrow().value, NodeValue::FrontMatter(_)))
    {
        return fallback(snapshot, SourceReason::UnsupportedOrAmbiguous);
    }
    let mut regions = Vec::new();
    let mut styles = Vec::new();
    let mut marker_scopes = Vec::new();
    let mut links = Vec::new();
    let mut resolved = Vec::new();
    let mut headings = Vec::new();
    let mut reasons = Vec::new();
    let mut range_count = 0;
    let mut blocks = Vec::new();
    content_blocks(root, &mut blocks, &mut reasons);
    let mut contexts = Vec::new();
    for node in root.children() {
        if matches!(
            node.data.borrow().value,
            NodeValue::List(_) | NodeValue::BlockQuote
        ) {
            let Some(range) = context.range(node) else {
                return fallback(snapshot, SourceReason::ParserCoordinates);
            };
            contexts
                .push(context.line_start(node.data.borrow().sourcepos.start.line - 1)..range.end);
        }
    }
    for node in blocks {
        let value = &node.data.borrow().value;
        let Some(mut block) = context.range(node) else {
            return fallback(snapshot, SourceReason::ParserCoordinates);
        };
        // Include authored indentation/BOM in the reveal block, while marker
        // coordinates continue to come from the exact AST/raw range.
        block.start = context.line_start(node.data.borrow().sourcepos.start.line - 1);
        let mut candidate = Candidate::default();
        let valid = context.block(node, &mut candidate).is_some()
            && candidate
                .styles
                .iter()
                .all(|s| context.boundary(s.range.start) && context.boundary(s.range.end));
        if matches!(value, NodeValue::Heading(h) if !h.setext) {
            let mut text = String::new();
            for child in node.descendants() {
                match &child.data.borrow().value {
                    NodeValue::Text(value) => text.push_str(value),
                    NodeValue::Code(code) => text.push_str(&code.literal),
                    // Authored as written, so `[[note#Area $x^2$]]` matches.
                    NodeValue::Math(_) => {
                        if let Some(raw) = context.range(child).and_then(|r| source.get(r)) {
                            text.push_str(raw)
                        }
                    }
                    _ => {}
                }
            }
            headings.push(Heading {
                text,
                offset: block.start,
                accepted: valid,
            });
        }
        if valid {
            if let Some(range) = decorations::checked_task_paragraph(node, context) {
                candidate.styles.push(StyleSpan {
                    range,
                    style: Style::CheckedTask,
                });
            }
            candidate.markers.sort_by_key(|r| r.start);
            range_count += 1 + candidate.markers.len();
            // Every descriptor has one Link style, so the existing style cap
            // bounds its count. Accepted link syntax ranges do not overlap.
            marker_scopes.extend(candidate.markers.iter().map(|marker| {
                let scope = candidate
                    .fragments
                    .iter()
                    .filter(|r| r.start <= marker.start && r.end >= marker.end)
                    .min_by_key(|r| r.len())
                    .cloned()
                    .unwrap_or_else(|| marker.clone());
                (marker.clone(), scope)
            }));
            links.extend(candidate.links);
            resolved.extend(candidate.references);
            styles.extend(candidate.styles);
            regions.push(Region::Conceal {
                block,
                markers: candidate.markers,
            });
        } else {
            range_count += 1;
            reasons.push(SourceReason::UnsupportedOrAmbiguous);
            regions.push(Region::Source(block));
        }
        if range_count > source_projection::MAX_RANGES
            || styles.len() + reasons.len() > MAX_STYLES_AND_REASONS
        {
            return fallback(snapshot, SourceReason::StructureLimit);
        }
    }
    // The parser consumes reference definitions; their rows remain raw Source
    // at their own height. Only top-level rows no block covers are styled.
    let mut covered = vec![false; context.index.line_at(source.len()) + 1];
    for node in root.children() {
        let pos = node.data.borrow().sourcepos;
        for line in pos.start.line..=pos.end.line {
            if let Some(slot) = covered.get_mut(line.wrapping_sub(1)) {
                *slot = true;
            }
        }
    }
    for (index, &is_covered) in covered.iter().enumerate() {
        let start = context.line_start(index);
        let end = context.index.line_start(index + 1).unwrap_or(source.len());
        let row = source[start..end].trim_end_matches(['\r', '\n']);
        if !is_covered && definition_row(row) {
            styles.push(StyleSpan {
                range: start..start + row.len(),
                style: Style::Definition,
            });
        }
    }
    // Code stays exact Source, but its metric style must still reach Live's
    // projection shaper. Include container indentation and authored fences;
    // never classify literal code as inline Markdown.
    for node in root.descendants() {
        if !matches!(node.data.borrow().value, NodeValue::CodeBlock(_)) {
            continue;
        }
        if let Some(mut range) = context.range(node) {
            range.start = context.line_start(node.data.borrow().sourcepos.start.line - 1);
            if context.boundary(range.start) && context.boundary(range.end) {
                styles.push(StyleSpan {
                    range,
                    style: Style::CodeBlock,
                });
            }
        }
    }
    styles.sort_by_key(|style| style.range.start);
    resolved.dedup_by(|a: &mut Reference, b: &mut Reference| a.label == b.label);
    if styles.len() + reasons.len() > MAX_STYLES_AND_REASONS {
        return fallback(snapshot, SourceReason::StructureLimit);
    }
    let plan = Plan::new(snapshot, regions);
    if source_projection::project_reusing(
        snapshot,
        &plan,
        &Active::default(),
        source_projection::MAX_WORK,
        previous,
    )
    .is_err()
    {
        return fallback(snapshot, SourceReason::ProjectionBoundary);
    }
    Classification {
        snapshot: snapshot.clone(),
        plan,
        styles,
        marker_scopes,
        contexts,
        references: resolved,
        decorations: decorations::extract(root, context).unwrap_or_default(),
        links,
        headings,
        reasons,
    }
}

/// Paragraphs and ATX headings at top level or inside supported list, task and
/// quote containers. Container syntax on their lines stays visible Source.
/// Other blocks and containers are never traversed for formatting; their exact
/// bytes remain uncovered Source, including unusual positions.
fn content_blocks<'a>(
    node: &'a AstNode<'a>,
    blocks: &mut Vec<&'a AstNode<'a>>,
    reasons: &mut Vec<SourceReason>,
) {
    for child in node.children() {
        match &child.data.borrow().value {
            NodeValue::Paragraph => blocks.push(child),
            NodeValue::Heading(h) if !h.setext => blocks.push(child),
            // A top-level row of only `<br>` tags is an empty line (#3259).
            NodeValue::HtmlBlock(html)
                if matches!(node.data.borrow().value, NodeValue::Document)
                    && break_rows(&html.literal) =>
            {
                blocks.push(child)
            }
            NodeValue::List(_)
            | NodeValue::Item(_)
            | NodeValue::TaskItem(_)
            | NodeValue::BlockQuote => content_blocks(child, blocks, reasons),
            _ => reasons.push(SourceReason::UnsupportedOrAmbiguous),
        }
    }
}

/// `[label]: destination` after at most three spaces of indentation.
pub(crate) fn definition_row(row: &str) -> bool {
    let indent = row.len() - row.trim_start_matches(' ').len();
    let Some((label, tail)) = row[indent..]
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("]:"))
    else {
        return false;
    };
    indent <= 3
        && !label.trim().is_empty()
        && !label.contains(['[', ']'])
        && !tail.trim().is_empty()
}

#[derive(Default)]
struct Candidate {
    markers: Vec<Range<usize>>,
    fragments: Vec<Range<usize>>,
    styles: Vec<StyleSpan>,
    links: Vec<NoteLink>,
    references: Vec<Reference>,
}

struct Context<'s> {
    source: &'s str,
    index: Index,
}

impl<'s> Context<'s> {
    fn new(source: &'s str) -> Self {
        Self {
            source,
            index: Index::new(source),
        }
    }
    fn new_reusing(
        snapshot: &'s Snapshot,
        previous: Option<&source_projection::Projection>,
    ) -> Self {
        Self {
            source: snapshot.source(),
            index: previous
                .and_then(|p| p.source_index_for(snapshot))
                .unwrap_or_else(|| Index::new(snapshot.source())),
        }
    }
    fn line_start(&self, line: usize) -> usize {
        self.index
            .line_start(line)
            .expect("canonical parser line exists")
    }
    fn boundary(&self, offset: usize) -> bool {
        self.index.binary_search(&offset).is_ok()
    }
    fn range(&self, node: &AstNode<'_>) -> Option<Range<usize>> {
        let pos = node.data.borrow().sourcepos;
        let start_line = self.index.line_start(pos.start.line.checked_sub(1)?)?;
        let end_line = self.index.line_start(pos.end.line.checked_sub(1)?)?;
        let start = start_line.checked_add(pos.start.column.checked_sub(1)?)?;
        let end = end_line.checked_add(pos.end.column)?;
        let end_limit = self
            .index
            .line_start(pos.end.line)
            .unwrap_or(self.source.len());
        let start_limit = self
            .index
            .line_start(pos.start.line)
            .unwrap_or(self.source.len());
        if start >= start_limit || end > end_limit || start >= end {
            return None;
        }
        self.source.get(start..end)?;
        Some(start..end)
    }
    fn block<'a>(&self, node: &'a AstNode<'a>, candidate: &mut Candidate) -> Option<()> {
        let range = self.range(node)?;
        if matches!(node.data.borrow().value, NodeValue::HtmlBlock(_)) {
            // Rows of only `<br>` (content_blocks): each tag conceals and its
            // row stays, an empty line as the Reader draws it (#3259).
            let mut at = range.start;
            for row in self.source.get(range.clone())?.split_inclusive('\n') {
                let indent = row.len() - row.trim_start_matches([' ', '\t']).len();
                let tag = break_tag(&row[indent..])?;
                candidate.markers.push(at + indent..at + indent + tag);
                at += row.len();
            }
            return Some(());
        }
        if let NodeValue::Heading(h) = &node.data.borrow().value {
            let raw = self.source.get(range.clone())?;
            let prefix = raw.bytes().take_while(|&b| b == b'#').count();
            if prefix != usize::from(h.level) || prefix == 0 || prefix > 6 {
                return None;
            }
            let first = self.range(node.first_child()?)?;
            let last = self.range(node.last_child()?)?;
            if !self
                .source
                .get(range.start + prefix..first.start)?
                .bytes()
                .all(|b| b == b' ' || b == b'\t')
            {
                return None;
            }
            candidate.markers.push(range.start..first.start);
            let suffix = self.source.get(last.end..range.end)?;
            if h.closed {
                let hashes = suffix.trim_matches([' ', '\t']);
                if hashes.is_empty() || !hashes.bytes().all(|b| b == b'#') {
                    return None;
                }
                candidate.markers.push(last.end..range.end);
            } else if !suffix.bytes().all(|b| b == b' ' || b == b'\t') {
                return None;
            }
            candidate.styles.push(StyleSpan {
                range: first.start..last.end,
                style: Style::Heading(h.level),
            });
        }
        for child in node.children() {
            self.inline(child, candidate)?;
        }
        // Brackets left as text are an unresolved reference (`[a][missing]`):
        // plain text, shown as written, as in CommonMark and Obsidian. A
        // malformed inline link, a footnote, or an embed or wikilink left as
        // text still keeps the block Source. The parser may split brackets
        // across text nodes, so look at the block's own text as a whole (#1092).
        let mut text = String::new();
        self.loose_text(node, &mut text)?;
        if ["](", "[^", "^[", "[["]
            .iter()
            .any(|syntax| text.contains(syntax))
        {
            return None;
        }
        // An unresolved reference is whole bracket pairs; a lone or nested
        // bracket (`[broken`) is malformed.
        let mut open = false;
        for byte in text.bytes() {
            match (byte, open) {
                (b'[', false) => open = true,
                (b']', true) => open = false,
                (b'[' | b']', _) => return None,
                _ => {}
            }
        }
        if open {
            return None;
        }
        Some(())
    }
    /// The text of `node` outside links, images and code, in source order.
    fn loose_text<'a>(&self, node: &'a AstNode<'a>, text: &mut String) -> Option<()> {
        for child in node.children() {
            match &child.data.borrow().value {
                NodeValue::Text(_) => text.push_str(self.source.get(self.range(child)?)?),
                NodeValue::Link(_)
                | NodeValue::WikiLink(_)
                | NodeValue::Image(_)
                | NodeValue::Code(_)
                | NodeValue::Math(_) => text.push('\u{0}'),
                _ => self.loose_text(child, text)?,
            }
        }
        Some(())
    }
    fn inline<'a>(&self, node: &'a AstNode<'a>, candidate: &mut Candidate) -> Option<()> {
        let data = node.data.borrow();
        if matches!(data.value, NodeValue::SoftBreak) {
            return Some(());
        }
        if matches!(data.value, NodeValue::LineBreak) {
            // A hard break already ends its source row. A backslash break
            // conceals its backslash; trailing spaces are invisible (#3259).
            if let Some(range) = self.range(node) {
                if self.source.as_bytes().get(range.start) == Some(&b'\\') {
                    candidate.markers.push(range.start..range.start + 1);
                }
            }
            return Some(());
        }
        if let NodeValue::HtmlInline(html) = &data.value {
            // Only a line break tag is admitted; other inline HTML keeps the
            // block Source. At a row's start or end the row already breaks, so
            // the tag conceals; mid-row Live Preview draws a line break in its
            // place (the shell's display overlay) (#3259).
            if break_tag(html) != Some(html.len()) {
                return None;
            }
            let range = self.range(node)?;
            let row_edge = |sibling: Option<&'a AstNode<'a>>| {
                sibling.is_none_or(|n| {
                    matches!(
                        n.data.borrow().value,
                        NodeValue::SoftBreak | NodeValue::LineBreak
                    )
                })
            };
            if row_edge(node.previous_sibling()) || row_edge(node.next_sibling()) {
                candidate.markers.push(range);
            }
            return Some(());
        }
        let range = self.range(node)?;
        let raw = self.source.get(range.clone())?;
        if !matches!(data.value, NodeValue::Text(_)) {
            candidate.fragments.push(range.clone());
        }
        let (width, style) = match &data.value {
            NodeValue::Text(_) => {
                plain(raw)?;
                let at_boundary = range.start == 0
                    || self.source[..range.start]
                        .chars()
                        .next_back()
                        .is_none_or(char::is_whitespace);
                for tag in crate::facets::inline_tag_ranges(raw) {
                    if tag.start == 0 && !at_boundary {
                        continue;
                    }
                    candidate.styles.push(StyleSpan {
                        range: range.start + tag.start..range.start + tag.end,
                        style: Style::Tag,
                    });
                }
                return Some(());
            }
            NodeValue::Strong => (2, Style::Strong),
            NodeValue::Emph => (1, Style::Emphasis),
            NodeValue::Strikethrough => (2, Style::Strike),
            NodeValue::Code(code) => {
                if raw.contains(['\r', '\n']) {
                    return None;
                }
                let width = code.num_backticks;
                if width == 0
                    || raw.len() <= width * 2
                    || !raw.as_bytes()[..width].iter().all(|&b| b == b'`')
                    || !raw.as_bytes()[raw.len() - width..]
                        .iter()
                        .all(|&b| b == b'`')
                {
                    return None;
                }
                candidate.markers.extend([
                    range.start..range.start + width,
                    range.end - width..range.end,
                ]);
                candidate.styles.push(StyleSpan {
                    range: range.start + width..range.end - width,
                    style: Style::Code,
                });
                return Some(());
            }
            NodeValue::Math(math) => return self.math(math, range, raw, candidate),
            NodeValue::Link(_) | NodeValue::WikiLink(_) => {
                return self.link(
                    node,
                    candidate,
                    matches!(data.value, NodeValue::WikiLink(_)),
                )
            }
            _ => return None,
        };
        let marker = *raw.as_bytes().first()?;
        if !matches!(
            (style, marker),
            (Style::Strong | Style::Emphasis, b'*' | b'_') | (Style::Strike, b'~')
        ) || raw.len() <= width * 2
            || !raw.as_bytes()[..width].iter().all(|&b| b == marker)
            || !raw.as_bytes()[raw.len() - width..]
                .iter()
                .all(|&b| b == marker)
        {
            return None;
        }
        let content = range.start + width..range.end - width;
        if self.range(node.first_child()?)?.start != content.start
            || self.range(node.last_child()?)?.end != content.end
        {
            return None;
        }
        candidate
            .markers
            .extend([range.start..content.start, content.end..range.end]);
        candidate.styles.push(StyleSpan {
            range: content,
            style,
        });
        for child in node.children() {
            self.inline(child, candidate)?;
        }
        Some(())
    }
    /// An inline `$…$` formula conceals its delimiters and styles its TeX.
    /// Display math and anything the conservative rule rejects (`$2$`) stay
    /// exact source text: the parser already kept TeX out of emphasis.
    fn math(
        &self,
        math: &comrak::nodes::NodeMath,
        range: Range<usize>,
        raw: &str,
        candidate: &mut Candidate,
    ) -> Option<()> {
        let content = range.start + 1..range.end - 1;
        if math.display_math
            || !math.dollar_math
            || raw.len() < 3
            || !raw.starts_with('$')
            || !raw.ends_with('$')
            || raw.starts_with("$$")
            || raw.contains(['\r', '\n'])
            || !crate::tex::is_inline_formula(self.source.get(content.clone())?)
        {
            return Some(());
        }
        candidate
            .markers
            .extend([range.start..content.start, content.end..range.end]);
        candidate.styles.push(StyleSpan {
            range: content,
            style: Style::Math,
        });
        Some(())
    }
    fn link<'a>(&self, node: &'a AstNode<'a>, candidate: &mut Candidate, wiki: bool) -> Option<()> {
        let range = self.range(node)?;
        let raw = self.source.get(range.clone())?;
        // `[^id]` is a footnote reference even when a `[^id]: …` line also
        // parses as a link definition: it keeps its block Source (#1092).
        if !wiki && raw.starts_with("[^") {
            return None;
        }
        let children: Vec<_> = node.children().collect();
        let (label, target) = if wiki {
            if raw.contains(['\r', '\n'])
                || children.len() != 1
                || !matches!(children[0].data.borrow().value, NodeValue::Text(_))
            {
                return None;
            }
            // Comrak trims label text before assigning its child coordinates.
            // Whitespace around the label is syntax to conceal, not evidence
            // of an unsupported link. Keep the target and source bytes intact.
            let inner = raw.strip_prefix("[[")?.strip_suffix("]]")?;
            let (target, authored_label) = inner.split_once('|').unwrap_or((inner, inner));
            if target.trim().is_empty() || target.contains(['[', ']', '|', '\\']) {
                return None;
            }
            let visible = authored_label.trim();
            if visible.is_empty() || visible.contains('|') {
                return None;
            }
            let label_start = range.end - 2 - authored_label.trim_start().len();
            let label = label_start..label_start + visible.len();
            // Comrak's child position starts before leading whitespace even
            // though its text is trimmed. Derive offsets from the checked raw
            // delimiters and require agreement with the literal parser text.
            if !matches!(&children[0].data.borrow().value,
                NodeValue::Text(text) if text == visible)
            {
                return None;
            }
            (label, target.to_owned())
        } else {
            // A label may wrap (#766): plain text and soft breaks only, with
            // text at both ends. The concealed delimiters stay on one line.
            let text = |n: &AstNode<'_>| matches!(n.data.borrow().value, NodeValue::Text(_));
            if !children.first().is_some_and(|n| text(n))
                || !children.last().is_some_and(|n| text(n))
                || !children
                    .iter()
                    .all(|n| text(n) || matches!(n.data.borrow().value, NodeValue::SoftBreak))
            {
                return None;
            }
            let label =
                self.range(children[0])?.start..self.range(children[children.len() - 1])?.end;
            let prefix = self.source.get(range.start..label.start)?;
            let suffix = self.source.get(label.end..range.end)?;
            // A wrapped label inside a quote would also cover the next quote
            // prefix; keep such labels raw rather than styling container syntax.
            if prefix != "["
                || suffix.contains(['\r', '\n'])
                || self
                    .source
                    .get(label.clone())?
                    .split('\n')
                    .skip(1)
                    .any(|line| line.trim_start().starts_with('>'))
            {
                return None;
            }
            if let Some(destination) = suffix.strip_prefix("](").and_then(|s| s.strip_suffix(')')) {
                if destination.is_empty()
                    || destination
                        .chars()
                        .any(|c| c.is_whitespace() || "()[]\\\"'<>`".contains(c))
                {
                    return None;
                }
                (label, destination.to_owned())
            } else {
                // Resolved reference forms: [label][ref], [label][] and [label].
                // Unresolved references are not links and stay raw text.
                let NodeValue::Link(link) = &node.data.borrow().value else {
                    return None;
                };
                let reference = match suffix {
                    "]" | "][]" => self.source.get(label.clone())?,
                    _ => suffix.strip_prefix("][")?.strip_suffix(']')?,
                };
                if reference.trim().is_empty()
                    || reference.contains(['[', ']', '\\', '\r', '\n'])
                    || link.url.is_empty()
                    || link
                        .url
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                {
                    return None;
                }
                candidate.references.push(Reference {
                    label: reference.to_owned(),
                    url: link.url.clone(),
                    title: link.title.clone(),
                });
                (label, link.url.clone())
            }
        };
        plain(self.source.get(label.clone())?)?;
        candidate.links.push(NoteLink {
            range: range.clone(),
            label: label.clone(),
            target,
            wiki,
        });
        candidate
            .markers
            .extend([range.start..label.start, label.end..range.end]);
        candidate.styles.push(StyleSpan {
            range: label,
            style: if wiki { Style::WikiLink } else { Style::Link },
        });
        Some(())
    }
}

/// The length of the `<br>`, `<br/>` or `<br />` tag (any case, spaces before
/// the slash) that `text` starts with.
pub fn break_tag(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'<' || !bytes[1..3].eq_ignore_ascii_case(b"br") {
        return None;
    }
    let mut at = 3;
    while bytes.get(at).is_some_and(|b| matches!(b, b' ' | b'\t')) {
        at += 1;
    }
    if bytes.get(at) == Some(&b'/') {
        at += 1;
    }
    (bytes.get(at) == Some(&b'>')).then_some(at + 1)
}

/// Whether an HTML block is only rows holding one `<br>` tag each.
fn break_rows(literal: &str) -> bool {
    let rows = literal.trim_end_matches(['\r', '\n']);
    !rows.is_empty()
        && rows.lines().all(|row| {
            let row = row.trim_matches([' ', '\t']);
            break_tag(row) == Some(row.len())
        })
}

/// The length and character of the HTML entity or numeric character
/// reference `text` starts with (`&nbsp;`, `&#38;`, `&#x26;`), decoded by the
/// same parser that classifies the note. None when it is not one, or when it
/// would draw a control character (`&#10;`).
pub fn character_reference(text: &str) -> Option<(usize, String)> {
    let body = text.strip_prefix('&')?;
    let end = body.bytes().take(33).position(|b| b == b';')?;
    let name = &body[..end];
    let raw = &text[..end + 2];
    if let Some(number) = name.strip_prefix('#') {
        let codepoint = if let Some(hex) = number.strip_prefix(['x', 'X']) {
            // Preserve the editor's 1..=6 hex digit rule for parity with main.
            if !(1..=6).contains(&hex.len()) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let mut cp = 0u32;
            for b in hex.bytes() {
                cp = (cp * 16 + ((b as u32 | 32) % 39 - 9)).min(0x11_0000);
            }
            cp
        } else {
            if !(1..=7).contains(&number.len()) || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut cp = 0u32;
            for b in number.bytes() {
                cp = (cp * 10 + (b - b'0') as u32).min(0x11_0000);
            }
            cp
        };
        let ch =
            if codepoint == 0 || (0xD800..=0xE000).contains(&codepoint) || codepoint >= 0x11_0000 {
                '\u{FFFD}'
            } else {
                char::from_u32(codepoint).unwrap_or('\u{FFFD}')
            };
        return (!ch.is_control()).then(|| (raw.len(), ch.to_string()));
    }
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    if let Some(common) = common_named_entity(name) {
        return Some((raw.len(), common.to_owned()));
    }
    type EntityCache = std::sync::RwLock<std::collections::HashMap<Box<str>, Option<Box<str>>>>;
    static ENTITY_CACHE: std::sync::OnceLock<EntityCache> = std::sync::OnceLock::new();
    const MAX_ENTITY_CACHE: usize = 2048;
    let cache = ENTITY_CACHE.get_or_init(Default::default);
    if let Ok(guard) = cache.read() {
        if let Some(entry) = guard.get(name) {
            return entry
                .as_ref()
                .map(|decoded| (raw.len(), decoded.to_string()));
        }
    }
    let decoded = decode_entity_via_comrak(raw);
    if let Ok(mut guard) = cache.write() {
        if guard.len() >= MAX_ENTITY_CACHE {
            guard.clear();
        }
        guard.insert(name.into(), decoded.as_deref().map(Box::<str>::from));
    }
    decoded.map(|value| (raw.len(), value))
}

fn common_named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "nbsp" => "\u{00a0}",
        "amp" | "AMP" => "&",
        "lt" | "LT" => "<",
        "gt" | "GT" => ">",
        "quot" | "QUOT" => "\"",
        "apos" => "'",
        "mdash" => "\u{2014}",
        "ndash" => "\u{2013}",
        "hellip" => "\u{2026}",
        "copy" | "COPY" => "\u{00a9}",
        "reg" | "REG" => "\u{00ae}",
        "trade" | "TRADE" => "\u{2122}",
        "times" => "\u{00d7}",
        "divide" => "\u{00f7}",
        "plusmn" => "\u{00b1}",
        "deg" => "\u{00b0}",
        "laquo" => "\u{00ab}",
        "raquo" => "\u{00bb}",
        "ldquo" => "\u{201c}",
        "rdquo" => "\u{201d}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "bull" => "\u{2022}",
        "middot" => "\u{00b7}",
        "sect" => "\u{00a7}",
        "para" => "\u{00b6}",
        "euro" => "\u{20ac}",
        "pound" => "\u{00a3}",
        "yen" => "\u{00a5}",
        "cent" => "\u{00a2}",
        "rarr" => "\u{2192}",
        "larr" => "\u{2190}",
        "uarr" => "\u{2191}",
        "darr" => "\u{2193}",
        "harr" => "\u{2194}",
        "thinsp" => "\u{2009}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        _ => return None,
    })
}

fn decode_entity_via_comrak(raw: &str) -> Option<String> {
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, raw, &Options::default());
    let paragraph = root.first_child()?;
    let child = paragraph.first_child()?;
    if child.next_sibling().is_some() {
        return None;
    }
    let decoded = match &child.data.borrow().value {
        NodeValue::Text(value) if &**value != raw => value.to_string(),
        _ => return None,
    };
    (!decoded.is_empty() && !decoded.chars().any(char::is_control)).then_some(decoded)
}

/// Keep authored escapes/entities. A `$` left as text is money or a formula
/// the conservative rule kept as text (#1645): plain, like any other symbol.
/// Unclassified markup-looking text makes the
/// containing block Source, including valid formatting next to a malformed link.
/// Brackets are the exception: the parser leaves an unresolved reference
/// (`[ref][id]`, `[id][]`, `[id]`) as text, and like CommonMark and Obsidian
/// Live Preview shows it as written while its neighbours render. A malformed
/// inline link (`](`), a footnote (`[^`), and an embed or wikilink left as
/// text (`[[`, `![[`) still make the block Source (`Context::block`, #1092).
fn plain(raw: &str) -> Option<()> {
    let mut bytes = raw.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'\\' {
            let next = bytes.next()?;
            if !next.is_ascii_punctuation() {
                return None;
            }
        } else if b"*_~`=".contains(&byte) {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod entity_fast_path_tests {
    use super::*;

    #[test]
    fn character_reference_fast_path_matches_comrak_reference() {
        let cases = [
            "&nbsp;",
            "&amp;",
            "&AMP;",
            "&lt;",
            "&LT;",
            "&gt;",
            "&GT;",
            "&quot;",
            "&QUOT;",
            "&apos;",
            "&mdash;",
            "&ndash;",
            "&hellip;",
            "&copy;",
            "&COPY;",
            "&reg;",
            "&REG;",
            "&trade;",
            "&TRADE;",
            "&times;",
            "&divide;",
            "&plusmn;",
            "&deg;",
            "&laquo;",
            "&raquo;",
            "&ldquo;",
            "&rdquo;",
            "&lsquo;",
            "&rsquo;",
            "&bull;",
            "&middot;",
            "&sect;",
            "&para;",
            "&euro;",
            "&pound;",
            "&yen;",
            "&cent;",
            "&rarr;",
            "&larr;",
            "&uarr;",
            "&darr;",
            "&harr;",
            "&thinsp;",
            "&ensp;",
            "&emsp;",
            // Rare named entities (cache + comrak fallback)
            "&alpha;",
            "&Omega;",
            "&frac12;",
            "&infin;",
            "&NotEqual;",
            // Invalid / non-entities
            "&notanentity;",
            "&;",
            "&foo",
            "&123;",
            // Numeric decimal & hex (including control chars, surrogates, zero, overflow)
            "&#0;",
            "&#9;",
            "&#10;",
            "&#13;",
            "&#31;",
            "&#32;",
            "&#38;",
            "&#65;",
            "&#127;",
            "&#128;",
            "&#160;",
            "&#8212;",
            "&#55296;",
            "&#57343;",
            "&#128512;",
            "&#1114111;",
            "&#1114112;",
            "&#9999999;",
            "&#10000000;",
            "&#;",
            "&#x0;",
            "&#x0a;",
            "&#x26;",
            "&#X26;",
            "&#x2014;",
            "&#xD800;",
            "&#xDFFF;",
            "&#x1F600;",
            "&#x10FFFF;",
            "&#x110000;",
            "&#x;",
        ];
        for raw in cases {
            let expected = {
                let end = raw.find(';');
                if let Some(end) = end.filter(|&e| e > 1 && e <= 33) {
                    decode_entity_via_comrak(&raw[..=end]).map(|v| (end + 1, v))
                } else {
                    None
                }
            };
            assert_eq!(
                character_reference(raw),
                expected,
                "character_reference mismatch for {raw:?}"
            );
            // Second call exercises the cache hit path for rare/unknown named entities.
            assert_eq!(
                character_reference(raw),
                expected,
                "cached character_reference mismatch for {raw:?}"
            );
        }
        // Preserve main's 6-digit hex editor rule (7-digit hex stays authored).
        assert_eq!(character_reference("&#x0002014;"), None);
        assert_eq!(character_reference("&#x1234567;"), None);
        assert_eq!(
            character_reference("&#x2014;"),
            Some((8, "\u{2014}".into()))
        );
    }
}
