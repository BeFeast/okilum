//! Untitled new files kept as drafts (#1528), like Notepad++ and Zed.
//!
//! Pure draft storage, link-rewriting save, retype, archive, and discard live in
//! `okilum_shell_platform::reader_untitled`. This module keeps the `Reader` UI
//! glue, save prompts/toasts, and GPUI glue; its Reader tests run from `tests/reader.rs` (`reader_untitled`) (#4008).
use super::*;
pub(super) use okilum_shell_platform::reader_untitled::{
    attachments, authoritative_document_name, content, create, create_typed, default_label,
    default_stem, document, document_extension, draft_folder, drafts_directory, home,
    is_document_name, label, label_from_line, list, origin, retire, retired, save_closed_draft,
    save_draft, suggested_name, sync_draft_file, typed_destination, Content, DraftFile, Listed,
    Refused,
};

pub(super) mod archive;
pub(super) mod discard;
/// Entry points for the untitled draft integration harness (#4008, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
pub(super) mod types;

/// A window can switch back to an empty draft as long as it still exists.
pub(super) fn switchable(session: &Path, folder: &Path, cx: &App) -> bool {
    document(folder).is_some_and(|file| !discard::pending(&file, cx) && !retired(session, folder))
}

impl Reader {
    /// The draft folder of the document on screen, if it is an untitled draft.
    /// A code or data draft shows as a file preview, so this reads the
    /// selected file, not only the note on screen (#3474).
    pub(super) fn current_draft(&self) -> Option<PathBuf> {
        if !self.single_file || !is_document_name(self.selected_file()) {
            return None;
        }
        let folder = draft_folder(self.session_directory.as_deref()?, &self.vault_root)?;
        (authoritative_document_name(&folder).as_deref() == Some(self.selected_file()))
            .then_some(folder)
    }

    /// The folder a new draft remembers for Save: the open file's folder.
    fn draft_origin(&self) -> Option<PathBuf> {
        if let Some(folder) = self.current_draft() {
            return origin(&folder);
        }
        if self.vault_root.as_os_str().is_empty() {
            return None;
        }
        let document = self.vault_root.join(self.selected_file());
        let folder = if self.selected_file().is_empty() {
            self.vault_root.clone()
        } else {
            document.parent()?.to_path_buf()
        };
        folder.is_dir().then_some(folder)
    }

    /// «New untitled file»: a draft with no name, opened for typing. In a
    /// single-file window it replaces the file on screen (no tabs: Recent
    /// brings the file back); a vault window keeps its vault and the draft
    /// gets its own window.
    pub(super) fn new_untitled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_untitled_typed(&types::MARKDOWN, window, cx);
    }

    /// `new_untitled` for a draft of `kind` (#3474).
    pub(super) fn new_untitled_typed(
        &mut self,
        kind: &'static types::DraftType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_directory.clone() else {
            reader_toast::error(
                "Draft storage is unavailable, so no untitled file was created.",
                window,
                cx,
            );
            return;
        };
        let origin = self.draft_origin();
        let in_place = self.single_file;
        let created = cx.background_executor().spawn(async move {
            create_typed(&session, origin.as_deref(), kind).map(|file| (file, session))
        });
        cx.spawn_in(window, async move |this, cx| {
            let created = created.await;
            let _ = this.update_in_own_window(cx, |this, window, cx| match created {
                Ok((file, session)) => {
                    this.load_open_drafts(cx);
                    let source = cx.entity_id();
                    cx.defer(move |cx| reader_open_drafts::refresh_scratch_windows(source, cx));
                    if in_place {
                        this.close_recent_gallery(window, cx);
                        this.start_loading(
                            Opts {
                                open_path: Some(file),
                                single_file: true,
                                created_note: true,
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                    } else {
                        // Opening a window reads the registered Readers, including this one.
                        cx.defer(move |cx| {
                            if let Err(error) = reader_open::open_window(
                                Opts {
                                    open_path: Some(file),
                                    single_file: true,
                                    created_note: true,
                                    session_directory: Some(session),
                                    ..Default::default()
                                },
                                cx,
                            ) {
                                reader_open::show_error(error, cx);
                            }
                        });
                    }
                }
                Err(error) => {
                    diagnostic_error!("Could not create an untitled draft: {error:#}");
                    reader_toast::error("The untitled file couldn’t be created.", window, cx);
                }
            });
        })
        .detach();
    }

    /// Open a file Recent lists outside this window's vault: a draft or a file
    /// opened on its own. A single-file window switches to it; a vault window
    /// opens it in its own window (or focuses the window that has it).
    pub(super) fn open_recent_file(
        &mut self,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if discard::pending(&file, cx) {
            return;
        }
        if self.single_file && self.vault_root.join(self.selected_file()) == file {
            return;
        }
        let existing_path_only = self.session_directory.as_deref().is_some_and(|state| {
            okilum_shell_kit::draft_storage::Storage::new(state).contains(&file)
        });
        let opts = Opts {
            open_path: Some(file),
            single_file: true,
            existing_path_only,
            session_directory: self.session_directory.clone(),
            ..Default::default()
        };
        if self.single_file {
            self.start_loading(opts, window, cx);
        } else {
            // Window reuse inspects all Readers, including this one once its
            // current update has ended.
            cx.defer(move |cx| {
                if let Err(error) = reader_open::open_window(opts, cx) {
                    reader_open::show_error(error, cx);
                }
            });
        }
    }

    /// Another window of this app shows the same draft.
    fn draft_open_elsewhere(&self, folder: &Path, cx: &Context<Self>) -> bool {
        reader_open::root_open_elsewhere(folder, cx.entity_id(), cx)
    }

    fn save_listed_scratch(
        &mut self,
        target: discard::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_directory.clone() else {
            return;
        };
        let folder = target.folder();
        if target.verify_unchanged().is_err() || !switchable(&session, folder, cx) {
            reader_toast::error("This draft is no longer available.", window, cx);
            return;
        }
        if self.current_draft().as_deref() == Some(folder) {
            self.save_open_draft_as(Some(target), window, cx);
            return;
        }
        let own = cx.entity_id();
        if let Some(owner) = reader_open::readers(cx)
            .into_iter()
            .find(|reader| reader.entity_id() != own && reader.read(cx).vault_root == folder)
        {
            let handle = owner.read(cx).reader_window;
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    owner.update(cx, |reader, cx| {
                        if reader.current_draft().as_deref() == Some(target.folder())
                            && target.verify_unchanged().is_ok()
                            && !discard::pending(&target.file, cx)
                        {
                            window.activate_window();
                            reader.save_open_draft_as(Some(target), window, cx);
                        } else {
                            reader_toast::error("Open this draft before saving it.", window, cx);
                        }
                    });
                });
            });
            return;
        }

        let contents = match content(&session, folder) {
            Content::Text(text) => text,
            Content::Unknown => {
                reader_toast::error(
                    "The draft couldn’t be read completely. It is kept.",
                    window,
                    cx,
                );
                return;
            }
        };
        let picker = prompt_draft_destination(folder, &contents, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = picker.await else {
                return;
            };
            let path = typed_destination(path, target.folder());
            let allowed = this.update_in_own_window(cx, |this, window, cx| {
                if discard::pending(&target.file, cx)
                    || this.current_draft().as_deref() == Some(target.folder())
                    || this.draft_open_elsewhere(target.folder(), cx)
                {
                    reader_toast::error(
                        "The draft is busy. Open it to save its latest text.",
                        window,
                        cx,
                    );
                    return false;
                }
                true
            });
            if !matches!(allowed, Ok(true)) {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { save_closed_draft(&session, &target, &path) })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| match result {
                Ok((name, retired)) => {
                    report_draft_saved(&name, retired, window, cx);
                    this.load_open_drafts(cx);
                    let source = cx.entity_id();
                    cx.defer(move |cx| reader_open_drafts::refresh_scratch_windows(source, cx));
                }
                Err(error) => show_draft_save_error(error, window, cx),
            });
        })
        .detach();
    }

    /// Save on an untitled draft: choose its name and folder (proposed: the
    /// folder it was created from), write it and its attachments there
    /// without overwriting anything, show the saved file in this window and
    /// retire the draft once nothing in it is newer than what was saved.
    pub(super) fn save_draft_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_open_draft_as(None, window, cx);
    }

    fn save_open_draft_as(
        &mut self,
        target: Option<discard::Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(folder), Some(session)) = (self.current_draft(), self.session_directory.clone())
        else {
            return;
        };
        let file = folder.join(self.selected_file());
        if discard::pending(&file, cx) {
            return;
        }
        if self.draft_open_elsewhere(&folder, cx) {
            reader_toast::error(
                "This draft is also open in another window. Close it there, then Save here.",
                window,
                cx,
            );
            return;
        }
        // The newest text: this editor, else recovery ahead of the file.
        let contents = match self.source_text(cx) {
            Some(text) => text,
            None => match content(&session, &folder) {
                Content::Text(text) => text,
                Content::Unknown => {
                    reader_toast::error(
                        "This draft couldn’t be read completely, so it was not saved. It is kept.",
                        window,
                        cx,
                    );
                    return;
                }
            },
        };
        let root = self.vault_root.clone();
        // Without an editor, the disk as Save found it is what this window knows.
        let disk_before = std::fs::read_to_string(&file).unwrap_or_default();
        let picker = prompt_draft_destination(&folder, &contents, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = picker.await else {
                return;
            };
            let path = typed_destination(path, &folder);
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                // The picker can outlive the draft on screen.
                if this.vault_root != root
                    || folder.join(this.selected_file()) != file
                    || this.current_draft().is_none()
                    || !switchable(&session, &folder, cx)
                    || target.as_ref().is_some_and(|target| target.verify_unchanged().is_err())
                {
                    return;
                }
                if this.draft_open_elsewhere(&folder, cx) {
                    reader_toast::error(
                        "This draft is also open in another window. Close it there, then Save here.",
                        window,
                        cx,
                    );
                    return;
                }
                // Text typed while the picker was open is saved too. The
                // draft keeps its own text; only the saved copy may get links
                // rewritten to renamed attachments.
                let draft_text = this.source_text(cx).unwrap_or(contents);
                // What this window last knew on disk, before Save changes it.
                let expected = this.source_disk_base().unwrap_or(disk_before);
                let Some(found) = attachments(&folder) else {
                    show_draft_save_error(anyhow::anyhow!("draft attachments unreadable"), window, cx);
                    return;
                };
                // Attachments go to a fresh folder beside the note under their
                // own names; links Okilum resolves to them are rewritten, and
                // every one is resolved again from the note's new place.
                // Anything that does not check out leaves nothing written.
                if let Err(Refused(reason)) = save_draft(&folder, &path, &found, &draft_text) {
                    diagnostic_error!("Save of the untitled draft refused: {reason}");
                    reader_toast::error(
                        format!("Nothing was saved and the draft is kept. {reason}"),
                        window,
                        cx,
                    );
                    return;
                }
                // Its text is saved: the draft's editor has nothing left to
                // protect. The draft file gets the same text only while the
                // disk is still what this window knew, so the manifest below
                // can prove nothing in the draft is newer.
                this.source_saved_elsewhere(cx);
                this.remember_source_mode();
                this.pane.editing = None;
                let retirable = match sync_draft_file(&folder, &draft_text, &expected) {
                    Ok(DraftFile::Same | DraftFile::Written) => true,
                    Ok(DraftFile::ChangedElsewhere) => {
                        reader_toast::error(
                            "The draft changed outside this window while saving. The saved file has this window’s text; the draft keeps the other changes and stays in Recent.",
                            window,
                            cx,
                        );
                        false
                    }
                    Err(error) => {
                        diagnostic_error!("Could not update the saved draft: {error:#}");
                        false
                    }
                };
                this.start_loading(
                    Opts {
                        open_path: Some(path.clone()),
                        single_file: true,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                let label = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                reader_toast::transient(format!("Saved as «{label}»"), window, cx);
                let history = this.session_directory.clone();
                if !retirable {
                    cx.notify();
                    return;
                }
                // The editor lock is released once its last journal write is
                // done; retire only then, and only if nothing changed.
                let source = cx.entity_id();
                cx.spawn(async move |this, cx| {
                    for _ in 0..50 {
                        let (at_session, at_folder, text, found) =
                            (session.clone(), folder.clone(), draft_text.clone(), found.clone());
                        let outcome = cx
                            .background_executor()
                            .spawn(async move { retire(&at_session, &at_folder, &text, &found) })
                            .await;
                        match outcome {
                            Ok(true) => {
                                if let Some(history) = &history {
                                    let _ = reader_history::ReadingHistory::forget_root(
                                        history, &folder,
                                    );
                                }
                                let _ = this.update(cx, |this, cx| this.load_open_drafts(cx));
                                cx.update(|cx| reader_open_drafts::refresh_scratch_windows(source, cx));
                                return;
                            }
                            Ok(false) => {
                                cx.background_executor()
                                    .timer(Duration::from_millis(100))
                                    .await
                            }
                            Err(error) => {
                                diagnostic_error!("Could not retire the saved draft: {error:#}");
                                return;
                            }
                        }
                    }
                    diagnostic_error!("The saved draft changed or stayed open; it is kept");
                })
                .detach();
                cx.notify();
            });
        })
        .detach();
    }
}

fn prompt_draft_destination(
    folder: &Path,
    contents: &str,
    cx: &mut App,
) -> impl std::future::Future<Output = Option<PathBuf>> {
    let directory = origin(folder)
        .or_else(|| {
            home().map(|home| {
                let documents = home.join("Documents");
                if documents.is_dir() {
                    documents
                } else {
                    home
                }
            })
        })
        .unwrap_or_else(std::env::temp_dir);
    let name = suggested_name(contents, &default_stem(folder), &document_extension(folder));
    let picker = cx.prompt_for_new_path(&directory, Some(&name));
    async move { picker.await.ok()?.ok()? }
}

fn report_draft_saved(name: &str, retired: bool, window: &mut Window, cx: &mut App) {
    if retired {
        reader_toast::transient(format!("Saved as «{name}»"), window, cx);
    } else {
        reader_toast::error(
            format!("Saved as «{name}». The original draft is kept."),
            window,
            cx,
        );
    }
}

fn show_draft_save_error(error: anyhow::Error, window: &mut Window, cx: &mut App) {
    diagnostic_error!("Could not save the untitled draft: {error:#}");
    reader_toast::error(
        format!("Couldn’t save this file. The draft is kept. {error}"),
        window,
        cx,
    );
}
