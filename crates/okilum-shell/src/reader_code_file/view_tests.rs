use super::*;
use ::core::prelude::v1::test;

pub(super) fn fixture<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    text: &str,
) -> (
    Entity<CodePreview>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(name);
    std::fs::write(&path, text).unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        crate::bind_keys(cx);
    });
    let mut preview = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| CodePreview::new(temp.path().into(), name.into(), path, window, cx));
        preview = Some(view.clone());
        Root::new(cx.new(|_| Surface(view)), window, cx)
    });
    visual.simulate_resize(size(px(1100.), px(700.)));
    visual.run_until_parked();
    (preview.unwrap(), visual, temp)
}

#[gpui::test]
fn code2809_copy_node_publishes_feedback_after_the_native_host_root_update(
    cx: &mut TestAppContext,
) {
    use gpui_component::WindowExt;
    let source = "<root>\n  <value>hello</value>\n</root>\n";
    let (preview, visual, _temp) = fixture(cx, "data.xml", source);
    visual.update(|window, cx| {
        let root = window.root::<Root>().flatten().unwrap();
        // Typed WindowHandle::update holds this same Root lease in the real
        // native harness. Copy must work without trying to reborrow that Root.
        root.update(cx, |_, cx| {
            preview.update(cx, |preview, cx| {
                let offset = source.find("hello").unwrap();
                preview
                    .input()
                    .unwrap()
                    .update(cx, |input, cx| input.set_selected_range(offset..offset, cx));
                preview.copy_node(window, cx);
            });
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().unwrap(),
                "<value>hello</value>",
                "native clipboard is updated before the host callback returns"
            );
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        let notices = window.notifications(cx);
        assert_eq!(notices.len(), 1, "the deferred toast is actually mounted");
    });
}

struct GuardObserver {
    _subscriptions: Vec<Subscription>,
}
pub(super) fn settle(visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.run_until_parked();
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(70));
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.run_until_parked();
}
#[gpui::test]
fn code2809_find_and_paging_render_zero_header_slots_and_notify_zero_side_panels(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let _cached = reader_side_panel::tests::CachedPanels::on();
    let source = format!("{{\"payload\":\"{} target\"}}", "x".repeat(150_000));
    let (reader, visual, _temp) =
        reader_viewer_chrome::tests::fixture_with_files(cx, "find.json", &[("find.json", &source)]);
    settle(visual);
    let code = reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .clone()
            .unwrap()
    });
    let started = Instant::now();
    while code.read_with(visual, |code, _| code.document.is_none()) {
        settle(visual);
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
    code.update_in(visual, |code, window, cx| code.open_find(window, cx));
    visual.simulate_keystrokes("home");
    settle(visual);
    let panels = reader.read_with(visual, |reader, _| reader.side_panels.clone());
    assert_eq!(panels.iter().flatten().count(), 2);
    let notifications = std::rc::Rc::new(std::cell::Cell::new([0; 2]));
    let _observer = visual.update(|_, cx| {
        cx.new(|cx: &mut Context<GuardObserver>| GuardObserver {
            _subscriptions: panels
                .iter()
                .enumerate()
                .map(|(i, panel)| {
                    let notifications = notifications.clone();
                    cx.observe(panel.as_ref().unwrap(), move |_, _, _| {
                        let mut value = notifications.get();
                        value[i] += 1;
                        notifications.set(value);
                    })
                })
                .collect(),
        })
    });
    visual.update(|_, cx| {
        for panel in panels.into_iter().flatten() {
            panel.update(cx, |_, cx| cx.notify());
        }
    });
    settle(visual);
    assert!(
        notifications.get().into_iter().all(|n| n > 0),
        "observer positive control"
    );
    notifications.set([0, 0]);
    let renders = reader_viewer_chrome::header_renders(reader.entity_id());
    assert!(renders > 0);
    let mut query = String::new();
    for ch in "target".chars() {
        query.push(ch);
        visual.simulate_input(&ch.to_string());
        settle(visual);
        code.read_with(visual, |code, cx| {
            assert_eq!(code.find.read(cx).value().as_ref(), query);
            assert!(!code.searching);
            assert_eq!(
                code.matches.len(),
                if query == "t" { 2 } else { 1 },
                "query actually completed"
            );
        });
        assert_eq!(
            reader_viewer_chrome::header_renders(reader.entity_id()),
            renders,
            "Find renders zero slots"
        );
        assert_eq!(notifications.get(), [0, 0]);
    }
    code.update_in(visual, |code, window, cx| {
        code.set_view(View::Raw, window, cx)
    });
    settle(visual);
    notifications.set([0, 0]);
    let renders = reader_viewer_chrome::header_renders(reader.entity_id());
    for part in [1, 2, 3, 0] {
        code.update_in(visual, |code, window, cx| code.show_page(part, window, cx));
        settle(visual);
        code.read_with(visual, |code, _| assert_eq!(code.page, part));
        assert_eq!(
            reader_viewer_chrome::header_renders(reader.entity_id()),
            renders,
            "paging renders zero slots"
        );
        assert_eq!(notifications.get(), [0, 0]);
    }
}

#[gpui::test]
fn code2809_copy_menu_disables_tree_selection_and_copies_exact_node_with_counted_toast(
    cx: &mut TestAppContext,
) {
    use gpui_component::WindowExt as _;
    let properties = (0..210)
        .map(|i| format!("  \"key{i}\": {i}"))
        .collect::<Vec<_>>()
        .join(",\n");
    let source = format!("{{\n{properties}\n}}");
    let (preview, visual, temp) = fixture(cx, "data.json", &source);
    preview.update_in(visual, |p, window, cx| p.set_view(View::Tree, window, cx));
    let chrome = preview.read_with(visual, |p, cx| p.chrome(preview.clone(), cx));
    let selection = chrome
        .copy_actions
        .iter()
        .find(|a| a.id == "code-copy-selection")
        .unwrap();
    assert!(!selection.enabled);
    assert_eq!(
        selection.disabled_reason.as_ref().unwrap().as_ref(),
        "Select text in Formatted or Raw"
    );
    let copy = chrome
        .copy_actions
        .iter()
        .find(|a| a.id == "code-copy-node")
        .unwrap();
    visual.update(|window, cx| {
        assert!(window.notifications(cx).is_empty());
        (copy.invoke)(window, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            "\"key0\": 0",
            "Tree starts on the first real node"
        );
        assert_eq!(window.notifications(cx).len(), 1, "copy posts a real toast");
    });
    preview.update_in(visual, |p, window, cx| {
        p.set_view(View::Raw, window, cx);
        p.input()
            .unwrap()
            .update(cx, |input, cx| input.set_selected_range(0..0, cx));
        p.copy_node(window, cx);
    });
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            source,
            "Raw still copies the entire root node"
        )
    });
    assert_eq!(view::copy_node_notice(&source), "Copied node · 212 lines");
    assert_eq!(
        std::fs::read_to_string(temp.path().join("data.json")).unwrap(),
        source
    );
}
