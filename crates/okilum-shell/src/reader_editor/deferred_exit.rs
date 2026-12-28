use super::*;
use crate::reader_panes::PaneId;
use okilum_shell_platform::reader_instance::close_wait::SaveWait;

pub(super) type ExitAction = Box<dyn FnOnce(&mut Reader, &mut Window, &mut Context<Reader>)>;

impl Editing {
    /// A requested exit waits for this editor's save.
    pub(crate) fn leaving(&self) -> bool {
        self.exit.is_some()
    }
}

impl Reader {
    pub(crate) fn request_pane_exit(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let input = self
            .surfaces()
            .find(|surface| surface.id() == pane)
            .and_then(|surface| surface.editing.as_ref())
            .filter(|editing| {
                editing.exit.is_some() || editing.is_dirty(cx) || editing.autosaving.is_some()
            })
            .map(|editing| editing.input.entity_id());
        if let Some(input) = input {
            self.for_editor(input, cx, |this, cx| {
                if let Some(pending) = this.pane.editing.as_mut().unwrap().exit.as_mut() {
                    *pending = Box::new(action);
                } else {
                    this.save_before_pane_exit(Box::new(action), cx);
                }
            });
        } else if self.guard_pane_exit(pane, cx).is_ok() {
            action(self, window, cx);
        }
    }

    fn save_before_pane_exit(&mut self, action: ExitAction, cx: &mut Context<Self>) {
        let Ok(save) = self.prepare_lifecycle_save(cx) else {
            if self.link_notice.as_deref() == Some(explicit_save::SLOW_SAVE_NOTICE) {
                self.link_notice = None;
                cx.notify();
            }
            return;
        };
        let ticket = self.pane.navigation_ticket();
        let editing = self.pane.editing.as_mut().unwrap();
        let Ok(mut copy) = editing.store.save_copy() else {
            self.link_notice = Some(DRAFT_WRITE_NOTICE.into());
            cx.notify();
            return;
        };
        let input = editing.input.entity_id();
        let stamp = editing.draft_stamp;
        let saves = editing.saves;
        let retained = save.retained;
        let root = self.vault_root.clone();
        let rel = self.pane.current_rel.clone();
        editing.autosaving = Some(editing.store.snapshot());
        editing.exit = Some(action);
        editing.save_status.update(cx, |_, cx| cx.notify());
        self.explain_waiting(explicit_save::SLOW_SAVE_PAUSE, cx);
        let worker = cx.background_executor().spawn(async move {
            let result = save.run(&mut copy, true);
            (copy, result)
        });
        let handle = self.reader_window;
        cx.spawn(async move |this, cx| {
            let (copy, mut outcome) = worker.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let active = this.is_active_pane(ticket.pane());
                    let mut resume = None;
                    this.for_editor(input, cx, |this, cx| {
                        let editing = this.pane.editing.as_mut().unwrap();
                        if editing.saves != saves {
                            return;
                        }
                        let Some(action) = editing.exit.take() else {
                            return;
                        };
                        editing.autosaving = None;
                        if this.vault_root != root
                            || this.pane.current_rel != rel
                            || editing.store.path() != copy.path()
                            || this.pane.deleted_note.is_some() != retained
                            || this.move_applying
                            || !this.pane.holds_navigation(ticket)
                        {
                            if this.link_notice.as_deref() == Some(explicit_save::SLOW_SAVE_NOTICE)
                            {
                                this.link_notice = None;
                            }
                            this.refresh_after_autosave(cx);
                            this.resume_saving(cx);
                            cx.notify();
                            return;
                        }
                        let editing = this.pane.editing.as_mut().unwrap();
                        outcome.asked |= std::mem::take(&mut editing.explicit_save).wants_copy();
                        if editing.input.read(cx).source_stamp() != stamp {
                            // The old receipt can establish the base for the next
                            // save, but only the newest native revision can leave.
                            editing.save_pending |= outcome.explicit_pending;
                            editing.explicit_save = if outcome.asked {
                                explicit_save::ExplicitSave::Next
                            } else {
                                explicit_save::ExplicitSave::None
                            };
                            this.save_before_pane_exit(action, cx);
                            return;
                        }
                        let table_pending = editing.table_pending(cx);
                        // Losing the file during this request cancels the action.
                        // A later request can use the existing deleted-note flow.
                        let missing = outcome.missing;
                        let refresh = std::mem::take(&mut editing.refresh_deferred);
                        editing.store = copy;
                        editing.source_status.set(None);
                        let (saved, protected) = this.finish_lifecycle_save(outcome, cx);
                        let may_leave = if missing && !retained {
                            false
                        } else {
                            this.allow_source_exit(saved, protected && missing, cx)
                        };
                        if !table_pending && may_leave {
                            let live = this.ui_state.live_preview;
                            this.finish_source_exit(cx);
                            if !active {
                                this.ui_state.live_preview = live;
                            }
                            resume = Some(action);
                        } else if refresh || missing {
                            this.refresh_after_autosave(cx);
                        }
                    });
                    if let Some(resume) = resume {
                        if !active {
                            this.restore_active_outline();
                        }
                        resume(this, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    pub(crate) fn wait_for_reader_close(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(now) = close_wait::window_preflight(self.reader_window, cx) {
            return now;
        }
        let (init, weak) = (self.save_panes_for_close(true, cx), cx.weak_entity());
        let retry = Box::new(move |w: &mut Window, cx: &mut App| {
            window_state::record_window(w, cx);
            let ok = weak.update(cx, |r, cx| {
                r.prepare_window_close(w, cx) && !r.close_waits_for_startup(cx)
            });
            if ok.unwrap_or(false) {
                w.remove_window();
            }
        });
        close_wait::register_window(self.reader_window, init, poll_close_saves, retry, cx)
    }
}

pub(super) fn poll_close_saves(t: Option<AnyWindowHandle>, first: bool, cx: &mut App) -> SaveWait {
    let (open, mut out) = (cx.windows(), SaveWait::Idle);
    for (e, owner) in cx.default_global::<Editors>().0.clone() {
        if open.contains(&owner) && t.is_none_or(|w| owner == w) {
            let s = e.update(cx, |r, cx| r.save_panes_for_close(first, cx));
            out = out.combine(s.unwrap_or(SaveWait::Idle));
        }
    }
    out
}
