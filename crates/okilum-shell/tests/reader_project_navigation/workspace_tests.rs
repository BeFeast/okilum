//! Project workspace Reader tests (Files snapshot across Project switches,
//! restart restore, in-flight restore cancellation, another vault's project),
//! moved from `okilum-shell/src/reader_project_navigation/workspace_tests.rs`
//! with unchanged names and assertions (#3983, epic #3241).
use ::core::prelude::v1::test;
use gpui::{point, px, size, Modifiers, TestAppContext};
use okilum_shell::reader_project_navigation_fixture::{
    self as harness, Launch, LeftMode, Panel, Section, ToggleNotes, WorkspaceReader,
};
use okilum_t3::projects::Project;
use std::path::Path;

/// Reader normalizes vault roots; macOS's /var alias must not change fixture identity.
fn canonical_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

#[gpui::test]
fn files_and_notes_shortcut_restore_the_global_tree_after_project_switches(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = canonical_tempdir();
    let vault = temp.path().join("vault");
    for folder in ["", "Work/App", "Music/Studio"] {
        let root = vault.join(folder);
        std::fs::create_dir_all(root.join("ops")).unwrap();
        std::fs::write(root.join("ops/project.toml"), "kind = 'knowledge'\n").unwrap();
        std::fs::write(root.join("plan.md"), "# Project plan\n").unwrap();
    }
    std::fs::create_dir_all(vault.join("Files")).unwrap();
    for index in 0..100 {
        std::fs::write(vault.join(format!("Files/note-{index:03}.md")), "# File\n").unwrap();
    }
    let (reader, visual) = WorkspaceReader::open(
        cx,
        Launch {
            vault: Some(vault.clone()),
            note: Some("plan.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            panel_settings_override: Some(temp.path().join("widths.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    reader.update(visual, |reader| {
        reader.sync_tree();
        reader.set_left_mode(LeftMode::Tree);
        reader.set_subtree("Files", true);
        reader.set_tree_cursor(Some("Files/note-020.md".into()));
        reader.open_panel(Panel::Notes);
        reader.set_notes_width(352.);
        reader.set_backlinks_width(268.);
        reader.notify();
    });
    visual.run_until_parked();
    reader.update(visual, |reader| {
        reader.set_tree_offset(point(px(0.), px(-300.)));
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("sidebar-tree-body").is_some(),
        "global Files positive control"
    );
    let before = reader.read_with(visual, |reader| {
        let offset = reader.tree_offset();
        assert!(offset.y < px(0.), "the original tree was scrolled");
        (
            reader.tree_rows(),
            reader.expanded_paths().clone(),
            reader.tree_cursor(),
            offset,
            reader.panel_widths(),
        )
    });
    // Switching nested projects and the vault-root project keeps one original
    // Files snapshot, including its scroll position.
    for folder in ["Work/App", "Music/Studio", ""] {
        let project = Project::read(&vault.join(folder)).unwrap();
        reader.update(visual, |reader| {
            reader.finish_enter_vault_project(project);
        });
        visual.run_until_parked();
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-backlinks-panel").is_some(),
            "Manager is still available"
        );
        assert!(visual.debug_bounds("reader-notes-panel").is_none());
        assert!(visual.debug_bounds("sidebar-tree-body").is_none());
    }
    let files = visual
        .debug_bounds("title-vault")
        .expect("vault path segment");
    visual.simulate_click(files.center(), Modifiers::none());
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        assert!(reader.active_project_folder().is_none());
        assert_eq!(reader.left_mode(), LeftMode::Tree);
        assert_eq!(reader.tree_rows(), before.0);
        assert_eq!(reader.expanded_paths(), &before.1);
        assert_eq!(reader.tree_cursor(), before.2);
        assert_eq!(reader.tree_offset(), before.3);
        assert_eq!(reader.panel_widths(), before.4);
    });
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    assert!(
        visual.debug_bounds("sidebar-header").is_some(),
        "the normal Files header returns; creation below exercises its file operations"
    );
    assert!(visual.debug_bounds("reader-files").is_none());
    let project = Project::read(&vault.join("Work/App")).unwrap();
    reader.update(visual, |reader| {
        reader.finish_enter_vault_project(project);
    });
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    visual.dispatch_action(ToggleNotes);
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        assert!(
            reader.active_project_folder().is_none(),
            "Notes requests Files, never a scoped tree"
        );
        assert_eq!(reader.expanded_paths(), &before.1);
        assert_eq!(reader.tree_cursor(), before.2);
        assert_eq!(reader.tree_offset(), before.3);
        assert_eq!(reader.panel_widths(), before.4);
    });
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    #[cfg(any(unix, windows))]
    {
        reader.update(visual, |reader| {
            reader.new_folder();
            let folder = reader
                .creation_folder()
                .expect("global file action is available");
            assert_eq!(
                folder, "Files",
                "creation follows the restored global cursor"
            );
            reader.set_creation_input("After project");
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(vault.join("Files/After project").is_dir());
        assert!(!vault.join("Work/App/After project").exists());
    }
}

/// Recreate the UI store from disk between Readers; no installed profile or app.
#[gpui::test]
fn persisted_project_restart_and_explicit_files_world(cx: &mut TestAppContext) {
    cx.update(harness::test_init);
    let temp = canonical_tempdir();
    let vault = temp.path().join("vault");
    let state = temp.path().join("state");
    std::fs::create_dir_all(vault.join("Work/App/ops")).unwrap();
    std::fs::write(
        vault.join("Work/App/ops/project.toml"),
        "kind = 'knowledge'\n",
    )
    .unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    // A healthy alternative makes selecting an arbitrary discovered project observable.
    std::fs::create_dir_all(vault.join("Other/ops")).unwrap();
    std::fs::write(vault.join("Other/ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: &Path,
        state: &Path,
        base: &Path,
        explicit: bool,
    ) -> (WorkspaceReader, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| harness::install_ui_state(state, cx));
        let (reader, visual) = WorkspaceReader::open(
            cx,
            Launch {
                vault: Some(vault.to_path_buf()),
                note: Some("home.md".into()),
                restore_workspace: !explicit,
                index_dir: Some(base.join("index")),
                session_directory: Some(state.to_path_buf()),
                panel_settings_override: Some(base.join("widths.json")),
                ..Default::default()
            },
        );
        visual.run_until_parked();
        (reader, visual)
    }
    let (first, visual) = open(cx, &vault, &state, temp.path(), false);
    first.update(visual, |reader| {
        reader.open_panel(Panel::Notes);
        reader.close_panel(Panel::Backlinks);
        reader.set_notes_width(333.);
        reader.set_backlinks_width(244.);
        reader.set_subtree("Work", true);
        reader.set_tree_cursor(Some("home.md".into()));
        reader.finish_enter_vault_project(Project::read(&vault.join("Work/App")).unwrap());
        assert!(!reader.workspace_panels().notes);
        reader.set_backlinks_width(830.);
        reader.close_panel(Panel::Backlinks);
        reader.leave_vault_project();
        assert!(reader.panels().notes);
        assert!(!reader.panels().backlinks);
        assert_eq!(reader.panel_widths().notes, 333.);
        assert_eq!(reader.panel_widths().backlinks, 244.);
        reader.finish_enter_vault_project(Project::read(&vault.join("Work/App")).unwrap());
        assert!(
            !reader.panels().backlinks,
            "explicit Project visibility survives a switch"
        );
        assert_eq!(reader.panel_widths().backlinks, 830.);
        reader.open_panel(Panel::Backlinks);
        reader.record_ui_state(true);
        reader.flush_ui_state();
    });
    first.update(visual, |reader| reader.remove_window());
    let persisted = std::fs::read(state.join("reader-ui.json")).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
    assert_eq!(
        json["vaults"][vault.to_str().unwrap()]["project"],
        "Work/App"
    );
    let (restarted, restart_visual) = open(cx, &vault, &state, temp.path(), false);
    restarted.read_with(restart_visual, |reader| {
        assert_eq!(
            reader.active_project_folder().unwrap(),
            vault.join("Work/App")
        );
        assert!(!reader.workspace_panels().notes);
        assert!(reader.panels().backlinks);
        assert_eq!(
            reader.panel_widths().backlinks,
            830.,
            "Project width survives restart"
        );
        assert_eq!(reader.current_rel(), "home.md");
    });
    restart_visual.update(|window, _| window.refresh());
    restart_visual.run_until_parked();
    assert!(restart_visual.debug_bounds("sidebar-tree-body").is_none());
    restarted.update(restart_visual, |reader| {
        reader.show_vault_files();
        assert!(reader.panels().notes);
        assert!(!reader.panels().backlinks);
        assert_eq!(reader.panel_widths().notes, 333.);
        assert_eq!(reader.panel_widths().backlinks, 244.);
        reader.set_notes_width(375.);
        assert_eq!(reader.tree_cursor().as_deref(), Some("home.md"));
        reader.record_ui_state(true);
        reader.flush_ui_state();
    });
    restarted.update(restart_visual, |reader| reader.remove_window());
    let (world, world_visual) = open(cx, &vault, &state, temp.path(), false);
    world.read_with(world_visual, |reader| {
        assert!(reader.active_project_folder().is_none());
        assert_eq!(
            reader.panel_widths().notes,
            375.,
            "Tree has its independent saved width"
        );
        assert!(!reader.panels().backlinks);
    });
    assert!(world_visual.debug_bounds("sidebar-tree-body").is_some());
    world.update(world_visual, |reader| {
        reader.finish_enter_vault_project(Project::read(&vault.join("Other")).unwrap());
        assert_eq!(
            reader.panel_widths().backlinks,
            830.,
            "Project presentation is shared by existing Project mode"
        );
        reader.leave_vault_project();
        assert_eq!(reader.panel_widths().notes, 375.);
        assert_eq!(reader.panel_widths().backlinks, 244.);
    });
    world.update(world_visual, |reader| reader.remove_window());
    // Restore the same saved Project and verify an explicit document wins.
    std::fs::write(state.join("reader-ui.json"), &persisted).unwrap();
    let (explicit, explicit_visual) = open(cx, &vault, &state, temp.path(), true);
    explicit.read_with(explicit_visual, |reader| {
        assert!(reader.active_project_folder().is_none());
        assert_eq!(reader.current_rel(), "home.md");
    });
    explicit.update(explicit_visual, |reader| reader.remove_window());
    std::fs::create_dir_all(vault.join("ops")).unwrap();
    std::fs::write(vault.join("ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    for relative in ["Other", "", "../outside"] {
        let mut saved: serde_json::Value = serde_json::from_slice(&persisted).unwrap();
        saved["vaults"][vault.to_str().unwrap()]["project"] = relative.into();
        std::fs::write(
            state.join("reader-ui.json"),
            serde_json::to_vec(&saved).unwrap(),
        )
        .unwrap();
        let (restored, visual) = open(cx, &vault, &state, temp.path(), false);
        restored.read_with(visual, |reader| {
            assert_eq!(
                reader.active_project_folder(),
                (relative != "../outside").then(|| vault.join(relative))
            );
        });
        restored.update(visual, |reader| reader.remove_window());
    }
    // Deleted project is a visible problem and safely retains World.
    std::fs::remove_file(vault.join("Work/App/ops/project.toml")).unwrap();
    std::fs::write(state.join("reader-ui.json"), &persisted).unwrap();
    let (deleted, deleted_visual) = open(cx, &vault, &state, temp.path(), false);
    deleted.read_with(deleted_visual, |reader| {
        assert!(reader.active_project_folder().is_none());
        assert!(!reader.discovery_errors().is_empty());
    });
    assert_eq!(
        std::fs::read_to_string(vault.join("home.md")).unwrap(),
        "# Home\n"
    );
}

/// Force user intent between scheduling manifest validation and its completion.
#[gpui::test]
fn user_intent_cancels_inflight_workspace_restore(cx: &mut TestAppContext) {
    cx.update(harness::test_init);
    let temp = canonical_tempdir();
    let vault = temp.path().join("vault");
    let state = temp.path().join("state");
    std::fs::create_dir_all(vault.join("Work/ops")).unwrap();
    std::fs::write(vault.join("Work/ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    std::fs::write(vault.join("target.md"), "# Target\n").unwrap();
    cx.update(|cx| harness::install_ui_state(&state, cx));
    let (reader, visual) = WorkspaceReader::open(
        cx,
        Launch {
            vault: Some(vault.clone()),
            note: Some("home.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(state.clone()),
            panel_settings_override: Some(temp.path().join("widths.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for (index, intent) in ["file", "same-note-link", "projects"]
        .into_iter()
        .enumerate()
    {
        reader.update(visual, |reader| {
            // Start the same asynchronous validation as restore_workspace_mode,
            // but hold the event loop until the newer user action is dispatched.
            reader.set_restoring_workspace(true);
            reader.enter_project_folder(vault.join("Work"));
            assert!(reader.restoring_workspace(), "positive in-flight control");
            let restoring_generation = reader.project_generation();
            match intent {
                "file" => reader.open_note("target.md"),
                "same-note-link" => {
                    let current = reader.current_rel().to_owned();
                    reader.open_link(&current, okilum_core::deep_link::Position::default());
                }
                _ => reader.show_app_section(Section::Projects),
            }
            assert!(!reader.restoring_workspace());
            assert_ne!(reader.project_generation(), restoring_generation);
        });
        visual.run_until_parked();
        reader.update(visual, |reader| {
            assert!(
                reader.active_project_folder().is_none(),
                "old validation must not enter Project"
            );
            if intent == "file" {
                assert_eq!(reader.current_rel(), "target.md");
            }
            reader.set_notes_width(321. + index as f32);
            reader.record_ui_state(true);
            reader.flush_ui_state();
        });
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state.join("reader-ui.json")).unwrap()).unwrap();
        assert_eq!(
            saved["vaults"][vault.to_str().unwrap()]["widths"]["notes"],
            321. + index as f32
        );
        assert!(
            saved["vaults"][vault.to_str().unwrap()]["project"].is_null(),
            "World persists after cancellation"
        );
    }
}

/// Regression for #3466: clicking a T3 project belonging to another vault from
/// inside a `Reader` update must not panic with a re-entrant `Reader` borrow
/// (`cannot read okilum::Reader while it is already being updated`).
#[gpui::test]
fn opening_project_in_another_vault_from_reader_update_does_not_reenter_reader(
    cx: &mut TestAppContext,
) {
    let temp = canonical_tempdir();
    let vault_a = temp.path().join("grove");
    let vault_b = temp.path().join("work-vault");
    let state = temp.path().join("state");
    std::fs::create_dir_all(&vault_a).unwrap();
    std::fs::write(vault_a.join("index.md"), "# Vault A\n").unwrap();
    std::fs::create_dir_all(vault_b.join(".obsidian")).unwrap();
    std::fs::create_dir_all(vault_b.join(".okilum")).unwrap();
    std::fs::write(vault_b.join("work.md"), "# Vault B\n").unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_reader_registry(cx);
        harness::install_ui_state(&state, cx);
        harness::set_vault_open("new", cx);
    });

    let (reader, visual) = WorkspaceReader::open(
        cx,
        Launch {
            vault: Some(vault_a.clone()),
            note: Some("index.md".into()),
            index_dir: Some(temp.path().join("index-a")),
            session_directory: Some(state.clone()),
            panel_settings_override: Some(temp.path().join("widths.json")),
            register: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();

    reader.update(visual, |reader| {
        reader.open_project_vault(vault_b.clone());
    });
    visual.run_until_parked();

    let opened_vault_b = cx.update(|cx| {
        harness::open_vault_roots(cx)
            .into_iter()
            .any(|root| root == vault_b)
    });
    assert!(
        opened_vault_b,
        "expected vault_b to be opened without re-entrant Reader borrow panic"
    );
}

/// #3582 / #3648 / #4061: a vault with `start.dashboard` opens on its Dashboard
/// on a fresh start, restores Files (with the saved note) after a session that
/// ended in Files, lets the user reopen the Dashboard in one action from any
/// note, and restores the Dashboard after a session that ended on the Dashboard.
#[gpui::test]
fn grove4061_restore_last_view_and_reopen_dashboard_from_a_note(cx: &mut TestAppContext) {
    cx.update(harness::test_init);
    let temp = canonical_tempdir();
    let vault = temp.path().join("vault");
    let state = temp.path().join("state");
    std::fs::create_dir_all(vault.join(".okilum")).unwrap();
    std::fs::write(
        vault.join(".okilum/vault.json"),
        r#"{"version": 1, "name": "Grove", "start": {"dashboard": true}}"#,
    )
    .unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    std::fs::write(vault.join("note.md"), "# Note\n\nKept in Files.\n").unwrap();
    fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: &Path,
        state: &Path,
        base: &Path,
    ) -> (WorkspaceReader, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| harness::install_ui_state(state, cx));
        let (reader, visual) = WorkspaceReader::open(
            cx,
            Launch {
                vault: Some(vault.to_path_buf()),
                restore_workspace: true,
                index_dir: Some(base.join("index")),
                session_directory: Some(state.to_path_buf()),
                panel_settings_override: Some(base.join("widths.json")),
                ..Default::default()
            },
        );
        visual.run_until_parked();
        (reader, visual)
    }
    let (first, visual) = open(cx, &vault, &state, temp.path());
    first.read_with(visual, |reader| {
        assert!(
            reader.viewing_vault_dashboard(),
            "positive control: a fresh start opens the Dashboard"
        );
        assert_eq!(reader.start_dashboard(), Some("Grove"));
    });
    // Leave the Dashboard for a note in Files and quit there.
    first.update(visual, |reader| {
        reader.show_vault_files();
        reader.open_note("note.md");
    });
    visual.run_until_parked();
    first.update(visual, |reader| {
        assert!(!reader.viewing_vault_dashboard());
        assert_eq!(reader.current_rel(), "note.md");
        reader.record_ui_state(true);
        reader.flush_ui_state();
        reader.remove_window();
    });
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.join("reader-ui.json")).unwrap()).unwrap();
    let saved = &saved["vaults"][vault.to_str().unwrap()];
    assert_eq!(saved["note"], "note.md");
    assert!(
        saved["workspace_view"].get("files").is_some(),
        "the session ended in Files: {saved}"
    );

    // Restart: Files and the saved note are restored, not the Dashboard (#4061).
    let (restarted, visual) = open(cx, &vault, &state, temp.path());
    restarted.read_with(visual, |reader| {
        assert!(
            !reader.viewing_vault_dashboard(),
            "restart after Files must restore Files, not the Dashboard"
        );
        assert_eq!(
            reader.current_rel(),
            "note.md",
            "the saved note is restored"
        );
    });
    // One action back to the Dashboard from the note (#3582), then quit there.
    restarted.update(visual, |reader| reader.open_vault_dashboard());
    visual.run_until_parked();
    restarted.update(visual, |reader| {
        assert!(reader.viewing_vault_dashboard(), "the Dashboard reopens");
        assert_eq!(reader.current_rel(), "note.md");
        reader.record_ui_state(true);
        reader.flush_ui_state();
        reader.remove_window();
    });

    // Restart from Dashboard: Dashboard is restored, with the note still beneath it.
    let (restarted_dashboard, visual) = open(cx, &vault, &state, temp.path());
    restarted_dashboard.read_with(visual, |reader| {
        assert!(
            reader.viewing_vault_dashboard(),
            "restart after Dashboard must restore the Dashboard"
        );
        assert_eq!(reader.current_rel(), "note.md");
    });
    restarted_dashboard.update(visual, |reader| reader.remove_window());
    assert_eq!(
        std::fs::read_to_string(vault.join("note.md")).unwrap(),
        "# Note\n\nKept in Files.\n"
    );
}
