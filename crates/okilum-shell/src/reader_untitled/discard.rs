//! Discard targets application-owned draft folders, independently of the open vault.
use super::*;
use anyhow::{ensure, Context as _};
use gpui_component::{menu::PopupMenuItem, notification::Notification};
use okilum_core::file_editor::{FileEditor, Save};
use std::fs;

const UNDO_TIME: Duration = Duration::from_secs(20);
pub(crate) use okilum_shell_kit::draft_types::DISCARD_LABEL as LABEL;

#[derive(Default)]
struct PendingDiscards(std::collections::HashSet<PathBuf>);
impl Global for PendingDiscards {}

// Only the freedesktop trash backend has an isolated `Trashed::test_move`.
#[cfg(all(test, unix))]
pub(crate) struct TestTrashDir(pub(crate) PathBuf);
#[cfg(all(test, unix))]
impl Global for TestTrashDir {}

pub(crate) fn pending(file: &Path, cx: &App) -> bool {
    cx.try_global::<PendingDiscards>()
        .is_some_and(|pending| pending.0.contains(file))
        || file
            .parent()
            .is_some_and(|folder| types::retype_pending(folder, cx))
}

#[derive(Debug)]
pub(super) struct Target {
    pub(super) session: PathBuf,
    pub(super) file: PathBuf,
    pub(super) meta: Meta,
}

impl Target {
    pub(super) fn verify(session: &Path, file: &Path) -> anyhow::Result<Self> {
        Self::verify_in(session, file, DIRECTORY)
    }

    pub(super) fn paths(
        session: &Path,
        file: &Path,
        directory: &str,
    ) -> anyhow::Result<(PathBuf, PathBuf)> {
        let canonical_session = session.canonicalize()?;
        let parent = canonical_session.join(directory);
        let folder = file.parent().context("Missing draft folder")?;
        let id = folder.file_name().context("Missing draft identifier")?;
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        ensure!(
            is_document_name(name)
                && (folder.parent() == Some(parent.as_path())
                    || folder.parent() == Some(session.join(directory).as_path()))
                && id.to_str().is_some_and(|id| {
                    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
                }),
            "Choose a draft in this session’s untitled folder"
        );
        Ok((canonical_session, parent.join(id).join(name)))
    }

    pub(super) fn verify_in(session: &Path, file: &Path, directory: &str) -> anyhow::Result<Self> {
        let (canonical_session, file) = Self::paths(session, file, directory)?;
        let parent = canonical_session.join(directory);
        let contained = file.parent().context("Missing draft folder")?;
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let meta_file = contained.join(META);
        ensure!(
            real_directory(&parent)?
                && real_directory(contained)?
                && fs::symlink_metadata(&file)?.is_file()
                && fs::symlink_metadata(&meta_file)?.is_file()
                && file.canonicalize()? == file
                && meta_file.canonicalize()? == meta_file,
            "Drafts and their metadata must be inside the untitled folder"
        );
        let meta = serde_json::from_slice(&fs::read(meta_file)?)?;
        ensure!(
            document_name_in(contained, &meta).as_deref() == Some(name),
            "The draft changed its type"
        );
        Ok(Self {
            session: canonical_session,
            file,
            meta,
        })
    }

    pub(super) fn folder(&self) -> &Path {
        self.file.parent().expect("verified draft")
    }

    fn details(&self, live_label: Option<String>) -> anyhow::Result<(String, String)> {
        let name = live_label
            .or_else(|| match content(&self.session, self.folder()) {
                Content::Text(text) => label(&text),
                Content::Unknown => None,
            })
            .unwrap_or_else(|| fallback_label(self.folder(), self.meta.number));
        let created = if self.meta.created > 0 {
            self.meta.created
        } else {
            seconds(fs::metadata(&self.file)?.modified()?)
        };
        Ok((
            name,
            reader_sidebar::age_label(created, reader_sidebar::now()),
        ))
    }

    pub(super) fn verify_unchanged(&self) -> anyhow::Result<()> {
        let current = Self::verify(&self.session, &self.file)?;
        ensure!(current.meta == self.meta, "The draft changed identity");
        Ok(())
    }

    fn move_to_trash(&self) -> anyhow::Result<Option<reader_trash_fs::Trashed>> {
        self.move_with(reader_trash_fs::move_to_trash)
    }

    // The callback is invoked with the source claim held through the move.
    fn move_with<T>(
        &self,
        move_folder: impl FnOnce(&Path, &Path) -> anyhow::Result<T>,
    ) -> anyhow::Result<Option<T>> {
        self.verify_unchanged()?;
        let state = recovery_directory(&self.session);
        match real_directory(&state) {
            Ok(real) => ensure!(real, "Invalid editor recovery folder"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if FileEditor::editor_active(&self.file, &state)? {
            return Ok(None);
        }
        // A closed draft can have newer text solely in its crash journal.
        // Publish through the normal safe-save path, so Trash holds that text
        // too. If the file and recovery disagree, keep both for review.
        if FileEditor::has_unsaved_draft(&self.file, &state)? {
            let mut editor = FileEditor::open(&self.file, &state)?;
            ensure!(
                editor.save()? == Save::Saved,
                "Open the draft and resolve its conflicting edits before discarding"
            );
        }
        let Some(_claim) = FileEditor::claim_idle_for_removal(&self.file, &state)? else {
            return Ok(None);
        };
        self.verify_unchanged()?;
        let root = drafts_directory(&self.session);
        let relative = self.folder().strip_prefix(&root)?;
        move_folder(&root, relative).map(Some)
    }
}

pub(super) fn real_directory(path: &Path) -> std::io::Result<bool> {
    Ok(fs::symlink_metadata(path)?.is_dir() && path.canonicalize()? == path)
}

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
    #[cfg(all(test, unix))]
    let test_trash = cx.try_global::<TestTrashDir>().map(|dir| dir.0.clone());
    let executor = cx.background_executor().clone();
    let moved = executor.clone().spawn(async move {
        for _ in 0..20 {
            #[cfg(all(test, unix))]
            let attempt = match &test_trash {
                Some(trash) => target.move_with(|root, rel| {
                    Ok(reader_trash_fs::Trashed::test_move(root, rel, trash))
                }),
                None => target.move_to_trash(),
            };
            #[cfg(not(all(test, unix)))]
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn discard_refuses_an_outside_file_or_a_symlink_to_another_draft() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, None).unwrap();
        let outside = create(&temp.path().join("other-state"), None).unwrap();
        fs::write(&outside, "Keep this").unwrap();
        assert!(Target::verify(&session, &outside).is_err());

        #[cfg(unix)]
        {
            let link = drafts_directory(&session).join(uuid::Uuid::new_v4().to_string());
            std::os::unix::fs::symlink(draft.parent().unwrap(), &link).unwrap();
            assert!(Target::verify(&session, &link.join(FILE)).is_err());

            let other_session = temp.path().join("symlinked-state");
            fs::create_dir(&other_session).unwrap();
            std::os::unix::fs::symlink(
                drafts_directory(&session),
                drafts_directory(&other_session),
            )
            .unwrap();
            let relative = draft.strip_prefix(&session).unwrap();
            assert!(Target::verify(&other_session, &other_session.join(relative)).is_err());
        }
        assert!(draft.exists());
        assert_eq!(fs::read_to_string(outside).unwrap(), "Keep this");
    }

    #[cfg(unix)]
    #[test]
    fn closed_draft_with_recovery_and_attachment_round_trips_through_trash() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, None).unwrap();
        fs::write(&draft, "On disk").unwrap();
        let attachment = draft.parent().unwrap().join("pasted-file");
        fs::write(&attachment, "Attachment").unwrap();
        let saved = temp.path().join("Saved.md");
        fs::write(&saved, "Saved elsewhere").unwrap();
        let state = recovery_directory(&session);
        let mut editor = FileEditor::open(&draft, &state).unwrap();
        editor.set_text("Latest scratch text".into()).unwrap();
        let queued_write = editor.recovery_write();
        let mut autosave = editor.save_copy().unwrap();
        drop(editor);
        let target = Target::verify(&session, &draft).unwrap();
        assert!(target
            .move_with::<()>(|_, _| panic!("editor still owns the draft"))
            .unwrap()
            .is_none());
        assert_eq!(fs::read_to_string(&draft).unwrap(), "On disk");
        // A late journal worker still holds the claim after an autosave ends.
        assert_eq!(autosave.save().unwrap(), Save::Saved);
        drop(autosave);
        assert!(target
            .move_with::<()>(|_, _| panic!("journal writer still owns the draft"))
            .unwrap()
            .is_none());
        queued_write.persist().unwrap();

        // Simulate a closed draft recovered from a crash before its first save.
        let mut editor = FileEditor::open(&draft, &state).unwrap();
        editor.set_text("Only in recovery".into()).unwrap();
        drop(editor);
        let trash = temp.path().join("isolated-trash");
        let trashed = target
            .move_with(|root, rel| Ok(reader_trash_fs::Trashed::test_move(root, rel, &trash)))
            .unwrap()
            .expect("idle draft can be moved");
        assert!(!draft.parent().unwrap().exists());
        assert!(list(&session).is_empty());
        assert!(okilum_core::source_history::drafts(&state, &session)
            .unwrap()
            .versions
            .is_empty());
        assert_eq!(fs::read_to_string(saved).unwrap(), "Saved elsewhere");

        trashed.restore().unwrap();
        assert_eq!(fs::read_to_string(&draft).unwrap(), "Only in recovery");
        assert_eq!(fs::read_to_string(attachment).unwrap(), "Attachment");
        assert_eq!(list(&session)[0].label, "Only in recovery");
    }
}
