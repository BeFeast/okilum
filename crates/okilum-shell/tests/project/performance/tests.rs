//! Manager timeline performance regressions (#4000), moved from
//! `src/project/performance/tests.rs`.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::project_fixture::{self as app, ProjectReader};

#[gpui::test]
fn reference_scroll_and_splitter_have_bounded_manager_timeline_work(cx: &mut TestAppContext) {
    cx.update(app::test_init);
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(vault.join("ops")).unwrap();
    std::fs::write(vault.join("ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    let (reader, visual) = ProjectReader::open(
        vault.clone(),
        "home.md",
        temp.path().join("index"),
        temp.path().join("state"),
        Some(temp.path().join("panels.json")),
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let project = reader.mount_reference_performance(temp.path().join("fixture"), &vault, visual);
    visual.run_until_parked();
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
    let (backlinks, notes) = reader.backlinks_open_notes_closed(visual);
    assert!(backlinks);
    assert!(!notes, "picker Escape must not toggle background panels");
    let feed = project.read_with(visual, |project, _| project.feed.clone());
    let chrome = project.read_with(visual, |project, _| project.chrome.clone());
    let renders = reader.header_render_calls(visual);
    assert!(
        renders > 0,
        "positive control: production fixed header is mounted"
    );
    reader.notify(visual);
    visual.run_until_parked();
    assert!(
        reader.header_render_calls(visual) > renders,
        "Reader publications must still update the header"
    );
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
        reader.set_header_render_calls(visual, 0);
        feed.read_with(visual, |feed, _| feed.row_calls.set(0));
        visual.simulate_event(gpui::ScrollEvent {
            position: history.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(240.))),
            ..Default::default()
        });
        visual.run_until_parked();
        assert_eq!(
            chrome.read_with(visual, |chrome, _| chrome.render_calls.get()),
            0,
            "Manager scrolling must not rebuild fixed identity/navigation chrome"
        );
        assert_eq!(
            reader.header_render_calls(visual),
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
    let handle = reader.splitter_anchor(visual);
    visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    for delta in [20., 50., 80., 40., 0.] {
        reader.set_header_render_calls(visual, 0);
        feed.read_with(visual, |feed, _| feed.row_calls.set(0));
        visual.simulate_mouse_move(
            handle + point(px(delta), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert_eq!(
            reader.header_render_calls(visual),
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
    assert!(
        reader.resizing_panel_active(visual),
        "positive control: production splitter is dragging"
    );
    visual.simulate_mouse_up(handle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, _| {
        assert!(
            window.captured_hitbox().is_none(),
            "release must end the native splitter grab"
        )
    });
}
