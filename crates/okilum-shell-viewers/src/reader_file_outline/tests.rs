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
        let outline = cx.new(|_| View::default());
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

fn doc(text: &str) -> Arc<Document> {
    crate::source_presentation::code_languages::install();
    Arc::new(Document::for_file(text.to_owned(), "json", true))
}

fn labels(doc: &Document, rows: &[tree::Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match row {
            tree::Row::Node { index, depth, .. } => format!(
                "{}{} {}",
                "  ".repeat(depth - 1),
                tree::row_key(doc, *index),
                tree::row_value(doc, *index)
            ),
            tree::Row::Group { depth, .. } => {
                let (key, value) = tree::group_label(doc, row);
                format!("{}[{key}] {value}", "  ".repeat(depth - 1))
            }
        })
        .collect()
}

fn shown(view: &View) -> Vec<String> {
    let doc = view.snapshot.doc.clone().expect("snapshot rows");
    labels(&doc, &view.snapshot.rows)
}

#[gpui::test]
fn contents2814_rows_and_their_document_change_together(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (view, visual) = cx.add_window_view(|_, _| View::default());
    let first = doc("{\"a\":1,\"b\":2}");
    view.update(visual, |v, cx| {
        v.snapshot.active = true;
        v.apply_source("a.json".into(), ContentsSource::Ready(first), cx);
    });
    visual.run_until_parked();
    view.read_with(visual, |v, _| assert_eq!(shown(v), ["a 1", "b 2"]));
    // A rebuilt document whose rows have not been computed yet.
    let second = doc("{\"new\":{\"x\":1},\"a\":1,\"b\":2}");
    view.update(visual, |v, cx| {
        v.apply_source("a.json".into(), ContentsSource::Ready(second), cx);
        assert_eq!(shown(v), ["a 1", "b 2"], "old rows keep their own document");
    });
    visual.run_until_parked();
    view.read_with(visual, |v, _| {
        assert_eq!(shown(v), ["new 1 key", "  x 1", "a 1", "b 2"])
    });
}

#[gpui::test]
fn contents2814_reading_timer_restarts_for_each_file(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (view, visual) = cx.add_window_view(|_, _| View::default());
    view.update(visual, |v, cx| {
        v.snapshot.active = true;
        v.apply_source("a.json".into(), ContentsSource::Loading, cx);
    });
    visual.executor().advance_clock(Duration::from_millis(200));
    visual.run_until_parked();
    view.update(visual, |v, cx| {
        v.apply_source("b.json".into(), ContentsSource::Loading, cx)
    });
    visual.executor().advance_clock(Duration::from_millis(150));
    visual.run_until_parked();
    view.read_with(visual, |v, _| {
        assert!(!v.has_entries(), "b.json has waited only 150 ms")
    });
    visual.executor().advance_clock(Duration::from_millis(200));
    visual.run_until_parked();
    view.read_with(visual, |v, _| {
        assert!(v.has_entries(), "b.json after its own 300 ms")
    });
}

#[gpui::test]
fn contents2814_reading_line_waits_300_ms(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (view, visual) = cx.add_window_view(|_, _| View::default());
    view.update(visual, |v, cx| {
        v.snapshot.active = true;
        v.apply_source("a.json".into(), ContentsSource::Loading, cx);
        assert!(!v.has_entries(), "nothing before 300 ms");
    });
    visual.executor().advance_clock(Duration::from_millis(250));
    visual.run_until_parked();
    view.read_with(visual, |v, _| {
        assert!(!v.has_entries(), "still nothing at 250 ms")
    });
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    view.read_with(visual, |v, _| {
        assert!(
            v.has_entries(),
            "heading and «Reading structure…» after about 300 ms"
        );
        assert_eq!(v.snapshot.state, SnapshotState::Loading { shown: true });
    });
}

#[test]
fn contents2814_offsets_map_through_line_edits() {
    let old = "a\nb\nkey: 1\nc\n";
    let new = "x\ny\na\nb\n  key: 1\nc\n";
    let key = old.find("key").unwrap();
    // The line with «key» changed (indented): the start of its replacement.
    assert_eq!(edit::map_offset(old, new, key), new.find("  key").unwrap());
    let c = old.find('c').unwrap();
    assert_eq!(
        edit::map_offset(old, new, c),
        new.find('c').unwrap(),
        "unchanged line keeps its column"
    );
    assert_eq!(edit::map_offset(old, old, 3), 3);
}
