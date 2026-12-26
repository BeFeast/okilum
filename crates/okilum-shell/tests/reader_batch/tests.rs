//! GPUI batch tests, moved from `okilum-shell/src/reader_batch.rs`.
use gpui::{px, size, Modifiers, TestAppContext};
use okilum_shell::reader_open_fixture as open;
use okilum_shell::reader_outline_fixture as outline;
use okilum_shell::reader_tree_fixture as tree;
use okilum_shell_text::reader_batch_ui::Step;

#[gpui::test]
fn issue2681_mounted_modified_clicks_select_without_opening_and_show_batch_actions(
    cx: &mut TestAppContext,
) {
    outline::init(cx, true);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    for path in ["A.md", "B.md", "C.md", "Home.md"] {
        std::fs::write(root.join(path), format!("# {path}\r\n")).unwrap();
    }
    let (reader, visual) = tree::open(cx, root, "Home.md", temp.path());
    visual.simulate_resize(size(px(1200.), px(900.)));
    visual.run_until_parked();
    reader.update(visual, |r| r.reveal_in_tree("A.md"));
    visual.run_until_parked();
    let toggle = Modifiers {
        control: !cfg!(target_os = "macos"),
        platform: cfg!(target_os = "macos"),
        ..Default::default()
    };
    let a = visual.debug_bounds("tree-row-A.md").expect("A visible");
    visual.simulate_click(a.center(), Modifiers::default());
    visual.run_until_parked();
    let b = visual.debug_bounds("tree-row-B.md").expect("B visible");
    visual.simulate_click(b.center(), toggle);
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert_eq!(r.tree().selected_paths(), ["A.md", "B.md"]);
        assert_eq!(r.current_rel(), "A.md", "modified click must not open B");
    });
    for id in ["batch-move", "batch-rename", "batch-trash"] {
        assert!(visual.debug_bounds(id).is_some(), "missing {id}");
    }
    let c = visual.debug_bounds("tree-row-C.md").unwrap();
    visual.simulate_click(
        c.center(),
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert_eq!(r.tree().selected_paths(), ["B.md", "C.md"])
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.update(visual, |r| assert!(r.tree().selected_paths().is_empty()));
}

#[gpui::test]
fn issue2681_batch_moves_rename_recovery_and_locked_item_stop(cx: &mut TestAppContext) {
    cx.update(|cx| {
        open::test_init(cx);
        open::bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Dest")).unwrap();
    let root = root.canonicalize().unwrap();
    let bytes = b"# Canonical\r\n\r\nSynthetic unchanged bytes.\r\n";
    for path in ["A.md", "B.md", "C.md", "Home.md"] {
        std::fs::write(root.join(path), bytes).unwrap();
    }
    let state = temp.path().join("state");
    let (reader, visual) = open::OpenReader::mount(
        cx,
        open::Opts {
            vault: Some(root.clone()),
            note: Some("A.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let move_to = |from: &str, to: &str| Step::Move {
        from: from.into(),
        to: to.into(),
    };
    reader.update_visual(visual, |r| {
        r.run_batch(
            root.clone(),
            vec![move_to("A.md", "Dest/A.md"), move_to("B.md", "Dest/B.md")],
        )
        .unwrap()
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(!r.batch_running() && !r.note_move_pending());
        assert_eq!(
            r.current_rel(),
            "Dest/A.md",
            "the open first item follows its move while the second item still completes"
        );
    });
    for path in ["Dest/A.md", "Dest/B.md"] {
        assert_eq!(std::fs::read(root.join(path)).unwrap(), bytes);
    }
    assert!(!root.join("A.md").exists() && !root.join("B.md").exists());
    let operations = okilum_core::link_rewrite::Operation::list(&state, &root).unwrap();
    assert_eq!(
        operations.operations.len(),
        2,
        "both moves retain their recovery journals"
    );
    reader.update_visual(visual, |r| {
        r.run_batch(
            root.clone(),
            vec![
                move_to("Dest/A.md", "Dest/One.md"),
                move_to("Dest/B.md", "Dest/Two.md"),
            ],
        )
        .unwrap()
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(!r.batch_running() && !r.note_move_pending());
        assert_eq!(
            r.current_rel(),
            "Dest/One.md",
            "the open item follows batch rename"
        );
    });
    for path in ["Dest/One.md", "Dest/Two.md"] {
        assert_eq!(std::fs::read(root.join(path)).unwrap(), bytes);
    }
    let guard = okilum_core::file_editor::FileEditor::reserve_destination(
        &root.join("Dest/Two.md"),
        &state.join("editor-drafts"),
    )
    .unwrap();
    reader.update_visual(visual, |r| {
        r.run_batch(
            root.clone(),
            vec![
                move_to("Dest/One.md", "One.md"),
                move_to("Dest/Two.md", "Two.md"),
                move_to("C.md", "Dest/C.md"),
            ],
        )
        .unwrap()
    });
    visual.run_until_parked();
    assert!(
        root.join("One.md").exists(),
        "first confirmed item completed"
    );
    assert!(
        root.join("Dest/Two.md").exists() && !root.join("Two.md").exists(),
        "locked item kept"
    );
    assert!(
        root.join("C.md").exists() && !root.join("Dest/C.md").exists(),
        "batch stopped before third item"
    );
    reader.read_with(visual, |r, _| {
        assert!(!r.batch_running() && !r.note_move_pending());
        assert_eq!(r.current_rel(), "One.md");
    });
    drop(guard);
    reader.update_visual(visual, |r| {
        r.run_batch(
            root.clone(),
            vec![Step::Trash("One.md".into()), Step::Trash("C.md".into())],
        )
        .unwrap()
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(!r.batch_running() && !r.trash_pending());
        assert!(r.current_rel().is_empty(), "successful explicit Trash closes the current document without blocking the second item");
    });
    assert!(
        !root.join("One.md").exists() && !root.join("C.md").exists(),
        "both files reached Trash"
    );
    for _ in 0..2 {
        reader.update_visual(visual, |r| r.undo_last_trash());
        visual.run_until_parked();
    }
    for path in ["One.md", "C.md"] {
        assert_eq!(
            std::fs::read(root.join(path)).unwrap(),
            bytes,
            "Undo restored {path}"
        );
    }
    assert_eq!(std::fs::read(root.join("Home.md")).unwrap(), bytes);
}
