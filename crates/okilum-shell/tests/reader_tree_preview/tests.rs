use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};

/// #3182 review: Today's note pressed while Quick Look shows an attachment
/// closes the preview, so the newly created note's editor is on screen.
#[cfg(unix)]
#[gpui::test]
fn todays_note_closes_quick_look_and_shows_the_new_note(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Alpha.bin"), [1, 2]).unwrap();
    std::fs::write(root.join("Start.md"), "# Start").unwrap();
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
    visual.simulate_resize(size(px(1200.), px(700.)));
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        r.reveal_in_tree("Alpha.bin", window);
        r.set_tree_cursor("Alpha.bin");
        r.focus_tree(window);
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.tree_preview_open(), "control: Quick Look is open");
        assert!(r.tree_quick_look_shown(), "control: it draws over the note");
    });
    reader.read_with(visual, |r| {
        let state = r.session_directory().clone().unwrap();
        okilum_shell_text::reader_daily_notes::save(
            &state,
            &r.vault_root(),
            &okilum_core::daily_notes::Settings::default(),
        )
        .unwrap();
    });
    let rel = okilum_core::vault::note_path(
        &okilum_core::daily_notes::Settings::default()
            .relative_path(okilum_shell_text::reader_daily_notes::now())
            .unwrap(),
    );
    assert!(!root.join(&rel).exists());
    reader.update_in(visual, |r, window| r.open_daily_note(window));
    visual.run_until_parked();
    assert!(root.join(&rel).is_file(), "today's note was created");
    reader.read_with(visual, |r| {
        assert!(!r.tree_preview_open());
        assert!(!r.tree_quick_look_shown());
        assert_eq!(r.current_rel(), rel);
        assert!(r.is_editing());
    });
    assert!(
        visual.debug_bounds("reader-source").is_some(),
        "the new note's editor is drawn, not Quick Look"
    );
}

#[gpui::test]
fn space_previews_selected_files_and_arrows_keep_compact_tree_focus(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Folder")).unwrap();
    std::fs::write(root.join("Alpha.bin"), [1, 2]).unwrap();
    std::fs::write(root.join("Beta.bin"), [3, 4]).unwrap();
    std::fs::write(root.join("Start.md"), "# Start").unwrap();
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
    visual.simulate_resize(size(px(800.), px(700.)));
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        r.reveal_in_tree("Alpha.bin", window);
        r.set_tree_cursor("Alpha.bin");
        r.focus_tree(window);
    });
    visual.run_until_parked();
    let history = reader.read_with(visual, |r| r.navigation_history());
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_eq!(r.view().navigation_history(), history);
        assert_eq!(r.view().current_rel(), "Start.md");
        assert!(!r.view().file_preview());
        assert!(r.view().tree_preview_open());
        assert_eq!(r.view().tree_preview_path().as_deref(), Some("Alpha.bin"));
        assert!(r.tree_focused_now(window));
        assert!(r.view().notes_panel_visible());
    });
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_eq!(r.view().tree_cursor().as_deref(), Some("Beta.bin"));
        assert_eq!(r.view().tree_preview_path().as_deref(), Some("Beta.bin"));
        assert!(r.tree_focused_now(window));
    });
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_eq!(r.tree_preview_path().as_deref(), Some("Alpha.bin"))
    });
    visual.simulate_keystrokes("space down");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(!r.tree_preview_open());
        assert_eq!(r.tree_cursor().as_deref(), Some("Beta.bin"));
        assert!(r.tree_preview_path().is_none());
        assert!(!r.file_preview(), "preview must not navigate");
    });
    visual.simulate_keystrokes("space escape");
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert!(!r.view().tree_preview_open());
        assert!(r.tree_focused_now(window));
    });
    reader.update_in(visual, |r, window| {
        r.set_tree_cursor("Folder");
        r.focus_tree(window);
    });
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.tree_row_expanded("Folder"));
        assert!(!r.tree_preview_open());
    });
    reader.update_in(visual, |r, window| {
        r.set_tree_cursor("Start.md");
        r.focus_tree(window);
    });
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_eq!(r.current_rel(), "Start.md");
        assert!(!r.file_preview());
        assert!(!r.tree_preview_open());
    });
}
