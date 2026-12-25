//! Where each top-level block of a rendered topic or area home comes from (#4192).
//!
//! A home page mixes authored Markdown with generated sections, and the reader
//! rewrites the whole text afterwards: offsets shift, comments disappear and
//! footnotes move to the end. Heading text and block numbers therefore cannot
//! identify a place on the page. An [`Origin`] can.
//!
//! The page is rendered a second time with a private comment before each block.
//! That copy only yields offsets: if it differs from the normal render in
//! anything but the comments, there are no origins, and it is never displayed.

use crate::{
    open_diagnostics,
    render::{self, ReaderDocument},
    Vault,
};
use comrak::{nodes::NodeValue, parse_document, Arena};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, ops::Range};

/// Start of the private comment before a block. `obsidian::starts_block` knows
/// it, so a footnote definition does not swallow the comment of the next block.
pub(crate) const MARK: &str = "<!--okilum-origin-";
const MARK_END: &str = "-->";
/// What the footnote pass puts between the text and the footnotes.
const FOOTNOTES: &str = "\n\n---\n\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Notice,
    Waiting,
    Today,
    KeyKnowledge,
    Changed,
    AllNotes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Heading,
    /// A block under the heading, counted from 0 within the section.
    Block(usize),
}

/// The identity of one top-level block. It is valid for one exact source text:
/// origins of two versions of a note must not be compared.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    /// A block of the note body (frontmatter stripped), without trailing
    /// whitespace. Sections copied out of a valid home block are authored too,
    /// including their headings, whose label alone changes.
    Authored {
        source: Range<usize>,
    },
    Generated {
        section: Section,
        part: Part,
    },
}

/// A generated list item by its origin. Unlike an authored range it names a role
/// on the page and not bytes of one source text, so it can be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GeneratedBlock {
    pub section: Section,
    pub part: Part,
    /// The list item within the origin, which can cover several.
    pub nth: usize,
}

/// Ranges of the rendered page with their origins, in page order and without
/// overlaps. Blocks that render to nothing are absent. Footnote definitions and
/// the footnote list at the end of the page have no origin.
pub type Origins = Vec<(Range<usize>, Origin)>;

/// A reading position. `T` is the caller's unit for the distance into a block.
#[derive(Clone, Debug, PartialEq)]
pub enum Place<T> {
    Top,
    Block { origin: Origin, offset: T },
}

/// Carry a place from one rendering of a source text to another rendering of
/// the same text. A block that is gone hands over to the start of the next
/// surviving block in the old order, or else of the nearest previous one.
/// `None` means that no block survived; it is never a reason to go to the top.
pub fn map_place<T: Default>(
    old: &[(Range<usize>, Origin)],
    new: &[(Range<usize>, Origin)],
    place: Place<T>,
) -> Option<Place<T>> {
    let survives = |origin: &Origin| new.iter().any(|(_, candidate)| candidate == origin);
    let origin = match place {
        Place::Top => return Some(Place::Top),
        Place::Block { origin, offset } if survives(&origin) => {
            return Some(Place::Block { origin, offset })
        }
        Place::Block { origin, .. } => origin,
    };
    let at = old.iter().position(|(_, candidate)| *candidate == origin)?;
    old[at + 1..]
        .iter()
        .chain(old[..at].iter().rev())
        .map(|(_, candidate)| candidate)
        .find(|candidate| survives(candidate))
        .map(|origin| Place::Block {
            origin: origin.clone(),
            offset: T::default(),
        })
}

/// The origins of a rendered page by the reader's list items: one item per
/// top-level block. One origin can cover several blocks (an expanded embed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageMap {
    origins: Origins,
    /// Where each top-level block starts, in page order.
    starts: Vec<usize>,
    len: usize,
}

impl PageMap {
    /// `origins` must belong to `rendered`.
    pub fn new(rendered: &str, origins: Origins) -> Self {
        let lines = render::markdown_line_offsets(rendered);
        let arena = Arena::new();
        let root = parse_document(&arena, rendered, &render::comrak_options());
        let starts = root
            .children()
            .map(|node| {
                let line = node.data.borrow().sourcepos.start.line;
                let start = lines.get(line.saturating_sub(1)).copied();
                start.unwrap_or(rendered.len())
            })
            .collect();
        Self {
            origins,
            starts,
            len: rendered.len(),
        }
    }

    /// The source range of each block, up to the start of the next one.
    pub fn block_ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let ends = self.starts.iter().skip(1).copied().chain([self.len]);
        self.starts
            .iter()
            .copied()
            .zip(ends)
            .map(|(at, end)| at..end)
    }

    fn origin_of(&self, block: usize) -> Option<&(Range<usize>, Origin)> {
        let start = *self.starts.get(block)?;
        let at = self
            .origins
            .partition_point(|(range, _)| range.end <= start);
        self.origins
            .get(at)
            .filter(|(range, _)| range.start <= start)
    }

    /// The ranges with an origin that `range` of the page touches, in page order.
    pub fn origins_in(&self, range: &Range<usize>) -> &[(Range<usize>, Origin)] {
        let first = self
            .origins
            .partition_point(|(at, _)| at.end <= range.start);
        let last = self.origins.partition_point(|(at, _)| at.start < range.end);
        self.origins.get(first..last).unwrap_or_default()
    }

    fn blocks_of(&self, range: &Range<usize>) -> Range<usize> {
        let before = |offset| self.starts.partition_point(|start| *start < offset);
        before(range.start)..before(range.end)
    }

    /// The saved form of `block`, if it is generated.
    pub fn generated(&self, block: usize) -> Option<GeneratedBlock> {
        let (range, Origin::Generated { section, part }) = self.origin_of(block)? else {
            return None;
        };
        Some(GeneratedBlock {
            section: *section,
            part: *part,
            nth: block - self.blocks_of(range).start,
        })
    }

    /// The list item of a saved generated block, if this page has it.
    pub fn find_generated(&self, saved: GeneratedBlock) -> Option<usize> {
        let origin = Origin::Generated {
            section: saved.section,
            part: saved.part,
        };
        let (range, _) = self.origins.iter().find(|(_, found)| *found == origin)?;
        self.blocks_of(range).nth(saved.nth)
    }

    /// Whether the content of `block` is on the page `new` too.
    pub fn survives(&self, new: &Self, block: usize) -> bool {
        self.origin_of(block)
            .is_some_and(|(_, origin)| new.origins.iter().any(|(_, found)| found == origin))
    }

    /// Carry a place, `offset` into `block`, to another rendering of the same
    /// source text. `None` means that the place is unknown there: the caller
    /// keeps the view where it is and never goes to the top.
    pub fn carry<T: Default>(&self, new: &Self, block: usize, offset: T) -> Option<(usize, T)> {
        let Some((range, origin)) = self.origin_of(block) else {
            // Only the footnotes at the end of a page have no origin.
            let from_end = self.starts.len().checked_sub(block).filter(|at| *at > 0)?;
            let block = new.starts.len().checked_sub(from_end)?;
            return new.origin_of(block).is_none().then_some((block, offset));
        };
        let place = Place::Block {
            origin: origin.clone(),
            offset: (block - self.blocks_of(range).start, offset),
        };
        let Place::Block {
            origin,
            offset: (nth, offset),
        } = map_place(&self.origins, &new.origins, place)?
        else {
            return None;
        };
        let (range, _) = new.origins.iter().find(|(_, found)| *found == origin)?;
        let blocks = new.blocks_of(range);
        let block = blocks.start + nth;
        if block < blocks.end {
            return Some((block, offset));
        }
        // Fewer blocks than before, or text that joined the block above it.
        Some((blocks.end.checked_sub(1)?, T::default()))
    }

    /// Carry the current search match. `old` and `new_hits` count the matches
    /// in each block of the two pages. Returns the block of the match here and
    /// its number there: matches in generated text above it shift the number.
    pub fn carry_match(
        &self,
        new: &Self,
        old: &[usize],
        new_hits: &[usize],
        current: usize,
    ) -> Option<(usize, usize)> {
        let mut nth = current;
        let block = old.iter().position(|hits| {
            let here = nth < *hits;
            if !here {
                nth -= hits;
            }
            here
        })?;
        let (target, nth) = self.carry(new, block, nth)?;
        let nth = nth.min(new_hits.get(target)?.saturating_sub(1));
        let number = new_hits[..target].iter().sum::<usize>() + nth;
        let total: usize = new_hits.iter().sum();
        Some((block, number.min(total.saturating_sub(1))))
    }
}

/// Origins of a note rendered as it is, without generated sections. `source` is
/// the whole note and `rendered` its [`ReaderDocument::rendered`].
pub fn note_origins(vault: &Vault, rel: &str, source: &str, rendered: &str) -> Option<Origins> {
    let body = render::without_frontmatter(source);
    let mut page = Page::default();
    page.source(body, 0..body.len());
    let frontmatter = &source[..source.len() - body.len()];
    page.origins(vault, rel, frontmatter, rendered)
}

#[derive(Clone, Debug)]
pub(super) enum Piece {
    /// Body text copied verbatim from this offset.
    Source(usize),
    /// A heading of the body shown under another label.
    SourceHeading(Range<usize>),
    Heading(Section),
    Generated(Section),
}

/// Page Markdown before the reader's rewrites, and where each byte came from.
#[derive(Default)]
pub(super) struct Page {
    text: String,
    pieces: Vec<(Range<usize>, Piece)>,
}

impl Page {
    pub(super) fn push(&mut self, piece: Piece, text: &str) {
        if !text.is_empty() {
            let start = self.text.len();
            self.text.push_str(text);
            self.pieces.push((start..self.text.len(), piece));
        }
    }

    pub(super) fn source(&mut self, body: &str, range: Range<usize>) {
        self.push(Piece::Source(range.start), &body[range]);
    }

    pub(super) fn render(
        &self,
        vault: &Vault,
        rel: &str,
        frontmatter: &str,
    ) -> (ReaderDocument, Option<Origins>) {
        let source = format!("{frontmatter}{}", self.text);
        let document = render::reader_document_from_source(vault, rel, &source);
        let origins = self.origins(vault, rel, frontmatter, &document.rendered);
        (document, origins)
    }

    fn origins(
        &self,
        vault: &Vault,
        rel: &str,
        frontmatter: &str,
        rendered: &str,
    ) -> Option<Origins> {
        let _phase = open_diagnostics::phase("origins");
        if self.text.contains(MARK) || rendered.contains(MARK) {
            return None;
        }
        let blocks = self.blocks();
        let (marked, gaps) = self.mark(&blocks);
        // The second render must not count its links and embeds again.
        let (copy, _) = open_diagnostics::capture(|| {
            render::reader_document_from_source(vault, rel, &format!("{frontmatter}{marked}"))
        });
        let (plain, starts) = strip(&copy.rendered, &gaps)?;
        (plain == rendered).then(|| ranges(rendered, &starts, blocks))
    }

    /// Top-level blocks in page order: line start and origin.
    fn blocks(&self) -> Vec<(usize, Origin)> {
        let text = self.text.as_str();
        let lines = render::markdown_line_offsets(text);
        let line_start = |line: usize| lines.get(line).copied().unwrap_or(text.len());
        let arena = Arena::new();
        let root = parse_document(&arena, text, &render::comrak_options());
        let mut spans: Vec<_> = root
            .children()
            .filter_map(|node| {
                let data = node.data.borrow();
                if matches!(data.value, NodeValue::FootnoteDefinition(_)) {
                    return None;
                }
                let first = data.sourcepos.start.line.checked_sub(1)?;
                let end = data.sourcepos.end.line.max(first + 1);
                Some((line_start(first), line_start(end)))
            })
            .collect();
        spans.sort_unstable();
        spans.dedup_by_key(|(start, _)| *start);
        // Comrak counts CRLF twice inside an HTML block, so its end can be late.
        for index in 1..spans.len() {
            spans[index - 1].1 = spans[index - 1].1.min(spans[index].0);
        }
        let mut counts = BTreeMap::<Section, usize>::new();
        spans
            .into_iter()
            .filter_map(|(start, end)| {
                let at = self.pieces.partition_point(|(range, _)| range.end <= start);
                let (range, piece) = self.pieces.get(at)?;
                let origin = match piece {
                    // An unclosed fence can run on into the next piece.
                    Piece::Source(source) => {
                        let len = text[start..end.min(range.end)].trim_end().len();
                        let from = source + start - range.start;
                        Origin::Authored {
                            source: from..from + len,
                        }
                    }
                    Piece::SourceHeading(source) => Origin::Authored {
                        source: source.clone(),
                    },
                    Piece::Heading(section) => Origin::Generated {
                        section: *section,
                        part: Part::Heading,
                    },
                    Piece::Generated(section) => {
                        let count = counts.entry(*section).or_default();
                        *count += 1;
                        Origin::Generated {
                            section: *section,
                            part: Part::Block(*count - 1),
                        }
                    }
                };
                Some((start, origin))
            })
            .collect()
    }

    /// The page with a marker line before each block, and the line breaks that
    /// belong to each marker. A blank line follows a marker only where one
    /// precedes it, so paragraphs and indented code keep their boundaries.
    fn mark(&self, blocks: &[(usize, Origin)]) -> (String, Vec<&'static str>) {
        let mut out = String::with_capacity(self.text.len() + blocks.len() * 32);
        let mut gaps = Vec::with_capacity(blocks.len());
        let mut copied = 0;
        for (index, (start, _)) in blocks.iter().enumerate() {
            let mut at = *start;
            if at == 0 && self.text.starts_with('\u{feff}') {
                // The reader strips a byte order mark only at the very start.
                at = '\u{feff}'.len_utf8();
            }
            out.push_str(&self.text[copied..at]);
            copied = at;
            let previous = self.text[..at]
                .strip_suffix(['\n', '\r'])
                .and_then(|text| text.rsplit('\n').next())
                .unwrap_or_default();
            let gap = if previous.trim().is_empty() {
                "\n\n"
            } else {
                "\n"
            };
            out.push_str(&format!("{MARK}{index}{MARK_END}{gap}"));
            gaps.push(gap);
        }
        out.push_str(&self.text[copied..]);
        (out, gaps)
    }
}

/// Remove the markers. Returns the text and `(block, offset)` for each marker
/// that is left; a marker inside a hidden comment is gone with it.
fn strip(marked: &str, gaps: &[&str]) -> Option<(String, Vec<(usize, usize)>)> {
    let mut out = String::with_capacity(marked.len());
    let mut starts: Vec<(usize, usize)> = Vec::with_capacity(gaps.len());
    let mut rest = marked;
    while let Some(at) = rest.find(MARK) {
        out.push_str(&rest[..at]);
        let (index, after) = rest[at + MARK.len()..].split_once(MARK_END)?;
        let index: usize = index.parse().ok()?;
        if starts.last().is_some_and(|(last, _)| *last >= index) {
            return None;
        }
        if before_footnotes(after) {
            // The last block rendered to nothing. Its marker kept the footnote
            // pass from trimming the blank lines before it.
            out.truncate(out.trim_end_matches(['\n', '\r', ' ', '\t']).len());
            for (_, start) in &mut starts {
                *start = (*start).min(out.len());
            }
            rest = after;
        } else {
            rest = after.strip_prefix(*gaps.get(index)?)?;
        }
        starts.push((index, out.len()));
    }
    out.push_str(rest);
    Some((out, starts))
}

fn before_footnotes(text: &str) -> bool {
    text.strip_prefix(FOOTNOTES)
        .is_some_and(|text| text.starts_with("~~~~") && first_footnote(text))
}

fn first_footnote(fence: &str) -> bool {
    fence
        .trim_start_matches('~')
        .strip_prefix(crate::obsidian::FOOTNOTE_LANG)
        .is_some_and(|info| info.starts_with(" 1 "))
}

/// Where the footnote list at the end of the page starts, its rule included.
/// Embedded notes have such lists too, but inside their own fence.
fn footnotes_start(rendered: &str) -> usize {
    if !rendered.contains(FOOTNOTES) {
        return rendered.len();
    }
    let lines = render::markdown_line_offsets(rendered);
    let arena = Arena::new();
    let root = parse_document(&arena, rendered, &render::comrak_options());
    let mut found = false;
    let blocks: Vec<_> = root.children().collect();
    for node in blocks.into_iter().rev() {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::CodeBlock(code)
                if code.info.split_whitespace().next() == Some(crate::obsidian::FOOTNOTE_LANG) =>
            {
                found = true;
            }
            NodeValue::ThematicBreak if found => {
                return lines
                    .get(data.sourcepos.start.line.saturating_sub(1))
                    .copied()
                    .unwrap_or(rendered.len());
            }
            _ => break,
        }
    }
    rendered.len()
}

fn ranges(rendered: &str, starts: &[(usize, usize)], blocks: Vec<(usize, Origin)>) -> Origins {
    let footnotes = footnotes_start(rendered);
    let mut origins: Vec<_> = blocks.into_iter().map(|(_, origin)| Some(origin)).collect();
    let mut out = Vec::with_capacity(starts.len());
    for (position, (index, start)) in starts.iter().enumerate() {
        let next = starts
            .get(position + 1)
            .map_or(rendered.len(), |(_, start)| *start);
        let Some(text) = rendered.get(*start..next.min(footnotes)) else {
            continue;
        };
        let end = start + text.trim_end().len();
        // An expanded embed starts with blank lines; keep code indentation.
        let blank = &text[..text.len() - text.trim_start().len()];
        let start = start + blank.rfind('\n').map_or(0, |at| at + 1);
        if start < end {
            out.extend(origins[*index].take().map(|origin| (start..end, origin)));
        }
    }
    out
}

#[cfg(test)]
#[path = "origin_tests.rs"]
mod tests;
