//! Real Reader, native wheel/click/drag dispatch and the same reference data as native QA.
use super::*;
use ::core::prelude::v1::test;

#[gpui::test]
fn reference_scroll_and_splitter_have_bounded_manager_timeline_work(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(vault.join("ops")).unwrap();
    std::fs::write(vault.join("ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    let (root, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("home.md".into()),
                    index_dir: Some(temp.path().join("index")),
                    session_directory: Some(temp.path().join("state")),
                    panel_settings_override: Some(temp.path().join("panels.json")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        Root::new(reader, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let reader = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<Reader>().unwrap()
    });
    let project = reader.update_in(visual, |reader, window, cx| {
        let project = cx.new(|cx| {
            fixture::view(
                temp.path().join("fixture"),
                Arc::new(fixture::Fake::default()),
                window,
                cx,
            )
        });
        populate(&project, cx);
        reader.project_navigation.active =
            Some(okilum_t3::projects::Project::read(&vault).unwrap());
        reader.project = Some(project.clone());
        reader.project_open = true;
        reader.panels.close(reader_layout::Panel::Notes);
        reader.panels.open(reader_layout::Panel::Backlinks);
        reader.panel_widths.backlinks = 560.;
        cx.notify();
        project
    });
    visual.run_until_parked();
    // This must be Reader-mounted: its Dismiss action consumes Escape before
    // low-level key listeners, which a standalone ProjectView cannot reproduce.
    let draft = "Keep the mounted Manager draft.";
    project.update_in(visual, |project, window, cx| {
        project
            .compose
            .update(cx, |input, cx| input.set_value(draft, window, cx));
        let target = project.manager_model_target().unwrap();
        project.open_models(target, window, cx);
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("project-model-panel").is_some(),
        "positive control: mounted deferred picker"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    project.update_in(visual, |project, window, cx| {
        assert!(
            !project.model_open,
            "Reader Escape must close the model picker"
        );
        assert!(project.compose.read(cx).focus_handle(cx).is_focused(window));
        assert_eq!(project.compose.read(cx).value().as_str(), draft);
        assert!(project.model_candidate.is_none());
    });
    reader.read_with(visual, |reader, _| {
        assert!(reader.panels.backlinks);
        assert!(
            !reader.panels.notes,
            "picker Escape must not toggle background panels"
        );
    });
    let feed = project.read_with(visual, |project, _| project.feed.clone());
    let chrome = project.read_with(visual, |project, _| project.chrome.clone());
    let header = reader.read_with(visual, |reader, _| reader.header_cache.clone());
    let renders = header.read_with(visual, |header, _| header.render_calls.get());
    assert!(
        renders > 0,
        "positive control: production fixed header is mounted"
    );
    reader.update(visual, |_, cx| cx.notify());
    visual.run_until_parked();
    assert!(
        header.read_with(visual, |header, _| header.render_calls.get()) > renders,
        "Reader publications must still update the header"
    );
    // Reader-mounted typing must keep the existing inner Feed cache (#2410).
    // Wrapping all of Manager in another cached view forces a subtree refresh
    // and silently defeats that boundary, unlike a standalone ProjectView test.
    project.update_in(visual, |project, window, cx| {
        project.compose.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("x");
    visual.run_until_parked();
    feed.read_with(visual, |feed, _| feed.row_calls.set(0));
    visual.simulate_keystrokes("y");
    visual.run_until_parked();
    assert!(
        project.read_with(visual, |project, cx| project
            .compose
            .read(cx)
            .value()
            .ends_with("xy")),
        "positive control: real composer typing: {:?}",
        project.read_with(visual, |project, cx| project.compose.read(cx).value())
    );
    assert_eq!(
        feed.read_with(visual, |feed, _| feed.row_calls.get()),
        0,
        "composer typing must not rebuild history"
    );
    // Native probes settle the pointer before timing. Match that here: GPUI
    // deliberately refreshes every cached view when keyboard modality changes
    // back to mouse after the Escape check above.
    visual.simulate_mouse_move(point(px(1100.), px(400.)), None, Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    let history = visual
        .debug_bounds("project-history")
        .expect("real mounted history");
    let start = feed.read_with(visual, |feed, cx| feed.performance_scroll_position(cx));
    for _ in 0..6 {
        chrome.read_with(visual, |chrome, _| chrome.render_calls.set(0));
        header.read_with(visual, |header, _| header.render_calls.set(0));
        feed.read_with(visual, |feed, _| feed.row_calls.set(0));
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: history.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(240.))),
            ..Default::default()
        });
        visual.run_until_parked();
        assert_eq!(
            chrome.read_with(visual, |chrome, _| chrome.render_calls.get()),
            0,
            "Manager scrolling must not rebuild fixed identity/navigation chrome"
        );
        assert_eq!(
            header.read_with(visual, |header, _| header.render_calls.get()),
            0,
            "scroll must not rebuild the fixed Reader header"
        );
        feed.read_with(visual, |feed, _| {
            assert!(
                feed.row_calls.get() <= 96,
                "scroll must render a viewport, not the timeline: {}",
                feed.row_calls.get()
            )
        });
    }
    assert_ne!(
        feed.read_with(visual, |feed, cx| feed.performance_scroll_position(cx)),
        start,
        "positive control: physical wheel moved the source viewport"
    );
    let handle = reader.read_with(visual, |reader, _| {
        point(
            reader.body_bounds.right() - px(560.) + px(2.),
            reader.body_bounds.top() + px(100.),
        )
    });
    visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    for delta in [20., 50., 80., 40., 0.] {
        header.read_with(visual, |header, _| header.render_calls.set(0));
        feed.read_with(visual, |feed, _| feed.row_calls.set(0));
        visual.simulate_mouse_move(
            handle + point(px(delta), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert_eq!(
            header.read_with(visual, |header, _| header.render_calls.get()),
            0,
            "splitter geometry must not publish a whole-Reader source change"
        );
        visual.update(|_, cx| {
            assert!(
                !cx.has_active_drag(),
                "a splitter must not trigger the framework's whole-window DnD refresh"
            )
        });
        feed.read_with(visual, |feed, _| {
            assert!(
                feed.row_calls.get() <= 96,
                "resize timeline work bound: {}",
                feed.row_calls.get()
            )
        });
    }
    reader.read_with(visual, |reader, _| {
        assert!(
            reader.resizing_panel.is_some(),
            "positive control: production splitter is dragging"
        )
    });
    visual.simulate_mouse_up(handle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, _| {
        assert!(
            window.captured_hitbox().is_none(),
            "release must end the native splitter grab"
        )
    });
}
