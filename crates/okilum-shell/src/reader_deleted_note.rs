//! An open note deleted outside Okilum (#1986).
//!
//! A file manager, `git checkout`, sync or a script can delete the note on
//! screen. Its contents are then only in this window: the Reader's rendered
//! source, or the editor's buffer. Okilum says so without a modal: a
//! persistent notice over the note offers Restore (write it back at its own
//! place) and Save as…, and the header strikes the title through. Leaving it
//! asks first in Read, Source and Live Preview. Recovery drafts remain a
//! fallback, not a substitute for the choice to save, discard or stay.
//!
//! When the file returns at the same place (a branch switch back), the notice
//! goes away. If it returns with different contents, the window keeps showing
//! what it had and offers to reload the version on disk; it never silently
//! replaces the only copy of the old contents. In the editor the existing
//! conflict view already offers Reload / Keep my version for that case.
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
mod navigation;

use super::*;
use gpui_component::{notification::Notification, WindowExt};

struct DeletedNotice;

/// What is on disk at the note's own place now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disk {
    /// Nothing: the contents are only in this window.
    Missing,
    /// A file is back, with other contents than the window shows (Read).
    Different,
}

pub(super) struct DeletedNote {
    root: PathBuf,
    rel: String,
    /// The source the Reader showed when the file went away. While editing,
    /// the editor's buffer is used instead: it may have changed since.
    contents: String,
    pub(super) disk: Disk,
}

/// The answer to «leave a deleted note?».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leave {
    SaveAs,
    DontSave,
    Cancel,
}

pub(super) type Continue = Box<dyn FnOnce(&mut Reader, &mut Window, &mut Context<Reader>)>;

/// The question asked before a deleted note's contents are left behind.
/// Escape, the close button and Cancel answer Cancel; Enter answers nothing.
fn ask_leave(
    window: &mut Window,
    cx: &mut App,
    title: String,
    disk: Disk,
) -> async_channel::Receiver<Leave> {
    let text = match disk {
        Disk::Missing => format!(
            "«{title}» was deleted from disk. Its contents are only in Okilum now and will be lost if you leave without saving."
        ),
        Disk::Different => format!(
            "«{title}» came back on disk with different contents. The version on screen is only in Okilum now and will be lost if you leave without saving."
        ),
    };
    let (send, receive) = async_channel::bounded(1);
    window.open_dialog(cx, move |dialog, _, _| {
        let cancel = send.clone();
        let close = send.clone();
        let footer_cancel = send.clone();
        let dont_save = send.clone();
        let save_as = send.clone();
        dialog
            .title("Save this note’s contents?")
            .width(px(480.))
            .child(v_flex().gap_2().child(div().text_sm().child(text.clone())))
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, _| {
                let _ = cancel.try_send(Leave::Cancel);
                true
            })
            .on_close(move |_, _, _| {
                let _ = close.try_send(Leave::Cancel);
            })
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("deleted-note-cancel")
                            .debug_selector(|| "deleted-note-cancel".into())
                            .ghost()
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                let _ = footer_cancel.try_send(Leave::Cancel);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("deleted-note-dont-save")
                            .debug_selector(|| "deleted-note-dont-save".into())
                            .ghost()
                            .label("Don’t Save")
                            .on_click(move |_, window, cx| {
                                let _ = dont_save.try_send(Leave::DontSave);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("deleted-note-save-as")
                            .debug_selector(|| "deleted-note-save-as".into())
                            .primary()
                            .label("Save As…")
                            .on_click(move |_, window, cx| {
                                let _ = save_as.try_send(Leave::SaveAs);
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
    receive
}

fn save_icon() -> Icon {
    Icon::default().path(SharedString::from(okilum_shell_kit::lucide::asset_path(
        "save",
    )))
}

pub(super) use okilum_shell_platform::reader_untitled::save_new_copy;

impl Reader {
    /// The deleted-note state for the note on screen, if any.
    pub(super) fn deleted_current(&self) -> Option<&DeletedNote> {
        self.pane.deleted_note.as_ref().filter(|deleted| {
            deleted.root == self.vault_root
                && deleted.rel == self.pane.current_rel
                && self.pane.file_preview.is_none()
        })
    }

    /// The contents that exist only in this window: the editor's buffer, or
    /// the source the Reader showed.
    fn deleted_contents(&self, cx: &App) -> Option<String> {
        let deleted = self.deleted_current()?;
        Some(
            self.source_text(cx)
                .unwrap_or_else(|| deleted.contents.clone()),
        )
    }

    /// Inventory reconciliation of the note on screen. Looks at the note's own
    /// place and records whether it went away or came back. Returns true when
    /// the displayed document must be kept as it is: its file is gone, or came
    /// back different and the person has not chosen to reload it.
    pub(super) fn track_deleted_note(
        &mut self,
        sources: &std::collections::HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pane.deleted_note.is_some() && self.deleted_current().is_none() {
            self.pane.deleted_note = None;
        }
        // The generated AI digest has no file of its own (#3354).
        if self.is_generated_ai_digest() {
            return false;
        }
        if self.pane.current_rel.is_empty()
            || self.pane.file_preview.is_some()
            || self.pane.outside_link
            || !self.document_ready()
        {
            return false;
        }
        let path = self.vault_root.join(&self.pane.current_rel);
        let on_disk = match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            // An unreadable or redirected return cannot authorize replacing
            // the retained buffer or dropping its navigation guard.
            Err(_) => return self.deleted_current().is_some(),
            Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
                return self.deleted_current().is_some();
            }
            Ok(_) => match self.deleted_current() {
                // A worker snapshot can predate the deletion/return. It cannot
                // prove that the retained contents are back on disk now.
                Some(_) => match std::fs::read_to_string(&path) {
                    Ok(text) => Some(text),
                    Err(_) => return true,
                },
                None => match sources.get(&self.pane.current_rel) {
                    Some(raw) => Some(raw.clone()),
                    None => return false,
                },
            },
        };
        self.track_deleted_observation(on_disk, cx)
    }

    /// A worker's checked observation; publication never reads source on the UI.
    pub(super) fn track_deleted_observation(
        &mut self,
        on_disk: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        // Still in its place: nothing to track, nothing to redraw (#4359).
        let in_place = on_disk.is_some() && self.pane.deleted_note.is_none();
        if in_place || self.is_generated_ai_digest() {
            return false;
        }
        let editing = self.pane.editing.is_some();
        let retained = self.source_text(cx);
        let mut returned = false;
        let held = match (on_disk, self.pane.deleted_note.as_mut()) {
            (None, Some(deleted)) => {
                deleted.disk = Disk::Missing;
                true
            }
            (None, None) => {
                let contents = self.source_text(cx).unwrap_or_else(|| {
                    self.pane
                        .note_canonical_source
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| self.pane.note_source.clone())
                });
                self.pane.deleted_note = Some(DeletedNote {
                    root: self.vault_root.clone(),
                    rel: self.pane.current_rel.clone(),
                    contents,
                    disk: Disk::Missing,
                });
                true
            }
            (Some(text), Some(deleted)) => {
                if text == retained.as_deref().unwrap_or(&deleted.contents) {
                    self.pane.deleted_note = None;
                    returned = true;
                    false
                } else {
                    deleted.disk = Disk::Different;
                    true
                }
            }
            (Some(_), None) => false,
        };
        if returned && editing {
            self.source_file_returned(cx);
        }
        if held && editing {
            self.clear_moved_or_deleted_notice();
        }
        if held {
            // A previously prepared refresh must not replace the retained copy.
            self.pane.navigation.reconciliation_generation = self
                .pane
                .navigation
                .reconciliation_generation
                .wrapping_add(1);
        }
        cx.notify();
        held
    }

    /// Recheck a retained read-only note's return on a worker. Even this less
    /// common watcher route must not hydrate/read the source on the UI thread.
    pub(super) fn reconcile_deleted_source_in_background(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.vault_root.clone();
        let rel = self.pane.current_rel.clone();
        self.pane.navigation.reconciliation_generation = self
            .pane
            .navigation
            .reconciliation_generation
            .wrapping_add(1);
        let generation = self.pane.navigation.reconciliation_generation;
        let vault = self.vault.clone();
        let selected = rel.clone();
        let task = cx.background_executor().spawn(async move {
            let read = || -> anyhow::Result<String> {
                anyhow::ensure!(
                    vault.root.canonicalize()? == vault.root,
                    "The retained vault was redirected"
                );
                let metadata = std::fs::symlink_metadata(vault.root.join(&selected))?;
                anyhow::ensure!(
                    metadata.is_file() && !metadata.file_type().is_symlink(),
                    "Returned note is not a regular file"
                );
                Ok(vault.read_note_display(&selected)?.text)
            };
            read()
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root
                    || this.pane.current_rel != rel
                    || this.pane.editing.is_some()
                    || this.pane.navigation.reconciliation_generation != generation
                {
                    return;
                }
                let source = match result {
                    Ok(raw) => Some(raw),
                    Err(error)
                        if error.chain().any(|cause| {
                            cause
                                .downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        }) =>
                    {
                        None
                    }
                    Err(error) => {
                        diagnostic_error!("Could not check returned note: {error:#}");
                        return;
                    }
                };
                if !this.track_deleted_observation(source.clone(), cx) {
                    this.reconcile_document_source(source.map(Arc::from), window, cx);
                }
            });
        })
        .detach();
    }

    /// The persistent notice. Overlays the document like every Reader notice,
    /// so it never takes a layout row.
    pub(super) fn sync_deleted_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .deleted_current()
            .map(|deleted| (deleted.rel.clone(), deleted.disk));
        if shown.is_some() && self.pane.editing.is_some() {
            // The editor's own «moved or deleted» notice says less than this one.
            self.clear_moved_or_deleted_notice();
        }
        if shown == self.displayed_deleted_notice {
            return;
        }
        self.displayed_deleted_notice = shown.clone();
        self.deleted_notice_generation = self.deleted_notice_generation.wrapping_add(1);
        let generation = self.deleted_notice_generation;
        let title = self.selected_title();
        let reader = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = reader.update(cx, |this, cx| {
                if this.deleted_notice_generation != generation {
                    return;
                }
                window.remove_notification::<DeletedNotice>(cx);
                let Some((_, disk)) = shown else {
                    return;
                };
                let message = match disk {
                    Disk::Missing => format!(
                        "«{title}» was deleted from disk. Its contents are only in Okilum for now."
                    ),
                    Disk::Different => format!(
                        "«{title}» is back on disk with different contents. This window still shows the earlier version."
                    ),
                };
                let actions = cx.weak_entity();
                window.push_notification(
                    Notification::new()
                        .id::<DeletedNotice>()
                        .message(message)
                        .content(move |_, _, cx| {
                            let restore = actions.clone();
                            let save = actions.clone();
                            h_flex()
                                .debug_selector(|| "deleted-note-notice".into())
                                .gap_1()
                                .map(|row| match disk {
                                    Disk::Missing => row.child(
                                        reader_icon_button(
                                            "deleted-note-restore",
                                            IconName::Undo2,
                                            "Restore",
                                            cx,
                                        )
                                        .debug_selector(|| "deleted-note-restore".into())
                                        .on_click(move |_, window, cx| {
                                            let _ = restore.update(cx, |this, cx| {
                                                this.restore_deleted_note(window, cx)
                                            });
                                        }),
                                    ),
                                    Disk::Different => row.child(
                                        reader_icon_button(
                                            "deleted-note-reload",
                                            IconName::RotateCw,
                                            "Reload from disk",
                                            cx,
                                        )
                                        .debug_selector(|| "deleted-note-reload".into())
                                        .on_click(move |_, window, cx| {
                                            let _ = restore.update(cx, |this, cx| {
                                                this.reload_returned_note(window, cx)
                                            });
                                        }),
                                    ),
                                })
                                .child(
                                    reader_icon_button(
                                        "deleted-note-save-as",
                                        save_icon(),
                                        "Save As…",
                                        cx,
                                    )
                                    .debug_selector(|| "deleted-note-notice-save-as".into())
                                    .on_click(move |_, window, cx| {
                                        let _ = save.update(cx, |this, cx| {
                                            this.save_deleted_note_as(None, window, cx)
                                        });
                                    }),
                                )
                                .into_any_element()
                        })
                        .placement(Anchor::TopRight)
                        .py_2()
                        .autohide(false),
                    cx,
                );
            });
        });
    }

    /// Show the notice again after it was closed (the header's «Deleted»).
    pub(super) fn reshow_deleted_notice(&mut self, cx: &mut Context<Self>) {
        self.displayed_deleted_notice = None;
        cx.notify();
    }

    /// Write the contents back at the note's own place. Never replaces a file
    /// that appeared there meanwhile.
    pub(super) fn restore_deleted_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(contents) = self.deleted_contents(cx) else {
            return;
        };
        if self.deleted_current().map(|deleted| deleted.disk) != Some(Disk::Missing) {
            return;
        }
        let rel = self.pane.current_rel.clone();
        let path = self.vault_root.join(&rel);
        let result = (|| -> anyhow::Result<()> {
            if let Some(parent) = Path::new(&rel)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
            {
                okilum_core::note_files::create_folders(&self.vault_root, parent, false)?;
            }
            okilum_core::note_files::create_attachment_with_source(
                &self.vault_root,
                Path::new(&rel),
                contents.as_bytes(),
            )
        })();
        match result {
            Ok(()) => {
                if self.pane.editing.is_some() && !self.source_restored(window, cx) {
                    // A recreated folder or a racing writer must not cause us
                    // to drop the retained editor and open unrelated bytes.
                    self.track_deleted_note(&Default::default(), cx);
                    reader_toast::error("The copy was restored, but the editor could not reconnect. Your buffer is still open; use Save As… to keep another copy.", window, cx);
                    return;
                }
                self.pane.deleted_note = None;
                reader_toast::transient("Note restored", window, cx);
            }
            Err(_) if std::fs::symlink_metadata(&path).is_ok() => {
                reader_toast::error(
                    "A file is already back at this place. Nothing was overwritten.",
                    window,
                    cx,
                );
            }
            Err(error) => {
                diagnostic_error!("Could not restore the deleted note: {error:#}");
                reader_toast::error(
                    "The note couldn’t be restored. Use Save As… to keep its contents elsewhere.",
                    window,
                    cx,
                );
            }
        }
        #[cfg(any(unix, windows))]
        self.queue_vault_mutation(
            okilum_core::Changes {
                changed: std::collections::BTreeSet::from([rel]),
                ..Default::default()
            },
            cx,
        );
        cx.notify();
    }

    /// The file came back different: show the version on disk.
    pub(super) fn reload_returned_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleted_current().map(|deleted| deleted.disk) != Some(Disk::Different) {
            return;
        }
        if self.pane.editing.is_some() {
            self.resolve_source(true, window, cx);
            return;
        }
        let path = self.vault_root.join(&self.pane.current_rel);
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                self.pane.deleted_note = None;
                self.reconcile_document_source(Some(raw.into()), window, cx);
            }
            Err(error) => {
                diagnostic_error!("Could not reload the returned note: {error:#}");
                reader_toast::error("The note on disk couldn’t be read.", window, cx);
            }
        }
        cx.notify();
    }

    /// Save the contents to a chosen place. With `then`, a navigation the
    /// person asked for continues once the contents are saved; without it, a
    /// copy saved inside the vault opens in place of the deleted note.
    pub(super) fn save_deleted_note_as(
        &mut self,
        then: Option<Continue>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(contents) = self.deleted_contents(cx) else {
            if let Some(then) = then {
                then(self, window, cx);
            }
            return;
        };
        let root = self.vault_root.clone();
        let rel = self.pane.current_rel.clone();
        let original = root.join(&rel);
        let directory = original
            .parent()
            .filter(|parent| parent.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.clone());
        let name = original
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Note.md".into());
        let generation = self.pane.navigation.preparation_generation;
        let picker = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut path))) = picker.await else {
                return;
            };
            if path.extension().is_none() {
                path.set_extension("md");
            }
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                // A picker can outlive the document or edits made behind it.
                // Never mark newer contents saved or replay stale navigation.
                if this.vault_root != root
                    || this.pane.current_rel != rel
                    || this.pane.navigation.preparation_generation != generation
                {
                    return;
                }
                if this.deleted_contents(cx).as_deref() != Some(contents.as_str()) {
                    reader_toast::error(
                        "The note changed while Save As was open. Nothing was saved. Use Save As again to keep the latest contents.",
                        window,
                        cx,
                    );
                    return;
                }
                let written = save_new_copy(&path, &contents);
                if let Err(error) = written {
                    diagnostic_error!("Could not save the deleted note: {error:#}");
                    reader_toast::error(
                        "The note couldn’t be saved there. Choose a new filename; existing files are never overwritten.",
                        window,
                        cx,
                    );
                    return;
                }
                let same = this.vault_root == root && this.pane.current_rel == rel;
                if same {
                    this.pane.deleted_note = None;
                    // Its contents are saved: the editor of the deleted file
                    // has nothing left to protect.
                    this.source_saved_elsewhere(cx);
                    this.remember_source_mode();
                    this.pane.editing = None;
                }
                let inside = root.canonicalize().ok().and_then(|root| {
                    let parent = path.parent()?.canonicalize().ok()?;
                    let full = parent.join(path.file_name()?);
                    full.strip_prefix(&root)
                        .ok()
                        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                });
                if let Some(saved) = inside.as_ref().filter(|_| this.vault_root == root) {
                    #[cfg(any(unix, windows))]
                    this.queue_vault_mutation(
                        okilum_core::Changes {
                            changed: std::collections::BTreeSet::from([saved.clone()]),
                            ..Default::default()
                        },
                        cx,
                    );
                }
                let label = path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                reader_toast::transient(format!("Saved as «{label}»"), window, cx);
                match then {
                    Some(then) => this.continue_deleted_navigation(then, window, cx),
                    None => {
                        if let Some(saved) = inside.filter(|_| same && this.vault_root == root) {
                            this.continue_deleted_navigation(Box::new(move |this, window, cx| {
                                this.open_note(&saved, None, window, cx);
                            }), window, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
