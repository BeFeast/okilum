use gpui::{point, px, size, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use gpui_component::WindowExt as _;
use okilum_shell::reader_create_fixture::{
    dispatch_new_folder, save_templates_folder, templates_preferences_path,
    test_init_and_bind_keys, CreateReader, CreateReaderOpts, CreatedUndoHandle,
};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::time::Duration;

fn confirm_deleted_navigation(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    let button = visual
        .debug_bounds("deleted-note-dont-save")
        .expect("leaving deleted content requires an explicit choice");
    visual.simulate_mouse_move(button.center(), None, Modifiers::default());
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(
            !window.has_active_dialog(cx),
            "positive control: explicit choice closed the dialog"
        )
    });
}

fn deleted_folder_operation(cx: &mut TestAppContext, operation: &str, nested: bool) {
    // Dialog bounds must describe the same frame that receives the click.
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    let folder = if nested { "Parent/mytpl" } else { "mytpl" };
    let note = format!("{folder}/Note.md");
    std::fs::create_dir_all(root.join(folder)).unwrap();
    std::fs::write(root.join(&note), "# Note\n").unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some(note.clone()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    assert_eq!(reader.selected_file(visual), note);
    reader.toggle_source(visual);
    reader.set_editing_value("# Unsaved שלום\r\n", visual);
    // Auto-reveal is optional (#1762); explicitly reveal the nested
    // folder before testing its deletion and header actions.
    reader.reveal_in_tree(folder, visual);
    assert!(reader.tree_has_row(folder, visual));
    visual.run_until_parked();
    std::fs::remove_dir_all(root.join(folder)).unwrap();
    reader.refresh_source_from_disk(visual);
    assert!(reader.has_deleted_current(visual));
    assert_eq!(reader.editing_value(visual), "# Unsaved שלום\r\n");
    reader.apply_vault_changes(
        okilum_core::Changes {
            directories: std::collections::BTreeSet::from([folder.into()]),
            ..Default::default()
        },
        visual,
    );
    visual.run_until_parked();
    assert!(!reader.tree_has_row(folder, visual));
    if operation == "recovery_failure" {
        // The recovery writer is debounced; exercise its actual publication
        // before replacing the journal destination with a failing directory.
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(301));
        visual.run_until_parked();
        let journal = std::fs::read_dir(state.join("editor-drafts"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        std::fs::remove_file(&journal).unwrap();
        std::fs::create_dir(&journal).unwrap();
        reader.open_note("start.md", visual);
        assert_eq!(reader.selected_file(visual), note);
        assert_eq!(reader.editing_value(visual), "# Unsaved שלום\r\n");
        visual.run_until_parked();
        confirm_deleted_navigation(visual);
        assert!(reader
            .link_notice(visual)
            .as_deref()
            .unwrap()
            .contains("Cannot protect this draft"));
        reader.new_note(None, visual);
        reader.set_creation_input("Blocked", visual);
        reader.commit_creation(visual);
        assert!(reader.is_editing(visual));
        visual.run_until_parked();
        confirm_deleted_navigation(visual);
        assert!(reader.is_editing(visual));
        assert!(!root.join("Blocked.md").exists());
        visual.update(|window, cx| assert!(!window.notifications(cx).is_empty()));
        return;
    }
    if operation == "quick_open" {
        reader.focus_reader(visual);
        visual.simulate_keystrokes("ctrl-k");
        visual.simulate_input("start");
        visual.run_until_parked();
        assert!(reader.quick_open_is_open(visual));
        assert!(reader.quick_open_has_row("start.md", visual));
        visual.simulate_keystrokes("enter");
    } else if operation == "sidebar" {
        reader.reveal_in_tree("start.md", visual);
        visual.run_until_parked();
        let row = visual.debug_bounds("tree-row-start.md").unwrap();
        visual.simulate_click(row.center(), Modifiers::default());
    } else {
        if operation == "keyboard" {
            reader.focus_reader(visual);
            visual.simulate_keystrokes("secondary-n");
        } else {
            reader.open_notes_panel(None, visual);
            visual.run_until_parked();
            let button = visual.debug_bounds("sidebar-new-note").unwrap();
            visual.simulate_click(button.center(), Modifiers::default());
        }
        visual.run_until_parked();
        // The deleted folder took the selection with it: nothing is
        // selected, so the root (#1512).
        assert_eq!(reader.creation_folder(visual), "");
        visual.simulate_input("Created");
        visual.simulate_keystrokes("enter");
    }
    visual.run_until_parked();
    confirm_deleted_navigation(visual);
    let destination = if operation == "quick_open" || operation == "sidebar" {
        "start.md"
    } else {
        "Created.md"
    };
    assert_eq!(
        reader.selected_file(visual),
        destination,
        "navigation must not depend on saving a deleted path"
    );
    visual.update(|window, cx| {
        assert!(
            !window.notifications(cx).is_empty(),
            "draft recovery must be announced"
        );
    });
    assert!(root.join(destination).is_file());
    assert!(
        !root.join(folder).exists(),
        "never recreate the deleted folder"
    );
    let drafts = state.join("editor-drafts");
    let listing = okilum_core::source_history::drafts(&drafts, &root).unwrap();
    let draft = listing
        .versions
        .iter()
        .find(|v| v.note.ends_with(&note))
        .expect("deleted source remains recoverable");
    assert_eq!(draft.text, "# Unsaved שלום\r\n");
    okilum_core::source_history::save_copy(&root, Path::new("Recovered.md"), &drafts, &draft.text)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("Recovered.md")).unwrap(),
        draft.text
    );
}

#[gpui::test]
fn deleted_folder_keyboard_creation_preserves_draft(cx: &mut TestAppContext) {
    deleted_folder_operation(cx, "keyboard", false);
}

#[gpui::test]
fn deleted_nested_folder_header_creation_goes_to_root(cx: &mut TestAppContext) {
    deleted_folder_operation(cx, "header", true);
}

#[gpui::test]
fn deleted_folder_quick_open_preserves_draft(cx: &mut TestAppContext) {
    deleted_folder_operation(cx, "quick_open", false);
}

#[gpui::test]
fn deleted_folder_sidebar_navigation_preserves_draft(cx: &mut TestAppContext) {
    deleted_folder_operation(cx, "sidebar", false);
}

#[gpui::test]
fn deleted_folder_failed_recovery_blocks_navigation_and_creation(cx: &mut TestAppContext) {
    deleted_folder_operation(cx, "recovery_failure", false);
}

#[test]
fn creation_undo_guard_preserves_changed_replaced_and_nonempty_items() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join("Created.md");
    std::fs::write(&path, "# Created\n").unwrap();
    let note = CreatedUndoHandle::capture(root, "Created.md", Some("# Created\n".into())).unwrap();
    assert!(note.verify().is_ok());
    std::fs::write(&path, "user content").unwrap();
    assert!(note.verify().is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "user content");
    std::fs::rename(&path, root.join("Original.md")).unwrap();
    std::fs::write(&path, "# Created\n").unwrap();
    assert!(
        note.verify().is_err(),
        "same bytes do not authorize a replacement inode"
    );
    std::fs::create_dir(root.join("Folder")).unwrap();
    let folder = CreatedUndoHandle::capture(root, "Folder", None).unwrap();
    assert!(folder.verify().is_ok());
    std::fs::write(root.join("Folder/Keep.md"), "keep").unwrap();
    assert!(folder.verify().is_err());
    assert!(root.join("Folder/Keep.md").exists());
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn creation_undo_keyboard_and_toast_keep_generated_content_recoverable(cx: &mut TestAppContext) {
    // Exercise hit testing at settled toast geometry, not animation timing.
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), "# Start").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Start.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1200.), px(860.)));
    visual.run_until_parked();
    for directory in [false, true] {
        let relative = if directory {
            "Parent/Empty"
        } else {
            "Created.md"
        };
        reader.begin_create(Some(""), directory, visual);
        reader.set_creation_input(if directory { "Parent/Empty" } else { "Created" }, visual);
        reader.commit_creation(visual);
        visual.run_until_parked();
        assert!(
            root.join(relative).exists(),
            "positive control: creation succeeded"
        );
        let bytes = (!directory).then(|| std::fs::read(root.join(relative)).unwrap());
        if !directory {
            visual.simulate_input("temporary text");
            visual.run_until_parked();
            assert!(reader.source_is_dirty(visual));
            visual.simulate_keystrokes("ctrl-z");
            visual.run_until_parked();
            assert_eq!(
                reader.editing_value(visual),
                std::str::from_utf8(bytes.as_ref().unwrap()).unwrap()
            );
            assert!(
                reader.creation_undo(visual).is_some(),
                "Source Undo must not undo creation"
            );
            assert!(!reader.trash_pending(visual));
            assert!(root.join(relative).exists());
        }
        // Toast stack geometry changes after the previous Undo feedback.
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
        for _ in 0..2 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
        let undo = visual
            .debug_bounds("undo-create")
            .expect("creation toast offers Undo");
        if directory {
            let probe = reader.creation_undo(visual).unwrap();
            assert_eq!(probe.relative(), relative);
            probe
                .verify()
                .expect("positive control: this creation can be undone");
            // A native pointer enters and expands the collapsed toast stack.
            // Its old painted button bounds can be covered by another toast.
            visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
            for _ in 0..2 {
                visual.update(|window, cx| {
                    window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                });
                visual.run_until_parked();
            }
            let undo = visual
                .debug_bounds("undo-create")
                .expect("expanded creation Undo");
            visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
            visual.simulate_click(undo.center(), Modifiers::default());
            assert_eq!(
                probe.pointer_clicks(),
                1,
                "positive control: real creation Undo callback fired"
            );
        } else {
            let original = std::str::from_utf8(bytes.as_ref().unwrap()).unwrap();
            reader.verify_dirty_source_blocks_undo_then_restore_and_focus_tree(
                &root, relative, original, visual,
            );
            visual.run_until_parked();
            visual.simulate_keystrokes("secondary-z");
        }
        visual.run_until_parked();
        assert!(
            reader.creation_undo(visual).is_none(),
            "Undo dispatched for {relative}: pending={}, dirty={}, loading={}, bounds={undo:?}",
            reader.trash_pending(visual),
            reader.source_is_dirty(visual),
            reader.loading_active(visual)
        );
        visual.update(|window, cx| {
            assert!(
                !window.has_active_dialog(cx),
                "our confirmed creation Undo must not ask about an external deletion (#2433)"
            );
        });
        assert!(
            !root.join(relative).exists(),
            "creation Undo removes the target: {relative}"
        );
        if directory {
            assert!(root.join("Parent").is_dir(), "ancestors are not removed");
        }
        reader.undo_last_trash(visual);
        visual.run_until_parked();
        assert!(
            root.join(relative).exists(),
            "system Trash remains recoverable"
        );
        if let Some(bytes) = bytes {
            assert_eq!(std::fs::read(root.join(relative)).unwrap(), bytes);
        }
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn creation_undo_is_scoped_to_its_toast_vault_and_tree(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let other = temp.path().join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(other.join("Second")).unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1200.), px(860.)));
    visual.run_until_parked();
    reader.new_folder(Some(""), visual);
    reader.set_creation_input("First", visual);
    reader.commit_creation(visual);
    let old = reader.creation_undo(visual).unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(7));
    visual.run_until_parked();
    reader.new_folder(Some(""), visual);
    reader.set_creation_input("Second", visual);
    reader.commit_creation(visual);
    let latest = reader.creation_undo(visual).unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("undo-create").is_some(),
        "old timer cannot dismiss a new toast"
    );
    reader.undo_creation(Some(&old), visual);
    assert!(reader.creation_undo(visual).unwrap().ptr_eq(&latest));
    assert!(
        !reader.trash_pending(visual),
        "stale callback cannot act on latest creation"
    );
    assert!(root.join("First").exists());
    assert!(root.join("Second").exists());
    visual.executor().advance_clock(Duration::from_secs(7));
    visual.run_until_parked();
    // The lifetime initiates dismissal; allow the notification exit phase
    // to unmount its action before checking rendered bounds.
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("undo-create").is_none(),
        "toast disappears after its eight-second lifetime and exit phase"
    );
    assert!(
        reader.creation_undo(visual).is_some(),
        "keyboard Undo survives toast expiry"
    );
    reader.new_note(Some(""), visual);
    visual.run_until_parked();
    visual.simulate_input("Scratch");
    visual.run_until_parked();
    assert_eq!(reader.creation_input_value(visual), "Scratch");
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    assert!(
        reader.creation_input_value(visual).is_empty(),
        "inline field keeps text Undo"
    );
    assert!(reader.creation_undo(visual).is_some());
    assert!(!reader.trash_pending(visual));
    reader.cancel_creation(visual);
    reader.set_vault_root(other.clone(), visual);
    reader.undo_creation(Some(&latest), visual);
    assert!(
        !reader.trash_pending(visual),
        "foreign vault callback must not begin deletion"
    );
    reader.set_vault_root(root.clone(), visual);
    reader.focus_tree(visual);
    assert!(other.join("Second").exists());
    assert!(root.join("Second").exists());
    visual.run_until_parked();
    assert!(
        reader.tree_contains_focused(visual),
        "tree must own keyboard focus"
    );
    assert!(reader.creation_undo(visual).is_some());
    assert!(!reader.source_is_dirty(visual));
    assert!(!reader.loading_active(visual));
    visual.simulate_keystrokes("secondary-z");
    visual.run_until_parked();
    assert!(
        reader.creation_undo(visual).is_none(),
        "tree keyboard Undo must reach the handler"
    );
    assert!(
        !root.join("Second").exists(),
        "expired toast still supports tree Undo"
    );
    assert!(root.join("First").exists());
    assert!(other.join("Second").exists());
    reader.undo_last_trash(visual);
    visual.run_until_parked();
    assert!(
        root.join("Second").exists(),
        "clean up recoverable Trash fixture"
    );
}

/// #1512: next to the tree selection; nothing selected is the vault
/// root, never the open note's folder or the first folder.
#[gpui::test]
fn creation_uses_tree_selection_else_root(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, false));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Open")).unwrap();
    std::fs::create_dir_all(root.join("Selected/Nested")).unwrap();
    std::fs::write(root.join("Open/Current.md"), "# Current").unwrap();
    std::fs::write(root.join("Selected/Other.md"), "# Other").unwrap();
    std::fs::write(root.join("Root.md"), "# Root").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Open/Current.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for directory in [false, true] {
        for (selected, explicit, expected) in [
            (Some("Selected/Nested"), None, "Selected/Nested"),
            (Some("Selected/Other.md"), None, "Selected"),
            (Some("Root.md"), None, ""),
            (None, None, ""),
            (Some("No longer exists.md"), None, ""),
            (Some("Selected/Nested"), Some(""), ""),
        ] {
            reader.set_tree_cursor(selected, visual);
            if directory {
                reader.new_folder(explicit, visual);
            } else {
                reader.new_note(explicit, visual);
            }
            assert_eq!(
                reader.creation_folder(visual),
                expected,
                "directory={directory}, selected={selected:?}, explicit={explicit:?}"
            );
            reader.cancel_creation(visual);
        }
    }
}

#[gpui::test]
fn empty_folder_persists_inventory_without_forking_or_copying_search(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, false));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let cache = temp.path().join("cache");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), "# Start").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Start.md".into()),
            index_dir: Some(cache.clone()),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let search = reader.searcher_ptr(visual);
    let before = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
    assert!(before.search_generation.is_some());
    reader.new_folder(Some(""), visual);
    reader.set_creation_input("Empty", visual);
    reader.commit_creation(visual);
    visual.run_until_parked();
    assert_eq!(reader.searcher_ptr(visual), search);
    assert!(reader.vault_has_entry("Empty", visual));
    let after = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
    assert_eq!(before.search_generation, after.search_generation);
    assert!(after.vault().entries.iter().any(
        |entry| entry.path == "Empty" && entry.kind == okilum_core::vault::EntryKind::Directory
    ));
}

/// #1117: typing right after creating a note writes into its body, after
/// the heading. #1352: the new note has no front matter nobody wrote, opens
/// in Live Preview, and leaving it keeps the Source choice made before.
#[gpui::test]
fn typing_right_after_create_lands_in_the_body(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let dir = std::env::temp_dir().join(format!("okilum-create-{}", uuid::Uuid::new_v4()));
    let root = dir.join("notes");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "start\n").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(dir.join("index")),
            session_directory: Some(dir.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    // As in the report: an existing note open in Source, then New note.
    reader.toggle_source(visual);
    reader.new_note(None, visual);
    reader.set_creation_input("Friend new note", visual);
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        !reader.ui_state_live_preview(visual),
        "the existing note was in Source"
    );
    assert!(
        reader.source_live_preview(visual),
        "the new note opens in Live Preview"
    );
    // Type at once, without clicking into the editor.
    visual.simulate_input("Body");
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "Friend new note.md");
    // Positive control: the keystrokes reached the new note's editor.
    assert_eq!(reader.editing_value(visual), "# Friend new note\nBody");
    assert!(reader.leave_source(visual));
    assert!(
        !reader.ui_state_live_preview(visual),
        "Source stays the choice for other notes"
    );
    let saved = std::fs::read_to_string(root.join("Friend new note.md")).unwrap();
    assert_eq!(saved, "# Friend new note\nBody");
    std::fs::remove_dir_all(dir).unwrap();
}

/// #1412: in a narrow window (half a screen, next to Settings) the
/// sidebar opened for the name row lies over the document. After Enter
/// it closes, so the new note is not drawn under it; a wide window keeps
/// its docked sidebar.
#[gpui::test]
fn narrow_window_shows_the_new_note_after_create(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let long: String = (1..=400).map(|n| format!("Line {n}\n\n")).collect();
    std::fs::write(root.join("Long.md"), format!("# Long\n\n{long}")).unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Long.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    for (width, name, docked) in [(683., "Narrow", false), (1366., "Wide", true)] {
        visual.simulate_resize(size(px(width), px(742.)));
        visual.run_until_parked();
        reader.new_note(None, visual);
        reader.set_creation_input(name, visual);
        visual.run_until_parked();
        let (overlay, visible) = reader.notes_panel_visible(visual);
        assert_eq!(overlay, !docked, "{name}");
        // Positive control: the name row shows the sidebar at both widths.
        assert!(visible, "{name}");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert_eq!(reader.current_rel(visual), format!("{name}.md"));
        assert!(
            reader.source_live_preview(visual),
            "{name} opens in Live Preview"
        );
        let (overlay, visible) = reader.notes_panel_visible(visual);
        assert_eq!(overlay, !docked, "{name}");
        assert_eq!(visible, docked, "{name}: sidebar after create");
        // The editor keeps focus: typing lands in the new note.
        visual.simulate_input("Body");
        visual.run_until_parked();
        assert_eq!(reader.editing_value(visual), format!("# {name}\nBody"));
        assert!(reader.leave_source(visual));
    }
}

/// #1394: a templates folder chosen in Settings applies to new notes,
/// like one from `.obsidian/templates.json`; a chosen folder that is not
/// in the vault still lets the note be created, without a template, and
/// says so.
#[gpui::test]
fn new_note_uses_the_templates_folder_chosen_in_settings(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let dir = std::env::temp_dir().join(format!("okilum-create-{}", uuid::Uuid::new_v4()));
    let root = dir.join("notes");
    std::fs::create_dir_all(root.join("templates")).unwrap();
    std::fs::create_dir_all(root.join("obsidian-templates")).unwrap();
    let root = root.canonicalize().unwrap();
    let state = dir.join("state");
    std::fs::write(root.join("start.md"), "start").unwrap();
    std::fs::write(
        root.join("templates/Note.md"),
        "# {{title}}\n\nFrom Settings\n",
    )
    .unwrap();
    std::fs::write(
        root.join("obsidian-templates/Note.md"),
        "# {{title}}\n\nFrom Obsidian\n",
    )
    .unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(dir.join("index")),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let mut create = |name: &str| {
        reader.new_note(None, visual);
        reader.set_creation_input(name, visual);
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(reader.leave_source(visual));
        reader.cancel_creation(visual);
        std::fs::read_to_string(root.join(format!("{name}.md"))).ok()
    };
    // Positive control: without a choice the note is just its title.
    assert_eq!(create("Plain").as_deref(), Some("# Plain\n"));
    // The folder chosen in Settings.
    save_templates_folder(&root, &state, &root.join("templates")).unwrap();
    // Rejecting the vault itself keeps the chosen folder usable (#1411).
    assert_eq!(
        save_templates_folder(&root, &state, &root)
            .unwrap_err()
            .to_string(),
        "Choose a folder inside the vault, not the vault itself"
    );
    assert_eq!(
        create("Chosen").as_deref(),
        Some("# Chosen\n\nFrom Settings\n"),
        "created, with the Settings template"
    );
    // The folder from Obsidian's own settings, with no Settings choice.
    std::fs::remove_file(templates_preferences_path(&root, &state).unwrap()).unwrap();
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::write(
        root.join(".obsidian/templates.json"),
        r#"{"folder":"obsidian-templates"}"#,
    )
    .unwrap();
    assert_eq!(
        create("Obsidian").as_deref(),
        Some("# Obsidian\n\nFrom Obsidian\n")
    );
    // A chosen folder that is not in the vault: created, no template.
    save_templates_folder(&root, &state, &root.join("templates")).unwrap();
    std::fs::remove_dir_all(root.join("templates")).unwrap();
    assert_eq!(create("Missing").as_deref(), Some("# Missing\n"));
    assert!(reader.creation_templates_missing(visual));
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn inline_create_templates_nested_paths_collision_and_cancel(cx: &mut TestAppContext) {
    // This test verifies file creation, not dialog animation. Keep the
    // hit target stable between selector lookup and dispatched input.
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let dir = std::env::temp_dir().join(format!("okilum-create-{}", uuid::Uuid::new_v4()));
    let root = dir.join("notes");
    std::fs::create_dir_all(root.join("Selected/Target")).unwrap();
    // macOS temp_dir uses /var, while Reader canonicalizes it to /private/var.
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "start").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(dir.join("index")),
            session_directory: Some(dir.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let generation = reader.loading_generation(visual);
    reader.new_note(Some("Selected/Target"), visual);
    assert!(reader.sidebar_has_create_after_tree_path("Selected/Target", visual));
    assert!(!visual.did_prompt_for_new_path());
    reader.set_creation_input("a/Новая 🧠", visual);
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "Selected/Target/a/Новая 🧠.md");
    assert_eq!(
        reader.loading_generation(visual),
        generation,
        "create must not enter full prepare"
    );
    assert!(reader.vault_has_note("Selected/Target/a/Новая 🧠.md", visual));
    assert_eq!(reader.search_count("Новая", 10, visual), 1);
    assert!(reader.vault_has_directory("Selected/Target/a", visual));
    assert!(reader.is_editing(visual));
    let history = reader.navigation_history(visual);
    assert_eq!(
        history.last().map(String::as_str),
        Some("Selected/Target/a/Новая 🧠.md")
    );
    assert!(history.iter().any(|path| path == "start.md"));
    let created = std::fs::read_to_string(root.join("Selected/Target/a/Новая 🧠.md")).unwrap();
    assert_eq!(
        created, "# Новая 🧠\n",
        "no front matter by default (#1352)"
    );
    reader.new_note(None, visual);
    assert_eq!(reader.creation_folder(visual), "Selected/Target/a");
    visual.run_until_parked();
    assert!(visual.debug_bounds("inline-create-row").is_some());
    assert!(reader.creation_input_is_focused(visual));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.has_creation(visual));
    assert!(reader.is_editing(visual));
    reader.new_note(Some(""), visual);
    reader.set_creation_input("../outside", visual);
    reader.commit_creation(visual);
    assert!(reader.creation_has_error(visual));
    reader.set_creation_input("start", visual);
    reader.commit_creation(visual);
    assert!(reader.creation_has_error(visual));
    assert_eq!(reader.current_rel(visual), "Selected/Target/a/Новая 🧠.md");
    reader.cancel_creation(visual);
    reader.new_folder(Some("Selected"), visual);
    reader.set_creation_input("empty/nested", visual);
    reader.commit_creation(visual);
    assert!(!reader.has_creation(visual));
    assert!(reader.tree_has_row("Selected/empty/nested", visual));
    assert!(root.join("Selected/empty/nested").is_dir());
    assert!(!dir.join("outside.md").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        "start"
    );
    let templates = root.join("@Schema/Templates");
    std::fs::create_dir_all(&templates).unwrap();
    std::fs::write(templates.join("Meeting.md"), "# {{title}}\n\nTemplate body").unwrap();
    // The open note is the tree selection: template creation goes
    // next to it.
    let current = reader.current_rel(visual);
    reader.set_tree_cursor(Some(&current), visual);
    reader.new_from_template(visual);
    visual.run_until_parked();
    assert!(
        reader.has_file_menu(visual),
        "template choices are a popup menu"
    );
    visual.update(|window, cx| {
        assert!(
            !window.has_active_dialog(cx),
            "template choice is not a modal"
        );
    });
    assert!(
        !reader.has_creation(visual),
        "a template must be chosen explicitly"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.has_file_menu(visual));
    assert!(!reader.has_creation(visual));
    reader.new_from_template(visual);
    visual.run_until_parked();
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    assert!(!visual.did_prompt_for_new_path());
    reader.set_creation_input("Meeting", visual);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("Selected/Target/a/Meeting.md")).unwrap(),
        "# Meeting\n\nTemplate body"
    );
    assert_eq!(
        std::fs::read_to_string(templates.join("Meeting.md")).unwrap(),
        "# {{title}}\n\nTemplate body"
    );
    assert_eq!(reader.current_rel(visual), "Selected/Target/a/Meeting.md");
    assert!(reader.is_editing(visual));
    std::fs::create_dir_all(root.join("@Schema/Templates")).unwrap();
    std::fs::write(root.join("@Schema/Templates/Note.md"), "Default {{title}}").unwrap();
    std::fs::write(
        root.join("@Schema/Templates/Meeting.md"),
        "Meeting {{title}} {{date:YYYY-MM-DD}}",
    )
    .unwrap();
    reader.new_note(Some(""), visual);
    assert_eq!(
        reader.creation_selected_template(visual).as_deref(),
        Some("Note.md")
    );
    reader.choose_creation_template(Some("Meeting.md".into()), visual);
    reader.set_creation_input("Planning", visual);
    reader.commit_creation(visual);
    assert_eq!(reader.current_rel(visual), "Planning.md");
    reader.new_note(None, visual);
    assert_eq!(
        reader.creation_selected_template(visual).as_deref(),
        Some("Note.md")
    );
    reader.cancel_creation(visual);
    reader.new_note(Some("@Schema/Templates"), visual);
    assert_eq!(reader.creation_folder(visual), "");
    reader.cancel_creation(visual);
    assert!(std::fs::read_to_string(root.join("Planning.md"))
        .unwrap()
        .starts_with("Meeting Planning "));
    assert_eq!(
        std::fs::read_to_string(root.join("@Schema/Templates/Meeting.md")).unwrap(),
        "Meeting {{title}} {{date:YYYY-MM-DD}}"
    );
    // Keep the missing-folder control on the explicitly selected legacy
    // path: an absent default now falls back to @Schema/Templates.
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::write(
        root.join(".obsidian/templates.json"),
        r#"{"folder":"@Schema/Templates"}"#,
    )
    .unwrap();
    std::fs::remove_dir_all(root.join("@Schema/Templates")).unwrap();
    reader.new_note(Some("@Schema/Templates"), visual);
    assert_eq!(reader.creation_folder(visual), "");
    reader.cancel_creation(visual);
    std::fs::remove_dir_all(dir).unwrap();
}

/// All public entry points must mount a name input, accept typing, and
/// create on disk without implicitly upgrading a plain folder to a vault.
fn creation_entry_points(cx: &mut TestAppContext, folder_mode: bool) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    for route in 0..5 {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("folder");
        std::fs::create_dir_all(root.join("Child")).unwrap();
        std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
        let (reader, visual) = CreateReader::open(
            cx,
            CreateReaderOpts {
                vault: (!folder_mode).then(|| root.clone()),
                open_path: folder_mode.then(|| root.join("Start.md")),
                index_dir: (!folder_mode).then(|| temp.path().join("cache")),
                session_directory: Some(temp.path().join("state")),
                panel_settings_override: Some(temp.path().join("panels.json")),
                ..Default::default()
            },
        );
        visual.simulate_resize(size(px(1400.), px(960.)));
        visual.run_until_parked();
        assert_eq!(reader.single_file(visual), folder_mode);
        reader.open_notes_panel(Some(320.), visual);
        if folder_mode {
            reader.load_quick_folder("", visual);
        }
        reader.set_tree_cursor(None, visual);
        reader.focus_tree(visual);
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("tree-row-Child").is_some(),
            "positive control: folder inventory is visible"
        );
        match route {
            0 => {
                visual.simulate_keystrokes("secondary-n");
                visual.run_until_parked();
            }
            1 => click(visual, "sidebar-new-note"),
            2 => click(visual, "sidebar-new-folder"),
            3 | 4 => {
                let at = visual.debug_bounds("tree-row-Child").unwrap().center();
                visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
                visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
                visual.run_until_parked();
                // From the end: Collapse all, Expand all, New Folder,
                // New File. Exercise the real folder context menu.
                for _ in 0..if route == 3 { 4 } else { 3 } {
                    visual.simulate_keystrokes("up");
                }
                visual.simulate_keystrokes("enter");
                visual.run_until_parked();
            }
            _ => unreachable!(),
        }
        let directory = route == 2 || route == 4;
        assert!(reader.has_creation(visual), "action reaches its handler");
        assert_eq!(reader.creation_is_directory(visual), directory);
        assert_eq!(
            reader.creation_folder(visual),
            if route >= 3 { "Child" } else { "" }
        );
        assert!(
            reader.sidebar_has_create(visual),
            "route {route}: focused name input must be mounted in folder mode"
        );
        assert!(reader.creation_input_value(visual).is_empty());
        assert!(visual.debug_bounds("create-destination").is_some());
        let name = if route == 2 {
            "Created/Nested"
        } else {
            "Created"
        };
        visual.simulate_input(name);
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        let relative = format!(
            "{}{name}{}",
            if route >= 3 { "Child/" } else { "" },
            if directory { "" } else { ".md" }
        );
        assert!(!reader.has_creation(visual), "creation must finish");
        assert_eq!(
            reader.single_file(visual),
            folder_mode,
            "creation does not enroll a vault"
        );
        assert!(
            reader.tree_has_row(&relative, visual),
            "route {route}: created item exists={}, inventory={:?}, rows={:?}",
            root.join(&relative).exists(),
            reader.vault_entry_paths(visual),
            reader.tree_row_paths(visual)
        );
        if directory {
            assert!(root.join(&relative).is_dir());
        } else {
            assert!(root.join(&relative).is_file());
            assert_eq!(reader.selected_file(visual), relative);
            assert!(reader.is_editing(visual), "new note opens in the editor");
            assert!(!reader.source_is_dirty(visual));
        }
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }
}

#[gpui::test]
fn folder_creation_entry_points_mount_and_commit(cx: &mut TestAppContext) {
    creation_entry_points(cx, true);
}

#[gpui::test]
fn vault_creation_entry_points_mount_and_commit(cx: &mut TestAppContext) {
    creation_entry_points(cx, false);
}

#[track_caller]
fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let Some(bounds) = visual.debug_bounds(selector) else {
        panic!("{selector} is shown");
    };
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

/// #1725: name entry must remain usable beside creation controls in a
/// normal-width sidebar, including a selected nested folder.
#[gpui::test]
fn creation_name_has_typing_space_in_nested_sidebar(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Security")).unwrap();
    std::fs::write(root.join("Security/start.md"), "# Start").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Security/start.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1580.), px(850.)));
    reader.open_notes_panel(None, visual);
    visual.run_until_parked();
    reader.reveal_in_tree("Security/start.md", visual);
    visual.run_until_parked();
    click(visual, "sidebar-new-note");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let field = visual
        .debug_bounds("create-name-input")
        .expect("name field rendered");
    assert!(
        field.size.width >= px(120.),
        "name field collapsed: {:?}",
        field
    );
    visual.simulate_click(field.center(), Modifiers::default());
    visual.simulate_input("Новая Security");
    assert_eq!(reader.creation_input_value(visual), "Новая Security");
    assert!(reader.creation_input_is_focused(visual));
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(root.join("Security/Новая Security.md").is_file());
}

/// #1512: New note / New folder go next to the tree selection (a
/// selected note: its folder); with nothing selected, to the vault root,
/// never the first folder («AI»). The inline row says where («in: …»)
/// and its list changes that before Enter; Esc or a click on the tree's
/// empty space deselects. From Project, creation shows Files and retains
/// the project destination; «/» in that browser is the vault root.
#[gpui::test]
fn creation_destination_is_shown_and_changeable(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, true));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("AI")).unwrap();
    // macOS temp_dir uses /var, while Reader canonicalizes it to /private/var.
    let root = root.canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Work/Projects")).unwrap();
    std::fs::create_dir_all(root.join("Work/ops")).unwrap();
    std::fs::write(root.join("Work/ops/project.yaml"), "kind: knowledge\n").unwrap();
    std::fs::write(root.join("AI/Prompt.md"), "# Prompt\n").unwrap();
    std::fs::write(root.join("Work/Plan.md"), "# Plan\n").unwrap();
    std::fs::write(root.join("Root.md"), "# Root\n").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Work/Plan.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    reader.open_notes_panel(None, visual);
    visual.run_until_parked();

    // With auto-reveal off (#1762), select the note explicitly.
    reader.reveal_in_tree("Work/Plan.md", visual);
    visual.run_until_parked();
    // New note goes beside the selected note, including from the header.
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Work/Plan.md"));
    click(visual, "sidebar-new-note");
    assert_eq!(reader.creation_folder(visual), "Work");
    assert_eq!(
        reader.creation_destination(visual),
        Some(("in: Work".into(), "Work".into()))
    );
    assert!(visual.debug_bounds("create-destination").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.has_creation(visual));
    assert_eq!(
        reader.tree_cursor(visual).as_deref(),
        Some("Work/Plan.md"),
        "Cancel keeps the selection"
    );

    // Both header actions must use the selected note's parent (#2278
    // regression), matching the keyboard route and preserving Cancel.
    click(visual, "sidebar-new-folder");
    assert!(reader.creation_is_directory(visual));
    assert_eq!(reader.creation_folder(visual), "Work");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.focus_tree(visual);
    visual.simulate_keystrokes("secondary-n");
    assert_eq!(reader.creation_folder(visual), "Work");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Esc in the tree deselects: New folder then goes to the root, first.
    reader.focus_tree(visual);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual), None);
    click(visual, "sidebar-new-folder");
    assert!(reader.creation_is_directory(visual));
    assert_eq!(
        reader.creation_folder(visual),
        "",
        "nothing selected: the vault root"
    );
    assert!(reader.sidebar_first_is_create(visual));
    assert_eq!(
        reader.creation_destination(visual),
        Some(("in: /".into(), "Vault root".into()))
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.has_creation(visual));
    assert_eq!(
        reader.tree_cursor(visual),
        None,
        "Cancel selects nothing new"
    );

    // A selected note in AI, then «/» from the row's list, then Enter.
    reader.reveal_in_tree("AI/Prompt.md", visual);
    visual.run_until_parked();
    click(visual, "sidebar-new-note");
    assert_eq!(reader.creation_folder(visual), "AI");
    assert_eq!(
        reader.creation_destination(visual),
        Some(("in: AI".into(), "AI".into()))
    );
    click(visual, "create-destination");
    assert!(visual.debug_bounds("move-folder-popover").is_some());
    click(visual, "move-folder-0");
    assert!(visual.debug_bounds("move-folder-popover").is_none());
    assert_eq!(
        reader.creation_folder(visual),
        "",
        "the root is first in the list"
    );
    assert!(reader.creation_input_is_focused(visual));
    assert_eq!(
        reader.creation_destination(visual),
        Some(("in: /".into(), "Vault root".into()))
    );
    visual.simulate_input("Top");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(root.join("Top.md").is_file());
    assert!(!root.join("AI/Top.md").exists());

    // Typing filters the list; Enter takes the match.
    reader.set_tree_cursor(None, visual);
    reader.new_folder(None, visual);
    visual.run_until_parked();
    click(visual, "create-destination");
    visual.simulate_input("proj");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.creation_folder(visual), "Work/Projects");
    assert!(reader.sidebar_has_create_after_tree_path("Work/Projects", visual));
    reader.cancel_creation(visual);

    // A click under the last row deselects too.
    reader.reveal_in_tree("AI", visual);
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("AI"));
    let body = visual.debug_bounds("sidebar-tree-body").unwrap();
    visual.simulate_click(
        point(body.center().x, body.bottom() - px(8.)),
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert_eq!(reader.tree_cursor(visual), None);
    reader.new_note(None, visual);
    assert_eq!(reader.creation_folder(visual), "");
    reader.cancel_creation(visual);

    // #2222: Project hides the vault tree. Keep an unrelated selection in
    // Files to verify that creation still defaults to the project folder.
    reader.reveal_in_tree("AI/Prompt.md", visual);
    reader.enter_vault_project(&root.join("Work"), visual);
    visual.run_until_parked();
    assert_eq!(
        reader.active_project_folder(visual),
        Some(root.join("Work"))
    );
    assert!(visual.debug_bounds("sidebar-tree-body").is_none());
    // New Note opens Files and shows the project destination there.
    reader.focus_reader(visual);
    visual.simulate_keystrokes("secondary-n");
    visual.run_until_parked();
    assert!(reader.active_project_folder(visual).is_none());
    assert_eq!(reader.tree_scope(visual), "");
    assert_eq!(reader.creation_folder(visual), "Work");
    assert_eq!(
        reader.creation_destination(visual),
        Some(("in: Work".into(), "Work".into()))
    );
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    assert!(visual.debug_bounds("create-name-input").is_some());
    click(visual, "create-destination");
    click(visual, "move-folder-0");
    assert_eq!(reader.creation_folder(visual), "");
    assert_eq!(
        reader.creation_destination(visual),
        Some(("in: /".into(), "Vault root".into()))
    );
    click(visual, "create-destination");
    // The restored browser exposes the whole vault, including the former
    // project's nested destination, and accepts its exact filtered match.
    visual.simulate_input("Work/Projects");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.creation_folder(visual), "Work/Projects");
    reader.cancel_creation(visual);
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("AI/Prompt.md"));
    reader.enter_vault_project(&root.join("Work"), visual);
    visual.run_until_parked();
    reader.focus_reader(visual);
    dispatch_new_folder(visual);
    visual.run_until_parked();
    assert!(reader.active_project_folder(visual).is_none());
    assert!(reader.creation_is_directory(visual));
    assert_eq!(reader.creation_folder(visual), "Work");
    assert!(visual.debug_bounds("create-name-input").is_some());
}

/// #4495: undoing a newly created note removes its row from Open / Drafts on
/// Windows as well as on Unix.
#[gpui::test]
fn issue4495_undo_creation_removes_open_drafts_row(cx: &mut TestAppContext) {
    cx.update(|cx| test_init_and_bind_keys(cx, false));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Existing.md"), "# Existing\n").unwrap();
    let (reader, visual) = CreateReader::open(
        cx,
        CreateReaderOpts {
            vault: Some(root.clone()),
            note: Some("Existing.md".into()),
            index_dir: Some(temp.path().join("cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.new_note(Some(""), visual);
    reader.set_creation_input("Fresh", visual);
    reader.commit_creation(visual);
    visual.run_until_parked();
    assert!(root.join("Fresh.md").is_file());
    if !reader.is_editing(visual) {
        reader.toggle_source(visual);
        visual.run_until_parked();
    }
    let original = reader.editing_value(visual);
    reader.verify_dirty_source_blocks_undo_then_restore_and_focus_tree(
        &root, "Fresh.md", &original, visual,
    );
    visual.run_until_parked();
    assert_eq!(
        reader.listed_notes(visual),
        ["Fresh.md"],
        "control: typing listed the created note in Open / Drafts"
    );
    reader.undo_creation(None, visual);
    for _ in 0..12 {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(100));
        visual.run_until_parked();
    }
    assert!(!root.join("Fresh.md").exists(), "creation was undone");
    assert!(
        reader.listed_notes(visual).is_empty(),
        "undone creation must leave Open / Drafts"
    );
}
