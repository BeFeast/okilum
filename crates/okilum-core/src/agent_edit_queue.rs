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

pub const BATCH_SCHEMA: &str = "okilum-agent-edit-batch/v1";
pub const MAX_ITEMS: usize = 10;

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
        let Some(replace) = single_replace_span(old_text, new_text) else {
            self.reconcile_against_text(path, new_text);
            // The next edit is compared with this text, not the one before it.
            self.snapshot_text(path, new_text);
            return;
        };
        for item in self.items.iter_mut().filter(|item| item.path == path) {
            if item.target_deleted {
                continue;
            }
            let range = item.byte_range[0]..item.byte_range[1];
            match remap_byte_range(range, replace) {
                RemapOutcome::Active(next) => item.byte_range = [next.start, next.end],
                RemapOutcome::TargetDeleted => item.target_deleted = true,
            }
        }
        self.reconcile_against_text(path, new_text);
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
    /// Every live anchor names its exact bytes in `disk`. A range that no
    /// longer matches (Read mode renders its own source) moves only to a
    /// single occurrence of its quote; nothing is guessed.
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
        let mut packet = self.build_batch(path, &bytes_revision(disk));
        for item in packet.items.iter_mut().filter(|item| !item.target_deleted) {
            let [start, end] = item.byte_range;
            if source.get(start..end) == Some(item.quote.as_str()) {
                continue;
            }
            let Some(range) = only_occurrence(source, &item.quote) else {
                return Err(format!(
                    "\"{}\" no longer matches the saved note. Remove it and queue it again",
                    short(&item.quote)
                ));
            };
            item.byte_range = [range.start, range.end];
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

pub fn single_replace_span(old: &str, new: &str) -> Option<TextReplace> {
    if old == new {
        return None;
    }
    let mut prefix = 0usize;
    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();
    while prefix < old_bytes.len()
        && prefix < new_bytes.len()
        && old_bytes[prefix] == new_bytes[prefix]
    {
        prefix += 1;
    }
    if !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        return None;
    }
    let mut old_suffix = 0usize;
    let mut new_suffix = 0usize;
    while old_suffix < old_bytes.len() - prefix
        && new_suffix < new_bytes.len() - prefix
        && old_bytes[old_bytes.len() - 1 - old_suffix]
            == new_bytes[new_bytes.len() - 1 - new_suffix]
    {
        old_suffix += 1;
        new_suffix += 1;
    }
    let old_end = old_bytes.len() - old_suffix;
    let new_end = new_bytes.len() - new_suffix;
    if !old.is_char_boundary(old_end) || !new.is_char_boundary(new_end) {
        return None;
    }
    Some(TextReplace {
        start: prefix,
        old_end,
        new_end,
    })
}

pub fn locate_quote_range(text: &str, quote: &str) -> Option<Range<usize>> {
    if quote.is_empty() {
        return None;
    }
    let start = text.find(quote)?;
    Some(start..start + quote.len())
}

/// The range of `quote` when `text` has it exactly once. Occurrences that
/// overlap count too: `aaa` is in `aaaa` twice, so it has no single place.
fn only_occurrence(text: &str, quote: &str) -> Option<Range<usize>> {
    let first = locate_quote_range(text, quote)?;
    let next = first.start + text[first.start..].chars().next()?.len_utf8();
    match text[next..].contains(quote) {
        true => None,
        false => Some(first),
    }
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
        // é and ê share their first byte, so there is no single replace span.
        assert_eq!(single_replace_span(source, "red ê tail"), None);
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
