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
    /// Asked for inside an input method composition; starts after it.
    Composing,
    /// Not asked for: a move of the note waits for the save on the worker.
    Move,
}

impl ExplicitSave {
    /// A Save that meets a conflict keeps both versions; a move is refused.
    pub(super) fn wants_copy(self) -> bool {
        !matches!(self, Self::None | Self::Move)
    }
}

/// How often a waiting Save looks whether the composition has ended. An input
/// method may end one without an edit or any other event.
const COMPOSITION_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// How long before a Save that waits for a composition says so. It is not
/// written after this: a long clause can take longer, and the file must not
/// have half of it.
const COMPOSITION_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);
pub(super) const COMPOSITION_NOTICE: &str =
    "Not saved yet. Finish or cancel the text you are composing, then it is saved.";

impl Editing {
    /// An input method composition is open. Live Preview keeps its own mark.
    pub(super) fn composing(&self, cx: &App) -> bool {
        self.input.read(cx).ime_composing() || self.live_host.read(cx).composing(cx)
    }

    /// A Save was asked for and is not in the file yet.
    pub(super) fn save_asked(&self) -> bool {
        self.save_pending || self.explicit_save != ExplicitSave::None
    }

    /// The editor on screen changes or loses the focus, and neither editor
    /// notices by itself: both keep their mark until the next input. The text
    /// composed so far counts as typed.
    pub(super) fn end_composition(&self, window: &mut Window, cx: &mut App) {
        self.live_host
            .update(cx, |host, cx| host.end_composition(cx));
        if self.input.read(cx).ime_composing() {
            self.input
                .update(cx, |input, cx| input.unmark_text(window, cx));
        }
    }
}

impl Reader {
    /// Save the open note now. Quit, close and navigation keep the synchronous
    /// `save_source`: they may not go on before the text is safe.
    pub(crate) fn save_explicit(&mut self, cx: &mut Context<Self>) {
        let moving = self.move_applying;
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        editing.save_pending = false;
        if moving || editing.autosaving.is_some() {
            // One writer at a time. The newest text is taken when it is back.
            editing.explicit_save = ExplicitSave::Next;
            self.explain_waiting(SLOW_SAVE_PAUSE, cx);
            return;
        }
        if editing.composing(cx) {
            // Not what the person typed yet, and the file must not have it.
            if editing.explicit_save != ExplicitSave::Composing {
                editing.explicit_save = ExplicitSave::Composing;
                self.save_after_composition(cx);
                self.explain_waiting(COMPOSITION_PAUSE, cx);
            }
            return;
        }
        editing.explicit_save = ExplicitSave::None;
        if self.link_notice.as_deref() == Some(COMPOSITION_NOTICE) {
            self.link_notice = None;
            cx.notify();
        }
        // Both need a decision or a copy, which the synchronous save makes.
        if editing.conflict_detected || self.pane.deleted_note.is_some() {
            self.save_source_explicit(cx);
            return;
        }
        // The grid shows why its cell text cannot be saved.
        if editing.table_pending(cx) {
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
        self.explain_waiting(SLOW_SAVE_PAUSE, cx);
        cx.notify();
    }

    /// The save on the worker is back and the store has its result.
    pub(super) fn finish_explicit_save(&mut self, conflict: bool, cx: &mut Context<Self>) {
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        if conflict && editing.explicit_save.wants_copy() {
            // The copy now, also inside a composition: it is not the note, and
            // Reload may come next. The note itself is not tried again here,
            // and a Save still in its short delay keeps its turn.
            editing.explicit_save = ExplicitSave::None;
            if editing.conflict.disk().is_none() {
                // The worker met the change but could not read it.
                editing.conflict.found(editing.store.current().ok(), cx);
            }
            if editing.conflict.disk().is_some() && self.pane.deleted_note.is_none() {
                self.keep_both_source(cx);
            }
            cx.notify();
            return;
        }
        match std::mem::take(&mut editing.explicit_save) {
            ExplicitSave::None => return,
            ExplicitSave::Composing => {
                editing.explicit_save = ExplicitSave::Composing;
                return;
            }
            ExplicitSave::Writing | ExplicitSave::Move => {}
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

    /// A composition outlives the window being inactive, and the focus may move
    /// before the window is active again: then no blur tells the editor.
    pub(crate) fn end_left_compositions(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        let left: Vec<_> = self
            .surfaces()
            .filter_map(|surface| surface.editing.as_ref())
            .filter(|e| e.composing(cx) && !e.input.focus_handle(cx).is_focused(window))
            .map(|e| e.input.entity_id())
            .collect();
        for input in left {
            let reader = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = reader.update(cx, |this, cx| {
                    this.for_editor(input, cx, |this, cx| {
                        if let Some(editing) = &this.pane.editing {
                            editing.end_composition(window, cx);
                        }
                        this.save_source_in_background(window, cx);
                    });
                });
            });
        }
    }

    fn save_after_composition(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.pane.editing.as_ref().map(|e| e.input.entity_id()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COMPOSITION_POLL).await;
            let _ = this.update(cx, |this, cx| {
                this.for_editor(input, cx, |this, cx| {
                    let waiting = this
                        .pane
                        .editing
                        .as_mut()
                        .filter(|e| e.explicit_save == ExplicitSave::Composing);
                    let Some(editing) = waiting else {
                        return;
                    };
                    if editing.composing(cx) && !this.move_applying {
                        this.save_after_composition(cx);
                    } else {
                        this.save_explicit(cx);
                    }
                });
            });
        })
        .detach();
    }

    /// The answer of a save on the worker. For a pane that is not active it
    /// waits until that pane is (#773), but not when a Save was asked for:
    /// that one has to end in the file or in a notice now.
    pub(super) fn for_saved_editor(
        &mut self,
        pane: reader_panes::PaneId,
        input: EntityId,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let asked = self
            .surfaces()
            .filter_map(|surface| surface.editing.as_ref())
            .any(|e| e.input.entity_id() == input && e.save_asked());
        if asked {
            self.for_editor(input, cx, f);
        } else {
            self.run_for_pane_without_window(pane, cx, f);
        }
    }

    /// Runs `f` for the editor with `input`, in whichever pane it is. A pane
    /// that is not active is swapped in for the call, with its notice, so the
    /// active one is not touched.
    pub(super) fn for_editor(
        &mut self,
        input: EntityId,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let other = |this: &Self| this.split.as_ref().and_then(|s| s.other.notice.clone());
        let before = other(self);
        self.with_pane_of_input(input, cx, f);
        if other(self) != before {
            cx.notify();
        }
    }

    /// Says why a requested Save has not reached the file after `pause`.
    fn explain_waiting(&mut self, pause: std::time::Duration, cx: &mut Context<Self>) {
        let Some(input) = self.pane.editing.as_ref().map(|e| e.input.entity_id()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(pause).await;
            let _ = this.update(cx, |this, cx| {
                this.for_editor(input, cx, |this, cx| {
                    let Some(editing) = this.pane.editing.as_ref() else {
                        return;
                    };
                    let notice = match editing.explicit_save {
                        ExplicitSave::Writing | ExplicitSave::Next => SLOW_SAVE_NOTICE,
                        ExplicitSave::Composing if pause == COMPOSITION_PAUSE => COMPOSITION_NOTICE,
                        _ => return,
                    };
                    // A conflict or an error already says that it is not saved.
                    let told = editing.conflict_detected || editing.save_failed;
                    if (told && this.link_notice.is_some())
                        || this.link_notice.as_deref() == Some(notice)
                    {
                        return;
                    }
                    this.link_notice = Some(notice.into());
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// A move is over: every pane may save again.
    pub(super) fn resume_saving_in_every_pane(&mut self, cx: &mut Context<Self>) {
        let inputs: Vec<_> = self
            .surfaces()
            .filter_map(|surface| surface.editing.as_ref())
            .map(|editing| editing.input.entity_id())
            .collect();
        for input in inputs {
            self.for_editor(input, cx, |this, cx| this.resume_saving(cx));
        }
    }
}
