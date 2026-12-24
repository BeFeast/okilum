//! Daily notes (#3182), after Obsidian's core Daily notes plugin.
//!
//! «Today's note» opens today's note, or creates it in the daily notes folder
//! from the daily template. Where the settings come from, in order:
//! the choice made in Okilum (stored with app state per vault, never in the
//! vault); the vault's `.obsidian/daily-notes.json`, used as is; otherwise
//! nothing is set up and the first press asks, in a small dialog with the
//! folder (`Daily`) and a template from the templates folder prefilled.
//! A daily note never goes into the vault root.
use super::*;
use anyhow::Context as _;
use gpui_component::{input::InputEvent, RopeExt as _, WindowExt as _};
use okilum_core::daily_notes::{Settings as DailySettings, Today};
#[allow(unused_imports)]
pub(super) use okilum_shell_text::reader_daily_notes::{
    effective_settings, effective_summary, folder_in_vault, load_with_folders, now, save,
    setup_preview, template_label, typed_folder, Origin, Prefs, Templates, FORMATS,
};
use okilum_shell_text::reader_daily_notes_ui::{self as ui, OtherTemplate, PickTemplate};

/// The first-press dialog's choices (#3182, #3700). An entity of its own: the
/// dialog layer is drawn inside the Reader's render, so its builder reads this,
/// never the Reader.
pub(super) struct Setup {
    root: PathBuf,
    vault_name: Option<String>,
    folder: Entity<InputState>,
    template: Option<String>,
    candidates: Vec<String>,
    error: Option<String>,
    _subscription: Subscription,
}

/// Where «Other file in this vault…» puts its choice.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PickFor {
    Setup,
    Template,
    Entry,
}

impl Reader {
    /// Settings shows the same preference «Today's note» uses; read once per
    /// vault and again after each change.
    pub(super) fn ensure_daily_prefs(&mut self) {
        if self
            .daily_notes
            .as_ref()
            .is_some_and(|(root, _)| root == &self.vault_root)
        {
            return;
        }
        let _ = self.reload_daily_prefs();
    }

    fn reload_daily_prefs(&mut self) -> Result<Prefs, String> {
        let folders = self.vault.folders();
        let loaded = match &self.session_directory {
            Some(state) => load_with_folders(state, &self.vault_root, folders)
                .map_err(|error| format!("{error:#}")),
            None => Err("No preference storage is available.".into()),
        };
        self.daily_templates = self
            .creation_templates()
            .map(|catalog| {
                let candidates =
                    okilum_core::daily_notes::template_candidates(&self.vault_root, &catalog);
                Templates {
                    suggested: okilum_core::daily_notes::suggested_template(&candidates),
                    candidates,
                }
            })
            .unwrap_or_default();
        self.daily_notes = Some((self.vault_root.clone(), loaded.clone()));
        loaded
    }

    fn set_daily_settings(&mut self, settings: DailySettings, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.session_directory.clone() else {
            return false;
        };
        self.daily_notes_error = save(&state, &self.vault_root, &settings)
            .err()
            .map(|error| format!("Could not save: {error}"));
        if self.daily_notes_error.is_none() {
            self.daily_notes = Some((
                self.vault_root.clone(),
                Ok(Prefs {
                    settings,
                    origin: Origin::Okilum,
                }),
            ));
        }
        cx.notify();
        self.daily_notes_error.is_none()
    }

    /// The settings to change from Settings: those in effect (what the
    /// dialog would propose while nothing is set up), or the defaults when the
    /// stored preference cannot be read (choosing again repairs it).
    fn daily_settings(&mut self) -> DailySettings {
        self.ensure_daily_prefs();
        match &self.daily_notes {
            Some((_, Ok(prefs))) => effective_settings(prefs, &self.daily_templates),
            _ => DailySettings::default(),
        }
    }

    fn set_daily_format(&mut self, format: &str, cx: &mut Context<Self>) {
        let mut settings = self.daily_settings();
        settings.format = format.into();
        self.set_daily_settings(settings, cx);
    }

    fn set_daily_template(&mut self, template: Option<String>, cx: &mut Context<Self>) {
        let mut settings = self.daily_settings();
        settings.template = template.unwrap_or_default();
        if let Err(error) = settings.template_parts() {
            self.daily_notes_error = Some(format!("{error:#}"));
            cx.notify();
            return;
        }
        self.set_daily_settings(settings, cx);
    }

    fn choose_daily_folder(&mut self, cx: &mut Context<Self>) {
        let root = self.vault_root.clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the daily notes folder in this vault".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let folder = folder_in_vault(&root, &chosen);
            let _ = this.update(cx, |this, cx| {
                if this.vault_root != root {
                    return;
                }
                match folder {
                    Some(folder) => {
                        let mut settings = this.daily_settings();
                        settings.folder = folder;
                        this.set_daily_settings(settings, cx);
                    }
                    None => {
                        this.daily_notes_error =
                            Some("Choose a folder inside this vault, not the vault itself.".into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// A template outside the list: any Markdown note in this vault, picked
    /// natively, for the open dialog, the daily template or the entry template.
    fn choose_daily_template_file(&mut self, target: PickFor, cx: &mut Context<Self>) {
        let setup = target == PickFor::Setup;
        let root = self.vault_root.clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose the daily note template in this vault".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let note = reader_reminder_settings::note_in_vault(&root, &chosen);
            let _ = this.update(cx, |this, cx| {
                if this.vault_root != root {
                    return;
                }
                let Some(note) = note else {
                    let error = "Choose a Markdown note inside this vault.".to_owned();
                    match this.daily_setup.clone().filter(|_| setup) {
                        Some(dialog) => dialog.update(cx, |dialog, cx| {
                            dialog.error = Some(error);
                            cx.notify();
                        }),
                        None => this.daily_notes_error = Some(error),
                    }
                    cx.notify();
                    return;
                };
                match target {
                    PickFor::Setup => this.set_setup_template(Some(note), cx),
                    PickFor::Template => this.set_daily_template(Some(note), cx),
                    PickFor::Entry => this.set_daily_entry(Some(note), cx),
                }
            });
        })
        .detach();
    }

    fn set_setup_template(&mut self, template: Option<String>, cx: &mut Context<Self>) {
        if let Some(setup) = self.daily_setup.clone() {
            let check = DailySettings {
                template: template.clone().unwrap_or_default(),
                ..Default::default()
            };
            let checked = check.template_parts();
            setup.update(cx, |setup, cx| {
                match checked {
                    Ok(_) => {
                        setup.template = template;
                        setup.error = None;
                    }
                    Err(error) => setup.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
            cx.notify();
        }
    }

    fn choose_setup_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.vault_root.clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the daily notes folder in this vault".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let folder = folder_in_vault(&root, &chosen);
            let _ = this.update_in(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                let Some(setup) = this.daily_setup.clone() else {
                    return;
                };
                match folder {
                    Some(folder) => {
                        let input = setup.read(cx).folder.clone();
                        input.update(cx, |input, cx| {
                            input.set_value(folder, window, cx);
                            input.focus(window, cx);
                        });
                        setup.update(cx, |setup, cx| {
                            setup.error = None;
                            cx.notify();
                        });
                    }
                    None => {
                        setup.update(cx, |setup, cx| {
                            setup.error = Some(
                                "Choose a folder inside this vault, not the vault itself.".into(),
                            );
                            cx.notify();
                        });
                    }
                }
                cx.notify();
                window.refresh();
            });
        })
        .detach();
    }

    /// Nothing set up yet: ask where, prefilled with a real folder, instead of
    /// writing anything.
    fn begin_daily_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folders = self.vault.folders();
        let initial = okilum_core::daily_notes::default_folder(&self.vault_root, folders);
        let folder = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(initial.clone())
                .default_value(initial)
        });
        let opened = folder.clone();
        let vault_name = vault_name::read(&self.vault_root);
        let template = self.daily_templates.suggested.clone();
        let candidates = self.daily_templates.candidates.clone();
        let root = self.vault_root.clone();
        let setup = cx.new(|cx| {
            let subscription = cx.subscribe_in(
                &folder,
                window,
                |setup: &mut Setup, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        setup.error = None;
                        cx.notify();
                        window.refresh();
                    }
                },
            );
            Setup {
                root,
                vault_name,
                folder,
                template,
                candidates,
                error: None,
                _subscription: subscription,
            }
        });
        self.daily_setup = Some(setup.clone());
        let reader = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            setup_dialog(dialog, &setup, reader.clone(), cx)
        });
        // The dialog claims focus as it opens; give focus back to the folder
        // field right after so typing or Enter works immediately.
        window.defer(cx, move |window, cx| {
            opened.update(cx, |input, cx| {
                let end = input.text().offset_to_position(input.text().len());
                input.set_cursor_position(end, window, cx);
            });
        });
        cx.notify();
    }

    /// The dialog's Create: save the choice, then make and open today's note.
    pub(super) fn confirm_daily_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(setup) = self.daily_setup.clone() else {
            return;
        };
        let (root, input, template) = {
            let setup = setup.read(cx);
            (
                setup.root.clone(),
                setup.folder.clone(),
                setup.template.clone().unwrap_or_default(),
            )
        };
        if root != self.vault_root {
            self.daily_setup = None;
            window.close_dialog(cx);
            return;
        }
        let folder = typed_folder(&input.read(cx).value());
        let settings = folder.and_then(|folder| {
            let settings = DailySettings {
                folder,
                format: okilum_core::daily_notes::DEFAULT_FORMAT.into(),
                template,
                entry: String::new(),
            };
            settings
                .relative_path(now())
                .and(settings.template_parts())
                .map_err(|error| format!("{error:#}"))?;
            Ok(settings)
        });
        let saved = match settings {
            Ok(settings) => {
                if self.set_daily_settings(settings, cx) {
                    Ok(())
                } else {
                    Err(self
                        .daily_notes_error
                        .clone()
                        .unwrap_or_else(|| "No preference storage is available.".into()))
                }
            }
            Err(error) => Err(error),
        };
        if let Err(error) = saved {
            setup.update(cx, |setup, cx| {
                setup.error = Some(error);
                cx.notify();
            });
            cx.notify();
            return;
        }
        self.daily_setup = None;
        window.close_dialog(cx);
        self.open_daily_note(window, cx);
    }

    pub(super) fn cancel_daily_setup(&mut self, cx: &mut Context<Self>) {
        if self.daily_setup.take().is_some() {
            cx.notify();
        }
    }

    /// «Today's note»: open today's note, or create it from the template.
    pub(super) fn open_daily_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creation.is_some()
            || self.renaming.is_some()
            || self.trash_pending
            || self.note_move_pending
            || self.daily_setup.is_some()
        {
            self.file_operation_blocked(
                "daily_note",
                "",
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        if self.loading.as_ref().is_some_and(|l| l.active) || self.session_directory.is_none() {
            self.file_operation_blocked(
                "daily_note",
                "",
                "Wait for the vault and draft recovery storage before creating files.",
                cx,
            );
            return;
        }
        // An untitled draft's folder is Okilum's own storage, not a vault:
        // a dated note there would be stranded in app state, and the draft
        // would lose its Save As (#1528). Also after browsing to another file
        // of that folder, so the check is on the root, not the file on screen.
        if self
            .session_directory
            .as_deref()
            .and_then(|state| reader_untitled::draft_folder(state, &self.vault_root))
            .is_some()
        {
            self.file_operation_blocked(
                "daily_note",
                "",
                "Today's note needs a vault. Open a folder first.",
                cx,
            );
            return;
        }
        if self.leaving_deleted_note(None, cx) {
            self.ask_leaving_deleted_note(
                Box::new(|this, window, cx| this.open_daily_note(window, cx)),
                window,
                cx,
            );
            return;
        }
        let folders = self.vault.folders();
        if folders.layout_unavailable() {
            reader_toast::error("Vault layout is unavailable".to_owned(), window, cx);
            return;
        }
        let prefs = match self.reload_daily_prefs() {
            Ok(prefs) => prefs,
            Err(error) => {
                reader_toast::error(format!("Cannot open today's note: {error}"), window, cx);
                return;
            }
        };
        if prefs.origin == Origin::Default {
            self.trace_file_operation("daily_note", "setup", "", None, cx);
            self.begin_daily_setup(window, cx);
            return;
        }
        let settings = effective_settings(&prefs, &self.daily_templates);
        let root = self.vault_root.clone();
        let result = (|| -> anyhow::Result<Today> {
            let state = self
                .session_directory
                .clone()
                .context("No draft recovery storage")?;
            let templates = self.creation_templates()?;
            anyhow::ensure!(
                self.save_source_for_navigation(cx),
                "Resolve the current note's save before opening another"
            );
            okilum_core::daily_notes::open_or_create(
                &root,
                &settings,
                &templates,
                now(),
                &state.join("editor-drafts"),
            )
        })();
        if result.is_ok() {
            self.prepare_daily_show(window, cx);
        }
        match result {
            Ok(Today::Existing(rel)) => self.append_daily_entry(rel, &settings, window, cx),
            Ok(Today::Created { rel, source }) => {
                self.trace_file_operation("daily_note", "created", &rel, None, cx);
                self.show_created_note(rel, source, window, cx);
            }
            Ok(Today::Draft { rel, text }) => {
                self.trace_file_operation("daily_note", "draft", &rel, None, cx);
                self.offer_daily_draft(rel, text, window, cx);
            }
            Err(error) => {
                let error = format!("{error:#}");
                self.trace_file_operation("daily_note", "failed", "", Some(&error), cx);
                reader_toast::error(format!("Cannot open today's note: {error}"), window, cx);
            }
        }
        cx.notify();
    }
}

impl Reader {
    /// A later press the same day (#3182): append a timed entry at the end of
    /// today's note and put the cursor under it. The note template is not
    /// applied again. An open editor saves and closes first, so the append
    /// goes through the note's own editor without a second lock holder.
    fn append_daily_entry(
        &mut self,
        rel: String,
        settings: &DailySettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.editing.is_some() && !self.leave_source(cx) {
            reader_toast::error(
                "Cannot add to today's note: resolve the current note's save first",
                window,
                cx,
            );
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        let drafts = state.join("editor-drafts");
        // Unsaved edits from before (a crash, another session) wait for the
        // normal recovery offer: open the note as it is and add nothing, so
        // the entry never publishes a draft nobody reviewed (#3182).
        if okilum_core::file_editor::FileEditor::has_unsaved_draft(
            &self.vault_root.join(&rel),
            &drafts,
        )
        .unwrap_or(true)
        {
            self.trace_file_operation("daily_note", "draft-waiting", &rel, None, cx);
            self.open_note(&rel, None, window, cx);
            reader_toast::transient(
                "Today's note has unsaved edits from before. Restore them or keep the note as it is, then press Today's note again to add an entry.",
                window,
                cx,
            );
            return;
        }
        match okilum_core::daily_notes::append_entry(
            &self.vault_root,
            &rel,
            settings,
            now(),
            &state.join("editor-drafts"),
        ) {
            Ok((source, cursor)) => {
                self.trace_file_operation("daily_note", "entry", &rel, None, cx);
                self.show_written_note(rel, &source, cursor, window, cx);
            }
            Err(error) => {
                let error = format!("{error:#}");
                self.trace_file_operation("daily_note", "failed", &rel, Some(&error), cx);
                reader_toast::error(format!("Cannot add to today's note: {error}"), window, cx);
                self.open_note(&rel, None, window, cx);
            }
        }
    }

    /// Bring the Reader to the note: from Inbox, Projects or Logs, and over
    /// Quick Look, as `open_note` does.
    fn prepare_daily_show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.now_row_opening = None;
        if self.project_navigation.active.is_none() {
            self.close_project(window, cx);
        }
        self.project_navigation.section = reader_project_navigation::Section::Reader;
        self.tree_preview.close();
    }

    /// Today's note is gone but its unsaved draft is kept (#3182): ask,
    /// never «choose another name».
    fn offer_daily_draft(
        &mut self,
        rel: String,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preview: String = text.lines().take(8).collect::<Vec<_>>().join("\n");
        let reader = cx.entity().downgrade();
        // Both answers act on exactly what is shown: this vault, this note.
        let root = self.vault_root.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            draft_dialog(dialog, &root, &rel, &preview, reader.clone(), cx)
        });
        cx.notify();
    }

    /// «Restore draft»: the draft becomes today's note again.
    pub(super) fn restore_daily_draft(
        &mut self,
        root: &Path,
        rel: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_choice_still_applies(root, window, cx) {
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        match okilum_core::daily_notes::restore_draft(
            &self.vault_root,
            &rel,
            &state.join("editor-drafts"),
        ) {
            Ok(Today::Created { rel, source }) => {
                self.trace_file_operation("daily_note", "restored", &rel, None, cx);
                self.prepare_daily_show(window, cx);
                self.show_created_note(rel, source, window, cx);
            }
            // The note came back meanwhile (Sync, another window): nothing was
            // written; it opens with its normal recovery offer.
            Ok(Today::Existing(rel)) | Ok(Today::Draft { rel, .. }) => {
                self.trace_file_operation("daily_note", "back", &rel, None, cx);
                self.prepare_daily_show(window, cx);
                self.open_note(&rel, None, window, cx);
                reader_toast::transient(
                    "Today's note is back on disk; nothing was overwritten. Its unsaved edits are offered on the note.",
                    window,
                    cx,
                );
            }
            Err(error) => {
                let error = format!("{error:#}");
                self.trace_file_operation("daily_note", "failed", &rel, Some(&error), cx);
                reader_toast::error(format!("Cannot restore the draft: {error}"), window, cx);
            }
        }
        cx.notify();
    }

    /// The vault the choice was shown in is still the one open; else nothing
    /// is touched and the person presses Today's note again.
    fn daily_choice_still_applies(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.vault_root == root {
            return true;
        }
        reader_toast::transient(
            "Another vault is open now; nothing was changed. Press Today's note again.",
            window,
            cx,
        );
        false
    }

    /// «Start fresh from template» for the note the choice was shown for
    /// (`rel`, not the clock's day): its draft stays in Recover notes.
    pub(super) fn start_fresh_daily_note(
        &mut self,
        root: &Path,
        rel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_choice_still_applies(root, window, cx) {
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        let result = (|| -> anyhow::Result<Today> {
            let prefs = self.reload_daily_prefs().map_err(anyhow::Error::msg)?;
            let templates = self.creation_templates()?;
            okilum_core::daily_notes::start_fresh(
                &self.vault_root,
                rel,
                &prefs.settings,
                &templates,
                now(),
                &state.join("editor-drafts"),
            )
        })();
        match result {
            Ok(Today::Created { rel, source }) => {
                self.trace_file_operation("daily_note", "fresh", &rel, None, cx);
                self.prepare_daily_show(window, cx);
                self.show_created_note(rel, source, window, cx);
                reader_toast::transient(
                    "The earlier draft is kept in File → Recover notes…",
                    window,
                    cx,
                );
            }
            Ok(Today::Existing(rel)) | Ok(Today::Draft { rel, .. }) => {
                self.prepare_daily_show(window, cx);
                self.open_note(&rel, None, window, cx);
            }
            Err(error) => {
                let error = format!("{error:#}");
                self.trace_file_operation("daily_note", "failed", "", Some(&error), cx);
                reader_toast::error(format!("Cannot start today's note: {error}"), window, cx);
            }
        }
        cx.notify();
    }

    fn set_daily_entry(&mut self, entry: Option<String>, cx: &mut Context<Self>) {
        let mut settings = self.daily_settings();
        settings.entry = entry.unwrap_or_default();
        if let Err(error) = settings.entry_parts() {
            self.daily_notes_error = Some(format!("{error:#}"));
            cx.notify();
            return;
        }
        self.set_daily_settings(settings, cx);
    }
}

/// A waiting draft of today's note: Restore it, or start fresh and keep it
/// in recovery. Built from values only; it never reads the Reader.
fn draft_dialog(
    dialog: gpui_component::dialog::Dialog,
    root: &Path,
    rel: &str,
    preview: &str,
    reader: WeakEntity<Reader>,
    cx: &mut App,
) -> gpui_component::dialog::Dialog {
    let (restore, fresh) = (reader.clone(), reader);
    let restore_rel = rel.to_owned();
    let fresh_rel = rel.to_owned();
    let (restore_root, fresh_root) = (root.to_path_buf(), root.to_path_buf());
    ui::draft_dialog(
        dialog,
        rel,
        preview,
        Rc::new(move |window, cx| {
            let _ = fresh.update(cx, |this, cx| {
                this.start_fresh_daily_note(&fresh_root, &fresh_rel, window, cx)
            });
        }),
        Rc::new(move |window, cx| {
            let rel = restore_rel.clone();
            let _ = restore.update(cx, |this, cx| {
                this.restore_daily_draft(&restore_root, rel, window, cx)
            });
        }),
        cx,
    )
}

/// The first-press dialog: folder and template, prefilled; Create or Cancel.
fn setup_dialog(
    dialog: gpui_component::dialog::Dialog,
    setup: &Entity<Setup>,
    reader: WeakEntity<Reader>,
    cx: &mut App,
) -> gpui_component::dialog::Dialog {
    let setup = setup.read(cx);
    let root = setup.root.clone();
    let vault_name = setup.vault_name.clone();
    let folder = setup.folder.clone();
    let template = setup.template.clone();
    let candidates = setup.candidates.clone();
    let error = setup.error.clone();
    let choose_folder = reader.clone();
    let pick_reader = reader.clone();
    let pick: PickTemplate = Rc::new(move |template, window, cx| {
        let _ = pick_reader.update(cx, |this, cx| this.set_setup_template(template, cx));
        window.refresh();
    });
    let other_reader = reader.clone();
    let other: OtherTemplate = Rc::new(move |_, cx| {
        let _ = other_reader.update(cx, |this, cx| {
            this.choose_daily_template_file(PickFor::Setup, cx)
        });
    });
    let (create, cancel) = (reader.clone(), reader);
    ui::setup_dialog(
        dialog,
        ui::SetupDialogProps {
            root,
            vault_name,
            folder,
            template,
            candidates,
            error,
            on_choose_folder: Rc::new(move |window, cx| {
                let _ = choose_folder.update(cx, |this, cx| this.choose_setup_folder(window, cx));
            }),
            on_pick_template: pick,
            on_other_template: other,
            on_confirm: Rc::new(move |window, cx| {
                let _ = create.update(cx, |this, cx| this.confirm_daily_setup(window, cx));
            }),
            on_cancel: Rc::new(move |cx| {
                let _ = cancel.update(cx, |this, cx| this.cancel_daily_setup(cx));
            }),
        },
        cx,
    )
}

/// Settings → Vault rows for daily notes. They call straight into the reader:
/// the preference belongs to the vault window, like the reminders note.
pub(super) fn controls(reader: &Entity<Reader>, cx: &App) -> AnyElement {
    let state = reader.read(cx);
    let storage = state.session_directory.is_some();
    let (prefs, load_error) = match &state.daily_notes {
        Some((root, Ok(prefs))) if root == &state.vault_root => (Some(prefs.clone()), None),
        Some((root, Err(error))) if root == &state.vault_root => (None, Some(error.clone())),
        _ => (None, None),
    };
    let templates = state.daily_templates.clone();
    let error = load_error.or_else(|| state.daily_notes_error.clone());
    let (folder_reader, format_reader) = (reader.clone(), reader.clone());
    let pick_reader = reader.downgrade();
    let other_reader = reader.downgrade();
    let entry_reader = reader.downgrade();
    let other_entry_reader = reader.downgrade();
    ui::controls(
        ui::DailyControlsProps {
            storage,
            prefs,
            error,
            templates,
            on_choose_folder: Rc::new(move |cx| {
                folder_reader.update(cx, |reader, cx| reader.choose_daily_folder(cx))
            }),
            on_set_format: Rc::new(move |format, cx| {
                format_reader.update(cx, |reader, cx| reader.set_daily_format(format, cx))
            }),
            on_pick_template: Rc::new(move |template, _, cx| {
                let _ = pick_reader.update(cx, |this, cx| this.set_daily_template(template, cx));
            }),
            on_other_template: Rc::new(move |_, cx| {
                let _ = other_reader.update(cx, |this, cx| {
                    this.choose_daily_template_file(PickFor::Template, cx)
                });
            }),
            on_pick_entry: Rc::new(move |entry, _, cx| {
                let _ = entry_reader.update(cx, |this, cx| this.set_daily_entry(entry, cx));
            }),
            on_other_entry: Rc::new(move |_, cx| {
                let _ = other_entry_reader.update(cx, |this, cx| {
                    this.choose_daily_template_file(PickFor::Entry, cx)
                });
            }),
        },
        cx,
    )
}

#[cfg(any(test, feature = "reader-test-support"))]
#[cfg_attr(test, allow(dead_code))]
pub struct SetupSnapshot {
    pub folder: String,
    pub template: Option<String>,
    pub candidates: Vec<String>,
    pub error: Option<String>,
}

#[cfg(any(test, feature = "reader-test-support"))]
#[cfg_attr(test, allow(dead_code))]
impl Setup {
    pub(super) fn snapshot(&self, cx: &App) -> SetupSnapshot {
        SetupSnapshot {
            folder: self.folder.read(cx).value().to_string(),
            template: self.template.clone(),
            candidates: self.candidates.clone(),
            error: self.error.clone(),
        }
    }
    pub(super) fn folder_input(&self) -> Entity<InputState> {
        self.folder.clone()
    }
}
