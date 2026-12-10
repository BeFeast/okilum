//! System Trash with Undo; only incoming links require a risk confirmation.
use super::*;
use gpui_component::{notification::Notification, WindowExt};
use okilum_core::file_editor::FileEditor;

#[derive(Default)]
pub(super) struct UndoHistory {
    items: Vec<reader_trash_fs::Trashed>,
    /// Items put back by Undo, newest last: (canonical vault root, path).
    /// Redo moves them to Trash again through the same guarded path, so it
    /// picks system Trash or the vault `.trash` exactly as the first move did.
    redo: Vec<(PathBuf, String)>,
    generation: u64,
    visible: std::rc::Rc<std::cell::Cell<bool>>,
}
struct TrashToast;

const TRASH_TOAST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(8);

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

fn under(path: &str, parent: &str) -> bool {
    Path::new(path).starts_with(parent)
}

/// `Trashed.root` is canonical; the open vault root normally is too, but a
/// non-canonical spelling of the same folder must still match.
fn same_vault(trashed_root: &Path, vault_root: &Path) -> bool {
    trashed_root == vault_root
        || vault_root
            .canonicalize()
            .is_ok_and(|root| root == trashed_root)
}

/// The name the tree shows for a trashed item: a note's title (file stem), or
/// the folder or attachment name as is. Never a path or a `.md` suffix.
fn trashed_title(relative: &Path) -> String {
    let name = if relative
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
    {
        relative.file_stem()
    } else {
        relative.file_name()
    };
    name.map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| relative.display().to_string())
}

/// Whether the item went to the vault's own `.trash` because its volume has
/// no system Trash (#1924). Windows always uses the Recycle Bin.
fn in_vault_trash(trashed: &reader_trash_fs::Trashed) -> bool {
    #[cfg(unix)]
    return trashed.in_vault_trash();
    #[cfg(not(unix))]
    {
        let _ = trashed;
        false
    }
}

/// The Undo toast. The vault fallback says why the item is not in system Trash.
fn moved_message(vault_trash: bool) -> String {
    if vault_trash {
        "This disk has no system Trash. Moved to .trash in the vault.".to_owned()
    } else {
        format!("Moved to the {}", platform::labels::Os::CURRENT.trash())
    }
}

/// The Redo toast, naming the Trash the item actually came back from.
fn restored_message(vault_trash: bool) -> String {
    if vault_trash {
        "Restored from .trash in the vault".to_owned()
    } else {
        format!(
            "Restored from the {}",
            platform::labels::Os::CURRENT.trash()
        )
    }
}

/// Undo never restores into a vault other than the open one (#561). The item
/// stays in Trash and the user is told how to get it back.
fn foreign_vault_notice(trashed: &reader_trash_fs::Trashed) -> String {
    let vault = trashed
        .root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| trashed.root.display().to_string());
    let title = trashed_title(&trashed.relative);
    if in_vault_trash(trashed) {
        format!(
            "\u{201c}{title}\u{201d} is in .trash of vault \u{201c}{vault}\u{201d}. \
             Open that vault to Undo."
        )
    } else {
        format!(
            "\u{201c}{title}\u{201d} is in system Trash (from vault \u{201c}{vault}\u{201d}). \
             Open that vault to Undo."
        )
    }
}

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
        let own_path = self
            .pane
            .editing
            .as_ref()
            .filter(|_| under(self.selected_file(), &relative))
            .map(|_| root.join(self.selected_file()));
        self.trash_pending = true;
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        window.push_notification(
            Notification::new()
                .id::<TrashToast>()
                .message(format!(
                    "Preparing to move to the {}…",
                    platform::labels::Os::CURRENT.trash()
                ))
                .placement(Anchor::BottomRight)
                .py_2()
                .autohide(false),
            cx,
        );
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let scan_root = root.clone();
            let scan_relative = relative.clone();
            let scan_own = own_path.clone();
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
                            if scan_own.as_ref() != Some(&path)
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
                        window.push_notification(
                            Notification::new()
                                .id::<TrashToast>()
                                .message(format!(
                                    "Cannot move to the {}: {error:#}",
                                    platform::labels::Os::CURRENT.trash()
                                ))
                                .placement(Anchor::BottomRight)
                                .py_2()
                                .autohide(false),
                            cx,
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
                window.push_notification(
                    Notification::new()
                        .id::<TrashToast>()
                        .message(format!(
                            "Moving to the {}…",
                            platform::labels::Os::CURRENT.trash()
                        ))
                        .placement(Anchor::BottomRight)
                        .py_2()
                        .autohide(false),
                    cx,
                );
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
                let editor = if own_path.as_ref() == Some(&root.join(this.selected_file())) {
                    this.pane.editing.take()
                } else {
                    None
                };
                Some((editor, clear_document))
            });
            let (held_editor, clear_document) = match held {
                Ok(Some(editor)) => editor,
                _ => return,
            };
            let held_path = own_path.clone();
            let has_editor = held_editor.is_some();
            let move_root = root.clone();
            let move_relative = relative.clone();
            let move_creation = creation.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _late_guard = match own_path.filter(|_| !has_editor) {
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
                        if this.vault_root == root && under(this.selected_file(), &relative) {
                            this.pane.editing = None;
                            if clear_document.as_ref().is_some_and(|(rel, generation)| {
                                rel == &this.pane.current_rel
                                    && *generation == this.pane.navigation.generation
                            }) {
                                // The confirmed move has a successful Trash
                                // receipt. Authorize only this document's close;
                                // its contents are recoverable through Undo.
                                this.pane.deleted_note = None;
                                this.continue_deleted_navigation(
                                    Box::new(|this, window, cx| this.show_empty_vault(window, cx)),
                                    window,
                                    cx,
                                );
                            } else {
                                this.show_empty_vault(window, cx);
                            }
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
                        if this.vault_root == root
                            && held_path.as_ref() == Some(&root.join(this.selected_file()))
                            && this.pane.editing.is_none()
                        {
                            this.pane.editing = held_editor;
                        }
                        window.push_notification(
                            Notification::new()
                                .id::<TrashToast>()
                                .message(format!(
                                    "Cannot move to the {}: {error:#}",
                                    platform::labels::Os::CURRENT.trash()
                                ))
                                .placement(Anchor::BottomRight)
                                .py_2()
                                .autohide(false),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_trash_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        let generation = self.trash_undo.generation;
        let visible = std::rc::Rc::new(std::cell::Cell::new(true));
        self.trash_undo.visible = visible.clone();
        let reader = cx.entity().downgrade();
        let announced = self.trash_undo.items.last().map(|t| t.root.clone());
        let vault_fallback = self.trash_undo.items.last().is_some_and(in_vault_trash);
        window.push_notification(
            Notification::new()
                .id::<TrashToast>()
                .message(moved_message(vault_fallback))
                .autohide(false)
                .py_2()
                .placement(Anchor::BottomRight)
                .on_close(move |_, _| visible.set(false))
                .action(move |_, _, cx| {
                    let reader = reader.clone();
                    let announced = announced.clone();
                    reader_icon_button(
                        "undo-trash",
                        IconName::Undo2,
                        reader_shortcuts::hint("Undo", &UndoTrash, cx),
                        cx,
                    )
                    .debug_selector(|| "undo-trash".into())
                    .on_click(move |_, window, cx| {
                        let _ = reader.update(cx, |this, cx| {
                            // The toast announced one vault's item; after a
                            // vault switch it must not undo another vault's.
                            match announced.as_deref() {
                                Some(root) if !same_vault(root, &this.vault_root) => {
                                    this.explain_foreign_trash(window, cx)
                                }
                                _ => this.undo_last_trash(window, cx),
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
                        // `trash_pending` blocked every history change meanwhile.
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

    /// «Restored» with a Redo glyph button. It shares the Trash toast slot, so
    /// Escape, the timer and a new move replace it the same way.
    fn show_restored_toast(
        &mut self,
        from_vault: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        let generation = self.trash_undo.generation;
        let visible = std::rc::Rc::new(std::cell::Cell::new(true));
        self.trash_undo.visible = visible.clone();
        let reader = cx.entity().downgrade();
        window.push_notification(
            Notification::new()
                .id::<TrashToast>()
                .message(restored_message(from_vault))
                .autohide(false)
                .py_2()
                .placement(Anchor::BottomRight)
                .on_close(move |_, _| visible.set(false))
                .action(move |_, _, cx| {
                    let reader = reader.clone();
                    reader_icon_button(
                        "redo-trash",
                        IconName::Redo2,
                        reader_shortcuts::hint("Redo", &RedoTrash, cx),
                        cx,
                    )
                    .debug_selector(|| "redo-trash".into())
                    .on_click(move |_, window, cx| {
                        let _ = reader.update(cx, |this, cx| this.redo_last_trash(window, cx));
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
        let Some(trashed) = self.trash_undo.items.last() else {
            return;
        };
        let message = foreign_vault_notice(trashed);
        // The explanation takes the Trash toast's slot: it replaces the
        // Moved to Trash/Undo toast and any earlier explanation (#626).
        self.trash_undo.visible.set(false);
        self.trash_undo.generation = self.trash_undo.generation.wrapping_add(1);
        window.push_notification(
            Notification::new()
                .id::<TrashToast>()
                .message(message)
                .placement(Anchor::BottomRight)
                .py_2()
                .autohide(false),
            cx,
        );
        cx.notify();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn trash_during_published_warm_refresh_completes_and_undo_restores(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp
            .path()
            .join("Library/Mobile Documents/iCloud~md~obsidian/Documents/Test Vault");
        std::fs::create_dir_all(root.join("Security/Folder")).unwrap();
        std::fs::write(root.join("Security/test.md"), "original").unwrap();
        std::fs::write(root.join("Security/Folder/probe.md"), "folder bytes").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Security/test.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        for relative in ["Security/Folder", "Security/test.md"] {
            reader.update_in(visual, |r, window, cx| {
                r.refresh_inventory(okilum_core::Changes::default(), window, cx);
                let load = r.loading.as_ref().unwrap();
                assert!(
                    load.active && load.warm && load.published,
                    "positive control: real published warm refresh"
                );
                r.delete_path(relative.into(), window, cx);
                assert!(
                    r.trash_pending,
                    "Trash request silently dropped during published warm refresh"
                );
            });
            visual.run_until_parked();
            assert!(
                !root.join(relative).exists(),
                "Trash must complete during refresh"
            );
            reader.read_with(visual, |r, _| {
                assert!(!r.trash_pending);
                assert_eq!(r.trash_undo.items.len(), 1);
            });
            reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
            visual.run_until_parked();
            assert!(root.join(relative).exists());
        }
        assert_eq!(
            std::fs::read(root.join("Security/test.md")).unwrap(),
            b"original"
        );
        assert_eq!(
            std::fs::read(root.join("Security/Folder/probe.md")).unwrap(),
            b"folder bytes"
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn delete_and_undo_publish_inventory_search_and_referrers_without_prepare(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("New.md"), "uniquetrashword").unwrap();
        std::fs::write(root.join("Ref.md"), "[[New]]").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("New.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        let generation = reader.read_with(visual, |v, _| {
            assert_eq!(v.vault.backlinks("New.md").len(), 1);
            v.loading.as_ref().unwrap().generation
        });
        reader.update_in(visual, |v, window, cx| {
            v.delete_path("New.md".into(), window, cx)
        });
        visual.run_until_parked();
        let bounds = visual
            .debug_bounds("confirm-trash")
            .expect("incoming link confirmation");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.loading.as_ref().unwrap().generation, generation);
            assert!(!v.vault.notes.iter().any(|note| note.path == "New.md"));
            assert!(v.vault.backlinks("New.md").is_empty());
            assert!(v
                .searcher
                .as_ref()
                .unwrap()
                .search("uniquetrashword", 10)
                .unwrap()
                .is_empty());
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual.debug_bounds("deleted-note-dont-save").is_none(),
            "our own successful Trash move must not open an external-deletion dialog"
        );
        reader.read_with(visual, |v, _| {
            assert!(v.pane.current_rel.is_empty());
            assert!(v.deleted_current().is_none());
            assert_eq!(v.trash_undo.items.len(), 1);
        });
        let undo = visual
            .debug_bounds("undo-trash")
            .expect("actual Trash Undo action");
        visual.simulate_click(undo.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(
                v.trash_undo.items.is_empty(),
                "positive control: Undo dispatched and restored at {undo:?}, pending={}, notice={:?}",
                v.trash_pending, v.link_notice
            );
            assert_eq!(v.loading.as_ref().unwrap().generation, generation);
            assert!(v.vault.notes.iter().any(|note| note.path == "New.md"));
            assert_eq!(v.vault.backlinks("New.md").len(), 1);
            assert_eq!(
                v.searcher
                    .as_ref()
                    .unwrap()
                    .search("uniquetrashword", 10)
                    .unwrap()
                    .len(),
                1
            );
        });
        assert_eq!(
            std::fs::read_to_string(root.join("New.md")).unwrap(),
            "uniquetrashword"
        );
    }

    #[gpui::test]
    fn trash_of_returned_source_keeps_the_earlier_displayed_copy(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let old = "# Home\n\nonly copy of the earlier displayed version\n";
        let returned = "# Home\n\nexternal returned version\n";
        std::fs::write(root.join("Home.md"), old).unwrap();
        let (reader, visual) = open_reader(cx, &root, temp.path());
        std::fs::remove_file(root.join("Home.md")).unwrap();
        reader.update_in(visual, |r, _, cx| {
            assert!(r.track_deleted_note(&Default::default(), cx));
        });
        std::fs::write(root.join("Home.md"), returned).unwrap();
        reader.update_in(visual, |r, window, cx| {
            assert!(r.track_deleted_note(&Default::default(), cx));
            assert_eq!(r.pane.note_source, old);
            r.delete_path("Home.md".into(), window, cx);
        });
        visual.run_until_parked();
        assert!(!root.join("Home.md").exists());
        reader.read_with(visual, |r, _| {
            assert_eq!(
                r.trash_undo.items.len(),
                1,
                "returned version reached Trash"
            );
            assert_eq!(r.pane.current_rel, "Home.md");
            assert_eq!(
                r.pane.note_source, old,
                "earlier display is still the only copy"
            );
            assert!(r.deleted_current().is_some());
        });
        assert!(
            visual.debug_bounds("deleted-note-dont-save").is_some(),
            "a retained external version still requires the explicit leave decision"
        );
        click(visual, "deleted-note-cancel");
        reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(root.join("Home.md")).unwrap(),
            returned
        );
        reader.update_in(visual, |r, _, cx| {
            assert!(r.track_deleted_note(&Default::default(), cx));
            assert_eq!(
                r.pane.note_source, old,
                "Undo cannot replace the retained display"
            );
            assert_eq!(r.pane.current_rel, "Home.md");
        });
    }

    #[gpui::test]
    fn trash_toast_expires_at_bottom_and_keyboard_undo_survives_dismissal(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("start.md"), "Keep open").unwrap();
        std::fs::write(root.join("gone.md"), "Exact bytes\r\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("start.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        for dismissal in ["timer", "escape", "close"] {
            let trashed = reader_trash_fs::Trashed::test_move(
                &root,
                Path::new("gone.md"),
                &temp.path().join("Trash"),
            );
            reader.update_in(visual, |r, window, cx| {
                window.push_notification(
                    Notification::new()
                        .id::<TrashToast>()
                        .message("Preparing to move to Trash…")
                        .autohide(false),
                    cx,
                );
                let with_progress = window.notifications(cx).len();
                r.trash_undo.items.push(trashed);
                r.show_trash_toast(window, cx);
                assert_eq!(
                    window.notifications(cx).len(),
                    with_progress,
                    "result replaces progress without touching unrelated toasts"
                );
                r.reveal_in_tree("start.md", window, cx);
            });
            visual.run_until_parked();
            let bounds = visual
                .debug_bounds("undo-trash")
                .expect("visible Undo action");
            visual.update(|window, _| {
                assert!(bounds.center().y > window.viewport_size().height / 2.)
            });
            match dismissal {
                "timer" => {
                    visual
                        .executor()
                        .advance_clock(std::time::Duration::from_secs(7));
                    visual.run_until_parked();
                    reader.read_with(visual, |r, _| assert!(r.trash_undo.visible.get()));
                    visual
                        .executor()
                        .advance_clock(std::time::Duration::from_secs(1));
                    visual.run_until_parked();
                }
                "escape" => visual.simulate_keystrokes("escape"),
                _ => {
                    // The stock notification close button invokes this same dismiss method.
                    visual.update(|window, cx| {
                        for note in window.notifications(cx).iter() {
                            note.update(cx, |n, cx| n.dismiss(window, cx));
                        }
                    });
                    visual.run_until_parked();
                    // Notification removal completes after its exit transition.
                    visual
                        .executor()
                        .advance_clock(std::time::Duration::from_secs(1));
                    visual.run_until_parked();
                }
            }
            reader.read_with(visual, |r, _| {
                assert!(!r.trash_undo.visible.get(), "{dismissal}");
                assert_eq!(r.trash_undo.items.len(), 1);
            });
            visual.simulate_keystrokes("secondary-z");
            visual.run_until_parked();
            assert_eq!(
                std::fs::read_to_string(root.join("gone.md")).unwrap(),
                "Exact bytes\r\n"
            );
            reader.read_with(visual, |r, _| assert!(r.trash_undo.items.is_empty()));
        }
    }

    #[test]
    fn foreign_vault_notice_names_the_item_vault_and_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Vault A");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("gone.md"), "x").unwrap();
        let trashed = reader_trash_fs::Trashed::test_move(
            &root,
            Path::new("gone.md"),
            &temp.path().join("Trash"),
        );
        let notice = foreign_vault_notice(&trashed);
        assert_eq!(
            notice,
            "\u{201c}gone\u{201d} is in system Trash (from vault \u{201c}Vault A\u{201d}). \
             Open that vault to Undo."
        );
        assert!(!notice.contains(".md"), "{notice}");
    }

    #[test]
    fn vault_trash_wording_names_where_the_item_is() {
        assert_eq!(
            moved_message(true),
            "This disk has no system Trash. Moved to .trash in the vault."
        );
        assert_eq!(restored_message(true), "Restored from .trash in the vault");
        // Positive control: the system path keeps the platform's own Trash name.
        let trash = platform::labels::Os::CURRENT.trash();
        assert_eq!(moved_message(false), format!("Moved to the {trash}"));
        assert_eq!(
            restored_message(false),
            format!("Restored from the {trash}")
        );
        for text in [moved_message(true), restored_message(true)] {
            assert!(!text.contains('/') && !text.contains(".md"), "{text}");
        }
    }

    #[test]
    fn foreign_vault_notice_for_vault_trash_names_the_vault_trash() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(false));
            }
        }
        let _reset = Reset;
        reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(true));
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("Vault A");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("gone.md"), "x").unwrap();
        let trashed = reader_trash_fs::move_to_trash(&root, Path::new("gone.md")).unwrap();
        assert!(
            trashed.in_vault_trash(),
            "positive control: injected no-Trash"
        );
        assert_eq!(
            foreign_vault_notice(&trashed),
            "\u{201c}gone\u{201d} is in .trash of vault \u{201c}Vault A\u{201d}. \
             Open that vault to Undo."
        );
        trashed.restore().unwrap();
    }

    #[test]
    fn trashed_title_is_the_tree_name_without_md() {
        for (relative, title) in [
            ("Release plan.md", "Release plan"),
            ("Projects/Release plan.MD", "Release plan"),
            ("Projects", "Projects"),
            ("Archive/v1.2", "v1.2"),
            ("Assets/diagram.png", "diagram.png"),
        ] {
            assert_eq!(trashed_title(Path::new(relative)), title, "{relative}");
        }
    }

    #[gpui::test]
    fn undo_after_vault_switch_keeps_the_other_vault_item_in_trash(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let trash = temp.path().join("Trash");
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("start.md"), "# Start").unwrap();
        }
        let a = a.canonicalize().unwrap();
        let b = b.canonicalize().unwrap();
        std::fs::write(a.join("gone.md"), "A bytes\r\n").unwrap();
        std::fs::write(b.join("own.md"), "B bytes").unwrap();
        let opts_for = |root: &Path| Opts {
            vault: Some(root.to_owned()),
            open_path: Some(root.join("start.md")),
            cache_base_override: Some(temp.path().join("os-cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        };
        let in_trash = |name: &str| -> Vec<String> {
            std::fs::read_dir(trash.join("files"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.to_string_lossy().ends_with(name))
                .map(|p| std::fs::read_to_string(p).unwrap())
                .collect()
        };
        let notices = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| window.notifications(cx).len())
        };
        let undo = |visual: &mut VisualTestContext, keyboard: bool| {
            if keyboard {
                visual.simulate_keystrokes("secondary-z");
            } else {
                visual.update(|window, cx| window.draw(cx).clear(cx));
                let button = visual
                    .debug_bounds("undo-trash")
                    .expect("visible Undo action");
                visual.simulate_click(button.center(), Modifiers::default());
            }
            visual.run_until_parked();
        };
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Reader::new(opts_for(&a), window, cx));
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let trashed = reader_trash_fs::Trashed::test_move(&a, Path::new("gone.md"), &trash);
        reader.update_in(visual, |r, window, cx| {
            r.trash_undo.items.push(trashed);
            r.show_trash_toast(window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.start_loading(opts_for(&b), window, cx)
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(r.vault_root, b, "positive control: the switch published B");
            r.reveal_in_tree("start.md", window, cx);
        });
        visual.run_until_parked();
        // Both the still-visible toast button and the keyboard refuse to cross
        // vaults. The explanation replaces the Undo toast and any earlier
        // explanation (#626): one toast, never a stack.
        let with_toast = notices(visual);
        assert!(with_toast >= 1, "positive control: the Undo toast is shown");
        for keyboard in [false, true, true] {
            undo(visual, keyboard);
            // Let a dismissed toast finish its exit transition before counting.
            visual
                .executor()
                .advance_clock(std::time::Duration::from_secs(1));
            visual.run_until_parked();
            assert!(!a.join("gone.md").exists(), "keyboard={keyboard}");
            assert!(!b.join("gone.md").exists(), "keyboard={keyboard}");
            assert_eq!(in_trash("gone.md"), ["A bytes\r\n"], "keyboard={keyboard}");
            assert_eq!(
                notices(visual),
                with_toast,
                "keyboard={keyboard}: explained in place of the Undo toast"
            );
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                visual.debug_bounds("undo-trash").is_none(),
                "keyboard={keyboard}: the Undo toast was replaced"
            );
            reader.read_with(visual, |r, _| {
                assert!(!r.trash_pending);
                assert!(!r.trash_undo.visible.get());
                assert_eq!(r.trash_undo.items.len(), 1);
            });
        }
        // Positive control: B's own item is undone by the same button in B.
        let own = reader_trash_fs::Trashed::test_move(&b, Path::new("own.md"), &trash);
        reader.update_in(visual, |r, window, cx| {
            r.trash_undo.items.push(own);
            r.show_trash_toast(window, cx);
        });
        visual.run_until_parked();
        undo(visual, false);
        assert_eq!(
            std::fs::read_to_string(b.join("own.md")).unwrap(),
            "B bytes"
        );
        assert!(!a.join("gone.md").exists());
        reader.read_with(visual, |r, _| assert_eq!(r.trash_undo.items.len(), 1));
        // Back in A, keyboard Undo restores the scoped item into A.
        reader.update_in(visual, |r, window, cx| {
            r.start_loading(opts_for(&a), window, cx)
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(r.vault_root, a);
            r.reveal_in_tree("start.md", window, cx);
        });
        visual.run_until_parked();
        undo(visual, true);
        assert_eq!(
            std::fs::read_to_string(a.join("gone.md")).unwrap(),
            "A bytes\r\n"
        );
        assert!(!b.join("gone.md").exists());
        assert!(in_trash("gone.md").is_empty());
        reader.read_with(visual, |r, _| assert!(r.trash_undo.items.is_empty()));
    }

    #[gpui::test]
    fn unlinked_folder_moves_without_dialog_and_undo_restores_contents(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Folder/Nested")).unwrap();
        std::fs::write(root.join("Home.md"), "# Home").unwrap();
        std::fs::write(root.join("Folder/Nested/Note.md"), "original\r\n").unwrap();
        std::fs::write(root.join("Folder/image.bin"), [0, 255, 42]).unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Home.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.delete_path("Folder".into(), window, cx)
        });
        visual.run_until_parked();
        assert!(!root.join("Folder").exists());
        assert!(visual.debug_bounds("confirm-trash").is_none());
        reader.read_with(visual, |r, _| assert_eq!(r.trash_undo.items.len(), 1));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let undo = visual
            .debug_bounds("undo-trash")
            .expect("visible Undo after direct folder Trash");
        visual.simulate_click(undo.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(
                !r.trash_pending,
                "Undo must finish before checking restored bytes"
            );
            // The Undo toast was replaced by the Restored/Redo toast.
            assert_eq!(
                r.trash_undo.redo.len(),
                1,
                "The actual Undo button must dispatch its action"
            );
            assert!(
                r.trash_undo.items.is_empty(),
                "Undo must succeed before checking restored bytes: {:?}",
                r.trash_undo.items
            );
        });
        assert_eq!(
            std::fs::read(root.join("Folder/Nested/Note.md")).unwrap(),
            b"original\r\n"
        );
        assert_eq!(
            std::fs::read(root.join("Folder/image.bin")).unwrap(),
            [0, 255, 42]
        );
        reader.read_with(visual, |r, _| assert!(r.trash_undo.items.is_empty()));
    }

    #[gpui::test]
    fn incoming_links_require_confirmation_and_cancel_preserves_source(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("target.md"), "# Target\n").unwrap();
        std::fs::create_dir(root.join("Folder")).unwrap();
        std::fs::write(root.join("Folder/first.md"), "first").unwrap();
        std::fs::write(root.join("source.md"), "[[target]]\n[[Folder/first]]\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("target.md")),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx);
            assert!(reader.pane.editing.is_some());
            reader.delete_path("target.md".into(), window, cx)
        });
        visual.run_until_parked();
        let cancel = visual
            .debug_bounds("cancel-trash")
            .expect("incoming links require confirmation");
        assert!(root.join("target.md").exists());
        visual.simulate_click(cancel.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(!reader.trash_pending);
            assert!(reader.pane.editing.is_some());
        });
        assert_eq!(
            std::fs::read_to_string(root.join("target.md")).unwrap(),
            "# Target\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("source.md")).unwrap(),
            "[[target]]\n[[Folder/first]]\n"
        );
        reader.update_in(visual, |reader, window, cx| {
            reader.delete_path("Folder".into(), window, cx)
        });
        visual.run_until_parked();
        let confirm = visual
            .debug_bounds("confirm-trash")
            .expect("folder with incoming links requires confirmation");
        // A new writer arrived after the displayed count and lock set were built.
        std::fs::write(root.join("Folder/new.md"), "new arrival").unwrap();
        visual.simulate_click(confirm.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(!reader.trash_pending);
            assert!(reader.pane.editing.is_some());
        });
        assert_eq!(
            std::fs::read_to_string(root.join("Folder/first.md")).unwrap(),
            "first"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("Folder/new.md")).unwrap(),
            "new arrival"
        );
    }

    fn open_reader<'a>(
        cx: &'a mut TestAppContext,
        root: &Path,
        temp: &Path,
    ) -> (Entity<Reader>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.to_owned()),
                        note: Some("Home.md".into()),
                        index_dir: Some(temp.join("cache")),
                        session_directory: Some(temp.join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        (reader, visual)
    }

    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("visible {selector} action"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }

    /// #1924 regression: a volume without system Trash (NFS/SMB on macOS)
    /// moves the note to the vault `.trash`, keeps it out of the tree and
    /// search, and Undo/Redo round-trip it through the same vault `.trash`.
    /// Before the fix there was no Redo and Undo left empty `.trash` folders.
    #[gpui::test]
    fn no_volume_trash_uses_vault_trash_with_undo_and_redo(cx: &mut TestAppContext) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(false));
            }
        }
        let _reset = Reset;
        reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(true));
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Projects")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("Home.md"), "# Home").unwrap();
        let note = root.join("Projects/Plan.md");
        let bytes = "uniquenfsword\r\n";
        std::fs::write(&note, bytes).unwrap();
        let (reader, visual) = open_reader(cx, &root, temp.path());
        let vault_trash_copies = || -> Vec<PathBuf> {
            let mut found = Vec::new();
            let mut pending = vec![root.join(".trash")];
            while let Some(dir) = pending.pop() {
                for entry in std::fs::read_dir(&dir).into_iter().flatten() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        pending.push(path);
                    } else {
                        found.push(path);
                    }
                }
            }
            found
        };
        let assert_trashed = |reader: &Entity<Reader>, visual: &mut VisualTestContext| {
            assert!(!note.exists());
            let copies = vault_trash_copies();
            assert_eq!(copies.len(), 1, "{copies:?}");
            assert!(copies[0].ends_with("Projects/Plan.md"), "{copies:?}");
            assert_eq!(std::fs::read_to_string(&copies[0]).unwrap(), bytes);
            reader.read_with(visual, |r, _| {
                assert!(!r.trash_pending);
                let item = r.trash_undo.items.last().expect("Undo history");
                assert!(item.in_vault_trash(), "fallback selected");
                assert!(r
                    .vault
                    .entries
                    .iter()
                    .all(|e| !e.path.starts_with(".trash")));
                assert!(!r.vault.notes.iter().any(|n| n.path.ends_with("Plan.md")));
                assert!(r
                    .searcher
                    .as_ref()
                    .unwrap()
                    .search("uniquenfsword", 10)
                    .unwrap()
                    .is_empty());
            });
        };
        let assert_restored = |reader: &Entity<Reader>, visual: &mut VisualTestContext| {
            assert_eq!(std::fs::read_to_string(&note).unwrap(), bytes);
            assert!(vault_trash_copies().is_empty());
            assert_eq!(
                std::fs::read_dir(root.join(".trash")).unwrap().count(),
                0,
                "Undo left empty folders in vault .trash"
            );
            reader.read_with(visual, |r, _| {
                assert!(!r.trash_pending);
                assert!(r.trash_undo.items.is_empty());
                assert_eq!(r.trash_undo.redo.len(), 1);
                assert!(r.vault.notes.iter().any(|n| n.path == "Projects/Plan.md"));
                assert_eq!(
                    r.searcher
                        .as_ref()
                        .unwrap()
                        .search("uniquenfsword", 10)
                        .unwrap()
                        .len(),
                    1
                );
            });
        };
        reader.update_in(visual, |r, window, cx| {
            r.delete_path("Projects/Plan.md".into(), window, cx)
        });
        visual.run_until_parked();
        assert_trashed(&reader, visual);
        // Undo by the toast's own button, Redo by the restored toast's button.
        click(visual, "undo-trash");
        assert_restored(&reader, visual);
        click(visual, "redo-trash");
        assert_trashed(&reader, visual);
        reader.read_with(visual, |r, _| assert!(r.trash_undo.redo.is_empty()));
        // Keyboard Undo and Redo after the toasts are gone.
        reader.update_in(visual, |r, window, cx| {
            r.reveal_in_tree("Home.md", window, cx);
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("secondary-z");
        visual.run_until_parked();
        assert_restored(&reader, visual);
        reader.update_in(visual, |r, window, cx| {
            r.dismiss_trash_toast(window, cx);
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-shift-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-y");
        visual.run_until_parked();
        assert_trashed(&reader, visual);
        // A fresh move starts a new history: Redo has nothing left to redo.
        visual.simulate_keystrokes("secondary-z");
        visual.run_until_parked();
        assert_restored(&reader, visual);
        std::fs::write(root.join("Other.md"), "other").unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.refresh_inventory(okilum_core::Changes::default(), window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.delete_path("Other.md".into(), window, cx)
        });
        visual.run_until_parked();
        assert!(!root.join("Other.md").exists());
        reader.read_with(visual, |r, _| assert!(r.trash_undo.redo.is_empty()));
        reader.update_in(visual, |r, window, cx| r.redo_last_trash(window, cx));
        visual.run_until_parked();
        assert_eq!(std::fs::read_to_string(&note).unwrap(), bytes);
    }

    /// Positive control for the system path: no injection, so the item goes
    /// to the freedesktop Trash, and Redo sends it there again.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn system_trash_undo_and_redo_never_use_vault_trash(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("Home.md"), "# Home").unwrap();
        std::fs::write(root.join("Local.md"), "local bytes").unwrap();
        let (reader, visual) = open_reader(cx, &root, temp.path());
        reader.update_in(visual, |r, window, cx| {
            r.delete_path("Local.md".into(), window, cx)
        });
        visual.run_until_parked();
        assert!(!root.join("Local.md").exists());
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_undo.items.last().unwrap().in_vault_trash())
        });
        click(visual, "undo-trash");
        assert_eq!(
            std::fs::read_to_string(root.join("Local.md")).unwrap(),
            "local bytes"
        );
        click(visual, "redo-trash");
        assert!(!root.join("Local.md").exists());
        assert!(
            !root.join(".trash").exists(),
            "system path used vault .trash"
        );
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_undo.items.last().unwrap().in_vault_trash())
        });
        reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(root.join("Local.md")).unwrap(),
            "local bytes"
        );
    }
}
