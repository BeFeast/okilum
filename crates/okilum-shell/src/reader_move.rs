//! Explicit rename/move with lossless link previews and revision-bound application.
use super::*;
/// Entry points for the rename/move integration harness (#4047, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
use gpui_component::{notification::Notification, WindowExt};
use okilum_core::{
    file_editor::{EditorLock, FileEditor},
    link_rewrite::{Operation, Preview},
    note_move::MovePlan,
};

pub(super) use okilum_shell_text::reader_move::display_name;
use okilum_shell_text::reader_move::{
    move_link_review, move_message, needs_move_confirmation, refusal, rename_destination,
    undo_message,
};
use okilum_shell_text::reader_move_preview_ui as move_preview_ui;

struct MoveProgress;

fn progress(message: &'static str) -> Notification {
    Notification::new()
        .id::<MoveProgress>()
        .message(message)
        .autohide(false)
        .placement(Anchor::BottomRight)
}

/// A move waits 30 s at most for the notes it may touch to be saved.
const SAVE_POLL: Duration = Duration::from_millis(50);
const SAVE_POLLS: usize = 600;

struct PendingMove {
    links: Preview,
    root: PathBuf,
    from: String,
    to: String,
    was_editing: bool,
    from_inbox: bool,
    current: String,
    // In read mode hold the same path lock as source editing throughout preview.
    guard: Option<FileEditor>,
    destination_guard: Option<EditorLock>,
}

pub(super) struct Renaming {
    pub path: String,
    pub in_header: bool,
    root: PathBuf,
    pub input: Entity<InputState>,
    pub error: Option<String>,
    error_input: Option<String>,
    directory: bool,
    _subscription: Subscription,
}

impl Reader {
    fn set_rename_disabled(&self, disabled: bool, cx: &mut Context<Self>) {
        if let Some(rename) = &self.renaming {
            rename
                .input
                .update(cx, |input, cx| input.set_disabled(disabled, cx));
        }
    }

    fn focus_after_header_rename(&self, window: &mut Window, cx: &mut App) {
        if self
            .renaming
            .as_ref()
            .is_some_and(|r| r.in_header && r.input.focus_handle(cx).is_focused(window))
        {
            self.focus_document(window, cx);
        }
    }

    fn rename_error(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_after_header_rename(window, cx);
        self.complete_batch_item(Err(message.clone()));
        let (operation, path) = match &self.renaming {
            Some(r) => ("rename", r.path.as_str()),
            None => ("move", self.pane.current_rel.as_str()),
        };
        self.trace_file_operation(operation, "failed", path, Some(&message), cx);
        let message = refusal(&message, self.renaming.is_some());
        self.set_rename_disabled(false, cx);
        if let Some(rename) = self.renaming.as_mut() {
            rename.error_input = Some(rename.input.read(cx).value().to_string());
            rename.error = Some(message);
        } else {
            self.link_notice = Some(message.into());
        }
    }

    fn move_undo_toast(
        &mut self,
        journal: PathBuf,
        message: String,
        undone: &'static str,
        link_review: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        let reader = cx.weak_entity();
        self.invalidate_creation_undo(window, cx);
        self.move_notice_generation = self.move_notice_generation.wrapping_add(1);
        let generation = self.move_notice_generation;
        window.push_notification(
            Notification::new()
                .id::<MoveProgress>()
                .placement(Anchor::BottomRight)
                .py_2()
                .autohide(false)
                .when(link_review.is_none(), |notice| {
                    notice.message(message.clone())
                })
                .when_some(link_review, |notice, details| {
                    notice.content(move |_, _, cx| {
                        h_flex()
                            .gap_1()
                            .child(div().text_sm().child(message.clone()))
                            .child(
                                reader_icon_button(
                                    "move-link-review",
                                    IconName::Info,
                                    "Links needing review",
                                    cx,
                                )
                                .tooltip(details.clone())
                                .debug_selector(|| "move-link-review".into()),
                            )
                            .into_any_element()
                    })
                })
                .action(move |_, _, cx| {
                    let notice = cx.weak_entity();
                    let reader = reader.clone();
                    let journal = journal.clone();
                    let state = state.clone();
                    reader_icon_button("undo-move", IconName::Undo2, "Undo", cx)
                        .debug_selector(|| "undo-move".into())
                        .on_click(move |_, window, cx| {
                            let _ = reader.update(cx, |r, cx| {
                                if r.renaming.is_some() {
                                    reader_toast::error(
                                        "Finish or cancel the rename first.",
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                if r.note_move_pending || r.trash_pending {
                                    reader_toast::error(
                                        "Wait for the current operation to finish.",
                                        window,
                                        cx,
                                    );
                                    return;
                                }
                                match r.revert_link_move(&journal, &state, window, cx) {
                                    Ok(()) => {
                                        let _ = notice.update(cx, |n, cx| n.dismiss(window, cx));
                                        reader_toast::transient(undone, window, cx);
                                    }
                                    Err(error) => reader_toast::error(
                                        format!("Cannot undo: {error:#}"),
                                        window,
                                        cx,
                                    ),
                                }
                            });
                        })
                }),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let _ = this.update_in_own_window(cx, |r, window, cx| {
                if r.move_notice_generation == generation {
                    window.remove_notification::<MoveProgress>(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn rename_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.pane.file_preview.is_some() {
            self.file_operation_blocked(
                "rename",
                &self.pane.current_rel.clone(),
                "Select a note or folder to rename.",
                cx,
            );
            return;
        }
        self.rename_note_title(window, cx);
    }

    pub(super) fn rename_tree_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.tree.selected_paths().len() > 1 {
            self.open_batch_dialog(reader_batch::Kind::Rename, window, cx);
            return;
        }
        if let Some(path) = self.tree.cursor.clone() {
            self.begin_rename(path, window, cx);
        } else {
            self.file_operation_blocked("rename", "", "Select a note or folder to rename.", cx);
        }
    }

    pub(super) fn begin_rename(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_rename_at(path, false, window, cx);
    }

    pub(super) fn rename_note_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_rename_at(self.pane.current_rel.clone(), true, window, cx);
    }

    fn begin_rename_at(
        &mut self,
        path: String,
        in_header: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        // Naming an untitled draft is saving it somewhere (#1528); renaming it
        // inside Okilum's storage would hide it from Recent.
        if self.current_draft().is_some() {
            self.save_draft_as(window, cx);
            return;
        }
        if self.note_move_pending || self.trash_pending || self.batch.running {
            self.file_operation_blocked(
                "rename",
                &path,
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        let directory =
            std::fs::symlink_metadata(self.vault_root.join(&path)).is_ok_and(|m| m.is_dir());
        if (!directory
            && !Path::new(&path)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md")))
            || self.loading.as_ref().is_some_and(|l| l.active)
        {
            self.file_operation_blocked(
                "rename",
                &path,
                "Select a note or folder and wait for loading to finish.",
                cx,
            );
            return;
        }

        self.creation = None;
        let was_expanded = self
            .tree
            .rows
            .iter()
            .any(|row| row.path == path && row.expanded);
        if !in_header {
            self.reveal_in_tree(&path, window, cx);
        }
        if directory && !was_expanded {
            self.tree.toggle(&path);
        }
        self.tree_revealed = path.clone();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Name");
            let name = if directory {
                Path::new(&path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                display_name(&path)
            };
            input.set_value(name, window, cx);
            input
        });
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit_rename(window, cx),
                InputEvent::Change => {
                    if let Some(rename) = this.renaming.as_mut() {
                        // Input may emit Change on Enter without changing bytes.
                        // Keep a rejected destination visible until it is edited.
                        if rename.error_input.as_deref()
                            != Some(rename.input.read(cx).value().as_ref())
                        {
                            rename.error = None;
                            rename.error_input = None;
                        }
                    }
                    cx.notify();
                }
                _ => {}
            });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.renaming = Some(Renaming {
            path,
            in_header,
            root: self.vault_root.clone(),
            input,
            error: None,
            error_input: None,
            directory,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.note_move_pending {
            self.file_operation_blocked(
                "rename",
                &self.pane.current_rel.clone(),
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        self.focus_after_header_rename(window, cx);
        let tree = self.renaming.take().is_some_and(|r| !r.in_header);
        // Ending an inline rename is not document navigation. Keep the selected
        // folder's expansion instead of revealing its open descendant again.
        self.tree_revealed = self.selected_file().to_owned();
        if tree {
            self.tree_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.note_move_pending {
            self.file_operation_blocked(
                "rename",
                &self.pane.current_rel.clone(),
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        let Some(rename) = self.renaming.as_ref() else {
            return;
        };
        let from = rename.path.clone();
        let value = rename.input.read(cx).value().to_string();
        if value.trim().is_empty() {
            self.focus_after_header_rename(window, cx);
            if let Some(rename) = self.renaming.as_mut() {
                rename.error = Some("Enter a name.".into());
                rename.error_input = Some(value);
            }
            cx.notify();
            return;
        }
        let destination = rename_destination(&from, &value, rename.directory);
        if rename.root == self.vault_root && destination == Path::new(&from) {
            self.cancel_rename(window, cx);
            return;
        }
        let result = if rename.root != self.vault_root {
            Err(anyhow::anyhow!("The open vault changed; start again"))
        } else {
            self.start_move_preview(&self.vault_root.join(&destination), &from, None, window, cx)
        };
        match result {
            Ok(()) => self.set_rename_disabled(true, cx),
            Err(error) => self.rename_error(format!("{error:#}"), window, cx),
        }
        cx.notify();
    }

    pub(super) fn remap_move_sidebar(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        self.sidebar.follow_move(from, to);
        self.tree_revealed = okilum_core::link_rewrite::moved_path(&self.tree_revealed, from, to);
        self.save_sidebar(cx);
    }

    pub(super) fn start_move_preview(
        &mut self,
        destination: &Path,
        from: &str,
        expected: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(!self.read_only, "This vault is read-only.");
        anyhow::ensure!(
            !self.batch.running || self.batch.dispatching,
            "A batch is running. Stop it before another file operation."
        );
        anyhow::ensure!(
            !self.loading.as_ref().is_some_and(|l| l.active),
            "Wait for loading to finish"
        );
        self.check_active_editor(from, cx)?;
        if !self.save_editors_for_move(true, cx) {
            return self.prepare_move_preview(destination, from, expected, window, cx);
        }
        // Unsaved text of the other panes is written first, on its worker (#4440).
        self.note_move_pending = true;
        window.push_notification(progress("Saving unsaved edits first…"), cx);
        let root = self.vault_root.clone();
        let destination = destination.to_owned();
        let from = from.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            for _ in 0..SAVE_POLLS {
                let saving = this.update(cx, |r, cx| r.save_editors_for_move(false, cx));
                if !saving.unwrap_or(false) {
                    break;
                }
                cx.background_executor().timer(SAVE_POLL).await;
            }
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                window.remove_notification::<MoveProgress>(cx);
                this.note_move_pending = false;
                let result = if this.vault_root == root {
                    this.prepare_move_preview(&destination, &from, expected, window, cx)
                } else {
                    Err(anyhow::anyhow!("The open vault changed; start again"))
                };
                if let Err(error) = result {
                    this.rename_error(format!("{error:#}"), window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        Ok(())
    }

    fn prepare_move_preview(
        &mut self,
        destination: &Path,
        from: &str,
        expected: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        self.check_move_editors(&[from.to_owned()], cx)?;
        let metadata = std::fs::symlink_metadata(self.vault_root.join(from))?;
        let directory = metadata.is_dir();
        let link = metadata.file_type().is_symlink();
        let edited = self.edited_in_any_pane(from, cx);
        let state = self
            .session_directory
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No recovery storage is available"))?;
        let guard = if !directory && !link && !edited {
            let editor =
                FileEditor::open(&self.vault_root.join(from), &state.join("editor-drafts"))?;
            anyhow::ensure!(
                !editor.dirty(),
                "Restore and save this note's unsaved draft before moving it"
            );
            Some(editor)
        } else {
            None
        };
        let mut path: PathBuf = destination.components().collect();
        if !directory && path.extension().is_none() {
            path.set_extension("md");
        }
        let relative = path
            .strip_prefix(&self.vault_root)
            .map_err(|_| anyhow::anyhow!("Choose a destination inside the open folder"))?;
        relative
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Use a UTF-8 filename"))?;
        let to = okilum_core::vault::note_path(relative);
        if !directory && !link {
            MovePlan::prepare(&self.vault_root, Path::new(from), Path::new(&to))?;
        }
        let destination_guard =
            FileEditor::reserve_destination(&path, &state.join("editor-drafts"))?;
        let root = self.vault_root.clone();
        let from = from.to_owned();
        let current = self.pane.current_rel.clone();
        let was_editing = self.pane.editing.is_some();
        let index = self.move_index.clone();
        let state = self.session_directory.clone();
        let cancel = reader_loading::Cancellation::default();
        self.trace_file_operation("move", "start", &from, None, cx);
        self.note_move_pending = true;
        self.move_notice_generation = self.move_notice_generation.wrapping_add(1);
        let button_cancel = cancel.clone();
        window.push_notification(
            progress(if Path::new(&from).parent() == Path::new(&to).parent() {
                "Preparing rename…"
            } else {
                "Preparing move…"
            })
            .action(move |_, _, cx| {
                let cancel = button_cancel.clone();
                reader_icon_button("cancel-move-scan", IconName::Close, "Cancel", cx)
                    .on_click(move |_, _, _| cancel.cancel())
            }),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let worker_cancel = cancel.clone();
            let worker_root = root.clone();
            let worker_from = from.clone();
            let worker_to = to.clone();
            let worker = cx.background_executor().spawn(async move {
                let result = Preview::prepare_with(
                    &worker_root,
                    &worker_from,
                    &worker_to,
                    index.as_deref(),
                    &mut |_, _| worker_cancel.check(),
                )
                .and_then(|preview| {
                    if let Some(hash) = expected {
                        preview.check_inbox_revision(hash)?;
                    }
                    Ok(preview)
                });
                if let Ok(preview) = &result {
                    reader_diagnostics::record_move_preview(
                        &worker_root,
                        state.as_deref(),
                        &preview.timings,
                    );
                }
                result
            });
            let result = worker.await;
            let answer = this
                .update_in_own_window(cx, |this, window, cx| {
                    window.remove_notification::<MoveProgress>(cx);
                    if cancel.check().is_err() {
                        this.complete_batch_item(Err("Move cancelled.".into()));
                        this.note_move_pending = false;
                        this.focus_after_header_rename(window, cx);
                        this.set_rename_disabled(false, cx);
                        cx.notify();
                        return None;
                    }
                    let result = result.and_then(|links| {
                        anyhow::ensure!(
                            this.vault_root == root
                                && this.pane.current_rel == current
                                && this.pane.editing.is_some() == was_editing,
                            "The open note changed; preview again"
                        );
                        this.check_move_editors(&links.editor_paths(), cx)?;
                        Ok(PendingMove {
                            links,
                            root,
                            from,
                            to,
                            was_editing,
                            from_inbox: expected.is_some(),
                            current,
                            guard,
                            destination_guard: Some(destination_guard),
                        })
                    });
                    match result {
                        Ok(pending) if needs_move_confirmation(&pending.links) => {
                            Some(this.show_move_preview(pending, window, cx))
                        }
                        Ok(pending) => {
                            this.finish_move(pending, true, window, cx);
                            None
                        }
                        Err(error) => {
                            this.note_move_pending = false;
                            this.rename_error(format!("{error:#}"), window, cx);

                            cx.notify();
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            if let Some((pending, answer)) = answer {
                let confirmed = answer.recv().await.unwrap_or(None);
                let _ = this.update_in_own_window(cx, |this, window, cx| {
                    this.note_move_pending = false;
                    if let Some(update) = confirmed {
                        this.finish_move(pending, update, window, cx);
                    } else {
                        this.complete_batch_item(Err("Move cancelled.".into()));
                        this.set_rename_disabled(false, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        Ok(())
    }

    fn show_move_preview(
        &mut self,
        pending: PendingMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (PendingMove, async_channel::Receiver<Option<bool>>) {
        let receive = move_preview_ui::show(pending.links.clone(), window, cx);
        (pending, receive)
    }

    fn finish_move(
        &mut self,
        pending: PendingMove,
        update: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut pending = pending;
        let result = (|| -> anyhow::Result<_> {
            anyhow::ensure!(!self.read_only, "This vault is read-only.");
            anyhow::ensure!(
                self.vault_root == pending.root
                    && self.pane.current_rel == pending.current
                    && self.pane.editing.is_some() == pending.was_editing,
                "The open note changed. Nothing was moved; preview again"
            );
            anyhow::ensure!(
                !self.loading.as_ref().is_some_and(|l| l.active),
                "Loading changed. Preview again"
            );
            self.check_move_editors(&pending.links.editor_paths(), cx)?;
            drop(pending.guard.take());
            drop(pending.destination_guard.take());
            let mut selected = pending.links.clone();
            if !update {
                selected.changes.clear();
            }
            let task = self.apply_link_move(&selected, window, cx)?;
            Ok(task)
        })();
        let task = match result {
            Ok(task) => task,
            Err(error) => {
                self.note_move_pending = false;
                self.rename_error(format!("{error:#}"), window, cx);

                cx.notify();
                return;
            }
        };
        self.note_move_pending = true;
        window.push_notification(progress("Renaming…"), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.and_then(|applied| {
                anyhow::ensure!(
                    applied.moved,
                    "{}",
                    applied
                        .warning
                        .unwrap_or_else(|| "Move interrupted; use Recover link moves".into())
                );
                Ok(applied)
            });
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                this.note_move_pending = false;
                window.remove_notification::<MoveProgress>(cx);
                this.complete_move(pending, update, result, window, cx);
            });
        })
        .detach();
    }

    fn complete_move(
        &mut self,
        pending: PendingMove,
        update: bool,
        result: anyhow::Result<okilum_core::link_rewrite::Applied>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_move_editor(cx);
        match result {
            Err(error) => {
                self.sync_move_input(window, cx);
                self.rename_error(format!("{error:#}"), window, cx);
            }
            Ok(moved) => {
                self.complete_batch_item(Ok(()));
                self.trace_file_operation("move", "finished", &pending.to, None, cx);
                // The replacement document inherits focus from the old one.
                // Reopening an editor also focuses it, even if the user has
                // moved on to another field while the worker was running.
                self.focus_after_header_rename(window, cx);
                let header = self.renaming.take().is_some_and(|r| r.in_header);
                let editor = self.source_input().map(|input| input.focus_handle(cx));
                let keep_focus = window
                    .focused(cx)
                    .filter(|f| header && Some(f) != editor.as_ref());
                let journal = moved.journal.clone();
                let mut changes = okilum_core::Changes {
                    changed: std::collections::BTreeSet::from([pending.to.clone()]),
                    removed: std::collections::BTreeSet::from([pending.from.clone()]),
                    ..Default::default()
                };
                if pending.links.directory.is_some() {
                    changes.directories.insert(pending.from.clone());
                    changes.directories.insert(pending.to.clone());
                    changes
                        .changed
                        .extend(pending.links.affected_paths().iter().map(|p| {
                            okilum_core::link_rewrite::moved_path(p, &pending.from, &pending.to)
                        }));
                }
                if update {
                    changes
                        .changed
                        .extend(pending.links.changes.iter().map(|c| {
                            okilum_core::link_rewrite::moved_path(
                                &c.path,
                                &pending.from,
                                &pending.to,
                            )
                        }));
                }
                if self.vault_root == pending.root {
                    if let Some(opened) = self.inbox_opened.as_mut().filter(|opened| {
                        pending.from_inbox && moved.warning.is_none() && opened.path == pending.from
                    }) {
                        opened.moved_to(pending.to.clone());
                    }
                    self.queue_vault_mutation(changes, cx);
                }
                self.tree.note_moved(&pending.from, &pending.to);
                #[cfg(any(unix, windows))]
                if self.vault_root == pending.root {
                    self.follow_moved_reminder_note(&pending.from, &pending.to, cx);
                }
                drop(pending.guard);
                drop(pending.destination_guard);
                for path in &mut self.pane.navigation.history {
                    *path = okilum_core::link_rewrite::moved_path(path, &pending.from, &pending.to);
                }
                self.remap_move_sidebar(&pending.from, &pending.to, cx);
                let next_current = okilum_core::link_rewrite::moved_path(
                    &self.pane.current_rel,
                    &pending.from,
                    &pending.to,
                );
                let showing_file = self.pane.file_preview.is_some();
                if let Some(file) = &self.pane.file_preview {
                    let next = okilum_core::link_rewrite::moved_path(
                        &file.rel,
                        &pending.from,
                        &pending.to,
                    );
                    if next != file.rel {
                        self.pane.editing = None;
                        self.preview_file(&next, window, cx);
                    }
                }
                if showing_file {
                    self.pane.current_rel = next_current.clone();
                    self.pane.current_title = self.vault.note_title(&next_current);
                }
                if showing_file || next_current == self.pane.current_rel {
                    self.sync_move_input(window, cx);
                    if let Some(warning) = moved.warning {
                        self.link_notice = Some(warning.into());
                    } else {
                        self.move_undo_toast(
                            journal.clone(),
                            move_message(
                                &pending.from,
                                &pending.to,
                                update.then_some(&pending.links),
                            ),
                            undo_message(&pending.from, &pending.to),
                            move_link_review(&pending.links),
                            window,
                            cx,
                        );
                    }
                    cx.notify();
                    return;
                }
                self.pane.editing = None;
                self.pane.navigation.preparation_generation =
                    self.pane.navigation.preparation_generation.wrapping_add(1);
                let success_message =
                    move_message(&pending.from, &pending.to, update.then_some(&pending.links));
                let document = okilum_core::render::reader_document(&self.vault, &next_current)
                    .map(|d| d.into());
                // Even a concurrent deletion/read failure must not leave the UI
                // pointing at the old path after a successful rename.
                self.pane.current_rel = next_current.clone();
                self.pane.current_title = self.vault.note_title(&next_current);
                self.accept_prepared_document(
                    prepared_links::DocumentRequest {
                        rel: next_current,
                        jump: None,
                        heading: None,
                        history_index: None,
                        restore_position: None,
                    },
                    document,
                    window,
                    cx,
                );
                if pending.was_editing && moved.warning.is_none() {
                    self.toggle_source(window, cx);
                    if let Some(focus) = keep_focus {
                        focus.focus(window, cx);
                    }
                }
                if let Some(warning) = moved.warning {
                    self.link_notice = Some(match self.link_notice.take() {
                        Some(error) => format!("{warning} {error}").into(),
                        None => warning.into(),
                    });
                } else {
                    self.move_undo_toast(
                        journal,
                        success_message,
                        undo_message(&pending.from, &pending.to),
                        move_link_review(&pending.links),
                        window,
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }
}

impl Reader {
    pub(super) fn recover_link_moves(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.session_directory.clone() else {
            self.link_notice = Some("No recovery storage is available in this window.".into());
            cx.notify();
            return;
        };
        let operations = match Operation::list(&state, &self.vault_root) {
            Ok(paths) => paths,
            Err(error) => {
                self.link_notice = Some(format!("Cannot read move recovery: {error:#}").into());
                cx.notify();
                return;
            }
        };
        let mut entries = vec![];
        let warnings = operations.warnings;
        for path in operations.operations {
            match Operation::load(&path) {
                Ok(op) => entries.push((
                    path,
                    reader_recovery_rows::move_row_label(
                        &op.from,
                        &op.to,
                        op.files.len(),
                        op.complete,
                    ),
                )),
                Err(error) => {
                    self.link_notice = Some(format!("Cannot read move recovery: {error:#}").into());
                    cx.notify();
                    return;
                }
            }
        }
        let reader = cx.weak_entity();
        window.open_dialog(cx,move |dialog,_,_|{
            let reader=reader.clone();let state=state.clone();
            dialog.title("Recover link moves").width(px(720.))
                .child("Review a move before undoing it. Its files must be unchanged since the move. Save or discard any open edits first.")
                .children(warnings.iter().map(|warning|div().child(warning.clone())))
                .child(if entries.is_empty(){"No moves to recover."}else{"Choose a move to review:"})
                .child(v_flex().id("link-move-recovery-list").max_h(px(360.)).overflow_y_scroll().gap_2().children(entries.iter().enumerate().map(|(i,(path,label))|{
                    let reader=reader.clone();let state=state.clone();let path=path.clone();
                    Button::new(("recover-link-move",i)).label(label.clone()).on_click(move |_,window,cx|{
                        window.close_dialog(cx);
                        let _=reader.update(cx,|r,cx|r.confirm_revert_link_move(path.clone(),state.clone(),window,cx));
                    })
                })))
        });
    }
    fn confirm_revert_link_move(
        &mut self,
        path: PathBuf,
        state: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = match Operation::load(&path) {
            Ok(op) => op,
            Err(error) => {
                self.link_notice = Some(error.to_string().into());
                cx.notify();
                return;
            }
        };
        let answer = reader_confirm::confirm(
            window,
            cx,
            "Revert this link move?",
            reader_confirm::Body {
                intro: vec![
                    format!("{} → {}", operation.to, operation.from),
                    "Revert the move and link changes in:".into(),
                ],
                items: operation.files.keys().cloned().collect(),
                outro: vec!["Files edited since this operation will not be overwritten. Original bytes remain available if recovery cannot finish.".into()],
            },
            "Revert",
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.recv().await != Ok(true) {
                // Back to the list the review came from; it only reads.
                let _ = this.update_in_own_window(cx, |this, window, cx| this.recover_link_moves(window, cx));
                return;
            }
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                match this.revert_link_move(&path, &state, window, cx) {
                    Ok(()) => reader_toast::transient("Link move reverted.", window, cx),
                    Err(error) => this.link_notice = Some(format!(
                        "Recovery stopped: {error:#}. Original bytes are retained; resolve the reported file and try again."
                    ).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
