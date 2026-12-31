//! Save chrome follows the editor without invalidating the Reader per key.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
struct StatusState {
    dirty: bool,
    store_dirty: bool,
    conflict: bool,
    save_failed: bool,
    saving: bool,
    saved_at: Option<time::OffsetDateTime>,
    file_preview: bool,
}

pub(super) struct SaveStatus {
    reader: WeakEntity<Reader>,
    state: Option<StatusState>,
    _subscriptions: [Subscription; 2],
}
impl SaveStatus {
    pub(super) fn new(
        reader: Entity<Reader>,
        input: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            reader: reader.downgrade(),
            state: None,
            _subscriptions: [
                cx.observe(input, |this, _, cx| this.synchronize(cx)),
                cx.observe(&reader, |this, _, cx| this.synchronize(cx)),
            ],
        }
    }

    fn read_state(reader: &Entity<Reader>, cx: &App) -> Option<StatusState> {
        let reader = reader.read(cx);
        let editing = reader.pane.editing.as_ref()?;
        let status = reader.source_presentation_status(cx)?;
        Some(StatusState {
            dirty: status.dirty,
            store_dirty: status.store_dirty,
            conflict: editing.conflict_detected,
            save_failed: editing.save_failed,
            saving: editing.save_pending || editing.autosaving.is_some(),
            saved_at: editing.saved_at,
            file_preview: reader.pane.file_preview.is_some(),
        })
    }

    fn synchronize(&mut self, cx: &mut Context<Self>) {
        let next = self
            .reader
            .upgrade()
            .and_then(|reader| Self::read_state(&reader, cx));
        if self.state != next {
            self.state = next;
            cx.notify();
        }
    }
}
impl Render for SaveStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.reader
            .upgrade()
            .map(|reader| {
                self.state = Self::read_state(&reader, cx);
                reader.read(cx).save_status_element(cx)
            })
            .unwrap_or_else(|| div().into_any_element())
    }
}
