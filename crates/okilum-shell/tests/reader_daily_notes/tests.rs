use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::daily_notes::Settings as DailySettings;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use okilum_shell_text::reader_daily_notes::{load, now, save, Origin};
use std::path::{Path, PathBuf};

fn open_vault<'a>(
    cx: &'a mut TestAppContext,
    temp: &tempfile::TempDir,
) -> (OpenReader, &'a mut VisualTestContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let root = temp.path().join("vault");
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("Start.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1200.), px(800.)));
    visual.run_until_parked();
    (reader, visual)
}

fn vault_with_daily_template() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Templates")).unwrap();
    std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
    std::fs::write(
        root.join("Templates/Daily.md"),
        "# {{title}}\n{{date:dddd, D MMMM YYYY}}\n\n## Plan\n",
    )
    .unwrap();
    std::fs::write(root.join("Templates/Meeting.md"), "# Meeting\n").unwrap();
    temp
}

fn root_entries(root: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// #3182: with nothing set up, the first press asks (folder Daily and the
/// daily template prefilled) and writes nothing; Create saves the choice,
/// creates Daily/<date>.md from the template and opens it; the next press
/// opens it without asking.
#[gpui::test]
fn first_press_asks_with_prefilled_folder_and_template_then_creates_in_daily(
    cx: &mut TestAppContext,
) {
    let temp = vault_with_daily_template();
    let root = temp.path().join("vault");
    let before = root_entries(&root);
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("daily-setup").is_some(),
        "the dialog asks"
    );
    assert!(visual.debug_bounds("daily-setup-create").is_some());
    reader.read_with(visual, |r, _| {
        let setup = r.daily_setup().expect("setup is open");
        assert_eq!(setup.folder, "Daily");
        assert_eq!(setup.template.as_deref(), Some("Templates/Daily.md"));
        assert_eq!(
            setup.candidates,
            ["Templates/Daily.md", "Templates/Meeting.md"]
        );
    });
    assert_eq!(root_entries(&root), before, "asking writes nothing");
    let create = visual.debug_bounds("daily-setup-create").unwrap();
    visual.simulate_click(create.center(), Modifiers::default());
    visual.run_until_parked();
    let now = now();
    let date = DailySettings::default().name(now).unwrap();
    let rel = format!("Daily/{date}.md");
    let long = DailySettings {
        format: "dddd, D MMMM YYYY".into(),
        ..Default::default()
    }
    .name(now)
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join(&rel)).unwrap(),
        format!("# {date}\n{long}\n\n## Plan\n"),
        "created from the template with Obsidian variables"
    );
    assert!(
        visual.debug_bounds("daily-setup").is_none(),
        "dialog closed"
    );
    reader.read_with(visual, |r, _| {
        assert!(r.daily_setup().is_none());
        assert_eq!(r.current_rel(), rel);
        assert!(r.editing());
        let state = r.session_directory().unwrap();
        let saved = load(&state, &r.vault_root()).unwrap();
        assert_eq!(saved.origin, Origin::Okilum);
        assert_eq!(saved.settings.folder, "Daily");
        assert_eq!(saved.settings.template, "Templates/Daily.md");
    });
    let mut after = before.clone();
    after.push("Daily".into());
    after.sort();
    assert_eq!(root_entries(&root), after, "nothing in the vault root");
    reader.update_visual(visual, |r| r.open_note("Start.md"));
    visual.run_until_parked();
    // Second press the same day: no question, no second template; a
    // `## HH:MM` entry at the end, the cursor on the line under it.
    let before = hhmm(okilum_shell_text::reader_daily_notes::now());
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    let after = hhmm(okilum_shell_text::reader_daily_notes::now());
    assert!(
        visual.debug_bounds("daily-setup").is_none(),
        "asks only once"
    );
    let text = std::fs::read_to_string(root.join(&rel)).unwrap();
    let base = format!("# {date}\n{long}\n\n## Plan\n");
    assert!(
        text == format!("{base}\n## {before}\n") || text == format!("{base}\n## {after}\n"),
        "the entry is appended once, the template not again: {text:?}"
    );
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), rel);
        let cursor = r.source_cursor().expect("open for writing");
        assert_eq!(cursor, text.len(), "under the heading");
        assert_eq!(r.source_text().as_deref(), Some(text.as_str()));
    });
}

/// Today's path set up in Okilum (Daily/, template Templates/Daily.md),
/// and a recovery draft left at it as an editor leaves one; with
/// `delete`, the note itself is gone (Oleg, beta 7925).
fn waiting_draft(temp: &tempfile::TempDir, delete: bool) -> (PathBuf, String) {
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    let settings = DailySettings {
        template: "Templates/Daily.md".into(),
        ..Default::default()
    };
    // The Reader keys its preference by the canonical vault root.
    save(&state, &root.canonicalize().unwrap(), &settings).unwrap();
    save(&state, &root, &settings).unwrap();
    let rel = okilum_core::vault::note_path(
        &settings
            .relative_path(okilum_shell_text::reader_daily_notes::now())
            .unwrap(),
    );
    let path = root.join(&rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "# saved\n").unwrap();
    {
        let mut editor =
            okilum_core::file_editor::FileEditor::open(&path, &state.join("editor-drafts"))
                .unwrap();
        editor.set_text("lost words\n".into()).unwrap();
    }
    if delete {
        std::fs::remove_file(&path).unwrap();
    }
    (root, rel)
}

/// #3182 (beta 7925): today's note was deleted after an unsaved edit.
/// Today's note asks instead of «choose another name»; Restore brings the
/// draft back as today's note, open for writing.
#[gpui::test]
fn waiting_draft_of_a_deleted_note_is_offered_and_restored(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let (root, rel) = waiting_draft(&temp, true);
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("daily-draft").is_some(),
        "the draft is offered"
    );
    assert!(
        !root.join(&rel).exists(),
        "nothing created before the choice"
    );
    let restore = visual.debug_bounds("daily-draft-restore").unwrap();
    visual.simulate_click(restore.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("daily-draft").is_none());
    assert_eq!(
        std::fs::read_to_string(root.join(&rel)).unwrap(),
        "lost words\n"
    );
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), rel);
        assert!(r.editing());
        assert_eq!(r.source_text().as_deref(), Some("lost words\n"));
    });
}

/// Start fresh: the note comes from the template and opens clean; the
/// draft stays in Recover notes.
#[gpui::test]
fn waiting_draft_start_fresh_keeps_it_in_recovery(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let (root, rel) = waiting_draft(&temp, true);
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    let fresh = visual.debug_bounds("daily-draft-fresh").expect("offered");
    visual.simulate_click(fresh.center(), Modifiers::default());
    visual.run_until_parked();
    let text = std::fs::read_to_string(root.join(&rel)).unwrap();
    assert!(
        text.ends_with("\n\n## Plan\n"),
        "from the template: {text:?}"
    );
    assert!(!text.contains("lost words"));
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), rel);
        assert_eq!(
            r.source_text().as_deref(),
            Some(text.as_str()),
            "opens clean"
        );
    });
    let listing =
        okilum_core::source_history::drafts(&temp.path().join("state/editor-drafts"), &root)
            .unwrap();
    assert!(
        listing.versions.iter().any(|v| v.text == "lost words\n"),
        "the draft stays in recovery"
    );
}

/// The note is there with unsaved edits from before: Today's note opens
/// it with the normal recovery offer and appends nothing.
#[gpui::test]
fn existing_note_with_a_draft_opens_with_the_recovery_offer(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let (root, rel) = waiting_draft(&temp, false);
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(visual.debug_bounds("daily-draft").is_none());
    assert_eq!(
        std::fs::read_to_string(root.join(&rel)).unwrap(),
        "# saved\n",
        "no entry over unreviewed edits"
    );
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), rel);
        assert!(!r.editing(), "the draft is not adopted silently");
        assert!(r.recovery_offer(), "the normal recovery offer");
    });
}

/// #3190 review: the note comes back (Sync) while the choice is open.
/// Restore overwrites nothing and opens it with the normal recovery offer.
#[gpui::test]
fn restore_after_the_note_came_back_opens_it_with_the_offer(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let (root, rel) = waiting_draft(&temp, true);
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(visual.debug_bounds("daily-draft").is_some());
    std::fs::write(root.join(&rel), "# synced back\n").unwrap();
    let restore = visual.debug_bounds("daily-draft-restore").unwrap();
    visual.simulate_click(restore.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join(&rel)).unwrap(),
        "# synced back\n"
    );
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), rel);
        assert!(!r.editing(), "the draft is not adopted silently");
        assert!(r.recovery_offer(), "the normal recovery offer");
    });
}

/// #3190 review: the choice was shown for an earlier day (the dialog
/// stayed open across midnight) and today's note has a draft of its own.
/// Start fresh for the shown day leaves today's journal untouched.
#[gpui::test]
fn start_fresh_acts_on_the_shown_day_and_keeps_todays_draft(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let (root, today) = waiting_draft(&temp, true);
    let drafts = temp.path().join("state/editor-drafts");
    let shown = "Daily/2000-01-01.md";
    std::fs::write(root.join(shown), "# old\n").unwrap();
    {
        let mut editor =
            okilum_core::file_editor::FileEditor::open(&root.join(shown), &drafts).unwrap();
        editor.set_text("draft of the shown day\n".into()).unwrap();
    }
    std::fs::remove_file(root.join(shown)).unwrap();
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| {
        let vault = r.view().vault_root();
        r.start_fresh_daily_note(&vault, shown)
    });
    visual.run_until_parked();
    let text = std::fs::read_to_string(root.join(shown)).unwrap();
    assert!(text.starts_with("# 2000-01-01\n"), "{text:?}");
    assert!(!root.join(&today).exists());
    assert_eq!(
        okilum_core::file_editor::FileEditor::unsaved_draft_text(&root.join(&today), &drafts)
            .unwrap()
            .as_deref(),
        Some("lost words\n"),
        "today's draft stays attached to today's note"
    );
    // A choice from another vault changes nothing.
    reader.update_visual(visual, |r| {
        r.start_fresh_daily_note(Path::new("/elsewhere"), &today)
    });
    visual.run_until_parked();
    assert!(!root.join(&today).exists());
    assert!(
        okilum_core::file_editor::FileEditor::has_unsaved_draft(&root.join(&today), &drafts)
            .unwrap()
    );
}

fn hhmm(at: time::OffsetDateTime) -> String {
    format!("{:02}:{:02}", at.hour(), at.minute())
}

/// Cancel and a folder that is the vault root create nothing.
#[gpui::test]
fn setup_cancel_and_root_folder_create_nothing(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let root = temp.path().join("vault");
    let before = root_entries(&root);
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.confirm_daily_folder("/");
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("daily-setup-error").is_some());
    reader.read_with(visual, |r, _| {
        let setup = r.daily_setup().expect("still asking");
        assert!(setup
            .error
            .as_deref()
            .unwrap()
            .contains("never go into the vault root"));
    });
    let cancel = visual.debug_bounds("daily-setup-cancel").unwrap();
    visual.simulate_click(cancel.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("daily-setup").is_none());
    reader.read_with(visual, |r, _| {
        assert!(r.daily_setup().is_none());
        let state = r.session_directory().unwrap();
        assert_eq!(
            load(&state, &r.vault_root()).unwrap().origin,
            Origin::Default
        );
    });
    assert_eq!(root_entries(&root), before, "nothing created");
}

/// A vault set up in Obsidian works as it is: no question, its folder,
/// name format and template.
#[gpui::test]
fn obsidian_daily_notes_settings_are_used_without_asking(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::write(
        root.join(".obsidian/daily-notes.json"),
        r#"{"folder":"Journal/","format":"YYYY/YYYY-MM-DD","template":"Templates/Daily"}"#,
    )
    .unwrap();
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(visual.debug_bounds("daily-setup").is_none(), "no question");
    let now = now();
    let date = DailySettings::default().name(now).unwrap();
    let rel = format!("Journal/{}/{date}.md", now.year());
    let source = std::fs::read_to_string(root.join(&rel)).unwrap();
    assert!(source.starts_with(&format!("# {date}\n")), "{source}");
    assert!(source.ends_with("## Plan\n"), "{source}");
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), rel));
}

/// #3700: a layout vault whose layout already places daily notes skips the
/// setup dialog and opens today's note directly in that folder.
#[gpui::test]
fn layout_vault_opens_todays_note_without_setup_dialog(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    std::fs::create_dir_all(root.join("@Schema/Templates")).unwrap();
    std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
    std::fs::write(
        root.join("@Schema/Templates/Daily Note.md"),
        "# {{title}}\n\n## Log\n",
    )
    .unwrap();
    std::fs::write(
        root.join("@Schema/layout.yaml"),
        r#"
version: 1
layers:
  state: "state/{domain}/{context}/{rest}"
  log: "log/{domain}/{context}/{kind}/{date}-{slug}.md"
domains:
  - { area: Life, dir: life }
default_context: common
types:
  daily: { layer: log, kind: daily }
legacy:
  - { match: "Daily/**", layer: log, domain: Life, context: journal, kind: daily }
"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".okilum/vault.json"),
        r#"{
              "name": "Grove",
              "layout": {
                "schema_version": 1,
                "managed_by": "gardener",
                "contract": "@Schema/layout.yaml",
                "roots": {"inbox":"inbox","sources":"sources","knowledge":"knowledge","state":"state","log":"log","views":"@views"},
                "domains": [{"id":"life","name":"Life","path":"state/life"}],
                "generated_at": "2026-12-06T00:00:00Z"
              }
            }"#,
    )
    .unwrap();
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("daily-setup").is_none(),
        "no setup dialog when the layout already defines the daily folder"
    );
    let date = DailySettings::default().name(now()).unwrap();
    let rel = format!("log/life/journal/daily/{date}.md");
    assert_eq!(
        std::fs::read_to_string(root.join(&rel)).unwrap(),
        format!("# {date}\n\n## Log\n")
    );
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), rel));
}

/// #3700: the folder picker button next to Folder updates the field and
/// rejects folders outside the vault or the vault root itself.
#[gpui::test]
fn setup_folder_picker_updates_folder_and_rejects_vault_root(cx: &mut TestAppContext) {
    let temp = vault_with_daily_template();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Journal/Days")).unwrap();
    let (reader, visual) = open_vault(cx, &temp);
    reader.update_visual(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    let choose = visual
        .debug_bounds("daily-setup-folder-choose")
        .expect("folder picker button beside Folder");
    visual.simulate_click(choose.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.did_prompt_for_paths(), "native folder picker opened");
    visual.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![root.join("Journal/Days")])
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        let setup = r.daily_setup().unwrap();
        assert_eq!(setup.folder, "Journal/Days");
        assert!(setup.error.is_none());
    });

    let choose = visual.debug_bounds("daily-setup-folder-choose").unwrap();
    visual.simulate_click(choose.center(), Modifiers::default());
    visual.run_until_parked();
    visual.simulate_path_prompt_response(|_| Some(vec![root.clone()]));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        let setup = r.daily_setup().unwrap();
        assert_eq!(setup.folder, "Journal/Days");
        assert!(setup
            .error
            .as_deref()
            .unwrap()
            .contains("not the vault itself"));
    });
}
