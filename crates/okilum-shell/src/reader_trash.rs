//! System Trash with Undo; only incoming links require a risk confirmation.
use super::*;
use gpui_component::{notification::Notification, WindowExt};
use okilum_core::file_editor::FileEditor;

#[derive(Default)]
pub(super) struct UndoHistory {
    items: Vec<reader_trash_fs::Trashed>,
    redo: Vec<(PathBuf, String)>,
    generation: u64,
    visible: std::rc::Rc<std::cell::Cell<bool>>,
}
struct TrashToast;

const TRASH_TOAST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(8);

fn trash_progress(window: &mut Window, cx: &mut App, message: impl Into<SharedString>) {
    window.push_notification(
        Notification::new()
            .id::<TrashToast>()
            .message(message)
            .placement(Anchor::BottomRight)
            .py_2()
            .autohide(false),
        cx,
    );
}

#[cfg(unix)]
type Inventory = Vec<(PathBuf, u64, u64, u64, i64, i64)>;
#[cfg(windows)]
type Inventory = Vec<(PathBuf, okilum_core::windows_files::Identity, u64, i64, i64)>;
fn inventory(path: &Path) -> anyhow::Result<Inventory> {
    let mut pending = vec![path.to_owned()];
    let mut entries = Vec::new();
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
        #[cfg(unix)]
        let (volume, index, len, seconds, nanos) = reader_trash_fs::stamp(&path, &meta);
        #[cfg(unix)]
        entries.push((path, volume, index, len, seconds, nanos));
        #[cfg(windows)]
        {
            let (identity, len, seconds, nanos) = reader_trash_fs::stamp(&path, &meta)?;
            entries.push((path, identity, len, seconds, nanos));
        }
    }
    entries.sort();
    Ok(entries)
}

use okilum_shell_platform::reader_trash_messages::{
    foreign_vault_notice, in_vault_trash, moved_message, restored_message, same_vault, under,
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

    #[cfg(unix)]
    pub(super) fn delete_created_path(
        &mut self,
        item: Arc<reader_create::CreatedUndo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_path_guarded(item.relative.clone(), Some(item), false, window, cx);
    }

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
        trash_progress(
            window,
            cx,
            format!(
                "Preparing to move to the {}…",
                platform::labels::Os::CURRENT.trash()
            ),
        );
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
            let own_paths = this
                .update(cx, |this, cx| this.trash_editor_paths(&relative, cx))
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
                    let mut pending = vec![scan_root.join(&scan_relative)];
                    let mut count = 0usize;
                    let mut locks = Vec::new();
                    while let Some(path) = pending.pop() {
                        let meta = std::fs::symlink_metadata(&path)?;
                        if meta.is_dir() {
                            for entry in std::fs::read_dir(path)? {
                                pending.push(entry?.path());
                            }
                        } else {
                            count += 1;
                            if !scan_own.iter().any(|own| own == &path)
                                && meta.is_file()
                                && path
                                    .extension()
                                    .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                            {
                                locks.push(FileEditor::reserve_destination(
                                    &path,
                                    &scan_state.join("editor-drafts"),
                                )?);
                            }
                        }
                    }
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
                        trash_progress(
                            window,
                            cx,
                            format!(
                                "Cannot move to the {}: {error:#}",
                                platform::labels::Os::CURRENT.trash()
                            ),
                        );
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
                        let message = if incoming == 1 {
                            "1 link will stop opening this item until you Undo.".to_string()
                        } else {
                            format!("{incoming} links will stop opening this item until you Undo.")
                        };
                        let contents = match count {
                            0 => None,
                            1 => Some("1 file".to_string()),
                            n => Some(format!("{n} files")),
                        };
                        window.open_dialog(cx, move |dialog, _, cx| {
                            let yes = send.clone();
                            let no = send.clone();
                            let close = send.clone();
                            let p = brand::palette(cx);
                            dialog
                                .title(platform::labels::Os::CURRENT.move_to_trash())
                                .width(px(440.))
                                .child(
                                    v_flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(name.clone()),
                                        )
                                        .when(directory, |d| {
                                            d.children(contents.clone().map(|text| {
                                                div().text_sm().text_color(p.text_muted).child(text)
                                            }))
                                        })
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(p.text_muted)
                                                .child(message.clone()),
                                        ),
                                )
                                .on_ok(move |_, _, _| {
                                    let _ = yes.try_send(true);
                                    true
                                })
                                .on_cancel(move |_, _, _| {
                                    let _ = no.try_send(false);
                                    true
                                })
                                .footer({
                                    let yes = send.clone();
                                    let no = send.clone();
                                    h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(
                                            Button::new("cancel-trash")
                                                .debug_selector(|| "cancel-trash".into())
                                                .ghost()
                                                .label("Cancel")
                                                .on_click(move |_, window, cx| {
                                                    let _ = no.try_send(false);
                                                    window.close_dialog(cx);
                                                }),
                                        )
                                        .child(
                                            reader_icon_button(
                                                "confirm-trash",
                                                Icon::default().path("icons/trash.svg"),
                                                platform::labels::Os::CURRENT.move_to_trash(),
                                                cx,
                                            )
                                            .danger()
                                            .debug_selector(|| "confirm-trash".into())
                                            .on_click(
                                                move |_, window, cx| {
                                                    let _ = yes.try_send(true);
                                                    window.close_dialog(cx);
                                                },
                                            ),
                                        )
                                })
                                .on_close(move |_, _, _| {
                                    let _ = close.try_send(false);
                                })
                        });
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
                trash_progress(
                    window,
                    cx,
                    format!("Moving to the {}…", platform::labels::Os::CURRENT.trash()),
                );
                this.trace_trash("trash_system_start", &relative, None, cx);
                this.track_deleted_note(&Default::default(), cx);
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
                let editor = this.take_trash_editors(&relative, cx);
                Some((editor, clear_document))
            });
            let (held_editor, clear_document) = match held {
                Ok(Some(editor)) => editor,
                _ => return,
            };
            let has_editor = !held_editor.is_empty();
            let move_root = root.clone();
            let move_relative = relative.clone();
            let move_creation = creation.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _late_guard = match own_paths.into_iter().find(|_| !has_editor) {
                        Some(path) => Some(FileEditor::reserve_destination(
                            &path,
                            &state.join("editor-drafts"),
                        )?),
                        None => None,
                    };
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
                        if !redo {
                            this.trash_undo.redo.clear();
                        }
                        this.trash_undo.items.push(trashed);
                        this.show_trash_toast(window, cx);
                    }
                    Err(error) => {
                        this.complete_batch_item(Err(format!("{error:#}")));
                        this.trace_trash(
                            "trash_failed",
                            &relative,
                            Some(&format!("{error:#}")),
                            cx,
                        );
                        if this.vault_root == root {
                            Reader::restore_trash_editors(held_editor, cx);
                        }
                        trash_progress(
                            window,
                            cx,
                            format!(
                                "Cannot move to the {}: {error:#}",
                                platform::labels::Os::CURRENT.trash()
                            ),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_trash_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vault_fallback = self.trash_undo.items.last().is_some_and(in_vault_trash);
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
            .rposition(|t| same_vault(&t.root, &self.vault_root))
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
        let trashed = self.trash_undo.items[index].clone();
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
                        this.trash_undo.items.remove(index);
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
        let announced = self.trash_undo.items.last().map(|t| t.root.clone());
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

    fn show_restored_toast(
        &mut self,
        from_vault: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_history_toast(restored_message(from_vault), true, window, cx);
    }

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
        let Some(trashed) = self.trash_undo.items.last() else {
            return;
        };
        let message = foreign_vault_notice(trashed);
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        trash_progress(window, cx, message);
        cx.notify();
    }
}

#[cfg(all(feature = "reader-test-support", not(test), unix))]
impl UndoHistory {
    pub(crate) fn items(&self) -> &[reader_trash_fs::Trashed] {
        &self.items
    }
    pub(crate) fn redo(&self) -> &[(PathBuf, String)] {
        &self.redo
    }
    pub(crate) fn visible(&self) -> bool {
        self.visible.get()
    }
    pub(crate) fn push(&mut self, item: reader_trash_fs::Trashed) {
        self.items.push(item);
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
