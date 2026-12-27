//! Explicit rename/move Reader tests (#4047, epic #3241).
use ::core::prelude::v1::test;
use gpui::{
    point, px, size, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext,
};
use okilum_core::file_editor::FileEditor;
use okilum_shell::reader_move_fixture::{self as harness, MoveReader};

#[gpui::test]
fn inline_names_receive_tree_keys_and_same_name_is_noop(cx: &mut TestAppContext) {
    cx.update(harness::test_init_and_bind_keys);
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("notes")).unwrap();
    let root = dir.path().join("notes").canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "Original bytes").unwrap();
    std::fs::write(root.join("Release.v2.md"), "Dotted name").unwrap();
    std::fs::create_dir(root.join("Archive.md")).unwrap();
    let (reader, visual) = MoveReader::open(
        cx,
        root.clone(),
        root.join("start.md"),
        dir.path().join("index"),
        dir.path().join("state"),
    );
    visual.run_until_parked();
    // Exercise inline tree inputs. Note-header rename now intentionally
    // returns focus to the document and is covered by the toolbar test.
    for rename in [false, true] {
        reader.update(visual, |r| {
            if rename {
                let rel = r.current_rel();
                r.begin_rename(rel);
            } else {
                r.new_note(Some(""));
            }
        });
        visual.run_until_parked();
        visual.simulate_input("two words");
        visual.simulate_keystrokes("left delete f2 down up");
        reader.read_with(visual, |r| {
            let value = if rename {
                r.renaming_value().unwrap()
            } else {
                r.creation_value().unwrap()
            };
            assert_eq!(value, "two word");
            assert!(!r.note_move_pending());
            assert!(!r.trash_pending());
            assert_eq!(r.current_rel(), "start.md");
        });
        visual.simulate_keystrokes("escape");
    }
    // Positive control: F2 still starts rename when the tree itself owns focus.
    visual.simulate_keystrokes("f2");
    reader.read_with(visual, |r| assert!(r.is_renaming()));
    // The suggested full name is selected. Enter must not erase it or start a move.
    visual.simulate_keystrokes("enter");
    reader.update(visual, |r| {
        assert!(!r.is_renaming());
        assert!(!r.note_move_pending());
        assert!(r.link_notice().is_none());
        assert!(r.tree_focused());
        let rel = r.current_rel();
        r.begin_rename(rel);
    });
    visual.run_until_parked();
    visual.simulate_input("start");
    visual.simulate_keystrokes("enter");
    reader.read_with(visual, |r| {
        assert!(!r.is_renaming());
        assert!(!r.note_move_pending());
        assert!(r.link_notice().is_none());
    });
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        "Original bytes"
    );
    assert!(!root.join("two word.md").exists());
    for path in ["Release.v2.md", "Archive.md"] {
        reader.update(visual, |r| r.begin_rename(path.into()));
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |r| {
            assert!(!r.is_renaming());
            assert!(!r.note_move_pending());
        });
        assert!(
            root.join(path).exists(),
            "dotted names must remain unchanged"
        );
    }
    // A real click preserves docked tree focus, but dismisses a compact
    // sidebar and focuses the document (#677), including after async load.
    for width in [1400., 800.] {
        visual.simulate_resize(size(px(width), px(860.)));
        visual.run_until_parked();
        reader.update(visual, |r| {
            r.reveal_in_tree("start.md");
            r.show_empty_vault();
        });
        visual.run_until_parked();
        for key in ["f2", "enter"] {
            let row = visual.debug_bounds("tree-row-start.md").unwrap();
            // Stay away from the pin affordance at the right of the row.
            visual.simulate_click(
                point(row.left() + px(70.), row.center().y),
                Modifiers::default(),
            );
            visual.run_until_parked();
            reader.update(visual, |r| {
                assert_eq!(
                    r.current_rel(),
                    "start.md",
                    "width={width}, key={key}, row={row:?}, cursor={:?}, notice={:?}",
                    r.tree_cursor(),
                    r.link_notice()
                );
                if harness::overlay(width) {
                    assert!(!r.notes_panel_visible(width));
                    assert!(!r.tree_focused());
                    assert!(r.content_focused());
                    // Rename remains available after explicitly reopening the tree.
                    r.reveal_in_tree("start.md");
                } else {
                    assert!(r.tree_focused(), "docked tree focus after load");
                    assert!(!r.content_focused());
                }
            });
            visual.run_until_parked();
            visual.simulate_keystrokes(key);
            reader.read_with(visual, |r| assert!(r.is_renaming(), "{key} after click"));
            visual.simulate_keystrokes("escape");
        }
    }
    // The toolbar rename lives in the document header, without opening
    // the compact navigator or changing bytes for a same-name submit.
    reader.update(visual, |r| {
        r.close_notes_panel();
        r.rename_note_title();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("reader-notes-panel").is_none());
    reader.read_with(visual, |r| assert!(r.renaming_in_header()));
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(!r.is_renaming());
        assert!(!r.note_move_pending());
    });
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        "Original bytes"
    );
}

#[gpui::test]
fn native_preview_cancel_move_and_recovery_guard(cx: &mut TestAppContext) {
    let directory = std::env::temp_dir().join(format!("okilum-move-{}", uuid::Uuid::new_v4()));
    let mut fixture = cx.new_app();
    let parent = cx;
    let cx = &mut fixture;
    // Modal animations use wall time, not the test executor clock. Keep
    // pointer hit targets stable while testing the move/recovery flow.
    cx.update(harness::test_init_and_bind_keys);
    let dir = directory.clone();
    std::fs::create_dir_all(dir.join("notes/Folder")).unwrap();
    let root = dir.join("notes").canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "# Source\r\n[[target]]\r\n").unwrap();
    std::fs::write(root.join("target.md"), "[[start]]").unwrap();
    let (reader, visual) = MoveReader::open(
        cx,
        root.clone(),
        root.join("start.md"),
        dir.join("index"),
        dir.join("state"),
    );
    visual.run_until_parked();
    let generation = reader.read_with(visual, |v| v.loading_generation().unwrap());
    reader.update(visual, |reader| {
        reader.reveal_in_tree("start.md");
        reader.focus_tree();
    });
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    assert!(visual.debug_bounds("inline-rename-row").is_some());
    assert!(!visual.did_prompt_for_new_path());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |reader| assert!(!reader.is_renaming()));
    reader.update(visual, |reader| reader.rename_note());
    reader.update(visual, |reader| {
        reader.set_rename_value("Folder/Новое 🧠.md")
    });
    visual.run_until_parked();
    reader.update(visual, |reader| {
        if let Some(focused) = reader.rename_input_focused() {
            assert!(focused, "rename input must receive Enter");
        }
    });
    // Cancel inline before submitting; Enter now commits immediately.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(root.join("start.md").exists());
    assert!(!root.join("Folder/Новое 🧠.md").exists());
    reader.update(visual, |reader| {
        reader.rename_note();
        reader.set_rename_value("target.md");
    });
    visual.run_until_parked();
    reader.update(visual, |reader| {
        if let Some(focused) = reader.rename_input_focused() {
            assert!(focused, "rename input must receive Enter");
        }
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |reader| assert!(reader.renaming_error().is_some()));
    assert_eq!(
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        "[[start]]"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // Read-mode recovery must be resolved explicitly, never stranded by rename.
    {
        let mut draft =
            FileEditor::open(&root.join("start.md"), &dir.join("state/editor-drafts")).unwrap();
        draft.set_text("durable draft".into()).unwrap();
    }
    reader.update(visual, |reader| reader.rename_note());
    reader.update(visual, |reader| {
        reader.set_rename_value("Folder/Новое 🧠.md")
    });
    visual.run_until_parked();
    reader.update(visual, |reader| {
        if let Some(focused) = reader.rename_input_focused() {
            assert!(focused, "rename input must receive Enter");
        }
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        assert!(reader
            .renaming_error()
            .unwrap()
            .contains("Restore and save"))
    });
    assert!(FileEditor::has_unsaved_draft(
        &root.join("start.md"),
        &dir.join("state/editor-drafts")
    )
    .unwrap());
    reader.update(visual, |reader| {
        reader.toggle_source();
        reader.rename_note();
        assert!(
            !reader.note_move_pending(),
            "Dirty editor must block before picker"
        );
        reader.set_rename_value("Dirty rename");
        reader.commit_rename();
        assert!(reader.renaming_error().unwrap().contains("unsaved edits"));
        assert!(reader.save_source());
        reader.rename_note();
    });
    reader.update(visual, |reader| {
        reader.set_rename_value("Folder/Новое 🧠.md")
    });
    visual.run_until_parked();
    reader.update(visual, |reader| {
        if let Some(focused) = reader.rename_input_focused() {
            assert!(focused, "rename input must receive Enter");
        }
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("move-update").is_none(),
        "ordinary move has no modal"
    );
    reader.read_with(visual, |reader| {
        assert_eq!(
            reader.loading_generation().unwrap(),
            generation,
            "move must not run full prepare"
        );
        assert!(reader.has_vault_note("Folder/Новое 🧠.md"));
        assert!(!reader.has_vault_note("start.md"));

        assert!(
            !reader.note_move_pending(),
            "Move did not finish; notice={:?}",
            reader.link_notice()
        );
        assert!(
            !root.join("start.md").exists(),
            "Move was refused after confirmation: {:?}",
            reader.link_notice()
        );
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Folder/Новое 🧠.md")).unwrap(),
        "durable draft"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        "[[Новое 🧠]]"
    );
    reader.read_with(visual, |reader| {
        assert_eq!(reader.current_rel(), "Folder/Новое 🧠.md");
        assert_eq!(reader.current_title(), "Новое 🧠");
        assert!(reader.note_source().contains("durable draft"));
        assert!(reader.editing());
    });
    std::fs::write(root.join("target.md"), "[[Folder/Новое 🧠#Heading|alias]]").unwrap();
    reader.update(visual, |reader| reader.rename_note());
    reader.update(visual, |reader| reader.set_rename_value("Final.md"));
    visual.run_until_parked();
    reader.update(visual, |reader| {
        if let Some(focused) = reader.rename_input_focused() {
            assert!(focused, "rename input must receive Enter");
        }
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("move-update").is_none());
    reader.read_with(visual, |reader| {
        assert!(
            root.join("Folder/Final.md").exists(),
            "pending={} renaming={} notice={:?}",
            reader.note_move_pending(),
            reader.is_renaming(),
            reader.link_notice()
        );
    });
    assert_eq!(
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        "[[Folder/Final#Heading|alias]]"
    );
    reader.read_with(visual, |reader| {
        assert_eq!(reader.current_rel(), "Folder/Final.md");
        assert!(reader.editing());
    });
    // Missing index uses cancellable background fallback, without another dialog.
    reader.update(visual, |r| {
        r.clear_move_index();
        r.rename_note();
    });
    visual.run_until_parked();
    visual.simulate_input("Fallback");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("scan-move-links").is_none());
    assert!(visual.debug_bounds("move-update").is_none());
    reader.read_with(visual, |r| {
        assert!(
            root.join("Folder/Fallback.md").exists(),
            "current={} pending={} rename={:?} notice={:?}",
            r.current_rel(),
            r.note_move_pending(),
            r.renaming_value().map(|v| (v, r.renaming_error())),
            r.link_notice()
        )
    });
    reader.update(visual, |r| r.rename_note());
    visual.run_until_parked();
    let undo = visual
        .debug_bounds("undo-move")
        .expect("previous move undo remains visible");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        root.join("Folder/Fallback.md").exists(),
        "Undo must not invalidate an open rename field"
    );
    reader.update(visual, |r| r.cancel_rename());
    visual.run_until_parked();
    let undo = visual.debug_bounds("undo-move").expect("move offers undo");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(root.join("Folder/Final.md").exists());
    assert!(!root.join("Folder/Fallback.md").exists());
    // Rename a selected row containing repeated unresolved links: no modal,
    // one result disclosure, and exact Undo (manager reproduction #722).
    let reference_before = format!(
        "{}\r\n{}",
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        "[[Missing target]]\r\n".repeat(9)
    );
    std::fs::write(root.join("target.md"), &reference_before).unwrap();
    reader.update(visual, |reader| {
        reader.clear_move_index();
        reader.reveal_in_tree("target.md");
        reader.focus_tree();
    });
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    assert!(visual.debug_bounds("inline-rename-row").is_some());
    reader.update(visual, |reader| reader.set_rename_value("Reference.md"));
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(root.join("Reference.md").exists());
    assert!(!root.join("target.md").exists());
    assert!(
        visual.debug_bounds("move-update").is_none(),
        "unresolved rename is immediate"
    );
    assert!(
        visual.debug_bounds("move-link-review").is_some(),
        "one result disclosure"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Reference.md")).unwrap(),
        reference_before
    );
    let undo = visual
        .debug_bounds("undo-move")
        .expect("rename offers Undo");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!root.join("Reference.md").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        reference_before
    );
    reader.read_with(visual, |reader| {
        assert_eq!(reader.current_rel(), "Folder/Final.md");
        assert!(reader.editing());
    });
    // Large changes require the compact sheet; cancellation writes nothing.
    for index in 0..21 {
        std::fs::write(root.join(format!("Many {index}.md")), "[[Folder/Final]]").unwrap();
    }
    reader.update(visual, |r| {
        r.clear_move_index();
        r.rename_note();
        r.set_rename_value("Confirmed");
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("move-update").is_some(),
        "large preview positive control"
    );
    assert!(root.join("Folder/Final.md").exists());
    assert!(!root.join("Folder/Confirmed.md").exists());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |r| assert!(!r.note_move_pending()));
    assert!(root.join("Folder/Final.md").exists());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let confirm = visual
        .debug_bounds("move-update")
        .expect("retry requires a new preview");
    std::fs::write(root.join("Many 0.md"), "External edit").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(!r.note_move_pending());
        assert!(
            r.renaming_error().is_some(),
            "stale preview error stays under input"
        );
    });
    assert!(root.join("Folder/Final.md").exists());
    assert!(!root.join("Folder/Confirmed.md").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("Many 0.md")).unwrap(),
        "External edit"
    );
    // Windows keeps the editor's draft handle open for the Reader lifetime.
    // Close the fixture window and release its entity before deleting files.
    let released = reader.downgrade();
    visual.update(|window, _| window.remove_window());
    drop(reader);
    cx.run_until_parked();
    assert!(
        released.is_released(),
        "fixture Reader must release its file handles"
    );
    // The fixture app can own resources beyond the last Reader window.
    cx.quit();
    drop(fixture);
    parent.run_until_parked();
    let cleanup = std::fs::remove_dir_all(&directory);
    if let Err(error) = &cleanup {
        eprintln!("fixture app stopped but cleanup failed: {error}; root={directory:?}");
        let mut pending = vec![directory.clone()];
        for _ in 0..100 {
            let Some(path) = pending.pop() else { break };
            eprintln!("remaining fixture path: {path:?}");
            if let Ok(entries) = std::fs::read_dir(&path) {
                pending.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
            }
        }
    }
    cleanup.unwrap();
    assert!(
        !directory.exists(),
        "fixture cleanup must actually complete"
    );
}

#[gpui::test]
fn folder_keys_rename_without_toggling_and_move_updates_descendant_links(cx: &mut TestAppContext) {
    cx.update(harness::test_init_and_bind_keys);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Folder/sub")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("Folder/a.md"), "# A\r\nExact bytes\r\n").unwrap();
    std::fs::write(root.join("Ref.md"), "[[Folder/a|alias]]").unwrap();
    // 22 section indexes with unresolved links: the folder move used to ask
    // for confirmation and list repeated "_index · link unchanged" rows.
    for index in 0..22 {
        let folder = root.join(format!("Folder/Section {index}"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("_index.md"), "[[Missing note]]").unwrap();
    }
    let (reader, visual) = MoveReader::open(
        cx,
        root.clone(),
        root.join("Folder/a.md"),
        temp.path().join("index"),
        temp.path().join("state"),
    );
    visual.run_until_parked();
    reader.update(visual, |r| {
        r.reveal_in_tree("Folder");
        r.set_tree_subtree("Folder", false);
    });
    visual.run_until_parked();
    for key in ["f2", "enter"] {
        visual.simulate_keystrokes(key);
        visual.run_until_parked();
        reader.read_with(visual, |r| {
            assert!(r.renaming_directory());
            assert!(!r.tree_row_expanded("Folder").unwrap());
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |r| {
            assert!(!r.is_renaming());
            assert!(!r.note_move_pending());
        });
    }
    assert!(!root.join("Folder.md").exists());
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    reader.read_with(visual, |r| assert!(r.tree_row_expanded("Folder").unwrap()));
    visual.simulate_keystrokes("right left");
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_eq!(r.tree_cursor(), Some("Folder")));
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-down");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-down");
    visual.run_until_parked();
    reader.read_with(visual, |r| assert!(r.tree_row_expanded("Folder").unwrap()));
    let row = visual.debug_bounds("tree-row-Folder").unwrap();
    let point = point(row.left() + px(65.), row.center().y);
    visual.simulate_click(point, Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(
            r.tree_row_expanded("Folder").unwrap(),
            "a single folder click only selects (#1512)"
        );
        assert_eq!(r.tree_cursor(), Some("Folder"));
    });
    visual.simulate_event(MouseDownEvent {
        position: point,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position: point,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(
            !r.tree_row_expanded("Folder").unwrap(),
            "a double click collapses an expanded folder (#1512)"
        )
    });
    // The chevron expands and collapses it again (#1512).
    let folder_expanded = |visual: &mut VisualTestContext| {
        reader.read_with(visual, |r| r.tree_row_expanded("Folder").unwrap())
    };
    let chevron = visual.debug_bounds("folder-disclosure-Folder").unwrap();
    visual.simulate_click(chevron.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(folder_expanded(visual), "the chevron expands the folder");
    visual.simulate_click(chevron.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!folder_expanded(visual), "the chevron collapses the folder");
    reader.update(visual, |r| r.toggle_source());
    visual.run_until_parked();
    visual.simulate_input("Unsaved descendant");
    visual.run_until_parked();
    reader.update(visual, |r| {
        r.begin_rename("Folder".into());
        r.set_rename_value("Dirty folder");
        r.commit_rename();
        assert!(r.renaming_error().unwrap().contains("unsaved edits"));
        assert!(root.join("Folder/a.md").exists());
    });
    reader.update(visual, |r| {
        r.cancel_rename();
        r.focus_editing_input();
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert!(r.save_source());
        r.toggle_source();
        r.clear_link_notice();
        r.reveal_in_tree("Folder");
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    visual.simulate_input("Новое 🧠//");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    if let Some(scan) = visual.debug_bounds("scan-move-links") {
        visual.simulate_click(scan.center(), Modifiers::default());
        visual.run_until_parked();
    }
    assert!(
        visual.debug_bounds("move-update").is_none(),
        "folder move with unresolved links applies at once"
    );
    assert!(
        visual.debug_bounds("move-link-review").is_some(),
        "skipped links are one disclosure in the result toast"
    );
    reader.read_with(visual, |r| {
        assert!(!r.note_move_pending(), "{:?}", r.link_notice());
        assert_eq!(r.current_rel(), "Новое 🧠/a.md", "{:?}", r.link_notice());
    });
    assert!(!root.join("Folder").exists());
    assert!(root.join("Новое 🧠/sub").is_dir());
    assert_eq!(
        std::fs::read(root.join("Новое 🧠/a.md")).unwrap(),
        b"# A\r\nExact bytes\r\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Ref.md")).unwrap(),
        "[[Новое 🧠/a|alias]]"
    );
    std::fs::write(root.join("Новое 🧠/asset.bin"), [0, 255, 128]).unwrap();
    reader.update(visual, |r| {
        r.preview_file("Новое 🧠/asset.bin");
        r.begin_rename("Новое 🧠".into());
    });
    visual.run_until_parked();
    visual.simulate_input("Again");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("move-update").is_none());
    reader.read_with(visual, |r| {
        assert_eq!(
            r.selected_file(),
            "Again/asset.bin",
            "{:?}",
            r.link_notice()
        );
        assert!(r.has_file_preview());
    });
    assert_eq!(
        std::fs::read(root.join("Again/asset.bin")).unwrap(),
        [0, 255, 128]
    );
    let undo = visual
        .debug_bounds("undo-move")
        .expect("folder move offers Undo");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!root.join("Again").exists());
    assert!(root.join("Новое 🧠/asset.bin").exists());
    for index in 0..22 {
        assert_eq!(
            std::fs::read_to_string(root.join(format!("Новое 🧠/Section {index}/_index.md")))
                .unwrap(),
            "[[Missing note]]"
        );
    }
}

#[gpui::test]
fn issue4464_rename_does_not_take_focus_back_from_the_tree(cx: &mut TestAppContext) {
    cx.update(harness::test_init_and_bind_keys);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "Original bytes").unwrap();
    let (reader, visual) = MoveReader::open(
        cx,
        root.clone(),
        root.join("start.md"),
        dir.path().join("index"),
        dir.path().join("state"),
    );
    visual.simulate_resize(size(px(1400.), px(860.)));
    visual.run_until_parked();
    reader.update(visual, |r| {
        r.toggle_source();
        r.reveal_in_tree("start.md");
        r.rename_note_title();
        r.set_rename_value("End");
        r.commit_rename();
        assert!(r.note_move_pending());
        r.focus_tree();
    });
    visual.run_until_parked();
    assert!(root.join("End.md").is_file());
    reader.update(visual, |r| assert!(r.tree_focused()));
}
