use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};

#[gpui::test]
fn appledouble_does_not_enter_tree_or_offer_encoding_repair(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let metadata = [0x00, 0x05, 0x16, 0x07, 0xff];
    std::fs::write(root.join("._Note.md"), metadata).unwrap();
    std::fs::write(root.join("Note.md"), "# Note\n").unwrap();
    std::fs::write(root.join("Damaged.md"), b"# Damaged\n\xff").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("Note.md".into()),
            session_directory: Some(fixture.path().join("state")),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    reader.read_with(visual, |reader| {
        assert!(reader.document_ready());
        assert_eq!(reader.current_rel(), "Note.md");
        assert!(!reader.encoding_read_only());
        assert!(reader.vault_entries_exclude("._Note.md"));
        assert!(
            reader.tree_has_row("Note.md"),
            "positive control: the real note is in the browsing tree"
        );
        assert!(reader.tree_rows_exclude("._Note.md"));
        assert!(reader.quick_open_excludes("._Note.md"));
    });
    assert!(visual.debug_bounds("note-encoding-repair").is_none());
    reader.update_in(visual, |reader, window| {
        reader.open_note("Damaged.md", window)
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("note-encoding-repair").is_some(),
        "positive control: an actual damaged note still offers Repair"
    );
    reader.update_in(visual, |reader, window| reader.open_note("Note.md", window));
    visual.run_until_parked();
    assert!(visual.debug_bounds("note-encoding-repair").is_none());
    assert_eq!(std::fs::read(root.join("._Note.md")).unwrap(), metadata);
    assert_eq!(
        std::fs::read_to_string(root.join("Note.md")).unwrap(),
        "# Note\n"
    );
}

#[gpui::test]
fn repair_button_unlocks_edit_and_history_restores_the_original_bytes(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let state = fixture.path().join("state");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("Synthetic.md");
    let original = b"# Synthetic note\n\nBefore \xff After\n";
    std::fs::write(&path, original).unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("Synthetic.md".into()),
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert!(r.view().encoding_read_only());
        r.toggle_source(window);
        assert!(!r.view().is_editing());
    });
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "no click never changes a byte"
    );
    let repair = visual.debug_bounds("note-encoding-repair").unwrap();
    visual.simulate_click(repair.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        String::from_utf8_lossy(original)
    );
    reader.update_in(visual, |r, window| {
        assert!(!r.view().encoding_read_only());
        assert!(!r.view().encoding_repair_pending());
        r.toggle_source(window);
        assert!(r.view().is_editing(), "Repair unlocks the real editor");
        r.toggle_source(window);
    });
    visual.run_until_parked();
    let history = okilum_core::source_history::list(&state.join("editor-drafts"), &root).unwrap();
    assert_eq!(history.versions.len(), 1);
    assert_eq!(history.versions[0].bytes(), original);
    reader.update_in(visual, |r, window| r.open_timeline(window));
    visual.run_until_parked();
    let version = visual.debug_bounds("history-version-0").unwrap();
    visual.simulate_click(version.center(), Modifiers::default());
    visual.run_until_parked();
    let restore = visual.debug_bounds("history-restore").unwrap();
    visual.simulate_click(restore.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original,
        "History restores the same file byte for byte"
    );
    reader.update_in(visual, |r, window| {
        assert!(r.view().encoding_read_only());
        r.toggle_source(window);
        assert!(!r.view().is_editing());
    });
    assert!(visual.debug_bounds("note-encoding-notice").is_some());
    assert!(std::fs::read_dir(&root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".okilum-save-")
    }));
}
