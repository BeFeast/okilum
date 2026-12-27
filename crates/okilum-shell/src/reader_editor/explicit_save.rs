//! Save asked for by the person (#4430). It writes on the autosave worker, so
//! a slow disk never stops the window, and it always ends in a write, a check
//! of the file, or a notice.
use super::*;

/// How long a Save may take before the window says what it waits for.
const SLOW_SAVE_PAUSE: std::time::Duration = std::time::Duration::from_secs(2);
pub(super) const SLOW_SAVE_NOTICE: &str =
    "Still saving. The disk is slow to answer. Your text is not in the file yet, so keep this window open.";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ExplicitSave {
    #[default]
    None,
    /// The save now on the worker was asked for.
    Writing,
    /// Asked for while something else was running; starts right after it.
    Next,
}

impl Reader {
    /// Save the open note now. Quit, close and navigation keep the synchronous
    /// `save_source`: they may not go on before the text is safe.
    pub(super) fn save_explicit(&mut self, cx: &mut Context<Self>) {
        let moving = self.move_applying;
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        editing.save_pending = false;
        if moving || editing.autosaving.is_some() {
            // One writer at a time. The newest text is taken when it is back.
            editing.explicit_save = ExplicitSave::Next;
            self.explain_slow_save(cx);
            return;
        }
        // Both need a decision or a copy, which the synchronous save makes.
        if editing.conflict_detected || self.pane.deleted_note.is_some() {
            self.save_source_explicit(cx);
            return;
        }
        let grid = editing.table_grid.clone();
        // The grid shows why its cell text cannot be saved.
        if grid.update(cx, |grid, cx| grid.retain_pending_cells(cx)) {
            return;
        }
        // A refused owner returns to Read with its notice.
        if !self.own_modified_buffer(cx) {
            return;
        }
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        // The command may run before the input's own change event.
        let snapshot = editing.input.read(cx).source_snapshot();
        let text =
            DraftText::from_identified_rope(snapshot.text.rope().clone(), snapshot.text.id());
        editing.draft_stamp = snapshot.stamp;
        if !editing.store.snapshot().same(&text) {
            editing.store.queue_reset_snapshot(text);
        }
        editing.autosave_schedule = Default::default();
        if !editing.store.has_pending_revision() {
            // Nothing to write. The refresh reads the file on a worker and
            // shows an outside change or an error.
            editing.saved_at = Some(
                time::OffsetDateTime::now_local()
                    .unwrap_or_else(|_| time::OffsetDateTime::now_utc()),
            );
            if matches!(
                self.link_notice.as_deref(),
                Some(DRAFT_WRITE_NOTICE | AUTOSAVE_START_NOTICE)
            ) {
                self.link_notice = None;
            }
            self.refresh_after_autosave(cx);
            cx.notify();
            return;
        }
        editing.explicit_save = ExplicitSave::Writing;
        let input_id = editing.input.entity_id();
        self.start_save(input_id, cx);
        self.explain_slow_save(cx);
        cx.notify();
    }

    /// The save on the worker is back and the store has its result.
    pub(super) fn finish_explicit_save(&mut self, conflict: bool, cx: &mut Context<Self>) {
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        match std::mem::take(&mut editing.explicit_save) {
            ExplicitSave::None => return,
            ExplicitSave::Writing if conflict => {
                self.save_source_explicit(cx);
            }
            ExplicitSave::Writing => {}
            ExplicitSave::Next => self.save_explicit(cx),
        }
        let waiting = self
            .pane
            .editing
            .as_ref()
            .is_some_and(|e| e.explicit_save != ExplicitSave::None);
        if !waiting && self.link_notice.as_deref() == Some(SLOW_SAVE_NOTICE) {
            self.link_notice = None;
        }
        cx.notify();
    }

    /// Edits whose timer ran while saving was not possible (a move, an older
    /// version on screen) get another one, and a Save asked for then runs.
    pub(crate) fn resume_saving(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.pane.editing.as_ref() else {
            return;
        };
        if editing.autosaving.is_some() {
            return;
        }
        if editing.explicit_save == ExplicitSave::Next {
            self.finish_explicit_save(false, cx);
        } else if editing.store.has_pending_revision() {
            let (input, epoch) = (editing.input.entity_id(), editing.recovery_epoch);
            self.schedule_autosave(input, epoch, cx);
        }
    }

    fn explain_slow_save(&mut self, cx: &mut Context<Self>) {
        let pane = self.pane.id();
        let input = self.pane.editing.as_ref().map(|e| e.input.entity_id());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_SAVE_PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                this.run_for_pane_without_window(pane, cx, move |this, cx| {
                    let waiting = this.pane.editing.as_ref().is_some_and(|e| {
                        Some(e.input.entity_id()) == input && e.explicit_save != ExplicitSave::None
                    });
                    if waiting && this.link_notice.is_none() {
                        this.link_notice = Some(SLOW_SAVE_NOTICE.into());
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }
}
