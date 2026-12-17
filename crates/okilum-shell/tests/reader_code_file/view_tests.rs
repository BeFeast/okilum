use super::support::{fixture, settle};
use crate::file_viewer::fixture_with_files;
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::{Root, WindowExt};
use okilum_shell::reader_file_viewer_fixture::{self as harness};
use okilum_shell_viewers::reader_code_file::{view, View};
use std::time::{Duration, Instant};

#[gpui::test]
fn code2809_copy_node_publishes_feedback_after_the_native_host_root_update(
    cx: &mut TestAppContext,
) {
    let source = "<root>\n  <value>hello</value>\n</root>\n";
    let (preview, visual, _temp) = fixture(cx, "data.xml", source);
    visual.update(|window, cx| {
        let root = window.root::<Root>().flatten().unwrap();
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

#[gpui::test]
fn code2809_find_and_paging_render_zero_header_slots_and_notify_zero_side_panels(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let _cached = harness::CachedPanels::on();
    let source = format!("{{\"payload\":\"{} target\"}}", "x".repeat(150_000));
    let (reader, visual, _temp) = fixture_with_files(cx, "find.json", &[("find.json", &source)]);
    settle(visual);
    let code = reader.read_with(visual, |reader| reader.code().unwrap());
    let started = Instant::now();
    while code.read_with(visual, |code, _| code.document.is_none()) {
        settle(visual);
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
    code.update_in(visual, |code, window, cx| code.open_find(window, cx));
    visual.simulate_keystrokes("home");
    settle(visual);
    let notifications = std::rc::Rc::new(std::cell::Cell::new([0u32; 2]));
    let n = notifications.clone();
    let _observer = reader.observe_side_panels(visual, move |i| {
        let mut value = n.get();
        value[i] += 1;
        n.set(value);
    });
    reader.notify_side_panels(visual);
    settle(visual);
    assert!(
        notifications.get().into_iter().all(|n| n > 0),
        "observer positive control"
    );
    notifications.set([0, 0]);
    let renders = harness::header_renders(reader.entity_id());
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
            harness::header_renders(reader.entity_id()),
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
    let renders = harness::header_renders(reader.entity_id());
    for part in [1, 2, 3, 0] {
        code.update_in(visual, |code, window, cx| code.show_page(part, window, cx));
        settle(visual);
        code.read_with(visual, |code, _| assert_eq!(code.page, part));
        assert_eq!(
            harness::header_renders(reader.entity_id()),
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
