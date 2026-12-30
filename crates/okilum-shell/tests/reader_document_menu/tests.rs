use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_open_fixture::{bind_keys, reader_ui_state, test_init, OpenReader, Opts};
use okilum_shell_kit::reader_history;

#[gpui::test]
fn nested_note_title_keeps_space_before_optional_editor_controls(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let relative = "Projects/Research/Archive/A reasonably long note title.md";
    std::fs::create_dir_all(root.join("Projects/Research/Archive")).unwrap();
    std::fs::write(
        root.join(relative),
        "# A reasonably long note title\n\nBody\n",
    )
    .unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        reader_ui_state::install(&fixture.path().join("state"), cx);
        cx.set_global(reader_history::TestSessionDirectory(
            fixture.path().join("history"),
        ));
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some(relative.into()),
            index_dir: Some(fixture.path().join("index")),
            panel_settings_override: Some(fixture.path().join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    visual.simulate_resize(size(px(480.), px(900.)));
    visual.run_until_parked();
    let reader_title_width = visual
        .debug_bounds("reader-document-root")
        .unwrap()
        .size
        .width;
    reader.update_visual(visual, |this| {
        this.toggle_source();
        this.set_live_preview(false);
    });
    visual.run_until_parked();
    visual.simulate_input("Unsaved edits");
    for labels in [false, true] {
        visual.update(|_, cx| reader_ui_state::set_toolbar_labels(labels, cx));
        visual.run_until_parked();
        let title = visual.debug_bounds("reader-document-root").unwrap();
        let header = visual.debug_bounds("document-header").unwrap();
        assert!(
            title.size.width >= reader_title_width - px(40.),
            "dirty editor retains title space: {title:?}"
        );
        assert!(title.size.width > px(180.), "positive title-space control");
        assert!(visual.debug_bounds("reader-edit").is_none());
        assert!(visual.debug_bounds("reader-reveal-current").is_none());
        for id in [
            "reader-history-back",
            "reader-history-forward",
            "reader-read",
            "reader-maximize-note",
            "document-more",
        ] {
            let bounds = visual.debug_bounds(id).unwrap();
            assert!(
                bounds.left() >= header.left() && bounds.right() <= header.right(),
                "{id} clipped: {bounds:?}"
            );
            assert!(
                bounds.right() <= title.left() || bounds.left() >= title.right(),
                "{id} overlaps title"
            );
        }
        // Optional controls appear only where they fit beside the title.
        for id in ["reader-live-preview", "source-save"] {
            if let Some(bounds) = visual.debug_bounds(id) {
                assert!(
                    bounds.right() <= title.left() || bounds.left() >= title.right(),
                    "{id} overlaps title"
                );
            }
        }
        reader.read_with(visual, |this, _| assert!(this.source_is_dirty()));
    }
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("reader-reveal-current").is_some(),
        "Reveal returns when there is room beside the title"
    );
    // Release the dirty editor before its temporary vault disappears.
    drop(reader);
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}

/// #1123: a folder without notes opens as an empty vault that invites
/// the first note, not as a failure with Retry.
#[gpui::test]
fn an_empty_folder_opens_as_a_new_vault(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Fresh");
    std::fs::create_dir_all(&root).unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_global(reader_history::TestSessionDirectory(
            fixture.path().join("state"),
        ));
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(v.document_ready(), "the empty vault is published");
        assert!(v.current_rel().is_empty());
        let load = v.load_phase();
        assert!(!load.contains("no readable"), "{}", load);
    });
    assert!(visual.debug_bounds("reader-empty-vault").is_some());
    assert!(visual.debug_bounds("reader-empty-vault-new").is_some());
    // #1348: the actions are buttons; with no notes, «New note» is
    // offered and «Search notes» is not. #1349: the side panel says what
    // it is for instead of showing dashes.
    assert!(visual.debug_bounds("empty-search-notes").is_none());
    assert!(visual.debug_bounds("empty-shortcuts").is_some());
    if cfg!(any(unix, windows)) {
        let new_note = visual
            .debug_bounds("empty-new-note")
            .expect("a New note button");
        visual.simulate_click(new_note.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(
                v.creation().is_some(),
                "clicking New note starts a new note"
            )
        });
        reader.update_visual(visual, |v| v.cancel_creation());
        visual.run_until_parked();
    }
    if reader.read_with(visual, |v, _| v.backlinks_visible()) {
        assert!(visual.debug_bounds("right-panel-no-note").is_some());
    }
    // Positive control: a vault with a note does not say it has none.
    std::fs::write(root.join("First.md"), "# First").unwrap();
    reader.update_visual(visual, |v| {
        v.refresh_inventory(okilum_core::Changes::default())
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| assert!(!v.vault().notes.is_empty()));
    assert!(visual.debug_bounds("reader-empty-vault-new").is_none());
    // Positive control: with notes, searching is offered again.
    assert!(visual.debug_bounds("empty-search-notes").is_some());
}

#[gpui::test]
fn close_keeps_vault_back_restores_note_and_empty_selection_is_saved(cx: &mut TestAppContext) {
    let fixture = std::env::temp_dir().join(format!("okilum-close-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    let state = fixture.join("state");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("One.md"), "# One\n\nExact text\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_global(reader_history::TestSessionDirectory(state.clone()));
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("One.md".into()),
            index_dir: Some(fixture.join("index")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_visual(visual, |this| {
        assert_eq!(
            this.view().current_rel(),
            "One.md",
            "loaded-note positive control"
        );
        this.focus_reader();
    });
    visual.simulate_keystrokes("secondary-w");
    reader.read_with(visual, |this, _| {
        assert!(this.current_rel().is_empty());
        assert_eq!(this.vault_root(), root);
        assert_eq!(this.navigation_history(), vec!["One.md", ""]);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("reader-empty-vault").is_some());
    // #1858: the Recent heading, action controls and recent rows share
    // one column, including when the document area becomes narrow.
    let mut column_widths = Vec::new();
    for width in [480., 1600.] {
        visual.simulate_resize(size(px(width), px(1000.)));
        visual.run_until_parked();
        let heading = visual.debug_bounds("empty-recent-heading").unwrap();
        let recent = visual.debug_bounds("empty-recent-0").unwrap();
        column_widths.push(recent.size.width);
        assert!(recent.size.width > px(80.), "a visible full-width row");
        for action in ["empty-new-note", "empty-search-notes", "empty-shortcuts"] {
            let bounds = visual.debug_bounds(action).unwrap();
            assert!((bounds.left() - heading.left()).abs() < px(1.), "{action}");
            assert!((bounds.right() - recent.right()).abs() < px(1.), "{action}");
            assert!(bounds.bottom() < heading.top(), "{action} precedes Recent");
        }
        assert!((heading.left() - recent.left()).abs() < px(1.));
    }
    assert!(column_widths[0] < px(560.), "narrow column is constrained");
    assert!((column_widths[1] - px(560.)).abs() < px(1.));
    assert!(column_widths[0] < column_widths[1]);
    assert_eq!(
        reader_history::ReadingHistory::last_document(&state, &root)
            .unwrap()
            .as_deref(),
        Some("")
    );
    reader.update_visual(visual, |this| this.navigate_history(-1));
    visual.run_until_parked();
    reader.update_visual(visual, |this| {
        assert_eq!(this.view().current_rel(), "One.md")
    });
    assert!(visual.debug_bounds("reader-empty-vault").is_none());
    reader.update_visual(visual, |this| this.navigate_history(1));
    visual.run_until_parked();
    assert!(visual.debug_bounds("reader-empty-vault").is_some());
    assert_eq!(
        std::fs::read_to_string(root.join("One.md")).unwrap(),
        "# One\n\nExact text\n"
    );
    assert!(
        visual.debug_bounds("reader-history-back").is_some(),
        "empty selection still offers document history navigation"
    );
    let before = visual.windows().len();
    visual.simulate_keystrokes("secondary-w");
    assert_eq!(
        visual.windows().len(),
        before - 1,
        "second Close closes the window"
    );
    let (restored_reader, restored) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            index_dir: Some(fixture.join("index")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    restored.run_until_parked();
    assert!(
        restored.debug_bounds("reader-empty-vault").is_some(),
        "restart retains explicit empty selection despite notes in vault"
    );
    restored_reader.read_with(restored, |reader, _| {
        assert!(
            reader.link_notice_ref().is_none(),
            "empty selection is not a missing document"
        );
    });
    std::fs::remove_dir_all(fixture).unwrap();
}

#[gpui::test]
fn document_header_stays_pinned_while_reader_and_source_scroll(cx: &mut TestAppContext) {
    let fixture = std::env::temp_dir().join(format!("okilum-header-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("Long.md"),
        format!("# Long\n\n{}", "Paragraph text.\n\n".repeat(150)),
    )
    .unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_global(reader_history::TestSessionDirectory(fixture.join("state")));
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("Long.md".into()),
            index_dir: Some(fixture.join("index")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    visual.simulate_resize(size(px(1200.), px(860.)));
    visual.run_until_parked();
    let wheel = |visual: &mut VisualTestContext, delta| {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let body = visual.debug_bounds("reader-document").unwrap();
        visual.simulate_event(ScrollEvent {
            position: point(body.center().x, body.top() + px(130.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            ..Default::default()
        });
        visual.run_until_parked();
    };
    for source in [false, true]
        .into_iter()
        .filter(|source| !source || cfg!(any(unix, windows)))
    {
        reader.update_visual(visual, |this| {
            this.scroll_to_start();
            if source {
                this.toggle_source();
            }
            this.notify();
        });
        visual.run_until_parked();
        let header = visual.debug_bounds("document-header-viewport").unwrap();
        assert_eq!(header.size.height, px(48.));
        let back = visual.debug_bounds("reader-history-back").unwrap();
        let forward = visual.debug_bounds("reader-history-forward").unwrap();
        let title = visual.debug_bounds("reader-document-root").unwrap();
        assert!(back.left() < forward.left() && forward.right() <= title.left());
        assert!(back.top() >= header.top() && back.bottom() <= header.bottom());
        for delta in [-24., -400.] {
            wheel(visual, delta);
            assert_eq!(
                visual.debug_bounds("document-header-viewport").unwrap(),
                header,
                "header stays pinned in source={source}"
            );
            reader.read_with(visual, |this, _| {
                assert!(
                    !this.document_at_top(),
                    "positive control: first wheel scrolls content"
                );
            });
        }
        if !source {
            reader.update_visual(visual, |r| r.focus_content());
            visual.run_until_parked();
            let before = reader.read_with(visual, |r, _| r.scroll_position());
            visual.simulate_keystrokes("pagedown");
            visual.run_until_parked();
            let after = reader.read_with(visual, |r, _| r.scroll_position());
            assert!(
                after.item_ix > before.item_ix || after.offset_in_item > before.offset_in_item,
                "positive control: Page Down moves the document"
            );
            assert_eq!(
                visual.debug_bounds("document-header-viewport").unwrap(),
                header
            );
        }
        wheel(visual, 10000.);
        wheel(visual, 100.);
        reader.read_with(visual, |r, _| assert!(r.document_at_top()));
        assert_eq!(
            visual.debug_bounds("document-header-viewport").unwrap(),
            header
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("Long.md")).unwrap(),
        format!("# Long\n\n{}", "Paragraph text.\n\n".repeat(150))
    );
    std::fs::remove_dir_all(fixture).unwrap();
}
