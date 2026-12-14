//! Untitled new files kept as drafts (#1528), like Notepad++ and Zed.
//!
//! Pure draft storage, link-rewriting save, retype, archive, and discard live in
//! `okilum_shell_platform::reader_untitled`. This module keeps the `Reader` UI
//! glue, save prompts/toasts, and GPUI integration tests.
use super::*;
pub(super) use okilum_shell_platform::reader_untitled::{
    attachments, authoritative_document_name, content, create, create_typed, default_label,
    default_stem, document, document_extension, draft_folder, drafts_directory, home,
    is_document_name, label, label_from_line, list, origin, retire, retired, save_closed_draft,
    save_draft, suggested_name, sync_draft_file, typed_destination, Content, DraftFile, Listed,
    Refused,
};
#[cfg(test)]
use okilum_shell_platform::reader_untitled::{
    collect, recovery_directory, FILE, SAVED, SAVED_LIFETIME,
};

pub(super) mod archive;
pub(super) mod discard;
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{size, TestAppContext, VisualTestContext};

    const LATER: u64 = 172_800;

    /// Real time for the watcher and writers, test time for the Reader's
    /// timers, until `done` holds or ~15 s are up.
    fn settle(
        visual: &mut VisualTestContext,
        reader: &Entity<Reader>,
        what: &str,
        done: impl Fn(&Reader, &App) -> bool,
    ) {
        for _ in 0..150 {
            std::thread::sleep(Duration::from_millis(100));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
            if reader.read_with(visual, |reader, cx| done(reader, cx)) {
                return;
            }
        }
        let state = reader.read_with(visual, |r, _| {
            format!(
                "root={:?} rel={:?} single={} editing={} loading={:?} notice={:?}",
                r.vault_root,
                r.pane.current_rel,
                r.single_file,
                r.pane.editing.is_some(),
                r.loading.as_ref().map(|l| l.active),
                r.link_notice
            )
        });
        panic!("not reached after 15 s: {what}; {state}");
    }

    fn open_single<'a>(
        cx: &'a mut TestAppContext,
        file: &Path,
        session: &Path,
    ) -> (Entity<Reader>, &'a mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(file.to_path_buf()),
                        session_directory: Some(session.to_path_buf()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        (entity.unwrap(), visual)
    }

    /// #3182 review: an untitled draft's folder is app state, not a vault.
    /// Today's note there is refused: nothing is published into the draft
    /// folder and the draft keeps its text and its Save As.
    #[gpui::test]
    fn todays_note_is_refused_in_an_untitled_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| r.new_untitled(window, cx));
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        visual.simulate_input("Keep me");
        visual.run_until_parked();
        let folder = reader.read_with(visual, |r, cx| {
            assert_eq!(r.source_text(cx).as_deref(), Some("Keep me"));
            r.current_draft().unwrap()
        });
        let today = okilum_core::daily_notes::Settings::default()
            .relative_path(crate::reader_daily_notes::now())
            .unwrap();
        reader.update_in(visual, |r, window, cx| r.open_daily_note(window, cx));
        visual.run_until_parked();
        assert!(!folder.join(&today).exists(), "no daily note in app state");
        assert!(!docs.join(&today).exists());
        let notes: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.to_lowercase().ends_with(".md"))
            .collect();
        assert_eq!(notes, [FILE], "only the draft itself");
        reader.read_with(visual, |r, cx| {
            assert_eq!(r.current_draft().as_deref(), Some(folder.as_path()));
            assert_eq!(r.pane.current_rel, FILE);
            assert_eq!(r.source_text(cx).as_deref(), Some("Keep me"));
            assert!(
                r.link_notice
                    .as_ref()
                    .is_some_and(|notice| notice.contains("needs a vault")),
                "the refusal says why: {:?}",
                r.link_notice.as_deref()
            );
        });
    }

    /// #1528 end to end: New untitled file needs no name; its text reaches
    /// Okilum's own storage while typing, so a kill loses nothing; after a
    /// restart Recent lists it with an «Unsaved» badge; Save proposes the
    /// folder it came from and the saved file replaces the draft.
    #[gpui::test]
    fn untitled_draft_survives_a_kill_and_saves_beside_its_source(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");

        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file, "positive control: a file opened on its own");
            assert_eq!(r.pane.current_rel, "Start.md");
            assert!(r.current_draft().is_none());
            r.new_untitled(window, cx);
        });
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        let draft = reader.read_with(visual, |r, _| r.vault_root.join(FILE));
        assert!(draft.starts_with(session.canonicalize().unwrap()));
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "");
        visual.simulate_input("Shopping list\nmilk");
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            // Positive control: the keystrokes reached the draft's editor.
            assert_eq!(r.source_text(cx).as_deref(), Some("Shopping list\nmilk"));
        });
        // Nothing explicit: autosave alone must put the text on disk.
        for _ in 0..150 {
            if std::fs::read_to_string(&draft).unwrap_or_default() == "Shopping list\nmilk" {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "Shopping list\nmilk",
            "the text is durable before any close: a kill now loses nothing"
        );
        // Kill: the window goes away without Save or any question.
        reader.update_in(visual, |_, window, _| window.remove_window());
        visual.run_until_parked();
        // A killed process holds no editor lock: release this one's too.
        drop(reader);
        visual.run_until_parked();
        // The draft had a pasted image, which lives below the draft folder
        // until Save, and an embed of it.
        let folder = draft.parent().unwrap().to_path_buf();
        let image = Path::new("@Assets/Images/Pasted image 1.png");
        std::fs::create_dir_all(folder.join(image).parent().unwrap()).unwrap();
        std::fs::write(folder.join(image), b"pasted").unwrap();
        std::fs::write(&draft, "Shopping list\nmilk\n![[Pasted image 1.png]]\n").unwrap();

        // Restart on the original file.
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| r.toggle_recent_gallery(window, cx));
        let draft_path = draft.to_string_lossy().into_owned();
        settle(visual, &reader, "Recent lists the draft", |r, _| {
            r.recent_gallery_entries()
                .iter()
                .any(|entry| entry.path == draft_path && entry.unsaved)
        });
        reader.read_with(visual, |r, _| {
            let entries = r.recent_gallery_entries();
            assert_eq!(entries[0].path, draft_path, "unsaved drafts lead");
            assert_eq!(entries[0].label, "Shopping list");
            let start = docs.join("Start.md").to_string_lossy().into_owned();
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.path == start && !entry.unsaved),
                "the file on screen is listed too: {entries:?}"
            );
        });
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        assert!(visual.debug_bounds("recent-gallery-overlay").is_some());
        assert!(
            visual.debug_bounds("recent-gallery-unsaved-0").is_some(),
            "the draft's card carries the Unsaved badge"
        );
        // The gallery opened on the file on screen; the draft card arrived
        // from the background read before it, and selection stayed put.
        reader.read_with(visual, |r, cx| {
            let start = docs.join("Start.md").to_string_lossy().into_owned();
            assert_eq!(r.recent_switcher.gallery_selection(cx), Some(start));
        });
        visual.simulate_keystrokes("left");
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.recent_switcher.gallery_selection(cx).as_deref(),
                Some(draft_path.as_str())
            );
        });
        visual.simulate_keystrokes("enter");
        settle(visual, &reader, "the draft is back on screen", |r, _| {
            r.current_draft().is_some() && r.pane.note_source.contains("milk")
        });

        // Save: the dialog starts in the folder the draft came from.
        reader.update_in(visual, |r, window, cx| {
            r.focus_handle.focus(window, cx);
        });
        visual.simulate_keystrokes("secondary-s");
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        let proposed = Rc::new(std::cell::RefCell::new(None));
        let saved = docs.join("Shopping list.md");
        visual.simulate_new_path_selection({
            let (proposed, saved) = (proposed.clone(), saved.clone());
            move |directory| {
                *proposed.borrow_mut() = Some(directory.to_path_buf());
                Some(saved)
            }
        });
        settle(
            visual,
            &reader,
            "the saved file replaces the draft",
            |r, _| r.pane.current_rel == "Shopping list.md" && r.current_draft().is_none(),
        );
        assert_eq!(proposed.borrow().as_deref(), Some(docs.as_path()));
        assert_eq!(
            std::fs::read_to_string(&saved).unwrap(),
            "Shopping list\nmilk\n![[Shopping list attachments/@Assets/Images/Pasted image 1.png]]\n",
            "the embed points into the attachments folder"
        );
        assert_eq!(
            std::fs::read(docs.join("Shopping list attachments").join(image)).unwrap(),
            b"pasted",
            "the attachment travels with the saved file under its own name"
        );
        settle(visual, &reader, "the saved draft leaves Recent", |_, _| {
            list(&session).is_empty()
        });
        collect(&session, reader_sidebar::now());
        assert!(folder.join(image).exists(), "kept for a while after Save");
        collect(&session, reader_sidebar::now() + SAVED_LIFETIME + 60);
        assert!(!folder.exists(), "removed once retired and expired");
        reader.read_with(visual, |r, _| assert!(r.single_file));
    }

    /// #3474 end to end in a window: typed text survives Change type, the
    /// window shows the draft under its new name without asking to save a
    /// «deleted» note, and Save proposes and keeps the new extension.
    #[gpui::test]
    fn change_type_reopens_the_draft_and_saves_with_its_extension(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| r.new_untitled(window, cx));
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        visual.simulate_input("const lantern = 42;");
        visual.run_until_parked();
        let folder = reader.read_with(visual, |r, cx| {
            // Positive control: the keystrokes reached the Markdown draft.
            assert_eq!(r.pane.current_rel, FILE);
            assert_eq!(r.source_text(cx).as_deref(), Some("const lantern = 42;"));
            r.current_draft().unwrap()
        });
        let js = types::by_extension("js").unwrap();
        reader.update_in(visual, |r, window, cx| r.change_draft_type(js, window, cx));
        settle(
            visual,
            &reader,
            "the draft shows under its new name",
            // A code draft shows as a file preview with its own editor.
            |r, cx| {
                r.selected_file() == "Untitled.js"
                    && r.source_text(cx)
                        .is_some_and(|text| text.contains("lantern"))
            },
        );
        assert!(
            !visual.update(gpui_component::WindowExt::has_active_dialog),
            "no «Save this note’s contents?» for the renamed draft"
        );
        reader.read_with(visual, |r, _| {
            assert!(r.pane.deleted_note.is_none());
            assert_eq!(r.current_draft().as_deref(), Some(folder.as_path()));
        });
        assert!(!folder.join(FILE).exists());
        assert_eq!(
            std::fs::read_to_string(folder.join("Untitled.js")).unwrap(),
            "const lantern = 42;"
        );

        reader.update_in(visual, |r, window, cx| r.save_draft_as(window, cx));
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        // A name typed without an extension keeps the draft's type.
        visual.simulate_new_path_selection(|_| Some(docs.join("lantern")));
        settle(
            visual,
            &reader,
            "the saved file replaces the draft",
            |r, _| r.selected_file() == "lantern.js" && r.current_draft().is_none(),
        );
        assert_eq!(
            std::fs::read_to_string(docs.join("lantern.js")).unwrap(),
            "const lantern = 42;",
            "saved as typed, no link rewriting for code"
        );
    }

    #[gpui::test]
    fn only_one_change_type_request_starts_per_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        std::fs::write(&file, "const lantern = 42;").unwrap();
        let (reader, visual) = open_single(cx, &file, &session);
        settle(visual, &reader, "the draft is open", |r, _| {
            r.current_draft().is_some()
        });
        reader.update_in(visual, |r, window, cx| {
            let before = r.watcher_generation;
            r.change_draft_type(types::by_extension("js").unwrap(), window, cx);
            let first = r.watcher_generation;
            assert_ne!(before, first, "the first request started");
            r.change_draft_type(types::by_extension("json").unwrap(), window, cx);
            assert_eq!(
                r.watcher_generation, first,
                "the second request did not start"
            );
        });
        settle(visual, &reader, "the first request wins", |r, _| {
            r.selected_file() == "Untitled.js"
        });
        assert!(!file.exists());
        assert!(!file.with_extension("json").exists());
        assert_eq!(
            std::fs::read_to_string(file.with_extension("js")).unwrap(),
            "const lantern = 42;"
        );
    }

    #[gpui::test]
    fn failed_change_type_does_not_recreate_a_missing_markdown_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        let (reader, visual) = open_single(cx, &file, &session);
        settle(visual, &reader, "the draft is open", |r, _| {
            r.current_draft().is_some()
        });

        let mut generation = 0;
        reader.update_in(visual, |r, window, cx| {
            generation = r.pane.navigation.preparation_generation;
            r.change_draft_type(types::by_extension("js").unwrap(), window, cx);
            std::fs::remove_file(&file).unwrap();
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.navigation.preparation_generation, generation);
        });
        assert!(!file.exists());
        assert!(!file.with_extension("js").exists());
    }

    #[gpui::test]
    fn change_draft_type_completion_after_navigation_preserves_deleted_note_guard(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        let keep = docs.join("Keep.md");
        std::fs::write(&keep, "# Keep me\n\nOnly copy in Read view.\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &keep, &session);

        reader.update_in(visual, |r, window, cx| r.new_untitled(window, cx));
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        let folder = reader.read_with(visual, |r, _| r.current_draft().unwrap());
        let draft_file = document(&folder).unwrap();
        reader.update(visual, |r, cx| {
            assert!(r.release_draft_editor(&draft_file, cx));
        });
        let recovery = recovery_directory(&session);
        let lock = okilum_core::file_editor::FileEditor::open(&draft_file, &recovery).unwrap();

        let js = types::by_extension("js").unwrap();
        reader.update_in(visual, |r, window, cx| r.change_draft_type(js, window, cx));

        // Navigate away while the background retype retry loop is still waiting.
        reader.update_in(visual, |r, window, cx| {
            r.start_loading(
                Opts {
                    open_path: Some(keep.clone()),
                    single_file: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        settle(visual, &reader, "Keep.md is open", |r, _| {
            r.selected_file() == "Keep.md" && r.pane.note_source.contains("Only copy")
        });
        std::fs::remove_file(&keep).unwrap();
        reader.update(visual, |r, cx| {
            assert!(r.track_deleted_note(&Default::default(), cx));
            assert!(r.pane.deleted_note.is_some());
        });

        drop(lock);
        settle(visual, &reader, "draft renamed on disk", |_, _| {
            folder.join("Untitled.js").is_file()
        });
        visual.run_until_parked();

        reader.read_with(visual, |r, _| {
            assert_eq!(r.selected_file(), "Keep.md");
            assert!(
                r.pane.deleted_note.is_some(),
                "late retype completion must not clear another note's deleted-note guard"
            );
            assert!(
                !r.left_deleted_note(),
                "late retype completion must not authorize leaving another deleted note"
            );
        });
    }

    #[gpui::test]
    fn type_picker_acceptance_after_navigation_does_not_retype_other_draft(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        std::fs::create_dir_all(&session).unwrap();
        let draft_a = create(&session, None).unwrap();
        let draft_b = create(&session, None).unwrap();
        std::fs::write(&draft_a, "Draft A\n").unwrap();
        std::fs::write(&draft_b, "Draft B\n").unwrap();

        let (reader, visual) = open_single(cx, &draft_a, &session);
        settle(visual, &reader, "draft A open", |r, _| {
            r.current_draft().as_deref() == draft_a.parent()
        });

        reader.update_in(visual, |r, window, cx| r.choose_draft_type(window, cx));
        let picker = reader.read_with(visual, |r, _| {
            r.open_drafts.type_picker.clone().expect("picker open")
        });

        // Navigate to draft B while the picker captured draft A.
        reader.update_in(visual, |r, window, cx| {
            r.start_loading(
                Opts {
                    open_path: Some(draft_b.clone()),
                    single_file: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        settle(visual, &reader, "draft B open", |r, _| {
            r.current_draft().as_deref() == draft_b.parent()
        });

        // Pick a non-Markdown type in the stale picker and accept it.
        picker.update_in(visual, |picker, window, cx| {
            picker.step(1, cx);
            picker.accept(window, cx);
        });
        visual.run_until_parked();

        assert!(
            draft_b.is_file(),
            "stale picker acceptance must not retype draft B"
        );
        assert!(
            draft_a.is_file(),
            "stale picker acceptance must not retype draft A either"
        );
    }

    #[gpui::test]
    fn non_authoritative_recognized_sibling_is_not_current_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        std::fs::create_dir_all(&session).unwrap();
        let md = create(&session, None).unwrap();
        std::fs::write(&md, "# Authoritative draft\n").unwrap();
        let attachment = md.parent().unwrap().join("Untitled.txt");
        std::fs::write(&attachment, "attachment text\n").unwrap();

        let (reader, visual) = open_single(cx, &attachment, &session);
        settle(visual, &reader, "attachment opened", |r, _| {
            r.selected_file() == "Untitled.txt"
        });
        reader.read_with(visual, |r, _| {
            assert!(
                r.current_draft().is_none(),
                "Untitled.txt attachment must not be treated as the draft document when Untitled.md is authoritative"
            );
        });
    }

    /// Re-review P1-2: an edit to the draft made outside this window while
    /// the Save dialog is open is never overwritten. Both are kept: the saved
    /// file has this window's text, the draft keeps the other edit and stays
    /// an unsaved draft in Recent.
    #[gpui::test]
    fn an_edit_elsewhere_during_save_keeps_both(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, Some(&docs)).unwrap();
        std::fs::write(&draft, "Mine\n").unwrap();
        let (reader, visual) = open_single(cx, &draft, &session);
        settle(visual, &reader, "the draft is on screen", |r, _| {
            r.current_draft().is_some() && r.pane.note_source.contains("Mine")
        });
        reader.update_in(visual, |r, window, cx| r.focus_handle.focus(window, cx));
        visual.simulate_keystrokes("secondary-s");
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        // Meanwhile something else writes the draft file.
        std::fs::write(&draft, "Theirs\n").unwrap();
        let saved = docs.join("Mine.md");
        visual.simulate_new_path_selection({
            let saved = saved.clone();
            move |_| Some(saved)
        });
        settle(visual, &reader, "the saved file is on screen", |r, _| {
            r.pane.current_rel == "Mine.md"
        });
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "Mine\n");
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "Theirs\n",
            "the other edit is never overwritten"
        );
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(50));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        let listed = list(&session);
        assert_eq!(listed.len(), 1, "the draft stays unsaved in Recent");
        assert_eq!(listed[0].label, "Theirs");
        collect(&session, reader_sidebar::now() + LATER);
        assert!(draft.exists());
    }

    /// Re-review 4: when the post-check refuses, Save leaves nothing behind
    /// and the draft is not retired: still on screen, unchanged, in Recent.
    #[gpui::test]
    fn a_refused_post_check_keeps_the_draft_unretired(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, Some(&docs)).unwrap();
        let folder = draft.parent().unwrap().to_path_buf();
        std::fs::write(folder.join("a.png"), b"image").unwrap();
        let text = "Mine ![p][p] ![q][q]\n\n[p]: a.png\n\n- [q]: a.png\n";
        std::fs::write(&draft, text).unwrap();
        let (reader, visual) = open_single(cx, &draft, &session);
        settle(visual, &reader, "the draft is on screen", |r, _| {
            r.current_draft().is_some() && r.pane.note_source.contains("Mine")
        });
        reader.update_in(visual, |r, window, cx| r.focus_handle.focus(window, cx));
        visual.simulate_keystrokes("secondary-s");
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        visual.simulate_new_path_selection({
            let saved = docs.join("Mine.md");
            move |_| Some(saved)
        });
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(50));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        assert!(
            std::fs::read_dir(&docs).unwrap().next().is_none(),
            "nothing is left in the destination"
        );
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), text);
        assert!(!folder.join(SAVED).exists(), "never retired");
        assert_eq!(list(&session).len(), 1, "still unsaved in Recent");
        reader.read_with(visual, |r, _| {
            assert!(r.current_draft().is_some(), "the draft stays on screen")
        });
        collect(&session, reader_sidebar::now() + LATER);
        assert!(draft.exists());
    }

    /// In a single-file window New note proposes the open file's folder, not
    /// the tree selection (#1528); explicit destinations and New Folder keep
    /// the tree's.
    #[gpui::test]
    fn single_file_new_note_goes_beside_the_open_file(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("folder");
        std::fs::create_dir_all(root.join("Child")).unwrap();
        std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
        std::fs::write(root.join("Child/Next.md"), "# Next\n").unwrap();
        let (reader, visual) = open_single(cx, &root.join("Start.md"), &temp.path().join("state"));
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file);
            r.load_quick_folder("Child".into(), cx);
            r.open_note("Child/Next.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(r.selected_file(), "Child/Next.md");
            // A real, unrelated selection is the positive control: without
            // the fix New note proposes the root instead of Child.
            r.tree.cursor = Some("Start.md".into());
            assert_eq!(r.tree.selected_creation_folder().as_deref(), Some(""));
            r.new_note(None, window, cx);
            assert_eq!(r.creation.as_ref().unwrap().folder, "Child");
            let input = r.creation.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_value("Sibling", window, cx));
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(root.join("Child/Sibling.md").is_file());
        assert!(!root.join("Sibling.md").exists());
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file, "creating a file never enrolls a vault");
            r.new_note(Some(""), window, cx);
            assert_eq!(r.creation.as_ref().unwrap().folder, "");
            r.cancel_creation(window, cx);
            r.tree.cursor = Some("Start.md".into());
            r.new_folder(None, window, cx);
            assert_eq!(r.creation.as_ref().unwrap().folder, "");
            r.cancel_creation(window, cx);
        });
    }

    /// #3458: the primary New scratch shortcut works from a single-file window
    /// (opening a draft in place) and from the start screen (app-level handler).
    #[gpui::test]
    fn new_scratch_shortcut_opens_draft_from_single_file_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
            reader_open::install(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.read_with(visual, |r, _| {
            assert!(r.single_file);
            assert!(r.current_draft().is_none());
        });
        visual.simulate_keystrokes(reader_open::NEW_SCRATCH_KEY);
        settle(
            visual,
            &reader,
            "the primary New scratch shortcut opens a draft in a single-file window",
            |r, _| r.current_draft().is_some() && r.pane.editing.is_some(),
        );
    }
}
