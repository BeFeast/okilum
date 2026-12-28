//! System Trash with Undo; only incoming links require a risk confirmation.
use super::*;
use gpui_component::{notification::Notification, WindowExt};
use okilum_core::file_editor::FileEditor;

#[derive(Default)]
pub(super) struct UndoHistory {
    items: Vec<(
        reader_trash_fs::Trashed,
        Vec<reader_open_drafts::TrashedListedWindow>,
    )>,
    /// Items put back by Undo, newest last: (canonical vault root, path).
    /// Redo moves them to Trash again through the same guarded path, so it
    /// picks system Trash or the vault `.trash` exactly as the first move did.
    redo: Vec<(PathBuf, String)>,
    generation: u64,
    visible: std::rc::Rc<std::cell::Cell<bool>>,
}
use okilum_shell_platform::reader_trash_dialog::{
    trash_progress, TrashToast, TRASH_TOAST_LIFETIME,
};
use okilum_shell_platform::reader_trash_inventory::{inventory, relative_paths, reserve_notes};
use okilum_shell_platform::reader_trash_messages::{
    cannot_move_message, folder_file_count, foreign_vault_notice, in_vault_trash,
    link_stop_message, moved_message, moving_message, preparing_message, restored_message,
    same_vault, under,
};

impl Reader {
    fn trace_trash(&self, phase: &'static str, path: &str, reason: Option<&str>, cx: &App) {
        #[cfg(test)]
        diagnostic_error!("Trash diagnostic: phase={phase}, path={path:?}, reason={reason:?}");
        if let Some(trace) = self
            .loading
            .as_ref()
            .and_then(|l| l.opts.diagnostics.clone())
            .or_else(|| reader_diagnostics::trace(cx))
        {
            trace.event(phase, serde_json::json!({"path": path, "reason": reason}));
        }
    }

    fn trash_blocked(&self, path: &str, reason: &str, window: &mut Window, cx: &mut App) {
        self.complete_batch_item(Err(reason.to_owned()));
        self.trace_trash("trash_blocked", path, Some(reason), cx);
        reader_toast::transient(reason.to_owned(), window, cx);
    }

    pub(super) fn delete_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.tree_focus.contains_focused(window, cx) && self.tree.selected_paths().len() > 1 {
            self.open_batch_dialog(reader_batch::Kind::Trash, window, cx);
            return;
        }
        let path = if self.tree_focus.contains_focused(window, cx) {
            self.tree.cursor.clone().unwrap_or_default()
        } else {
            self.selected_file().to_owned()
        };
        self.delete_path(path, window, cx);
    }

    pub(super) fn delete_path(
        &mut self,
        relative: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        self.delete_path_guarded(relative, None, false, window, cx);
    }

    /// Windows undoes a creation through `windows_files::undo_created`
    /// (`reader_creation_undo_windows`), which removes the unchanged item
    /// instead of filling the Recycle Bin.
    #[cfg(unix)]
    pub(super) fn delete_created_path(
        &mut self,
        item: Arc<reader_create::CreatedUndo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_path_guarded(item.relative.clone(), Some(item), false, window, cx);
    }

    /// `redo` re-applies a move the user already made and undid: it keeps the
    /// rest of the Redo history, while a fresh move starts a new history.
    fn delete_path_guarded(
        &mut self,
        relative: String,
        creation: Option<Arc<reader_create::CreatedUndo>>,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.batch.running && !self.batch.dispatching {
            reader_toast::transient(
                "A batch is running. Stop it before another file operation.",
                window,
                cx,
            );
            return;
        }
        self.trace_trash("trash_requested", &relative, None, cx);
        let blocked = if relative.is_empty() {
            Some("Select a file or folder first")
        } else if okilum_core::note_symlink::is_vault_symlink_note(
            &self.vault_root,
            Path::new(&relative),
        ) {
            Some(okilum_core::note_symlink::LINK_TRASH_REFUSED)
        } else if self.trash_pending
            || self.note_move_pending
            || (self.batch.running && !self.batch.dispatching)
        {
            Some("Another file operation is still running. Please wait")
        } else if self
            .loading
            .as_ref()
            .is_some_and(|l| l.active && !(l.warm && l.published))
        {
            Some("The vault is still opening. Please try moving to Trash when it is ready")
        } else {
            None
        };
        if let Some(reason) = blocked {
            self.trash_blocked(&relative, reason, window, cx);
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            self.trash_blocked(
                &relative,
                "Recovery storage is unavailable. The item was kept",
                window,
                cx,
            );
            return;
        };
        if creation.is_some() && self.source_is_dirty(cx) {
            self.trash_blocked(
                &relative,
                "Finish editing before undoing creation; your note was kept",
                window,
                cx,
            );
            return;
        }
        if !self.save_source(cx) {
            self.trash_blocked(
                &relative,
                "Unsaved changes could not be saved. The item was kept",
                window,
                cx,
            );
            return;
        }
        self.save_editors_for_move(true, cx);
        if creation.is_none() {
            self.invalidate_creation_undo(window, cx);
        }
        let root = self.vault_root.clone();
        let directory = root.join(&relative).is_dir();
        let targets: Vec<_> = self
            .vault
            .entries
            .iter()
            .filter(|e| under(&e.path, &relative))
            .map(|e| e.path.clone())
            .collect();
        let incoming: usize = targets
            .iter()
            .map(|path| {
                self.vault
                    .backlinks(path)
                    .iter()
                    .filter(|link| !under(&link.path, &relative))
                    .count()
            })
            .sum();
        self.trash_pending = true;
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        trash_progress(window, cx, preparing_message());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            for _ in 0..reader_move::SAVE_POLLS {
                if !this
                    .update(cx, |r, cx| r.save_editors_for_move(false, cx))
                    .unwrap_or(false)
                {
                    break;
                }
                cx.background_executor().timer(reader_move::SAVE_POLL).await;
            }
            let checked = this.update_in_own_window(cx, |this, window, cx| {
                this.check_move_editors(std::slice::from_ref(&relative), cx)
                    .map_err(|error| {
                        this.trash_pending = false;
                        let reason = format!("{error:#}");
                        this.link_notice = Some(reason.clone().into());
                        this.trash_blocked(&relative, &reason, window, cx);
                    })
                    .is_ok()
            });
            if !matches!(checked, Ok(true)) {
                let _ = this.update(cx, |this, _| this.trash_pending = false);
                return;
            }
            let mut own_paths = this
                .update(cx, |this, cx| this.trash_paths(&relative, cx))
                .unwrap_or_default();
            let scan_root = root.clone();
            let scan_relative = relative.clone();
            let scan_own = own_paths.clone();
            let scan_state = state.clone();
            let scan_creation = creation.clone();
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    if let Some(item) = &scan_creation {
                        item.verify()?;
                    }
                    let before = inventory(&scan_root.join(&scan_relative))?;
                    let (count, locks) = reserve_notes(
                        &scan_root.join(&scan_relative),
                        &scan_own,
                        &scan_state.join("editor-drafts"),
                    )?;
                    anyhow::ensure!(
                        inventory(&scan_root.join(&scan_relative))? == before,
                        "The item changed while preparing to move it. Try again"
                    );
                    Ok::<_, anyhow::Error>((count, locks, before))
                })
                .await;
            let (count, _locks, before) = match prepared {
                Ok(value) => value,
                Err(error) => {
                    let _ = this.update_in_own_window(cx, |this, window, cx| {
                        this.trash_pending = false;
                        this.complete_batch_item(Err(format!("{error:#}")));
                        this.trace_trash(
                            "trash_failed",
                            &relative,
                            Some(&format!("{error:#}")),
                            cx,
                        );
                        trash_progress(window, cx, cannot_move_message(&format!("{error:#}")));
                        cx.notify();
                    });
                    return;
                }
            };
            if incoming > 0 && creation.is_none() {
                let (send, receive) = async_channel::bounded(1);
                let shown = this
                    .update_in_own_window(cx, |this, window, cx| {
                        window.remove_notification::<TrashToast>(cx);
                        if this.vault_root != root {
                            this.trash_pending = false;
                            this.trash_blocked(
                                &relative,
                                "The vault changed. Nothing was moved",
                                window,
                                cx,
                            );
                            return false;
                        }
                        let name = Path::new(&relative)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy();
                        let name = if directory {
                            name.to_string()
                        } else {
                            name.strip_suffix(".md").unwrap_or(&name).to_string()
                        };
                        okilum_shell_platform::reader_trash_dialog::open_link_dialog(
                            window,
                            cx,
                            name,
                            directory,
                            folder_file_count(count),
                            link_stop_message(incoming),
                            send.clone(),
                        );
                        true
                    })
                    .unwrap_or(false);
                if !shown || receive.recv().await != Ok(true) {
                    let _ = this.update_in_own_window(cx, |this, window, cx| {
                        this.trash_pending = false;
                        this.trash_blocked(
                            &relative,
                            "Move to Trash cancelled; the item was kept",
                            window,
                            cx,
                        );
                        cx.notify();
                    });
                    return;
                }
            }
            let held = this.update_in_own_window(cx, |this, window, cx| {
                let dirty_creation = creation.is_some() && this.source_is_dirty(cx);
                if this.vault_root != root || dirty_creation || !this.save_source(cx) {
                    window.remove_notification::<TrashToast>(cx);
                    this.trash_pending = false;
                    this.trash_blocked(
                        &relative,
                        if dirty_creation {
                            "Finish editing before undoing creation; your note was kept"
                        } else {
                            "The vault or unsaved edits changed. Nothing was moved"
                        },
                        window,
                        cx,
                    );
                    cx.notify();
                    return None;
                }
                if let Err(error) = this.check_move_editors(std::slice::from_ref(&relative), cx) {
                    window.remove_notification::<TrashToast>(cx);
                    this.trash_pending = false;
                    let reason = format!("{error:#}");
                    this.link_notice = Some(reason.clone().into());
                    this.trash_blocked(&relative, &reason, window, cx);
                    cx.notify();
                    return None;
                }
                trash_progress(window, cx, moving_message());
                this.trace_trash("trash_system_start", &relative, None, cx);
                this.track_deleted_note(&Default::default(), cx);
                // An already retained external version is still the only copy
                // of that displayed text. Explicit Trash must not discard it.
                let clear_document = (this.deleted_current().is_none()
                    && this.pane.file_preview.is_none()
                    && !this.pane.current_rel.is_empty()
                    && under(&this.pane.current_rel, &relative))
                .then(|| {
                    (
                        this.pane.current_rel.clone(),
                        this.pane.navigation.generation,
                    )
                });
                let editor = this.take_trash_editors(&relative, &mut own_paths, cx);
                Some((editor, clear_document))
            });
            let (held_editor, clear_document) = match held {
                Ok(Some(editor)) => editor,
                _ => return,
            };
            let trashed_paths = relative_paths(&root, &before);
            let move_root = root.clone();
            let move_relative = relative.clone();
            let move_creation = creation.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let drafts = state.join("editor-drafts");
                    let guards = own_paths.iter();
                    let _late_guards = guards
                        .map(|path| FileEditor::reserve_destination(path, &drafts))
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    anyhow::ensure!(
                        inventory(&move_root.join(&move_relative))? == before,
                        "The item changed since confirmation. Nothing was moved; try again"
                    );
                    if let Some(item) = &move_creation {
                        item.verify()?;
                    }
                    reader_trash_fs::move_to_trash(&move_root, Path::new(&move_relative))
                })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                this.trash_pending = false;
                match result {
                    Ok(trashed) => {
                        this.complete_batch_item(Ok(()));
                        this.trace_trash("trash_done", &relative, None, cx);
                        if creation.as_ref().is_some_and(|completed| {
                            this.creation_undo
                                .as_ref()
                                .is_some_and(|current| Arc::ptr_eq(current, completed))
                        }) {
                            this.invalidate_creation_undo(window, cx);
                        }
                        if this.vault_root == root {
                            let mut changes = okilum_core::Changes::default();
                            if directory {
                                changes.directories.insert(relative.clone());
                            } else {
                                changes.removed.insert(relative.clone());
                            }
                            this.queue_vault_mutation(changes, cx);
                        }
                        if this.vault_root == root
                            && under(this.selected_file(), &relative)
                            && clear_document.as_ref().is_some_and(|(rel, generation)| {
                                rel == &this.pane.current_rel
                                    && *generation == this.pane.navigation.generation
                            })
                        {
                            this.pane.editing = None;
                            // The confirmed move has a successful Trash
                            // receipt. Authorize only this document's close;
                            // its contents are recoverable through Undo.
                            this.pane.deleted_note = None;
                            this.continue_deleted_navigation(
                                Box::new(|this, window, cx| this.show_empty_vault(window, cx)),
                                window,
                                cx,
                            );
                        }
                        if this.vault_root == root {
                            this.close_trash_panes(&relative, window, cx);
                        }
                        let removed_listed =
                            this.remove_trashed_listed_notes(&root, &trashed_paths, cx);
                        if !redo {
                            this.trash_undo.redo.clear();
                        }
                        this.trash_undo.items.push((trashed, removed_listed));
                        this.show_trash_toast(window, cx);
                    }
                    Err(error) => {
                        let trashed_without_undo = error
                            .chain()
                            .any(|cause| cause.is::<reader_trash_fs::TrashedWithoutUndo>());
                        this.complete_batch_item(Err(format!("{error:#}")));
                        this.trace_trash(
                            "trash_failed",
                            &relative,
                            Some(&format!("{error:#}")),
                            cx,
                        );
                        if trashed_without_undo {
                            if this.vault_root == root {
                                let mut changes = okilum_core::Changes::default();
                                if directory {
                                    changes.directories.insert(relative.clone());
                                } else {
                                    changes.removed.insert(relative.clone());
                                }
                                this.queue_vault_mutation(changes, cx);
                                this.close_trash_panes(&relative, window, cx);
                            }
                            this.remove_trashed_listed_notes(&root, &trashed_paths, cx);
                        } else if this.vault_root == root {
                            this.restore_trash_editors(held_editor, cx);
                        }
                        trash_progress(window, cx, cannot_move_message(&format!("{error:#}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_trash_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vault_fallback = self
            .trash_undo
            .items
            .last()
            .is_some_and(|(item, _)| in_vault_trash(item));
        self.show_history_toast(moved_message(vault_fallback), false, window, cx);
    }

    pub(super) fn dismiss_trash_toast(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.trash_undo.visible.replace(false) {
            return false;
        }
        window.remove_notification::<TrashToast>(cx);
        true
    }

    /// Undo history is scoped to the open vault: items trashed from another
    /// vault stay in system Trash until that vault is open again.
    pub(super) fn undo_last_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.trash_undo.items.is_empty() || self.trash_pending {
            self.trash_blocked(
                "",
                if self.trash_pending {
                    "Another file operation is still running. Please wait"
                } else {
                    "There is no move to Trash to undo in this session"
                },
                window,
                cx,
            );
            return;
        }
        let Some(index) = self
            .trash_undo
            .items
            .iter()
            .rposition(|(t, _)| same_vault(&t.root, &self.vault_root))
        else {
            self.trace_trash(
                "trash_blocked",
                "",
                Some("Undo belongs to another vault"),
                cx,
            );
            self.explain_foreign_trash(window, cx);
            return;
        };
        let trashed = self.trash_undo.items[index].0.clone();
        let Some(state) = self.session_directory.clone() else {
            self.trash_blocked(
                "",
                "Recovery storage is unavailable. The item remains in Trash",
                window,
                cx,
            );
            return;
        };
        let restored_root = trashed.root.clone();
        let restored_path = trashed.relative.clone();
        let restored_from_vault = in_vault_trash(&trashed);
        self.dismiss_trash_toast(window, cx);
        self.trash_pending = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _guard = if trashed
                        .relative
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                    {
                        Some(FileEditor::reserve_destination(
                            &trashed.root.join(&trashed.relative),
                            &state.join("editor-drafts"),
                        )?)
                    } else {
                        None
                    };
                    trashed
                        .restore()
                        .map(|()| trashed.root.join(&trashed.relative).is_dir())
                })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                this.trash_pending = false;
                this.trace_trash(
                    if result.is_ok() {
                        "trash_undo_done"
                    } else {
                        "trash_failed"
                    },
                    &restored_path.to_string_lossy(),
                    result.as_ref().err().map(|e| format!("{e:#}")).as_deref(),
                    cx,
                );
                if let Ok(directory) = &result {
                    if this.vault_root == restored_root {
                        let mut changes = okilum_core::Changes::default();
                        if *directory {
                            changes
                                .directories
                                .insert(okilum_core::vault::note_path(&restored_path));
                        } else {
                            changes
                                .changed
                                .insert(okilum_core::vault::note_path(&restored_path));
                        }
                        this.queue_vault_mutation(changes, cx);
                    }
                }
                match result {
                    Ok(_) => {
                        // `trash_pending` blocked every history change meanwhile.
                        let (_, listed) = this.trash_undo.items.remove(index);
                        this.restore_trashed_listed_notes(&restored_root, listed, cx);
                        this.trash_undo.redo.push((
                            restored_root.clone(),
                            restored_path.to_string_lossy().into_owned(),
                        ));
                        this.show_restored_toast(restored_from_vault, window, cx);
                    }
                    Err(error) => {
                        reader_toast::error(format!("Cannot Undo: {error:#}"), window, cx)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_history_toast(
        &mut self,
        message: String,
        redo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        let generation = self.trash_undo.generation;
        let visible = std::rc::Rc::new(std::cell::Cell::new(true));
        self.trash_undo.visible = visible.clone();
        let reader = cx.entity().downgrade();
        let announced = self.trash_undo.items.last().map(|(t, _)| t.root.clone());
        window.push_notification(
            Notification::new()
                .id::<TrashToast>()
                .message(message)
                .autohide(false)
                .py_2()
                .placement(Anchor::BottomRight)
                .on_close(move |_, _| visible.set(false))
                .action(move |_, _, cx| {
                    let reader = reader.clone();
                    let announced = announced.clone();
                    let (id, icon, hint) = if redo {
                        (
                            "redo-trash",
                            IconName::Redo2,
                            reader_shortcuts::hint("Redo", &RedoTrash, cx),
                        )
                    } else {
                        (
                            "undo-trash",
                            IconName::Undo2,
                            reader_shortcuts::hint("Undo", &UndoTrash, cx),
                        )
                    };
                    reader_icon_button(id, icon, hint, cx)
                        .debug_selector(move || id.into())
                        .on_click(move |_, window, cx| {
                            let _ = reader.update(cx, |this, cx| {
                                if redo {
                                    this.redo_last_trash(window, cx);
                                } else {
                                    match announced.as_deref() {
                                        // The toast announced one vault's item; after a
                                        // vault switch it must not undo another vault's.
                                        Some(root) if !same_vault(root, &this.vault_root) => {
                                            this.explain_foreign_trash(window, cx)
                                        }
                                        _ => this.undo_last_trash(window, cx),
                                    }
                                }
                            });
                        })
                }),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(TRASH_TOAST_LIFETIME).await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this.trash_undo.generation == generation {
                    this.dismiss_trash_toast(window, cx);
                }
            });
        })
        .detach();
    }

    /// «Restored» with a Redo glyph button. It shares the Trash toast slot, so
    /// Escape, the timer and a new move replace it the same way.
    fn show_restored_toast(
        &mut self,
        from_vault: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_history_toast(restored_message(from_vault), true, window, cx);
    }

    /// Redo the last undone move to Trash in the open vault. It runs the full
    /// guarded move again (save, inventory, link confirmation), so the item
    /// goes to system Trash, or to the vault `.trash` when the volume has none.
    pub(super) fn redo_last_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.trash_pending || self.note_move_pending {
            self.trash_blocked(
                "",
                "Another file operation is still running. Please wait",
                window,
                cx,
            );
            return;
        }
        let Some(index) = self
            .trash_undo
            .redo
            .iter()
            .rposition(|(root, _)| same_vault(root, &self.vault_root))
        else {
            self.trash_blocked(
                "",
                if self.trash_undo.redo.is_empty() {
                    "There is no move to Trash to redo in this session"
                } else {
                    "Redo belongs to another vault. Open that vault to Redo"
                },
                window,
                cx,
            );
            return;
        };
        let (_, relative) = self.trash_undo.redo.remove(index);
        self.dismiss_trash_toast(window, cx);
        self.delete_path_guarded(relative, None, true, window, cx);
    }

    fn explain_foreign_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((trashed, _)) = self.trash_undo.items.last() else {
            return;
        };
        let message = foreign_vault_notice(trashed);
        // The explanation takes the Trash toast's slot: it replaces the
        // Moved to Trash/Undo toast and any earlier explanation (#626).
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        trash_progress(window, cx, message);
        cx.notify();
    }
}

#[cfg(all(feature = "reader-test-support", not(test), unix))]
impl UndoHistory {
    pub(crate) fn items(&self) -> Vec<reader_trash_fs::Trashed> {
        self.items.iter().map(|(item, _)| item.clone()).collect()
    }
    pub(crate) fn redo(&self) -> &[(PathBuf, String)] {
        &self.redo
    }
    pub(crate) fn visible(&self) -> bool {
        self.visible.get()
    }
    pub(crate) fn push(&mut self, item: reader_trash_fs::Trashed) {
        self.items.push((item, Vec::new()));
    }
}

#[cfg(all(feature = "reader-test-support", not(test), unix))]
impl Reader {
    pub(crate) fn fixture_show_trash_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_trash_toast(window, cx);
    }

    pub(crate) fn fixture_push_trash_progress(&self, window: &mut Window, cx: &mut App) {
        window.push_notification(
            Notification::new()
                .id::<TrashToast>()
                .message("Preparing to move to Trash…")
                .autohide(false),
            cx,
        );
    }
}
