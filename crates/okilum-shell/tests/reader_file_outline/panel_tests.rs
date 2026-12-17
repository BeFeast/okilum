//! File panel Contents regressions moved from `src/reader_file_outline/tests.rs`.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_file_viewer_fixture::{
    self as harness, measured_bounds, set_json_code_view_formatted, FileReader, Launch,
};
use okilum_shell_viewers::contents_tree as tree;
use okilum_shell_viewers::reader_file_outline::View as OutlineView;
use std::time::Duration;

fn settle(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    files: &[(&str, &str)],
    note: &str,
    session: Option<&std::path::Path>,
) -> (FileReader, &'a mut VisualTestContext, tempfile::TempDir) {
    cx.update(|cx| {
        harness::test_init(cx);
        set_json_code_view_formatted(cx);
    });
    let root = tempfile::tempdir().unwrap();
    for (name, text) in files {
        if let Some(parent) = std::path::Path::new(name).parent() {
            std::fs::create_dir_all(root.path().join(parent)).unwrap();
        }
        std::fs::write(root.path().join(name), text).unwrap();
    }
    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root.path().to_path_buf()),
            note: Some(note.into()),
            index_dir: Some(root.path().join(".index")),
            session_directory: session.map(|p| p.to_path_buf()),
            backlinks_panel: true,
            ..Launch::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(800.)));
    settle(visual);
    (reader, visual, root)
}

fn outline(reader: &FileReader, visual: &VisualTestContext) -> Entity<OutlineView> {
    reader.read_with(visual, |r| r.file_outline().unwrap())
}

#[gpui::test]
fn file_panel_tracks_pretty_raw_and_hides_contents_without_hiding_backlinks(
    cx: &mut TestAppContext,
) {
    let big = format!("{{\"head\":\"{}\",\"tail\":1}}", "x".repeat(300_000));
    let (reader, visual, root) = open(
        cx,
        &[
            ("config.json", r#"{"first":{"child":true},"second":2}"#),
            ("plain.txt", "Ordinary text\n"),
            ("big.json", &big),
        ],
        "config.json",
        None,
    );
    let outline = outline(&reader, visual);
    assert!(
        visual.debug_bounds("file-contents-heading").is_some(),
        "positive control: actual file Contents rendered"
    );
    assert!(visual.debug_bounds("file-linked-from-heading").is_none());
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
    let raw = measured_bounds(visual, "code-view-raw").expect("actual JSON mode control");
    visual.simulate_click(raw.center(), Modifiers::default());
    settle(visual);
    assert_eq!(rows(visual), pretty_rows, "Raw keeps the same rows");
    reader.update(visual, |r| r.open_note("plain.txt"));
    settle(visual);
    assert!(visual.debug_bounds("file-contents-heading").is_some());
    assert!(visual.debug_bounds("file-linked-from-heading").is_none());
    outline.read_with(visual, |view, _| assert!(!view.has_entries()));
    reader.update(visual, |r| r.open_note("big.json"));
    settle(visual);
    assert!(measured_bounds(visual, "code-view-raw").is_some());
    assert!(visual.debug_bounds("file-linked-from-heading").is_none());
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
    drop(root);
}

#[gpui::test]
fn cached_panel_tracks_preview_and_source_without_changing_selection(cx: &mut TestAppContext) {
    let _cache = harness::CachedPanels::on();
    let session = tempfile::tempdir().unwrap();
    let source = format!(
        "class First:\n    def child(self): pass\n{}class Second:\n    def value(self): pass\n{}",
        "# padding\n".repeat(100),
        "# tail\n".repeat(100)
    );
    let (reader, visual, root) = open(
        cx,
        &[("config.py", &source)],
        "config.py",
        Some(session.path()),
    );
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
    let outline = outline(&reader, visual);
    reader.update(visual, |r| r.toggle_source());
    settle(visual);
    let input = outline.read_with(visual, |view, _| view.input_for_test().unwrap());
    reader.read_with(visual, |r| {
        assert_eq!(Some(input.clone()), r.source_input());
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
        assert!((2..102).contains(&input.top_visible_line().unwrap()));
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
