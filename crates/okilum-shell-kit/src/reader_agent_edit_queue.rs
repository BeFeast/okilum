//! Per-pane queue for agent edits. Anchors and packet validation use the core
//! document queue, which keeps both the panel rows and the batch in queue order.

use std::ops::Range;

use okilum_core::agent_edit_queue::{AgentEditAnchor, BatchPacket, DocumentQueue, QueueAddError};

#[derive(Debug, Default)]
pub struct AgentEditQueue {
    document: DocumentQueue,
    sending: bool,
}

impl AgentEditQueue {
    pub fn document(&self) -> &DocumentQueue {
        &self.document
    }

    pub fn items(&self) -> &[AgentEditAnchor] {
        &self.document.items
    }

    pub fn push(
        &mut self,
        path: &str,
        source: &str,
        range: Range<usize>,
        quote: String,
        instruction: String,
    ) -> Result<(), QueueAddError> {
        self.document.push_anchor(path, range, quote, instruction)?;
        self.document.snapshot_text(path, source);
        Ok(())
    }

    pub fn adopt(
        &mut self,
        pending: &mut DocumentQueue,
        path: &str,
        source: &str,
        instruction: &str,
    ) -> Result<(), QueueAddError> {
        // Only changes to the pending selection's own note move its anchor.
        pending.note_text_changed(path, source);
        self.document.adopt(pending, instruction)
    }

    pub fn note_text_changed(&mut self, path: &str, source: &str) -> bool {
        self.document.note_text_changed(path, source)
    }

    pub fn remove(&mut self, id: &str) {
        self.document.remove(id);
    }

    pub fn clear(&mut self) {
        self.document.clear();
    }

    pub fn can_send(&self) -> bool {
        !self.sending && !self.items().is_empty()
    }

    pub fn checked_batch(&self, path: &str, disk: Option<&[u8]>) -> Result<BatchPacket, String> {
        self.document.checked_batch(path, disk)
    }

    pub fn begin_send(&mut self) {
        self.sending = true;
    }

    /// A successful dispatch removes the matching anchors. On failure the
    /// current queue is kept for retry.
    pub fn finish_send(&mut self, delivered: Option<&BatchPacket>) {
        self.sending = false;
        if let Some(packet) = delivered {
            self.document.delivered(packet);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATH: &str = "note.md";
    const SOURCE: &str = "first second third";

    fn push(queue: &mut AgentEditQueue, range: Range<usize>, quote: &str) {
        queue
            .push(PATH, SOURCE, range, quote.into(), "Revise".into())
            .unwrap();
    }

    #[test]
    fn batch_uses_queue_order_and_delivery_keeps_new_items_in_order() {
        let mut queue = AgentEditQueue::default();
        push(&mut queue, 6..12, "second");
        push(&mut queue, 0..5, "first");
        let packet = queue.checked_batch(PATH, Some(SOURCE.as_bytes())).unwrap();
        assert_eq!(
            packet
                .items
                .iter()
                .map(|item| item.quote.as_str())
                .collect::<Vec<_>>(),
            ["second", "first"]
        );
        queue.begin_send();
        push(&mut queue, 13..18, "third");
        let removed = queue.items()[0].id.clone();
        queue.remove(&removed);
        push(&mut queue, 6..12, "second");
        assert!(!queue.can_send());

        queue.finish_send(Some(&packet));
        assert_eq!(
            queue
                .items()
                .iter()
                .map(|item| item.quote.as_str())
                .collect::<Vec<_>>(),
            ["third", "second"]
        );
        assert!(queue.can_send());
    }

    #[test]
    fn failure_allows_retry_and_clearing_does_not_end_an_active_send() {
        let mut queue = AgentEditQueue::default();
        assert!(!queue.can_send());
        push(&mut queue, 0..5, "first");
        queue.begin_send();
        queue.finish_send(None);
        assert!(queue.can_send());
        assert_eq!(queue.items()[0].quote, "first");

        let packet = queue.checked_batch(PATH, Some(SOURCE.as_bytes())).unwrap();
        queue.begin_send();
        queue.clear();
        push(&mut queue, 0..5, "first");
        assert!(!queue.can_send());
        queue.finish_send(Some(&packet));
        assert!(queue.can_send());

        let last = queue.items()[0].id.clone();
        queue.remove(&last);
        assert!(!queue.can_send());
    }

    #[test]
    fn pending_selection_follows_its_note_until_adopted() {
        let mut queue = AgentEditQueue::default();
        let changed = "zero first second third";
        let mut pending = DocumentQueue::pending(PATH, SOURCE, 0..5, "first".into()).unwrap();
        queue.adopt(&mut pending, PATH, changed, "Revise").unwrap();
        let mut pending = DocumentQueue::pending(PATH, changed, 11..17, "second".into()).unwrap();
        queue
            .adopt(&mut pending, "other.md", "other note", "Shorten")
            .unwrap();

        let [first, second] = queue.items() else {
            panic!("expected two queued edits");
        };
        assert_eq!(first.byte_range, [5, 10]);
        assert_eq!(second.path, PATH);
        assert_eq!(second.byte_range, [11, 17]);
        assert_eq!(second.instruction, "Shorten");
    }
}
