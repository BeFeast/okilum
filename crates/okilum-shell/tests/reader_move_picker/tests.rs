use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::WindowExt;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};

#[gpui::test]
fn picker_and_tree_drop_use_link_move_and_exact_undo(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Source/Child")).unwrap();
    std::fs::create_dir(root.join("Target")).unwrap();
    std::fs::create_dir(root.join("_Target")).unwrap();
    std::fs::create_dir(root.join("@Target")).unwrap();
    std::fs::write(root.join("Source/Note.md"), "# Note\r\n").unwrap();
    std::fs::write(root.join("Source/data.bin"), [0, 255, 7]).unwrap();
    std::fs::write(root.join("Start.md"), "[[Source/Note]]\n").unwrap();
    let root = root.canonicalize().unwrap();
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("Start.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        // Guards must be visible without starting a write. The remainder of
        // this test positively exercises move, rename and exact Undo.
        r.choose_move_folder(String::new(), window);
        assert_eq!(
            r.view().link_notice().as_deref(),
            Some("Select a note or folder first.")
        );
        assert!(!r.view().move_picker_active());
        r.set_note_move_pending(true);
        r.clear_link_notice();
        r.choose_move_folder("Source/Note.md".into(), window);
        assert_eq!(
            r.view().link_notice().as_deref(),
            Some("Finish the current file operation first.")
        );
        assert!(!r.view().move_picker_active());
        r.clear_link_notice();
        r.begin_rename("Source/Note.md".into(), window);
        assert_eq!(
            r.view().link_notice().as_deref(),
            Some("Finish the current file operation first.")
        );
        assert!(!r.view().renaming());
        r.clear_link_notice();
        r.new_note(window);
        assert_eq!(
            r.view().link_notice().as_deref(),
            Some("Finish the current file operation first.")
        );
        assert!(!r.view().creation_active());
        r.set_note_move_pending(false);
        r.clear_link_notice();
        assert_eq!(
            std::fs::read(root.join("Source/Note.md")).unwrap(),
            b"# Note\r\n"
        );
        r.choose_move_folder("Source/Note.md".into(), window);
        let folders = r.view().move_picker_folders();
        assert!(
            folders.iter().any(|path| path == "_Target"),
            "#2847 ordinary underscore destination"
        );
        assert!(
            !folders.iter().any(|path| path == "@Target"),
            "hidden positive control"
        );
        assert!(
            !window.has_active_dialog(r.cx()),
            "Move picker must not open a modal"
        );
    });
    visual.run_until_parked();
    visual.simulate_input("Target");
    visual.simulate_keystrokes("escape");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("move-folder-0").is_none(),
        "Escape must close the picker"
    );
    assert!(root.join("Source/Note.md").exists());
    assert!(!root.join("Target/Note.md").exists());
    reader.update_in(visual, |r, window| {
        r.choose_move_folder("Source/Note.md".into(), window);
        let folders = r.view().move_picker_folders();
        assert!(
            folders.iter().any(|path| path == "_Target"),
            "#2847 ordinary underscore destination"
        );
        assert!(
            !folders.iter().any(|path| path == "@Target"),
            "hidden positive control"
        );
        assert!(
            !window.has_active_dialog(r.cx()),
            "Move picker must not open a modal"
        );
    });
    visual.run_until_parked();
    visual.simulate_input("Target");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(root.join("Target/Note.md").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        "[[Target/Note]]\n"
    );
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let undo = visual.debug_bounds("undo-move").expect("move Undo");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read(root.join("Source/Note.md")).unwrap(),
        b"# Note\r\n"
    );
    reader.update_in(visual, |r, window| {
        assert!(r
            .move_to_folder(&root, "Source", "Source/Child", window)
            .is_err());
        assert!(r
            .move_to_folder(temp.path(), "Source", "Target", window)
            .is_err());
        r.reveal_in_tree("Source", window);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let source = visual
        .debug_bounds("tree-row-Source")
        .expect("source folder")
        .center();
    let target = visual
        .debug_bounds("tree-row-Target")
        .expect("destination folder")
        .center();
    visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        source + point(px(10.), px(0.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    visual.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        !root.join("Source").exists(),
        "the actual drop must move the folder"
    );
    assert_eq!(
        std::fs::read(root.join("Target/Source/data.bin")).unwrap(),
        [0, 255, 7]
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        "[[Source/Note]]\n"
    );
    reader.read_with(visual, |r| {
        assert_eq!(
            r.vault_resolve_from("Source/Note", "Start.md").as_deref(),
            Some("Target/Source/Note.md")
        );
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let undo = visual.debug_bounds("undo-move").expect("folder move Undo");
    visual.simulate_click(undo.center(), Modifiers::default());
    // Check before background index/watcher work can repair the tree. The
    // open note is unrelated to the moved folder (the QA reproduction).
    reader.read_with(visual, |r| {
        assert_eq!(r.current_rel(), "Start.md");
        assert!(r.tree_has_row("Source"));
        assert!(!r.tree_has_row("Target/Source"));
    });
    visual.run_until_parked();
    // Recent destinations outrank alphabetical entries; outside click dismisses
    // without intercepting the rest of the window or opening a modal.
    reader.update_in(visual, |r, window| {
        r.choose_move_folder("Source/Note.md".into(), window);
        assert_eq!(r.view().move_picker_first_match(), "Target");
        assert!(!window.has_active_dialog(r.cx()));
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let bounds = visual.debug_bounds("move-folder-popover").unwrap();
    let outside = if bounds.origin.x > px(10.) {
        point(px(1.), px(1.))
    } else {
        point(bounds.right() + px(10.), px(1.))
    };
    visual.simulate_click(outside, Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r| assert!(!r.move_picker_active()));
    // Verify actual arrow bindings with multiple choices, not a one-result query.
    let picker = reader.update_in(visual, |r, window| {
        r.mount_move_arrow_picker(root.clone(), window)
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("down");
    assert_eq!(picker.read_with(visual, |p, _| p.selected), 1);
    visual.simulate_keystrokes("up");
    assert_eq!(picker.read_with(visual, |p, _| p.selected), 0);
    visual.simulate_keystrokes("escape");
    assert!(root.join("Source/Child").is_dir());
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        "[[Source/Note]]\n"
    );
}
