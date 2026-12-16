//! In-app agent edit queue: anchored selections, batch packet, mock/T3 dispatch (#3970).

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
    pub byte_range: [usize; 2],
    pub quote: String,
    pub instruction: String,
    #[serde(default)]
    pub target_deleted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentQueue {
    pub items: Vec<AgentEditAnchor>,
    /// Source text used for the last remap (edit mode).
    last_text: String,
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
    pub fn last_text(&self) -> &str {
        &self.last_text
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.last_text.clear();
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.id != id);
        self.items.len() < before
    }

    pub fn push_anchor(
        &mut self,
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
            byte_range: [byte_range.start, byte_range.end],
            quote,
            instruction,
            target_deleted: false,
        };
        self.items.push(anchor.clone());
        Ok(anchor)
    }

    pub fn snapshot_text(&mut self, text: &str) {
        self.last_text = text.to_owned();
    }

    pub fn remap_for_text_change(&mut self, old_text: &str, new_text: &str) {
        let Some(replace) = single_replace_span(old_text, new_text) else {
            self.reconcile_against_text(new_text);
            return;
        };
        for item in &mut self.items {
            if item.target_deleted {
                continue;
            }
            let range = item.byte_range[0]..item.byte_range[1];
            match remap_byte_range(range, replace) {
                RemapOutcome::Active(next) => item.byte_range = [next.start, next.end],
                RemapOutcome::TargetDeleted => item.target_deleted = true,
            }
        }
        self.reconcile_against_text(new_text);
        self.last_text = new_text.to_owned();
    }

    fn reconcile_against_text(&mut self, text: &str) {
        for item in &mut self.items {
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

pub fn write_batch_outbox(state_dir: &std::path::Path, packet: &BatchPacket) -> Result<(), String> {
    let dir = state_dir.join("agent-edit-queue/outbox");
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    let path = dir.join(format!("{}.json", packet.batch_id));
    let json = serde_json::to_vec_pretty(packet).map_err(|err| err.to_string())?;
    std::fs::write(path, json).map_err(|err| err.to_string())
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
                .push_anchor(ix..ix + 1, "x".into(), "do".into())
                .unwrap();
        }
        assert!(matches!(
            queue.push_anchor(0..1, "y".into(), "z".into()),
            Err(QueueAddError::CapReached)
        ));
    }

    #[test]
    fn document_queue_remaps_on_insert_between_items() {
        let mut queue = DocumentQueue::default();
        queue.push_anchor(0..1, "a".into(), "first".into()).unwrap();
        queue.push_anchor(2..3, "c".into(), "third".into()).unwrap();
        queue.snapshot_text("abc");
        queue.remap_for_text_change("abc", "aXYc");
        assert_eq!(queue.items[0].byte_range, [0, 1]);
        assert_eq!(queue.items[1].byte_range, [3, 4]);
        assert!(!queue.items[0].target_deleted);
        assert!(!queue.items[1].target_deleted);
    }

    #[test]
    fn target_deleted_preserved_when_quote_removed() {
        let mut queue = DocumentQueue::default();
        queue
            .push_anchor(1..4, "bar".into(), "tweak".into())
            .unwrap();
        queue.snapshot_text("xbarz");
        queue.remap_for_text_change("xbarz", "xz");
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
}
