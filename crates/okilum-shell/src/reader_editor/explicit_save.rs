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
}

/// How often a waiting Save looks whether the composition has ended. An input
/// method may end one without an edit or any other event.
const COMPOSITION_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Put before the notice of a note in the pane that is not active.
const OTHER_PANE: &str = "In the other pane: ";

impl Editing {
    /// An input method composition is open. Live Preview keeps its own mark.
    pub(super) fn composing(&self, cx: &App) -> bool {
        self.input.read(cx).ime_composing() || self.live_host.read(cx).composing(cx)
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
            self.explain_slow_save(cx);
            return;
        }
        if editing.composing(cx) {
            // Not what the person typed yet, and the file must not have it.
            if editing.explicit_save != ExplicitSave::Composing {
                editing.explicit_save = ExplicitSave::Composing;
                self.save_after_composition(cx);
            }
            return;
        }
        editing.explicit_save = ExplicitSave::None;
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
            ExplicitSave::Composing => {
                editing.explicit_save = ExplicitSave::Composing;
                return;
            }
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
                    if let Some(editing) = waiting {
                        editing.explicit_save = ExplicitSave::None;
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
            .any(|e| {
                e.input.entity_id() == input
                    && (e.save_pending || e.explicit_save != ExplicitSave::None)
            });
        if asked {
            self.for_editor(input, cx, f);
        } else {
            self.run_for_pane_without_window(pane, cx, f);
        }
    }

    /// Runs `f` for the editor with `input`, in whichever pane it is. A pane
    /// that is not active is swapped in for the call, so the active one is not
    /// touched. The notice line belongs to the window: what `f` says about the
    /// other pane is shown as such, and as its own once that pane is active.
    pub(super) fn for_editor(
        &mut self,
        input: EntityId,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let active = self
            .pane
            .editing
            .as_ref()
            .is_some_and(|e| e.input.entity_id() == input);
        if active {
            f(self, cx);
            return;
        }
        let shown = self.link_notice.take();
        self.with_pane_of_input(input, cx, |this, cx| {
            this.link_notice = this
                .pane
                .editing
                .as_mut()
                .and_then(|e| e.away_notice.take());
            f(this, cx);
            let notice = this.link_notice.take();
            if let Some(editing) = this.pane.editing.as_mut() {
                editing.away_notice = notice;
            }
        });
        self.link_notice = shown;
        self.show_away_notice(cx);
    }

    /// The other pane's notice, unless this one has a save problem of its own.
    pub(crate) fn show_away_notice(&mut self, cx: &mut Context<Self>) {
        let away = self
            .split
            .as_ref()
            .and_then(|split| split.other.editing.as_ref())
            .and_then(|e| e.away_notice.as_deref())
            .map(|notice| format!("{OTHER_PANE}{notice}"));
        let old = self
            .link_notice
            .as_deref()
            .is_some_and(|n| n.starts_with(OTHER_PANE));
        let own_problem = self
            .pane
            .editing
            .as_ref()
            .is_some_and(|e| e.conflict_detected || e.save_failed);
        if self.link_notice.as_deref() == away.as_deref()
            || (away.is_none() && !old)
            || (own_problem && !old && self.link_notice.is_some())
        {
            return;
        }
        self.link_notice = away.map(Into::into);
        cx.notify();
    }

    /// The panes were exchanged for good: each notice about a save goes with
    /// its note.
    pub(crate) fn exchange_save_notices(&mut self, cx: &mut Context<Self>) {
        if self.link_notice.as_deref() == Some(SLOW_SAVE_NOTICE) {
            let left = self
                .split
                .as_mut()
                .and_then(|split| split.other.editing.as_mut())
                .filter(|e| e.explicit_save != ExplicitSave::None);
            let notice = self.link_notice.take();
            if let Some(editing) = left {
                editing.away_notice = notice;
            }
        }
        let own = self
            .pane
            .editing
            .as_mut()
            .and_then(|e| e.away_notice.take());
        if own.is_some() {
            self.link_notice = own;
        }
        self.show_away_notice(cx);
    }

    fn explain_slow_save(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.pane.editing.as_ref().map(|e| e.input.entity_id()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_SAVE_PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                this.for_editor(input, cx, |this, cx| {
                    let waiting = this.pane.editing.as_ref().is_some_and(|e| {
                        matches!(e.explicit_save, ExplicitSave::Writing | ExplicitSave::Next)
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
