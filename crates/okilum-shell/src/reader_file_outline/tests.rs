use super::*;
use ::core::prelude::v1::test;
use gpui_component::input::{Editor, Position};

struct Surface {
    input: Entity<EditorState>,
    outline: Entity<View>,
}
impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .child(
                div()
                    .debug_selector(|| "outline-editor-viewport".into())
                    .w(px(500.))
                    .h_full()
                    .child(Editor::new(&self.input).readonly(true).size_full()),
            )
            .child(
                div()
                    .w(px(280.))
                    .h_full()
                    .relative()
                    .child(self.outline.clone())
                    .child(View::track_viewport({
                        let outline = self.outline.downgrade();
                        move |_| outline.upgrade()
                    })),
            )
    }
}

#[gpui::test]
fn expanding_clicking_and_scrolling_use_the_real_editor_lines(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::test_init(cx);
        // Scrollbar fade/width animations use wall time and independently ask
        // for frames. This viewport/idle regression uses the real reduced-motion
        // setting so those decorative animations cannot decide its result.
        cx.set_reduce_motion(true);
    });
    let source = format!(
        "first:\n  child: true\n{}second:\n  value: true\n{}",
        "# padding\n".repeat(100),
        "# tail\n".repeat(100)
    );
    let mut entities = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let input = cx.new(|cx| {
            let mut input = EditorState::new(window, cx)
                .soft_wrap(false)
                .line_number(true);
            input.set_value(source, window, cx);
            input
        });
        let outline = cx.new(|_| View::new());
        outline.update(cx, |view, cx| {
            // The outline stays idle until a supported file is actually bound.
            assert!(view.task.is_none());
            assert!(!view.has_entries());
            view.language = Some("yaml");
            view.attach(Some(input.clone()), true, cx);
        });
        entities = Some((input.clone(), outline.clone()));
        let surface = cx.new(|_| Surface { input, outline });
        Root::new(surface, window, cx)
    });
    let (input, outline) = entities.unwrap();
    visual.simulate_resize(size(px(900.), px(450.)));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
    outline.read_with(visual, |view, _| {
        assert_eq!(view.visible, vec![0, 2]);
        assert_eq!(view.data.entries[2].line, 102);
    });
    let expand = visual
        .debug_bounds("file-outline-toggle-0")
        .expect("a real expandable parent");
    visual.simulate_click(expand.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("file-outline-row-1").is_some());
    let second = visual
        .debug_bounds("file-outline-text-2")
        .expect("a real row click target");
    visual.simulate_click(second.center(), Modifiers::default());
    visual.run_until_parked();
    // As in the cached Markdown panel regression, the test platform needs an
    // explicit display frame. Paint publishes the viewport; observers then run.
    let frame = |visual: &mut VisualTestContext| {
        // Deliver the finite post-layout callbacks as a real platform would.
        for _ in 0..2 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
        visual.run_until_parked();
    };
    frame(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.top_visible_line(), Some(102))
    });
    outline.read_with(visual, |view, _| assert_eq!(view.current, Some(2)));
    // A real wheel scroll is independent of the outline's jump API and caret.
    let editor = visual.debug_bounds("outline-editor-viewport").unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: editor.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(600.))),
        ..Default::default()
    });
    visual.run_until_parked();
    frame(visual);
    input.read_with(visual, |input, _| {
        assert!((2..102).contains(&input.top_visible_line().unwrap()))
    });
    outline.read_with(visual, |view, _| assert_eq!(view.current, Some(1)));
    input.read_with(visual, |input, _| {
        assert_eq!(input.cursor_position(), Position::default())
    });
    // Frame demand must drain once the viewport settles. Deliver callbacks
    // without forcing extra paints (as the platform's idle frame loop does).
    let fired = std::rc::Rc::new(std::cell::Cell::new(false));
    visual.update(|window, cx| {
        let fired = fired.clone();
        window.on_next_frame(move |_, _| fired.set(true));
        assert_eq!(
            window.simulate_next_frame(cx),
            1,
            "callback probe positive control"
        );
    });
    assert!(fired.get());
    for _ in 0..2 {
        assert_eq!(
            visual.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "no outline frame callbacks at idle"
        );
        visual.run_until_parked();
    }
    outline.read_with(visual, |view, _| assert!(!view.sample_pending));
}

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
            assert!(view.snapshot.active, "JSON in Read uses the viewer's tree");
            view.snapshot.rows.len()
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
        let doc = view.snapshot.doc.clone().unwrap();
        assert!(doc.pages.len() > 1, "positive: paged");
        let keys: Vec<_> = view
            .snapshot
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
    let input = outline.read_with(visual, |view, _| view.input.clone().unwrap());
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
    outline.update_in(visual, |view, window, cx| view.jump(2, window, cx));
    settle(visual);
    assert_eq!(
        input.read_with(visual, |input, _| input.top_visible_line()),
        Some(102)
    );
    outline.read_with(visual, |view, _| assert_eq!(view.current, Some(2)));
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
        assert_eq!(view.current, Some(0), "collapsed child maps to parent");
        assert!(!view.sample_pending);
    });
    outline.update(visual, |view, cx| view.toggle(0, cx));
    settle(visual);
    outline.read_with(visual, |view, _| assert_eq!(view.current, Some(1)));
    outline.update(visual, |view, cx| view.toggle(0, cx));
    settle(visual);
    outline.read_with(visual, |view, _| assert_eq!(view.current, Some(0)));
    assert_eq!(
        std::fs::read_to_string(root.path().join("config.py")).unwrap(),
        source
    );
}
