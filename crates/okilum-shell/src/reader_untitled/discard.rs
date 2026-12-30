//! Discard targets application-owned draft folders, independently of the open vault.
use super::*;
use gpui_component::{menu::PopupMenuItem, notification::Notification};

const UNDO_TIME: Duration = Duration::from_secs(20);
pub(crate) use okilum_shell_kit::draft_types::DISCARD_LABEL as LABEL;

#[derive(Default)]
struct PendingDiscards(std::collections::HashSet<PathBuf>);
impl Global for PendingDiscards {}

// Only the freedesktop trash backend has an isolated `Trashed::test_move`.
#[cfg(all(any(test, feature = "reader-test-support"), unix))]
pub(crate) struct TestTrashDir(pub(crate) PathBuf);
#[cfg(all(any(test, feature = "reader-test-support"), unix))]
impl Global for TestTrashDir {}

pub(crate) fn pending(file: &Path, cx: &App) -> bool {
    cx.try_global::<PendingDiscards>()
        .is_some_and(|pending| pending.0.contains(file))
        || file
            .parent()
            .is_some_and(|folder| types::retype_pending(folder, cx))
}

pub(super) use okilum_shell_platform::reader_untitled::discard::Target;

pub(crate) fn menu_item(reader: WeakEntity<Reader>, file: PathBuf) -> PopupMenuItem {
    PopupMenuItem::new(LABEL).on_click(move |_, window, cx| {
        let _ = reader.update(cx, |reader, cx| {
            reader.confirm_discard_draft(file.clone(), window, cx)
        });
    })
}

pub(crate) fn confirm_from_start_screen(
    session: PathBuf,
    file: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    confirm_draft(session, file, None, None, false, window, cx);
}

#[derive(Clone, Copy)]
enum Choice {
    Cancel,
    Save,
    Discard,
}

fn confirm_draft(
    session: PathBuf,
    file: PathBuf,
    live_label: Option<String>,
    reader: Option<WeakEntity<Reader>>,
    offer_save: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let handle = window.window_handle();
    let inspect = cx.background_executor().spawn(async move {
        let target = Target::verify(&session, &file)?;
        let (name, age) = target.details(live_label)?;
        Ok::<_, anyhow::Error>((target, name, age))
    });
    cx.spawn(async move |cx| {
        let inspected = inspect.await;
        let answer = handle.update(cx, |_, window, cx| {
            let (target, name, age) = match inspected {
                Ok(details) => details,
                Err(error) => {
                    reader_toast::error(format!("Cannot discard draft: {error:#}"), window, cx);
                    return None;
                }
            };
            if pending(&target.file, cx) {
                return None;
            }
            if let Some(reader) = &reader {
                let _ = reader.update(cx, |this, cx| this.close_recent_gallery(window, cx));
            }
            let answer = reader_confirm::choose(
                window,
                cx,
                if offer_save {
                    "Close this draft?"
                } else {
                    "Discard this draft?"
                },
                reader_confirm::Body {
                    intro: vec![name, format!("Draft age · {age}")],
                    items: Vec::new(),
                    outro: vec![if offer_save {
                        "Discard moves the draft and its attachments to Trash.".into()
                    } else {
                        "The draft and its attachments will be moved to Trash.".into()
                    }],
                },
                if offer_save {
                    &[("Save", Choice::Save), ("Discard", Choice::Discard)]
                } else {
                    &[("Discard", Choice::Discard)]
                },
                Choice::Cancel,
            );
            Some((target, answer))
        });
        if let Ok(Some((target, answer))) = answer {
            match answer.recv().await {
                Ok(Choice::Discard) => {
                    let _ = handle.update(cx, |_, window, cx| {
                        discard_verified(target, reader.as_ref(), window, cx)
                    });
                }
                Ok(Choice::Save) => {
                    let _ = handle.update(cx, |_, window, cx| {
                        if let Some(reader) = reader {
                            let _ = reader.update(cx, |reader, cx| {
                                reader.save_listed_scratch(target, window, cx);
                            });
                        }
                    });
                }
                Ok(Choice::Cancel) | Err(_) => {}
            }
        }
    })
    .detach();
}

fn discard_verified(
    target: Target,
    origin: Option<&WeakEntity<Reader>>,
    window: &mut Window,
    cx: &mut App,
) {
    if pending(&target.file, cx) {
        return;
    }

    if let Err(error) = target.verify_unchanged() {
        reader_toast::error(format!("Cannot discard draft: {error:#}"), window, cx);
        return;
    }

    // All local editors must let go before the worker can take the same
    // editor lock. Already queued journal and autosave workers share it.
    let mut released = true;
    let mut seen = None;
    if let Some(reader) = origin.and_then(WeakEntity::upgrade) {
        seen = Some(reader.entity_id());
        released = reader.update(cx, |reader, cx| {
            reader.release_draft_editor(&target.file, cx)
        });
    }
    if released {
        released = reader_open::readers(cx)
            .into_iter()
            .filter(|reader| Some(reader.entity_id()) != seen)
            .all(|reader| {
                reader.update(cx, |reader, cx| {
                    reader.release_draft_editor(&target.file, cx)
                })
            });
    }
    if !released {
        reader_toast::error(
            "Resolve the draft’s pending edits before discarding it.",
            window,
            cx,
        );
        return;
    }

    cx.default_global::<PendingDiscards>()
        .0
        .insert(target.file.clone());
    let file = target.file.clone();
    let handle = window.window_handle();
    #[cfg(all(any(test, feature = "reader-test-support"), unix))]
    let test_trash = cx.try_global::<TestTrashDir>().map(|dir| dir.0.clone());
    let executor = cx.background_executor().clone();
    let moved = executor.clone().spawn(async move {
        for _ in 0..20 {
            #[cfg(all(any(test, feature = "reader-test-support"), unix))]
            let attempt = match &test_trash {
                Some(trash) => target.move_with(|root, rel| {
                    Ok(reader_trash_fs::Trashed::test_move(root, rel, trash))
                }),
                None => target.move_to_trash(),
            };
            #[cfg(not(all(any(test, feature = "reader-test-support"), unix)))]
            let attempt = target.move_to_trash();
            if let Some(trashed) = attempt? {
                return Ok(trashed);
            }
            executor.timer(Duration::from_millis(50)).await;
        }
        anyhow::bail!("The draft still has an active editor. Close it and try again.")
    });
    cx.spawn(async move |cx| {
        let moved = moved.await;
        cx.update(|cx| {
            cx.default_global::<PendingDiscards>().0.remove(&file);
            if moved.is_ok() {
                update_draft_windows(&file, true, cx);
            }
            let _ = handle.update(cx, |_, window, cx| match moved {
                Ok(trashed) => show_undo(trashed, file, window, cx),
                Err(error) => {
                    reader_toast::error(format!("Cannot discard draft: {error:#}"), window, cx)
                }
            });
        });
    })
    .detach();
}

impl Reader {
    pub(crate) fn discarded_scratch_folder(&self) -> bool {
        self.single_file
            && self.session_directory.as_ref().is_some_and(|session| {
                let parent = drafts_directory(session);
                self.vault_root.parent().is_some_and(|root| {
                    root == parent || parent.canonicalize().is_ok_and(|parent| parent == root)
                })
            })
            && !self.vault_root.is_dir()
    }

    pub(crate) fn confirm_discard_draft(
        &mut self,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_scratch_action(file, false, window, cx);
    }

    pub(crate) fn confirm_close_scratch(
        &mut self,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_scratch_action(file, true, window, cx);
    }

    fn confirm_scratch_action(
        &mut self,
        file: PathBuf,
        offer_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_directory.clone() else {
            return;
        };
        let live_label = if self.is_open_draft(&file) {
            self.source_text(cx).as_deref().and_then(label)
        } else {
            None
        };
        confirm_draft(
            session,
            file,
            live_label,
            Some(cx.entity().downgrade()),
            offer_save,
            window,
            cx,
        );
    }

    fn is_open_draft(&self, file: &Path) -> bool {
        !self.selected_file().is_empty() && self.vault_root.join(self.selected_file()) == file
    }

    pub(super) fn release_draft_editor(&mut self, file: &Path, cx: &mut Context<Self>) -> bool {
        if self
            .loading
            .as_ref()
            .and_then(|loading| loading.opts.open_path.as_deref())
            == Some(file)
        {
            self.cancel_loading(cx);
        }
        self.for_each_pane(cx, |reader, cx| {
            !reader.is_open_draft(file) || reader.leave_source(cx)
        })
        .into_iter()
        .all(std::convert::identity)
    }

    fn leave_discarded_draft(&mut self, file: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if file.parent() == Some(&self.vault_root) {
            // Retire the discarded folder's browsing session and any work it
            // dispatched; a missing folder is expected after this operation.
            self.watcher = None;
            self.watcher_generation = self.watcher_generation.wrapping_add(1);
            self.watcher_poll_active = false;
            self.open_note_watch = None;
            self.quick_folders.clear();
            self.quick_folder_refreshes.clear();
            self.deferred_vault_changes = Default::default();
            self.sidebar.recent.clear();
        }
        if let Some(other) = self.split.as_ref().map(|split| &split.other) {
            if !other.current_rel.is_empty() && self.vault_root.join(&other.current_rel) == file {
                let _ = self.close_pane(other.id(), window, cx);
            }
        }
        if self.is_open_draft(file) && self.close_pane(self.pane.id(), window, cx).is_err() {
            self.pane.deleted_note = None;
            // The discard dialog already authorized leaving this exact file.
            // Suppress the external-deletion prompt when showing the empty view.
            self.continue_deleted_navigation(Box::new(Self::show_empty_vault), window, cx);
        }
    }
}

fn update_draft_windows(file: &Path, discarded: bool, cx: &mut App) {
    for reader in reader_open::readers(cx) {
        let handle = reader.read(cx).reader_window;
        let _ = handle.update(cx, |_, window, cx| {
            reader.update(cx, |reader, cx| {
                if discarded {
                    reader.leave_discarded_draft(file, window, cx);
                }
                reader.refresh_recent_drafts(discarded.then_some(file), cx);
                reader.refresh_open_drafts(discarded.then_some(file), cx);
            });
        });
    }
    if let Some(entry) = reader_startup::entry_entity(cx) {
        entry.update(cx, |entry, cx| {
            entry.refresh_drafts(discarded.then_some(file), cx);
        });
    }
    reader_open_windows::record_soon(cx);
}

fn show_undo(trashed: reader_trash_fs::Trashed, file: PathBuf, window: &mut Window, cx: &mut App) {
    let started = Rc::new(std::cell::Cell::new(false));
    let notification = Notification::new()
        .message("Draft discarded")
        .action(move |_, _, cx| {
            let toast = cx.weak_entity();
            let trashed = trashed.clone();
            let file = file.clone();
            let started = started.clone();
            Button::new("undo-discard-draft")
                .debug_selector(|| "undo-discard-draft".into())
                .small()
                .label("Undo")
                .on_click(move |_, window, cx| {
                    if started.replace(true) {
                        return;
                    }
                    let trashed = trashed.clone();
                    let restored = cx
                        .background_executor()
                        .spawn(async move { trashed.restore() });
                    let file = file.clone();
                    let started = started.clone();
                    let toast = toast.clone();
                    let handle = window.window_handle();
                    cx.spawn(async move |cx| {
                        let result = restored.await;
                        cx.update(|cx| {
                            if result.is_ok() {
                                update_draft_windows(&file, false, cx);
                            }
                            let _ = handle.update(cx, |_, window, cx| match result {
                                Ok(()) => {
                                    let _ = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                                    reader_toast::transient("Draft restored", window, cx);
                                }
                                Err(error) => {
                                    started.set(false);
                                    reader_toast::error(
                                        format!("Cannot restore draft: {error:#}"),
                                        window,
                                        cx,
                                    );
                                }
                            });
                        });
                    })
                    .detach();
                })
        });
    reader_toast::push(notification, Some(UNDO_TIME), window, cx);
}
