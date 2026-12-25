//! In-app agent edit queue: anchored selections, batch packet, mock executor
//! (#3970). The T3 dispatch is `okilum_t3::edit_batch` (#3961).

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agent_source::bytes_revision;
use crate::agent_write::{
    AgentWriteStore, ByteRangeEdit, ProposalStatus, ProposeEditRequest, ProposeEditResult,
};
use crate::records::origin::{Origin, PageMap};
use crate::render::{without_frontmatter, EMBED_LANG};

pub const BATCH_SCHEMA: &str = "okilum-agent-edit-batch/v1";
pub const MAX_ITEMS: usize = 10;
pub const NO_SELECTION: &str = "Select text to queue an agent edit";
pub const UNPLACED_SELECTION: &str =
    "This selection has no exact place in the note source. Select it in Edit mode";
pub const GENERATED_SELECTION: &str =
    "This selection has text that Okilum added to the page. Select only text of the note";
pub const EMBEDDED_SELECTION: &str =
    "This selection has text of another note. Open that note to queue an edit there";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEditAnchor {
    pub id: String,
    /// Vault-relative note the text was selected in. A pane keeps its queue
    /// while it moves between notes, so every anchor names its own.
    #[serde(default)]
    pub path: String,
    pub byte_range: [usize; 2],
    pub quote: String,
    pub instruction: String,
    #[serde(default)]
    pub target_deleted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentQueue {
    pub items: Vec<AgentEditAnchor>,
    /// A batch of this queue is on its way to T3; Send waits for its outcome.
    pub sending: bool,
    /// Per note, the source text its anchors were last placed in. A note's
    /// anchors are only ever compared with that note's own text.
    texts: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueAddError {
    EmptySelection,
    CapReached,
    InvalidRange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchPacketItem {
    pub anchor_id: String,
    pub byte_range: [usize; 2],
    pub quote: String,
    pub instruction: String,
    pub target_deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchPacket {
    pub schema: String,
    pub batch_id: String,
    pub path: String,
    pub expected_revision: String,
    pub items: Vec<BatchPacketItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct MockResponseItem {
    #[serde(default)]
    pub anchor_id: String,
    pub replacement: String,
    #[serde(default)]
    pub rationale: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct MockResponse {
    pub items: Vec<MockResponseItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextReplace {
    pub start: usize,
    pub old_end: usize,
    pub new_end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemapOutcome {
    Active(Range<usize>),
    TargetDeleted,
}

impl DocumentQueue {
    pub fn clear(&mut self) {
        self.items.clear();
        self.texts.clear();
    }

    fn has_anchor_in(&self, path: &str) -> bool {
        self.items.iter().any(|item| item.path == path)
    }

    fn forget_unused_texts(&mut self) {
        let items = &self.items;
        self.texts
            .retain(|path, _| items.iter().any(|item| item.path == *path));
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.id != id);
        self.forget_unused_texts();
        self.items.len() < before
    }

    pub fn push_anchor(
        &mut self,
        path: &str,
        byte_range: Range<usize>,
        quote: String,
        instruction: String,
    ) -> Result<AgentEditAnchor, QueueAddError> {
        if quote.trim().is_empty() {
            return Err(QueueAddError::EmptySelection);
        }
        if self.items.len() >= MAX_ITEMS {
            return Err(QueueAddError::CapReached);
        }
        if byte_range.start > byte_range.end {
            return Err(QueueAddError::InvalidRange);
        }
        let anchor = AgentEditAnchor {
            id: Uuid::new_v4().to_string(),
            path: path.to_owned(),
            byte_range: [byte_range.start, byte_range.end],
            quote,
            instruction,
            target_deleted: false,
        };
        self.items.push(anchor.clone());
        Ok(anchor)
    }

    /// One selection of `path`, waiting for its instruction, with the `source`
    /// it was made in. It follows edits like any queue until `adopt`ed.
    pub fn pending(
        path: &str,
        source: &str,
        byte_range: Range<usize>,
        quote: String,
    ) -> Result<Self, QueueAddError> {
        let mut pending = Self::default();
        pending.push_anchor(path, byte_range, quote, String::new())?;
        pending.snapshot_text(path, source);
        Ok(pending)
    }

    /// Queues the selection in `pending` together with the source it is placed
    /// in, so the note need not be on screen. Anchors already queued in that
    /// note move to the same source first: one note has one baseline.
    pub fn adopt(&mut self, pending: &Self, instruction: &str) -> Result<(), QueueAddError> {
        let item = pending.items.first().ok_or(QueueAddError::EmptySelection)?;
        if self.items.len() >= MAX_ITEMS {
            return Err(QueueAddError::CapReached);
        }
        let source = pending.texts.get(&item.path);
        if let Some(source) = source {
            self.note_text_changed(&item.path, source);
        }
        self.items.push(AgentEditAnchor {
            instruction: instruction.to_owned(),
            ..item.clone()
        });
        if let Some(source) = source {
            self.snapshot_text(&item.path, source);
        }
        Ok(())
    }

    /// Remembers `text` as the source of the note `path`, if it is queued.
    pub fn snapshot_text(&mut self, path: &str, text: &str) {
        if self.has_anchor_in(path) {
            self.texts.insert(path.to_owned(), text.to_owned());
        }
    }

    /// The editor of `path` now holds `new_text`: moves that note's anchors
    /// and no others. Returns whether the queue has any there to update.
    pub fn note_text_changed(&mut self, path: &str, new_text: &str) -> bool {
        if !self.has_anchor_in(path) {
            return false;
        }
        match self.texts.get(path).cloned() {
            Some(old_text) if old_text == new_text => return false,
            Some(old_text) => self.remap_for_text_change(path, &old_text, new_text),
            None => self.snapshot_text(path, new_text),
        }
        true
    }

    fn remap_for_text_change(&mut self, path: &str, old_text: &str, new_text: &str) {
        if old_text != new_text {
            for item in self.items.iter_mut().filter(|item| item.path == path) {
                if item.target_deleted {
                    continue;
                }
                let range = item.byte_range[0]..item.byte_range[1];
                match follow_text(range, &item.quote, old_text, new_text) {
                    RemapOutcome::Active(next) => item.byte_range = [next.start, next.end],
                    RemapOutcome::TargetDeleted => item.target_deleted = true,
                }
            }
        }
        self.reconcile_against_text(path, new_text);
        // The next edit is compared with this text, not the one before it.
        self.snapshot_text(path, new_text);
    }

    fn reconcile_against_text(&mut self, path: &str, text: &str) {
        for item in self.items.iter_mut().filter(|item| item.path == path) {
            if item.target_deleted {
                continue;
            }
            let [start, end] = item.byte_range;
            if end > text.len() || start > end {
                item.target_deleted = true;
                continue;
            }
            if text.get(start..end) != Some(item.quote.as_str()) {
                item.target_deleted = true;
            }
        }
    }

    /// The batch for the note as saved on disk, or why it must not be sent.
    /// Every live anchor names its exact bytes in `disk`. The note may have
    /// changed since the anchors were placed (Read mode does not follow it), so
    /// a copy of the queue first moves from its own text to the saved one: the
    /// same quote at the old range can be another occurrence (#4263). An anchor
    /// that this change touched is found again only if its quote was and is in
    /// the note exactly once; nothing is guessed.
    pub fn checked_batch(&self, path: &str, disk: Option<&[u8]>) -> Result<BatchPacket, String> {
        if let Some(other) = self.items.iter().find(|item| item.path != path) {
            return Err(format!(
                "\"{}\" was queued in {}. Open that note to send it, or remove it",
                short(&other.quote),
                other.path
            ));
        }
        if self.items.iter().all(|item| item.target_deleted) {
            return Err("every queued text was deleted from the note".into());
        }
        let disk = disk.ok_or_else(|| format!("{path} is not saved on disk"))?;
        let source = std::str::from_utf8(disk).map_err(|_| format!("{path} is not UTF-8"))?;
        let mut placed = self.clone();
        placed.note_text_changed(path, source);
        let mut packet = placed.build_batch(path, &bytes_revision(disk));
        for (item, queued) in packet.items.iter_mut().zip(&self.items) {
            let [start, end] = item.byte_range;
            let exact = source.get(start..end) == Some(item.quote.as_str());
            if queued.target_deleted || (exact && !item.target_deleted) {
                continue;
            }
            let was_only = self
                .texts
                .get(path)
                .is_none_or(|text| only_occurrence(text, &item.quote).is_some());
            let Some(range) = only_occurrence(source, &item.quote).filter(|_| was_only) else {
                return Err(format!(
                    "\"{}\" no longer matches the saved note. Remove it and queue it again",
                    short(&item.quote)
                ));
            };
            item.byte_range = [range.start, range.end];
            item.target_deleted = false;
        }
        Ok(packet)
    }

    /// Forget what `packet` delivered. Items queued meanwhile stay.
    pub fn delivered(&mut self, packet: &BatchPacket) {
        self.items
            .retain(|item| !packet.items.iter().any(|sent| sent.anchor_id == item.id));
        self.forget_unused_texts();
    }

    pub fn build_batch(&self, path: &str, expected_revision: &str) -> BatchPacket {
        BatchPacket {
            schema: BATCH_SCHEMA.to_owned(),
            batch_id: Uuid::new_v4().to_string(),
            path: path.to_owned(),
            expected_revision: expected_revision.to_owned(),
            items: self
                .items
                .iter()
                .map(|item| BatchPacketItem {
                    anchor_id: item.id.clone(),
                    byte_range: item.byte_range,
                    quote: item.quote.clone(),
                    instruction: item.instruction.clone(),
                    target_deleted: item.target_deleted,
                })
                .collect(),
        }
    }
}

fn short(quote: &str) -> String {
    let line = quote.trim().lines().next().unwrap_or_default();
    match line.char_indices().nth(40) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

pub fn remap_byte_range(range: Range<usize>, replace: TextReplace) -> RemapOutcome {
    let (start, end) = (range.start, range.end);
    let ins_start = replace.start;
    let ins_old_end = replace.old_end;
    if end <= ins_start {
        return RemapOutcome::Active(range);
    }
    if start >= ins_old_end {
        let delta = (replace.new_end as isize) - (ins_old_end as isize);
        let new_start = (start as isize + delta) as usize;
        let new_end = (end as isize + delta) as usize;
        return RemapOutcome::Active(new_start..new_end);
    }
    if start >= ins_start && end <= ins_old_end {
        return RemapOutcome::TargetDeleted;
    }
    RemapOutcome::TargetDeleted
}

/// Where the `quote` at `range` of `old` is in `new`, or `TargetDeleted` when
/// its place cannot be told. The spans take the change for one edit. It can be
/// several, and then a repeat of the quote may stand where the target would
/// be. So a repeated quote moves only if at most one character was removed and
/// one typed, as in the editor, or if its whole lines are the same and
/// - no occurrence was touched, so none appeared, went or changed its place
///   among the others, or
/// - neither text has these lines twice.
fn follow_text(range: Range<usize>, quote: &str, old: &str, new: &str) -> RemapOutcome {
    let Some(spans) = replace_spans(old, new) else {
        return RemapOutcome::Active(range);
    };
    let RemapOutcome::Active(at) = follow_change(range.clone(), spans) else {
        return RemapOutcome::TargetDeleted;
    };
    let unique = || only_occurrence(old, quote).is_some() && only_occurrence(new, quote).is_some();
    let typed = |span: &TextReplace| {
        let one = |text: &str| text.chars().nth(1).is_none();
        one(&old[span.start..span.old_end]) && one(&new[span.start..span.new_end])
    };
    let untouched = |span: &TextReplace| {
        let outside =
            |text, end| occurrences(text, quote).all(|at| at.end <= span.start || end <= at.start);
        outside(old, span.old_end) && outside(new, span.new_end)
    };
    let certain = unique()
        || spans.iter().all(typed)
        || same_lines(old, &range, new, &at, spans.iter().all(untouched));
    match certain {
        true => RemapOutcome::Active(at),
        false => RemapOutcome::TargetDeleted,
    }
}

/// Whether the whole lines around `a_at` and `b_at` are the same text, with the
/// range at the same place in it. Unless `repeated` lines are fine, neither
/// text may have them twice.
fn same_lines(a: &str, a_at: &Range<usize>, b: &str, b_at: &Range<usize>, repeated: bool) -> bool {
    fn lines<'a>(text: &'a str, at: &Range<usize>) -> (Range<usize>, &'a str) {
        let start = text[..at.start].rfind('\n').map_or(0, |end| end + 1);
        let end = text[at.end..].find('\n').map_or(text.len(), |n| at.end + n);
        (start..end, &text[start..end])
    }
    let ((a_lines, block), (b_lines, other)) = (lines(a, a_at), lines(b, b_at));
    let once =
        |text: &str| only(occurrences(text, block).filter(|at| lines(text, at).0 == *at)).is_some();
    block == other
        && a_at.start - a_lines.start == b_at.start - b_lines.start
        && (repeated || (once(a) && once(b)))
}

/// Where `range` of the old text is after the change `spans` describe, or
/// `TargetDeleted` when it was touched or its place cannot be told.
fn follow_change(range: Range<usize>, [first, last]: [TextReplace; 2]) -> RemapOutcome {
    let inserted = first.start == first.old_end && last.start == last.old_end;
    match (
        remap_byte_range(range.clone(), first),
        remap_byte_range(range, last),
    ) {
        (RemapOutcome::Active(a), RemapOutcome::Active(b)) if a == b => RemapOutcome::Active(a),
        // Text typed at the edge of the target and equal to it there ("text"
        // to "textt") leaves the target whole. A removal may have taken it.
        (RemapOutcome::Active(at), RemapOutcome::TargetDeleted)
        | (RemapOutcome::TargetDeleted, RemapOutcome::Active(at))
            if inserted =>
        {
            RemapOutcome::Active(at)
        }
        _ => RemapOutcome::TargetDeleted,
    }
}

/// The one span that turns `old` into `new`, on whole characters of both: an
/// edit inside a character (é to ê) replaces that character. `None` only when
/// the texts are equal. Where repeats allow several, this is the last one.
pub fn single_replace_span(old: &str, new: &str) -> Option<TextReplace> {
    replace_spans(old, new).map(|[_, last]| last)
}

/// The first and the last single span that turn `old` into `new`. They differ
/// when the text around the change repeats: removing either line of "a\na\n"
/// gives the same note, and the texts alone do not say which one went.
fn replace_spans(old: &str, new: &str) -> Option<[TextReplace; 2]> {
    if old == new {
        return None;
    }
    let same = |(a, b): &(u8, u8)| a == b;
    let mut prefix = old.bytes().zip(new.bytes()).take_while(same).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let (old_back, new_back) = (old.bytes().rev(), new.bytes().rev());
    let whole_suffix = |mut suffix: usize| {
        while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix)
        {
            suffix -= 1;
        }
        suffix
    };
    let suffix = whole_suffix(old_back.zip(new_back).take_while(same).count());
    let shorter = old.len().min(new.len());
    let span = |prefix: usize, suffix: usize| TextReplace {
        start: prefix,
        old_end: old.len() - suffix,
        new_end: new.len() - suffix,
    };
    let mut first_prefix = prefix.min(shorter - suffix);
    while !old.is_char_boundary(first_prefix) || !new.is_char_boundary(first_prefix) {
        first_prefix -= 1;
    }
    Some([
        span(first_prefix, suffix),
        span(prefix, whole_suffix(suffix.min(shorter - prefix))),
    ])
}

pub fn locate_quote_range(text: &str, quote: &str) -> Option<Range<usize>> {
    if quote.is_empty() {
        return None;
    }
    let start = text.find(quote)?;
    Some(start..start + quote.len())
}

/// Every range of `quote` in `text`. Occurrences that overlap count too:
/// `aaa` is in `aaaa` twice.
fn occurrences<'a>(text: &'a str, quote: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || {
        let found = locate_quote_range(&text[from..], quote)?;
        let start = from + found.start;
        from = start + text[start..].chars().next()?.len_utf8();
        Some(start..start + quote.len())
    })
}

fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    items.next().filter(|_| items.next().is_none())
}

/// The range of `quote` when `text` has it exactly once.
fn only_occurrence(text: &str, quote: &str) -> Option<Range<usize>> {
    only(occurrences(text, quote))
}

/// The bytes of the note `source` selected in Read mode as `quote`, or `None`
/// when they cannot be told from a repeat; the first match is never assumed.
///
/// `shown` is the Markdown that Read mode renders: `source` without its
/// properties and with links, highlights and embeds rewritten. `selected` is
/// the selection's range in `shown`. It covers the rendered text, so markup
/// around a whole selected run is in `quote` but not in the range.
pub fn locate_read_selection(
    shown: &str,
    source: &str,
    selected: Option<Range<usize>>,
    quote: &str,
) -> Option<Range<usize>> {
    let body = without_frontmatter(source);
    let offset = source.len() - body.len();
    locate_in_body(shown, body, selected, quote).map(|at| offset + at.start..offset + at.end)
}

/// [`locate_read_selection`] in a `body` without properties, or a part of it.
fn locate_in_body(
    shown: &str,
    body: &str,
    selected: Option<Range<usize>>,
    quote: &str,
) -> Option<Range<usize>> {
    let at = match &selected {
        Some(selected) => only(
            occurrences(shown, quote)
                .filter(|at| at.start <= selected.start && selected.end <= at.end),
        )
        .or_else(|| {
            only_occurrence(shown, quote)
                .filter(|at| at.start < selected.end && selected.start < at.end)
        }),
        None => only_occurrence(shown, quote),
    };
    match at {
        Some(at) => shown_range_in_body(shown, body, at),
        // Select all copies the authored text, which `shown` need not contain.
        None if selected == Some(0..shown.len()) => only_occurrence(body, quote),
        None => None,
    }
}

/// The bytes of the note `source` selected as `quote` on its area or topic
/// page, or why they cannot be queued. `page` is the Markdown of that page,
/// `map` says where its blocks come from, `selected` is the range in `page`.
///
/// The place is looked for only in the blocks of the note that the selection
/// touches, so the same text elsewhere, generated or written, is never taken.
pub fn locate_page_selection(
    page: &str,
    map: &PageMap,
    source: &str,
    selected: Option<Range<usize>>,
    quote: &str,
) -> Result<Range<usize>, &'static str> {
    // Without a range only a quote that the page has once tells the blocks.
    let selected = selected
        .or_else(|| only_occurrence(page, quote))
        .ok_or(UNPLACED_SELECTION)?;
    let blocks = map.origins_in(&selected);
    let mut written = Vec::with_capacity(blocks.len());
    for (_, origin) in blocks {
        match origin {
            Origin::Authored { source } => written.push(source),
            Origin::Generated { .. } => return Err(GENERATED_SELECTION),
        }
    }
    let embedded = map.block_ranges().any(|block| {
        let fence = page[block.clone()].trim_start_matches('~');
        block.start < selected.end
            && selected.start < block.end
            && fence.len() < block.len()
            && fence.split_whitespace().next() == Some(EMBED_LANG)
    });
    if embedded {
        return Err(EMBEDDED_SELECTION);
    }
    let in_order = written.windows(2).all(|two| two[0].end <= two[1].start);
    let (Some((first, _)), Some((last, _)), true) = (blocks.first(), blocks.last(), in_order)
    else {
        return Err(UNPLACED_SELECTION);
    };
    let shown = first.start..last.end;
    let body = without_frontmatter(source);
    let from = written[0].start;
    let written = body
        .get(from..written[written.len() - 1].end)
        .ok_or(UNPLACED_SELECTION)?;
    let within = |at: usize| at.clamp(shown.start, shown.end) - shown.start;
    let selected = within(selected.start)..within(selected.end);
    let at = locate_in_body(&page[shown.clone()], written, Some(selected), quote)
        .ok_or(UNPLACED_SELECTION)?;
    let offset = source.len() - body.len() + from;
    Ok(offset + at.start..offset + at.end)
}

/// Where the text at `at` in the rendered `shown` is in `body`.
fn shown_range_in_body(shown: &str, body: &str, at: Range<usize>) -> Option<Range<usize>> {
    let quote = &shown[at.clone()];
    // Text before the first rewrite, or after the last one, keeps its distance
    // from that end of the note.
    let same = |(a, b): &(u8, u8)| a == b;
    let prefix = shown.bytes().zip(body.bytes()).take_while(same).count();
    let suffix = shown
        .bytes()
        .rev()
        .zip(body.bytes().rev())
        .take_while(same)
        .count();
    let from_start = (at.end <= prefix).then_some(at.start);
    let from_end = (shown.len() - at.start <= suffix).then(|| at.start + body.len() - shown.len());
    let start = match (from_start, from_end) {
        (Some(a), Some(b)) if a != b => return None,
        (Some(start), _) | (_, Some(start)) => start,
        // Between rewrites: the same occurrence by number, if a rewrite added
        // or removed none and the text beside it on the line agrees.
        (None, None) => {
            let in_body: Vec<_> = occurrences(body, quote).collect();
            let index = occurrences(shown, quote).position(|other| other == at)?;
            if in_body.len() != occurrences(shown, quote).count() {
                return None;
            }
            let found = in_body[index].clone();
            if in_body.len() > 1 && !same_line_context(shown, &at, body, &found) {
                return None;
            }
            found.start
        }
    };
    Some(start..start + quote.len())
}

fn same_line_context(a: &str, at_a: &Range<usize>, b: &str, at_b: &Range<usize>) -> bool {
    fn beside<'a>(text: &'a str, at: &Range<usize>) -> (&'a str, &'a str) {
        (
            text[..at.start].rsplit('\n').next().unwrap_or_default(),
            text[at.end..].split('\n').next().unwrap_or_default(),
        )
    }
    let (a, b) = (beside(a, at_a), beside(b, at_b));
    a == b || (a.0 == b.0 && !a.0.is_empty()) || (a.1 == b.1 && !a.1.is_empty())
}

pub fn apply_mock_batch(
    store: &AgentWriteStore,
    packet: &BatchPacket,
    response: &MockResponse,
) -> Result<Vec<ProposeEditResult>, String> {
    let current = store
        .read_exact_bytes_optional(&packet.path)
        .map_err(|err| err.message)?;
    let revision = current
        .as_deref()
        .map(bytes_revision)
        .ok_or_else(|| "note not found for mock batch".to_owned())?;
    if revision != packet.expected_revision {
        return Err(format!(
            "revision mismatch: packet {:?}, disk {revision:?}",
            packet.expected_revision
        ));
    }
    let mut results = Vec::new();
    for (index, item) in response.items.iter().enumerate() {
        let anchor = if item.anchor_id.is_empty() {
            packet
                .items
                .get(index)
                .ok_or_else(|| format!("mock response has more items than batch ({index})"))?
        } else {
            packet
                .items
                .iter()
                .find(|a| a.anchor_id == item.anchor_id)
                .ok_or_else(|| format!("unknown anchor_id {}", item.anchor_id))?
        };
        if anchor.target_deleted {
            return Err(format!(
                "anchor {} is target_deleted",
                if item.anchor_id.is_empty() {
                    index.to_string()
                } else {
                    item.anchor_id.clone()
                }
            ));
        }
        let [start, end] = anchor.byte_range;
        let request = ProposeEditRequest {
            path: packet.path.clone(),
            expected_revision: Some(packet.expected_revision.clone()),
            content_base64: None,
            edits: Some(vec![ByteRangeEdit {
                byte_range: [start, end],
                replacement: Some(item.replacement.clone()),
                replacement_base64: None,
            }]),
            rationale: if item.rationale.is_empty() {
                anchor.instruction.clone()
            } else {
                item.rationale.clone()
            },
            sources: vec![],
            operation_id: None,
        };
        let result = store.propose_edit(request).map_err(|err| err.message)?;
        if result.status != ProposalStatus::Pending {
            return Err(format!(
                "proposal for {:?} not pending: {:?}",
                item.anchor_id, result.status
            ));
        }
        results.push(result);
    }
    Ok(results)
}

pub fn load_mock_response(path: &std::path::Path) -> Result<MockResponse, String> {
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    serde_json::from_slice(&bytes).map_err(|err| err.to_string())
}

pub fn mock_response_path(state_dir: &std::path::Path) -> std::path::PathBuf {
    state_dir.join("agent-edit-queue/mock-response.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_unchanged_before_edit() {
        let replace = TextReplace {
            start: 10,
            old_end: 12,
            new_end: 13,
        };
        assert_eq!(remap_byte_range(0..5, replace), RemapOutcome::Active(0..5));
    }

    #[test]
    fn remap_shifts_after_edit() {
        let replace = TextReplace {
            start: 2,
            old_end: 2,
            new_end: 3,
        };
        assert_eq!(remap_byte_range(5..7, replace), RemapOutcome::Active(6..8));
    }

    #[test]
    fn remap_inside_deletion_marks_deleted() {
        let replace = TextReplace {
            start: 4,
            old_end: 10,
            new_end: 4,
        };
        assert_eq!(remap_byte_range(5..8, replace), RemapOutcome::TargetDeleted);
    }

    #[test]
    fn remap_exact_deleted_span() {
        let replace = TextReplace {
            start: 3,
            old_end: 8,
            new_end: 3,
        };
        assert_eq!(remap_byte_range(3..8, replace), RemapOutcome::TargetDeleted);
    }

    #[test]
    fn cap_rejects_eleventh_item() {
        let mut queue = DocumentQueue::default();
        for ix in 0..MAX_ITEMS {
            queue
                .push_anchor("n.md", ix..ix + 1, "x".into(), "do".into())
                .unwrap();
        }
        assert!(matches!(
            queue.push_anchor("n.md", 0..1, "y".into(), "z".into()),
            Err(QueueAddError::CapReached)
        ));
    }

    #[test]
    fn document_queue_remaps_on_insert_between_items() {
        let mut queue = DocumentQueue::default();
        queue
            .push_anchor("n.md", 0..1, "a".into(), "first".into())
            .unwrap();
        queue
            .push_anchor("n.md", 2..3, "c".into(), "third".into())
            .unwrap();
        queue.snapshot_text("n.md", "abc");
        assert!(queue.note_text_changed("n.md", "aXYc"));
        assert_eq!(queue.items[0].byte_range, [0, 1]);
        assert_eq!(queue.items[1].byte_range, [3, 4]);
        assert!(!queue.items[0].target_deleted);
        assert!(!queue.items[1].target_deleted);
    }

    #[test]
    fn target_deleted_preserved_when_quote_removed() {
        let mut queue = DocumentQueue::default();
        queue
            .push_anchor("n.md", 1..4, "bar".into(), "tweak".into())
            .unwrap();
        queue.snapshot_text("n.md", "xbarz");
        assert!(queue.note_text_changed("n.md", "xz"));
        assert!(queue.items[0].target_deleted);
        assert_eq!(queue.items[0].quote, "bar");
    }

    #[test]
    fn single_replace_span_detects_one_edit() {
        let edit = single_replace_span("hello world", "hello brave world").unwrap();
        assert_eq!(edit.start, 6);
        assert_eq!(edit.old_end, 6);
        assert_eq!(edit.new_end, 12);
    }

    fn queued(path: &str, quotes: &[(usize, &str)]) -> DocumentQueue {
        let mut queue = DocumentQueue::default();
        for (start, quote) in quotes {
            queue
                .push_anchor(
                    path,
                    *start..start + quote.len(),
                    (*quote).into(),
                    "change it".into(),
                )
                .unwrap();
        }
        queue
    }

    #[test]
    fn checked_batch_names_the_exact_saved_bytes() {
        let disk = "---\na: 1\n---\nпервый and second";
        let start = disk.find("second").unwrap();
        // The second anchor's range came from a rendered source without the
        // properties; its quote occurs once, so it moves to the saved bytes.
        let queue = queued("n.md", &[(start, "second"), (0, "первый")]);
        let packet = queue.checked_batch("n.md", Some(disk.as_bytes())).unwrap();
        assert_eq!(packet.schema, BATCH_SCHEMA);
        assert_eq!(packet.expected_revision, bytes_revision(disk.as_bytes()));
        assert_eq!(packet.items[0].byte_range, [start, start + 6]);
        for item in &packet.items {
            let [start, end] = item.byte_range;
            assert_eq!(&disk[start..end], item.quote);
        }
    }

    #[test]
    fn checked_batch_refuses_what_it_would_have_to_guess() {
        let queue = queued("a.md", &[(0, "one")]);
        let error = queue.checked_batch("b.md", Some(b"one")).unwrap_err();
        assert!(error.contains("queued in a.md"), "{error}");
        let error = queue.checked_batch("a.md", Some(b"- one one")).unwrap_err();
        assert!(error.contains("no longer matches"), "{error}");
        assert!(queue.checked_batch("a.md", Some(b"two")).is_err());
        assert!(queue.checked_batch("a.md", None).is_err());

        let mut queue = queue;
        queue.items[0].target_deleted = true;
        let error = queue.checked_batch("a.md", Some(b"one")).unwrap_err();
        assert!(error.contains("deleted"), "{error}");
    }

    #[test]
    fn editing_another_note_leaves_the_anchors_of_the_first_alone() {
        let a = "one two";
        let mut queue = queued("a.md", &[(4, "two")]);
        queue.snapshot_text("a.md", a);
        let before = queue.items.clone();

        // The pane shows b.md, which has nothing queued.
        assert!(!queue.note_text_changed("b.md", "x"));
        assert!(!queue.note_text_changed("b.md", ""));
        assert_eq!(queue.items, before);

        // b.md gets its own anchor, and an edit there moves only that one.
        queue
            .push_anchor("b.md", 0..3, "bee".into(), "buzz".into())
            .unwrap();
        queue.snapshot_text("b.md", "bee");
        assert!(queue.note_text_changed("b.md", "a bee"));
        assert_eq!(queue.items[0], before[0]);
        assert_eq!(queue.items[1].byte_range, [2, 5]);
        assert!(!queue.items[1].target_deleted);
        let bee = queue.items[1].id.clone();
        assert!(queue.remove(&bee));

        // Back in a.md: intact, sendable, and still following its own text.
        let packet = queue.checked_batch("a.md", Some(a.as_bytes())).unwrap();
        assert_eq!(packet.items[0].byte_range, [4, 7]);
        assert!(!queue.note_text_changed("a.md", a));
        assert!(queue.note_text_changed("a.md", "one, two"));
        assert_eq!(queue.items[0].byte_range, [5, 8]);
        assert!(!queue.items[0].target_deleted);
    }

    #[test]
    fn a_prompt_submitted_from_another_note_keeps_its_own_source() {
        let a = "red X red";
        // The prompt opens on the first "red" of a.md, the pane moves to b.md
        // and the prompt is submitted there.
        let mut pending = DocumentQueue::pending("a.md", a, 0..3, "red".into()).unwrap();
        assert!(!pending.note_text_changed("b.md", "bee"));
        let mut queue = DocumentQueue::default();
        queue.adopt(&pending, "make it blue").unwrap();
        assert_eq!(queue.items[0].instruction, "make it blue");
        assert_eq!(queue.items[0].byte_range, [0, 3]);

        // Back in a.md, the first edit removes the selected occurrence.
        assert!(queue.note_text_changed("a.md", "blue red"));
        assert!(queue.items[0].target_deleted);
        let error = queue.checked_batch("a.md", Some(b"blue red")).unwrap_err();
        assert!(error.contains("deleted"), "{error}");
    }

    #[test]
    fn a_selection_edited_away_while_its_prompt_is_open_is_deleted() {
        let mut pending = DocumentQueue::pending("a.md", "red X red", 0..3, "red".into()).unwrap();
        assert!(pending.note_text_changed("a.md", "blue red"));
        let mut queue = DocumentQueue::default();
        queue.adopt(&pending, "make it blue").unwrap();
        assert!(queue.items[0].target_deleted);
        assert!(queue.checked_batch("a.md", Some(b"blue red")).is_err());
    }

    #[test]
    fn an_edit_inside_a_unicode_character_still_moves_the_baseline() {
        let source = "red é tail";
        let mut pending = DocumentQueue::pending("a.md", source, 0..3, "red".into()).unwrap();
        // é and ê share their first byte; the span covers the whole character.
        let span = single_replace_span(source, "red ê tail").unwrap();
        assert_eq!((span.start, span.old_end, span.new_end), (4, 6, 6));
        assert!(pending.note_text_changed("a.md", "red ê tail"));
        assert!(pending.note_text_changed("a.md", "X red ê tail"));

        let mut queue = DocumentQueue::default();
        queue.adopt(&pending, "recolour").unwrap();
        assert_eq!(queue.items[0].byte_range, [2, 5]);
        assert!(!queue.items[0].target_deleted);
        let packet = queue
            .checked_batch("a.md", Some("X red ê tail".as_bytes()))
            .unwrap();
        assert_eq!(packet.items[0].byte_range, [2, 5]);
        assert!(!packet.items[0].target_deleted);
    }

    #[test]
    fn an_edit_inside_a_unicode_character_shifts_the_text_after_it() {
        // é/ê share their first byte, é/© their last, 😀/😁 their first three.
        for (old, new) in [
            ("é red", "êx red"),
            ("é red", "x© red"),
            ("😀 red é", "😁😁 red é"),
            ("é red", "e red"),
        ] {
            let mut queue = DocumentQueue::default();
            let start = old.find("red").unwrap();
            let pending =
                DocumentQueue::pending("a.md", old, start..start + 3, "red".into()).unwrap();
            queue.adopt(&pending, "recolour").unwrap();
            assert!(queue.note_text_changed("a.md", new));
            let start = new.find("red").unwrap();
            assert!(!queue.items[0].target_deleted, "{old} -> {new}");
            assert_eq!(queue.items[0].byte_range, [start, start + 3]);
        }
    }

    /// Selects occurrence `index` of `word` in `shown`.
    fn read(shown: &str, source: &str, word: &str, index: usize, quote: &str) -> Option<usize> {
        let selected = occurrences(shown, word).nth(index).unwrap();
        let range = locate_read_selection(shown, source, Some(selected), quote)?;
        assert_eq!(&source[range.clone()], quote);
        Some(range.start)
    }

    #[test]
    fn a_later_repeat_selected_in_read_mode_is_the_one_queued() {
        let shown = "red é red\n\nred";
        for (index, start) in [0, 7, 12].into_iter().enumerate() {
            assert_eq!(read(shown, shown, "red", index, "red"), Some(start));
        }
        // Properties are not rendered; the anchor names the saved bytes, and
        // Send accepts them although the quote repeats.
        let source = format!("---\ntag: red\n---\n{shown}");
        let start = read(shown, &source, "red", 1, "red").unwrap();
        assert_eq!(start, source.len() - shown.len() + 7);
        let queue = queued("n.md", &[(start, "red")]);
        let packet = queue
            .checked_batch("n.md", Some(source.as_bytes()))
            .unwrap();
        assert_eq!(packet.items[0].byte_range, [start, start + 3]);
        // The selected range has no markup of its own, the quote does.
        let bold = "**red** and **red**";
        assert_eq!(read(bold, bold, "red", 1, "**red**"), Some(12));
    }

    #[test]
    fn repeats_around_rewritten_markdown_keep_their_place() {
        let source = "red [[A]] red [[B]] red";
        let shown = "red [A](okilum://A) red [B](okilum://B) red";
        assert_eq!(read(shown, source, "red", 0, "red"), Some(0));
        assert_eq!(read(shown, source, "red", 2, "red"), Some(20));
        // Both sides of the line are rewritten: nothing confirms the place.
        assert_eq!(read(shown, source, "red", 1, "red"), None);
        let source = "[[A]]\n\n- red one\n- red two\n\n[[B]]";
        let shown = "[A](okilum://A)\n\n- red one\n- red two\n\n[B](okilum://B)";
        assert_eq!(
            read(shown, source, "red", 1, "red"),
            source.rfind("red"),
            "a repeat between two rewrites"
        );
    }

    #[test]
    fn a_read_selection_that_could_be_another_repeat_is_refused() {
        // The view gives no range: only a unique quote has a place.
        assert_eq!(
            locate_read_selection("red red", "red red", None, "red"),
            None
        );
        assert_eq!(
            locate_read_selection("a red", "a red", None, "red"),
            Some(2..5)
        );
        // The quote is somewhere else than the selection.
        assert_eq!(read("`a b` `a`", "`a b` `a`", "a", 0, "`a`"), None);
        // The selected text comes from an embed, not from this note.
        let shown = "red\n\nred\n\nred";
        let source = "red\n\n![[E]]\n\nred";
        assert_eq!(read(shown, source, "red", 0, "red"), Some(0));
        assert_eq!(read(shown, source, "red", 1, "red"), None);
        assert_eq!(read(shown, source, "red", 2, "red"), source.rfind("red"));
        // An embed that looks like its neighbours fits two places.
        assert_eq!(read("red\nred\nred", "red\nred", "red", 1, "red"), None);
        assert_eq!(locate_read_selection("red", "red", Some(0..3), ""), None);
    }

    #[test]
    fn select_all_in_read_mode_names_the_authored_text() {
        let (shown, body) = ("[A](okilum://A) red", "[[A]] red");
        let source = format!("---\na: 1\n---\n{body}");
        let range = locate_read_selection(shown, &source, Some(0..shown.len()), body).unwrap();
        assert_eq!(&source[range], body);
    }

    /// Markdown of a page, its map, and the note body it is made of: `None`
    /// marks a generated block, `Some` the text that the note has for it.
    fn page_of(blocks: &[(&str, Option<&str>)]) -> (String, PageMap, String) {
        use crate::records::origin::{Part, Section};
        let (mut page, mut body, mut origins) = (String::new(), String::new(), Vec::new());
        for (index, (shown, written)) in blocks.iter().enumerate() {
            let origin = match written {
                Some(written) => {
                    body.push_str(written);
                    Origin::Authored {
                        source: body.len() - written.len()..body.len(),
                    }
                }
                None => Origin::Generated {
                    section: Section::AllNotes,
                    part: Part::Block(index),
                },
            };
            page.push_str(shown);
            origins.push((page.len() - shown.len()..page.len(), origin));
            page.push_str("\n\n");
            body.push_str(if written.is_some() { "\n\n" } else { "" });
        }
        let map = PageMap::new(&page, origins);
        (page, map, body)
    }

    #[test]
    fn a_page_selection_is_placed_in_its_own_block_of_the_note() {
        let (page, map, body) = page_of(&[
            ("red", None),
            ("one red", Some("one red")),
            ("see [A](okilum://A)", Some("see [[A]]")),
            ("---", Some("---")),
            ("red and red", Some("red and red")),
            ("~~~~embed A\nred\n~~~~", Some("![[A]]")),
            ("red", None),
        ]);
        let source = format!("---\ntag: red\n---\n{body}");
        let select = |nth: usize| {
            let at = occurrences(&page, "red").nth(nth);
            locate_page_selection(&page, &map, &source, at, "red")
        };
        let red = |nth: usize| occurrences(&source, "red").nth(nth).ok_or("");
        assert_eq!(select(0), Err(GENERATED_SELECTION));
        assert_eq!(select(1), red(1));
        assert_eq!(select(2), red(2));
        assert_eq!(select(3), red(3));
        assert_eq!(select(4), Err(EMBEDDED_SELECTION));
        assert_eq!(select(5), Err(GENERATED_SELECTION));
        let all = Some(0..page.len());
        let all = locate_page_selection(&page, &map, &source, all, &body);
        assert_eq!(all, Err(GENERATED_SELECTION));
        // Without a range only a quote that is there once has a place.
        let quote = |quote| locate_page_selection(&page, &map, &source, None, quote);
        assert_eq!(quote("red"), Err(UNPLACED_SELECTION));
        assert_eq!(
            quote("one"),
            Ok(source.find("one").map(|at| at..at + 3).unwrap())
        );
    }

    #[test]
    fn a_page_in_another_order_than_the_note_has_no_place_across_blocks() {
        let page = "b\n\na\n";
        let at = |range: Range<usize>, source| (range, Origin::Authored { source });
        let map = PageMap::new(page, vec![at(0..1, 3..4), at(3..4, 0..1)]);
        let locate = |range, quote| locate_page_selection(page, &map, "a\n\nb\n", range, quote);
        assert_eq!(locate(Some(0..4), "b\n\na"), Err(UNPLACED_SELECTION));
        assert_eq!(locate(Some(0..1), "b"), Ok(3..4));
        // The note changed under the page.
        assert_eq!(
            locate_page_selection(page, &map, "a", Some(0..1), "b"),
            Err(UNPLACED_SELECTION)
        );
    }

    #[test]
    fn adopting_a_selection_moves_the_queued_anchors_to_its_source() {
        let mut queue = DocumentQueue::default();
        let first = DocumentQueue::pending("a.md", "one two", 4..7, "two".into()).unwrap();
        queue.adopt(&first, "first").unwrap();
        let second = DocumentQueue::pending("a.md", "zero one two", 5..8, "one".into()).unwrap();
        queue.adopt(&second, "second").unwrap();
        assert_eq!(queue.items[0].byte_range, [9, 12]);
        assert!(queue.note_text_changed("a.md", "one two"));
        assert_eq!(queue.items[0].byte_range, [4, 7]);
        assert_eq!(queue.items[1].byte_range, [0, 3]);
        assert!(queue.items.iter().all(|item| !item.target_deleted));
    }

    #[test]
    fn overlapping_occurrences_of_a_quote_are_ambiguous() {
        let queue = queued("n.md", &[(9, "aaa")]);
        let error = queue.checked_batch("n.md", Some(b"aaaa")).unwrap_err();
        assert!(error.contains("no longer matches"), "{error}");
        let queue = queued("n.md", &[(90, "ыы")]);
        assert!(queue.checked_batch("n.md", Some("ыыы".as_bytes())).is_err());
        let packet = queue
            .checked_batch("n.md", Some("- ыы".as_bytes()))
            .unwrap();
        assert_eq!(packet.items[0].byte_range, [2, 6]);
    }

    /// Queues `word` on its line `line` of `source`, as Read mode does.
    fn queued_on_line(source: &str, line: &str, word: &str) -> DocumentQueue {
        let line_at = source.find(line).unwrap();
        let start = line_at + line.find(word).unwrap();
        let range = start..start + word.len();
        let pending = DocumentQueue::pending("n.md", source, range, word.into()).unwrap();
        let mut queue = DocumentQueue::default();
        queue.adopt(&pending, "do it").unwrap();
        queue
    }

    /// The line of `disk` that the batch targets, or the refusal.
    fn target_line<'a>(queue: &DocumentQueue, disk: &'a str) -> Result<&'a str, String> {
        let packet = queue.checked_batch("n.md", Some(disk.as_bytes()))?;
        assert_eq!(packet.expected_revision, bytes_revision(disk.as_bytes()));
        let item = &packet.items[0];
        assert!(!item.target_deleted);
        let [start, end] = item.byte_range;
        assert_eq!(&disk[start..end], item.quote);
        let from = disk[..start].rfind('\n').map_or(0, |at| at + 1);
        Ok(disk[from..].lines().next().unwrap())
    }

    #[test]
    fn an_outside_change_never_moves_the_batch_to_another_repeat() {
        for (source, lines, word) in [
            (
                "TODO one\nTODO two\nTODO six\nTODO ten\n",
                ["TODO one", "TODO two", "TODO six", "TODO ten"],
                "TODO",
            ),
            (
                "ДЕЛО раз\r\nДЕЛО два\r\nДЕЛО шесть 😀\r\nДЕЛО семь é\r\n",
                ["ДЕЛО раз", "ДЕЛО два", "ДЕЛО шесть 😀", "ДЕЛО семь é"],
                "ДЕЛО",
            ),
        ] {
            let newline = if source.contains('\r') { "\r\n" } else { "\n" };
            // The issue's case is certain, so it is sent.
            let queue = queued_on_line(source, lines[2], word);
            let disk = source.replace(&format!("{}{newline}", lines[0]), "");
            assert_eq!(target_line(&queue, &disk), Ok(lines[2]));
            for wanted in lines {
                let queue = queued_on_line(source, wanted, word);
                let before = queue.clone();
                assert_eq!(target_line(&queue, source).unwrap(), wanted, "control");
                for removed in lines {
                    let disk = source.replace(&format!("{removed}{newline}"), "");
                    let found = target_line(&queue, &disk);
                    assert!(
                        found.is_err() || found == Ok(wanted),
                        "{wanted} without {removed}: {found:?}"
                    );
                }
                let disk = format!("{word} new{newline}{source}");
                let found = target_line(&queue, &disk);
                assert!(found.is_err() || found == Ok(wanted), "{found:?}");
                assert_eq!(queue, before, "checking a batch moves no anchor");
            }
        }
    }

    #[test]
    fn a_removed_line_never_hands_its_edit_to_the_next_one() {
        // Either line could be the removed one: the texts look the same.
        let queue = queued_on_line("TODO one\nTODO two", "TODO one", "TODO");
        let error = target_line(&queue, "TODO two").unwrap_err();
        assert!(error.contains("no longer matches"), "{error}");
        // One occurrence is left, but there were two.
        let queue = queued_on_line("x TODO one\ny TODO two", "x TODO one", "TODO");
        assert!(target_line(&queue, "y TODO two").is_err());
        // Changes on both sides leave a repeat without a certain place.
        let queue = queued_on_line("a\nTODO\nb\nTODO\nc", "TODO", "TODO");
        assert!(target_line(&queue, "A\nTODO\nb\nTODO\nC").is_err());
        // A quote that was and is unique has one, whatever else changed.
        let queue = queued_on_line("a\nBETA\nc", "BETA", "BETA");
        assert_eq!(target_line(&queue, "A\nx\nBETA\nC"), Ok("BETA"));
    }

    #[test]
    fn two_outside_edits_never_move_an_edit_to_a_repeat() {
        for (source, line, word, disk) in [
            (
                "TODO one\nTODO two\n",
                "TODO two",
                "TODO",
                "X TODO one\nTODO two\nOTHER TODO two\n",
            ),
            (
                "ДЕЛО é\r\nДЕЛО 😀\r\n",
                "ДЕЛО 😀",
                "ДЕЛО",
                "Ж ДЕЛО é\r\nДЕЛО 😀\r\nДРУГОЕ ДЕЛО 😀\r\n",
            ),
            // The target went, and a change made its neighbour end like it.
            ("a TODO x\nb TODO x\n", "b TODO x", "TODO", "c TODO x\n"),
            // The target's line went and the next one changed, or the
            // target's own line changed.
            (
                "X TODO a\nX TODO aa\nX TODO b\n",
                "X TODO aa",
                "TODO",
                "X TODO a\nX TODO b\nb\nTODO b\n",
            ),
            // One insertion above, or one word above and two lines below.
            (
                "TODO a\nTODO b\n",
                "TODO b",
                "TODO",
                "X TODO a\nTODO b\nTODO a\nTODO b\n",
            ),
        ] {
            let queue = queued_on_line(source, line, word);
            let error = target_line(&queue, disk).unwrap_err();
            assert!(error.contains("queue it again"), "{error}");
            // Nor when the queue follows the note first, as it does when
            // another selection is queued before Send.
            let mut queue = queue;
            queue.note_text_changed("n.md", disk);
            assert!(queue.items[0].target_deleted, "{disk}");
        }
    }

    #[test]
    fn one_outside_edit_elsewhere_keeps_a_repeated_target() {
        // Lines that are all alike, and an edit that has none of them.
        let queue = queued_on_line("- TODO\n- TODO\nend\n", "- TODO", "TODO");
        let disk = "- TODO\n- TODO\nthe end\n";
        let packet = queue.checked_batch("n.md", Some(disk.as_bytes())).unwrap();
        assert_eq!(packet.items[0].byte_range, [2, 6]);
        // A new line with the same word: the target's own line tells it.
        let queue = queued_on_line("TODO one\nTODO two\n", "TODO two", "TODO");
        assert_eq!(
            target_line(&queue, "TODO new\nTODO one\nTODO two\n"),
            Ok("TODO two")
        );
        // The same word typed letter by letter below two equal lines.
        let mut queue = queued_on_line("- TODO\n- TODO\n", "- TODO", "TODO");
        for end in 1..=4 {
            let text = format!("- TODO\n- TODO\n{}", &"TODO"[..end]);
            assert!(queue.note_text_changed("n.md", &text));
            assert_eq!(queue.items[0].byte_range, [2, 6]);
            assert!(!queue.items[0].target_deleted, "{text}");
        }
    }

    #[test]
    fn random_outside_edits_target_the_same_line_or_nothing() {
        let mut seed = 0x4280_u64;
        let mut below = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as usize % limit
        };
        let pool = ["TODO a", "TODO b", "X TODO a", "X TODO b", "b", "é TODO b"];
        let mut sent = 0;
        for _ in 0..20_000 {
            let before: Vec<&str> = (0..1 + below(4)).map(|_| pool[below(6)]).collect();
            let target = below(before.len());
            if !before[target].contains("TODO") {
                continue;
            }
            let mut after = before.clone();
            for _ in 0..1 + below(3) {
                let at = below(after.len() + 1);
                match below(3) {
                    0 => after.insert(at, pool[below(6)]),
                    _ if at == after.len() => {}
                    1 => after[at] = pool[below(6)],
                    _ => drop(after.remove(at)),
                }
            }
            let start: usize = before[..target].iter().map(|line| line.len() + 1).sum();
            let start = start + before[target].find("TODO").unwrap();
            let (source, disk) = (before.join("\n"), after.join("\n"));
            let range = start..start + 4;
            let pending = DocumentQueue::pending("n.md", &source, range, "TODO".into()).unwrap();
            let mut queue = DocumentQueue::default();
            queue.adopt(&pending, "do it").unwrap();
            let Ok(line) = target_line(&queue, &disk) else {
                continue;
            };
            let count = |text: &str| text.matches("TODO").count();
            // A change of one character is taken for one edit.
            let one_edit = single_replace_span(&source, &disk).is_none_or(|span| {
                span.old_end <= span.start + 2 && span.new_end <= span.start + 2
            });
            if (count(&source), count(&disk)) != (1, 1) && !one_edit {
                sent += 1;
                assert_eq!(line, before[target], "{source:?} -> {disk:?}");
            }
        }
        assert!(sent > 1_000, "{sent}");
    }

    #[test]
    fn text_typed_at_the_edge_of_a_target_keeps_it() {
        let mut queue = queued_on_line("a text b", "a text b", "text");
        assert!(queue.note_text_changed("n.md", "a textt b"));
        assert!(!queue.items[0].target_deleted);
        assert_eq!(queue.items[0].byte_range, [2, 6]);
        assert!(queue.note_text_changed("n.md", "a  textt b"));
        assert_eq!(queue.items[0].byte_range, [3, 7]);
        assert!(!queue.items[0].target_deleted);
    }

    #[test]
    fn delivered_keeps_items_queued_while_the_batch_was_sent() {
        let mut queue = queued("n.md", &[(0, "one")]);
        let packet = queue.checked_batch("n.md", Some(b"one two")).unwrap();
        queue
            .push_anchor("n.md", 4..7, "two".into(), "later".into())
            .unwrap();
        queue.delivered(&packet);
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].quote, "two");
    }

    #[test]
    fn mock_batch_still_stores_one_proposal_per_item() {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::write(vault.join("n.md"), "one two").unwrap();
        let store = AgentWriteStore::open(&vault, Some(&temp.path().join("state"))).unwrap();
        let packet = queued("n.md", &[(0, "one"), (4, "two")])
            .checked_batch("n.md", Some(b"one two"))
            .unwrap();
        let response: MockResponse =
            serde_json::from_str(r#"{"items":[{"replacement":"1"},{"replacement":"2"}]}"#).unwrap();
        let results = apply_mock_batch(&store, &packet, &response).unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.status == ProposalStatus::Pending));
        assert_eq!(std::fs::read(vault.join("n.md")).unwrap(), b"one two");
    }
}
