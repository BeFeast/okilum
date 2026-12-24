//! Now rows shown before the vault is accepted, and their quiet correction (#4107).
use super::*;
use okilum_shell_text::now_workbench_ui::Early;

impl Reader {
    /// Rows for the page only: `workbench` stays empty until the vault is
    /// accepted, so no index is ever continued from them.
    pub(crate) fn show_early_workbench(&mut self, early: Early, cx: &mut Context<Self>) {
        if self.workbench_current || !self.document_published() {
            return;
        }
        self.keep_now_place(&early.index);
        let retired = (
            self.workbench_ready.replace(early.index),
            std::mem::replace(&mut self.workbench_times, early.labels),
        );
        cx.background_executor()
            .spawn(async move { drop(retired) })
            .detach();
    }

    fn document_published(&self) -> bool {
        self.loading.as_ref().is_some_and(|load| load.published)
    }

    pub(super) fn now_refresh(&self) -> ui::Refresh {
        if self.workbench_current {
            return ui::Refresh::Current;
        }
        let stopped = !self.incremental_initializing
            && self
                .loading
                .as_ref()
                .is_some_and(|load| !load.active && load.phase != "Ready");
        if stopped {
            ui::Refresh::Failed
        } else {
            ui::Refresh::Updating
        }
    }

    /// Keep the project at the top of a scrolled list in place when `next`
    /// replaces the shown rows.
    pub(super) fn keep_now_place(&self, next: &Index) {
        let mut offset = self.workbench_scroll.offset();
        let Some(shown) = self.workbench_ready.as_ref().filter(|_| offset.y < px(0.)) else {
            return;
        };
        let t3_activity = self.now_t3_activity();
        let projects = |index| ui::Projects {
            index,
            t3_activity: &t3_activity,
            current_rel: &self.pane.current_rel,
            now_expanded: &self.sidebar.now_expanded,
        };
        let shift = ui::anchored_shift(&projects(shown), &projects(next), -f32::from(offset.y));
        offset.y = (offset.y - px(shift)).min(px(0.));
        self.workbench_scroll.set_offset(offset);
    }

    /// Open a row at once, as every other list does: the newest choice wins.
    pub(super) fn open_now_row(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.vault.entries.iter().any(|entry| {
            entry.path == path && entry.kind == okilum_core::vault::EntryKind::Directory
        });
        if folder {
            self.reveal_in_tree(path, window, cx);
        } else {
            self.open_note(path, None, window, cx);
            self.now_row_opening = Some(self.pane.preparation_ticket());
        }
    }

    /// A row of Now may name a note deleted since. If its opening is still the
    /// newest one and no other view was chosen after it (`now_row_opening`), go
    /// back to Now with a short message instead of an error.
    pub(crate) fn return_to_now(
        &mut self,
        rel: &str,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A nested error may be about another file.
        let missing = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        let ticket = Some(self.pane.preparation_ticket());
        if !missing || self.now_row_opening.take() != ticket {
            return false;
        }
        self.ui_state.now_page = true;
        let message = format!("«{}» is no longer in the vault", self.vault.note_title(rel));
        reader_toast::transient(message, window, cx);
        cx.notify();
        true
    }

    /// Record the first frame with early rows and the first with current ones.
    pub(super) fn trace_now_rows(&mut self, index: &Index, window: &Window, cx: &Context<Self>) {
        let refresh = self.now_refresh();
        if refresh == ui::Refresh::Failed {
            return;
        }
        let shown = (self.vault_root.clone(), refresh == ui::Refresh::Current);
        if self.now_rows_traced.as_ref() == Some(&shown) {
            return;
        }
        let Some(trace) = reader_diagnostics::trace(cx) else {
            return;
        };
        let current = shown.1;
        self.now_rows_traced = Some(shown);
        let projects = index.view.project_count;
        // The next frame starts after the one drawn now was presented.
        window.on_next_frame(move |_, _| {
            trace.event(
                "now_rows_drawn",
                serde_json::json!({"current": current, "projects": projects}),
            );
        });
    }
}
