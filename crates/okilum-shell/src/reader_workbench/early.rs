//! Now rows shown before the vault is accepted, and their quiet correction (#4107).
use super::*;
use okilum_core::vault::warm::Snapshot;
use okilum_shell_text::now_workbench_ui::Early;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

/// Builds rows beside the preparation worker, which never waits for them.
pub(crate) struct EarlyRows {
    root: PathBuf,
    send: async_channel::Sender<reader_loading::Event>,
    cancel: reader_loading::Cancellation,
    executor: gpui::BackgroundExecutor,
    trace: Option<reader_diagnostics::Trace>,
    started: AtomicU32,
    /// The newest build already sent: an older snapshot never follows it.
    sent: Arc<Mutex<u32>>,
}

impl EarlyRows {
    pub(crate) fn new(
        root: &Path,
        send: &async_channel::Sender<reader_loading::Event>,
        cancel: &reader_loading::Cancellation,
        executor: gpui::BackgroundExecutor,
        trace: Option<reader_diagnostics::Trace>,
    ) -> Self {
        Self {
            root: root.to_owned(),
            send: send.clone(),
            cancel: cancel.clone(),
            executor,
            trace,
            started: Default::default(),
            sent: Default::default(),
        }
    }

    pub(crate) fn build(&self, snapshot: &Snapshot) {
        let order = self.started.fetch_add(1, Ordering::Relaxed) + 1;
        let snapshot = snapshot.clone();
        let (root, send, sent) = (self.root.clone(), self.send.clone(), self.sent.clone());
        let (cancel, trace) = (self.cancel.clone(), self.trace.clone());
        self.executor
            .spawn(async move {
                let _phase = trace.as_ref().map(|trace| trace.phase("now_early_build"));
                if cancel.check().is_err() {
                    return;
                }
                let Some(early) = ui::early(&snapshot, &root) else {
                    return;
                };
                let Ok(mut sent) = sent.lock() else {
                    return;
                };
                if *sent < order && send.try_send(reader_loading::Event::Now(early)).is_ok() {
                    *sent = order;
                }
            })
            .detach();
    }
}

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

    /// Open a row. Rows that are still being checked may name a note deleted
    /// since: that stays on Now with a short message instead of an error.
    pub(super) fn open_now_row(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workbench_current {
            self.open_checked_now_row(&path, window, cx);
            return;
        }
        let root = self.vault_root.clone();
        let file = root.join(&path);
        let gone = cx.background_executor().spawn(async move {
            std::fs::symlink_metadata(file)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        });
        cx.spawn_in(window, async move |this, cx| {
            let gone = gone.await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root || !this.showing_now_feed() {
                    return;
                }
                if gone {
                    let title = this.vault.note_title(&path);
                    let message = format!("«{title}» is no longer in the vault");
                    reader_toast::transient(message, window, cx);
                } else {
                    this.open_checked_now_row(&path, window, cx);
                }
            });
        })
        .detach();
    }

    fn open_checked_now_row(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.vault.entries.iter().any(|entry| {
            entry.path == path && entry.kind == okilum_core::vault::EntryKind::Directory
        });
        if folder {
            self.reveal_in_tree(path, window, cx);
        } else {
            self.open_note(path, None, window, cx);
        }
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
