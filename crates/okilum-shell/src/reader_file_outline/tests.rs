use super::*;
use ::core::prelude::v1::test;

#[gpui::test]
fn file_panel_tracks_pretty_raw_and_hides_contents_without_hiding_backlinks(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
        reader_ui_state::set_code_view("json", reader_code_file::View::Formatted, cx);
    });
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.json"),
        r#"{"first":{"child":true},"second":2}"#,
    )
    .unwrap();
    std::fs::write(root.path().join("plain.txt"), "Ordinary text\n").unwrap();
    std::fs::write(
        root.path().join("big.json"),
        format!("{{\"head\":\"{}\",\"tail\":1}}", "x".repeat(300_000)),
    )
    .unwrap();
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut reader = Reader::new(
                Opts {
                    vault: Some(root.path().to_path_buf()),
                    note: Some("config.json".into()),
                    index_dir: Some(root.path().join(".index")),
                    ..Default::default()
                },
                window,
                cx,
            );
            reader.panels.open(reader_layout::Panel::Backlinks);
            reader
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    let reader = reader.unwrap();
    let outline = reader.read_with(visual, |reader, cx| {
        reader.side_panels[1]
            .as_ref()
            .unwrap()
            .read(cx)
            .file_outline
            .clone()
            .unwrap()
    });
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("file-contents-heading").is_some(),
        "positive control: actual file Contents rendered"
    );
    // #2885: data files have no «Linked from» section.
    assert!(visual.debug_bounds("file-linked-from-heading").is_none());
    // #2814: a JSON file reads its rows from the viewer's tree, in every view.
    let rows = |visual: &mut VisualTestContext| {
        outline.read_with(visual, |view, _| {
            assert!(
                view.snapshot_for_test().active,
                "JSON in Read uses the viewer's tree"
            );
            view.snapshot_for_test().rows.len()
        })
    };
    let pretty_rows = rows(visual);
    assert_eq!(pretty_rows, 3, "first, child, second");
    let raw = reader_viewer_chrome::tests::measured_bounds(visual, "code-view-raw")
        .expect("actual JSON mode control");
    visual.simulate_click(raw.center(), Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
    assert_eq!(rows(visual), pretty_rows, "Raw keeps the same rows");
    reader.update_in(visual, |reader, window, cx| {
        reader.open_note("plain.txt", None, window, cx)
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
    // #2885: plain text keeps the Contents heading with its empty line and
    // drops the always-empty «Linked from».
    assert!(
        visual.debug_bounds("file-contents-heading").is_some(),
        "positive control: file panel remains rendered"
    );
    assert!(visual.debug_bounds("file-linked-from-heading").is_none());
    outline.read_with(visual, |view, _| assert!(!view.has_entries()));
    reader.update_in(visual, |reader, window, cx| {
        reader.open_note("big.json", None, window, cx)
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
    assert!(
        reader_viewer_chrome::tests::measured_bounds(visual, "code-view-raw").is_some(),
        "positive control: the paged JSON opened"
    );
    assert!(visual.debug_bounds("file-linked-from-heading").is_none());
    // #2814: a long-line file gets Contents from the whole-file tree, never
    // from a 32 KiB fragment.
    assert!(visual.debug_bounds("file-contents-heading").is_some());
    outline.read_with(visual, |view, _| {
        let doc = view.snapshot_for_test().doc.clone().unwrap();
        assert!(doc.pages.len() > 1, "positive: paged");
        let keys: Vec<_> = view
            .snapshot_for_test()
            .rows
            .iter()
            .map(|row| match *row {
                tree::Row::Node { index, .. } => tree::row_key(&doc, index),
                tree::Row::Group { .. } => String::new(),
            })
            .collect();
        assert_eq!(keys, ["head", "tail"]);
    });
}

/// Exercise the production sampling wrapper outside a cached right panel,
/// including replacing the read-only preview with the writable Source editor.
#[gpui::test]
fn cached_panel_tracks_preview_and_source_without_changing_selection(cx: &mut TestAppContext) {
    let _cache = reader_side_panel::tests::CachedPanels::on();
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
    });
    let root = tempfile::tempdir().unwrap();
    let session = tempfile::tempdir().unwrap();
    // #2814: YAML, TOML, XML and JSON read Contents from the edit buffer
    // too; the private outline stays the Source editor's for Rust and
    // Python, exercised here with the same shape.
    let source = format!(
        "class First:\n    def child(self): pass\n{}class Second:\n    def value(self): pass\n{}",
        "# padding\n".repeat(100),
        "# tail\n".repeat(100)
    );
    std::fs::write(root.path().join("config.py"), &source).unwrap();
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut reader = Reader::new(
                Opts {
                    vault: Some(root.path().to_path_buf()),
                    note: Some("config.py".into()),
                    session_directory: Some(session.path().to_path_buf()),
                    index_dir: Some(root.path().join(".index")),
                    ..Default::default()
                },
                window,
                cx,
            );
            reader.panels.open(reader_layout::Panel::Backlinks);
            reader
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    let reader = reader.unwrap();
    visual.simulate_resize(size(px(1400.), px(650.)));
    let settle = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(130));
        visual.run_until_parked();
        for _ in 0..2 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
    };
    settle(visual);
    let outline = reader.read_with(visual, |reader, cx| {
        reader.side_panels[1]
            .as_ref()
            .unwrap()
            .read(cx)
            .file_outline
            .clone()
            .unwrap()
    });
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    settle(visual);
    let input = outline.read_with(visual, |view, _| view.input_for_test().unwrap());
    reader.read_with(visual, |reader, _| {
        assert_eq!(
            Some(input.clone()),
            reader.source_input(),
            "Source owns the outline"
        );
    });
    input.update(visual, |input, cx| input.set_selected_range(0..5, cx));
    settle(visual);
    let before = input.read_with(visual, |input, _| {
        (
            input.selected_range(),
            input.cursor_position(),
            input.text().clone(),
        )
    });
    // The strict surface regression above clicks the real row. A cached
    // subtree intentionally has no debug bounds on reused frames; invoke
    // its same jump action here without invalidating the cache for a probe.
    outline.update_in(visual, |view, window, cx| view.jump_for_test(2, window, cx));
    settle(visual);
    assert_eq!(
        input.read_with(visual, |input, _| input.top_visible_line()),
        Some(102)
    );
    outline.read_with(visual, |view, _| {
        assert_eq!(view.current_for_test(), Some(2))
    });
    let viewport = visual.debug_bounds("reader-document").unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(600.))),
        ..Default::default()
    });
    settle(visual);
    input.read_with(visual, |input, _| {
        assert!(
            (2..102).contains(&input.top_visible_line().unwrap()),
            "real wheel moved the viewport"
        );
        assert_eq!(
            (
                input.selected_range(),
                input.cursor_position(),
                input.text().clone()
            ),
            before
        );
    });
    outline.read_with(visual, |view, _| {
        assert_eq!(
            view.current_for_test(),
            Some(0),
            "collapsed child maps to parent"
        );
        assert!(!view.sample_pending_for_test());
    });
    outline.update(visual, |view, cx| view.toggle_for_test(0, cx));
    settle(visual);
    outline.read_with(visual, |view, _| {
        assert_eq!(view.current_for_test(), Some(1))
    });
    outline.update(visual, |view, cx| view.toggle_for_test(0, cx));
    settle(visual);
    outline.read_with(visual, |view, _| {
        assert_eq!(view.current_for_test(), Some(0))
    });
    assert_eq!(
        std::fs::read_to_string(root.path().join("config.py")).unwrap(),
        source
    );
}
