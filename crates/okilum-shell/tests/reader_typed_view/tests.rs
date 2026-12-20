use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::render::WIKI_SCHEME;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use std::{sync::Arc, time::Duration};

#[gpui::test]
fn heading_navigation_keeps_tasks_keyboard_focus(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = crate::reader_temp::directory(cx);
    let vault = fixture.join("vault");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("Start.md"), "# Start\n\n[[Dashboard#Focus]]\n").unwrap();
    std::fs::write(
        vault.join("Dashboard.md"),
        "---\ntype: dashboard\nview: tasks\n---\n## Focus\n```tasks\nnot done\n```\n",
    )
    .unwrap();
    std::fs::write(
        vault.join("Work.md"),
        "- [ ] Ship dashboard\n- [ ] Review checklist\n",
    )
    .unwrap();
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some("Start.md".into()),
            index_dir: Some(fixture.join("index")),
            session_directory: Some(fixture.join("state")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.focus_content(window));
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.find_open(), "ordinary note positive control")
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // A rendered-link click focuses the Markdown TextView before dispatch.
    reader.update_in(visual, |r, window| {
        r.focus_content(window);
    });
    let url = format!("{WIKI_SCHEME}Dashboard.md#Focus");
    reader.handle_link(visual, &url);
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    assert!(visual.debug_bounds("native-tasks-dashboard").is_some());
    reader.read_with(visual, |r| {
        assert_eq!(r.current_rel(), "Dashboard.md");
        assert!(r.landing_complete());
    });
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.find_open(), "Find after heading navigation")
    });
    visual.simulate_input("Review");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("tasks-count-1").is_some(),
        "Find remains focused and filters native tasks"
    );
    visual.simulate_keystrokes("escape escape");
    visual.run_until_parked();
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.quick_open(), "other reader shortcuts remain available")
    });
}

#[gpui::test]
fn native_dashboard_keeps_source_escape_and_markdown_fallback(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = crate::reader_temp::directory(cx);
    let vault = fixture.join("vault");
    std::fs::create_dir(&vault).unwrap();
    let source = "---\nview: tasks\n---\n## Focus\n```tasks\nnot done\n```\n";
    std::fs::write(vault.join("Dashboard.md"), source).unwrap();
    std::fs::write(vault.join("Work.md"), "- [ ] Ship dashboard\n").unwrap();
    let (view, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some("Dashboard.md".into()),
            index_dir: Some(fixture.join("cache")),
            session_directory: Some(fixture.join("state")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("native-tasks-dashboard").is_some());
    #[cfg(unix)]
    {
        let (index, task) = view.read_with(visual, |v| {
            let index = v.tasks_index().cloned().unwrap();
            let task = index
                .query(&okilum_core::tasks::Query::parse(
                    "not done",
                    okilum_shell_text::reader_tasks::today(),
                ))
                .remove(0);
            (index, task)
        });
        view.update_in(visual, |v, window| {
            v.apply_task_change(
                index.clone(),
                task.clone(),
                okilum_core::task_edit::Change::Checked(true),
                window,
            )
        });
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(vault.join("Work.md")).unwrap(),
            "- [x] Ship dashboard\n"
        );
        // GPUI's one-shot paint animation uses wall time, unlike the test
        // executor's notification lifetime clock. Click only its final bounds.
        std::thread::sleep(Duration::from_millis(450));
        visual.update(|window, _| window.refresh());
        visual.executor().advance_clock(Duration::from_millis(400));
        visual.run_until_parked();
        let undo = visual
            .debug_bounds("task-undo")
            .expect("visible Undo after actual save");
        visual.update(|window, _| {
            assert!(
                Bounds::new(point(px(0.), px(0.)), window.viewport_size()).contains(&undo.center()),
                "Undo outside viewport: {undo:?}"
            )
        });
        visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
        visual.simulate_click(undo.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(vault.join("Work.md")).unwrap(),
            "- [ ] Ship dashboard\n"
        );
        view.update_in(visual, |v, window| {
            v.apply_task_change(
                index.clone(),
                task.clone(),
                okilum_core::task_edit::Change::Due(time::macros::date!(2027 - 02 - 17)),
                window,
            );
        });
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(vault.join("Work.md")).unwrap(),
            "- [ ] Ship dashboard 📅 2027-02-17\n"
        );
        std::fs::write(vault.join("Work.md"), "New prose\n\n- [ ] Ship dashboard\n").unwrap();
        view.update_in(visual, |v, window| {
            v.apply_task_change(
                index,
                task,
                okilum_core::task_edit::Change::Checked(true),
                window,
            )
        });
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(vault.join("Work.md")).unwrap(),
            "New prose\n\n- [ ] Ship dashboard\n"
        );
    }
    assert!(
        visual.debug_bounds("reader-edit").is_some(),
        "Source escape is visible"
    );
    view.update(visual, |v| {
        let mut index = okilum_core::tasks::Index::default();
        index.replace(
            "Many.md",
            &(0..60)
                .map(|i| format!("- [ ] Ship {i:03}\n"))
                .collect::<String>(),
        );
        v.set_tasks_index(Some(Arc::new(index)));
        v.notify();
    });
    visual.simulate_resize(size(px(1400.), px(400.)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("tasks-count-60").is_some());
    view.update_in(visual, |v, window| {
        v.focus_reader(window);
        v.scroll_reader_key(1., true, window);
    });
    visual.run_until_parked();
    view.read_with(visual, |v| assert!(v.scroll_y() < px(0.)));
    let scrolled = view.read_with(visual, |v| v.scroll_y());
    view.update(visual, |v| {
        v.scroll_to_heading("Focus");
    });
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    view.read_with(visual, |v| {
        assert!(v.landing_complete());
        assert!(
            v.scroll_y() > scrolled,
            "heading link moves the visible surface"
        );
    });
    view.update_in(visual, |v, window| {
        v.find("Ship 059", window);
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("tasks-count-1").is_some(),
        "Find filters native results"
    );
    view.update_in(visual, |v, window| v.close_find(window));
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    view.update_in(visual, |v, window| v.toggle_source(window));
    visual.run_until_parked();
    view.read_with(visual, |v| assert!(v.is_editing()));
    assert!(visual.debug_bounds("native-tasks-dashboard").is_none());
    view.update_in(visual, |v, window| v.toggle_source(window));
    visual.run_until_parked();
    assert!(visual.debug_bounds("native-tasks-dashboard").is_some());
    view.update(visual, |v| {
        v.set_note_source(source.replace("view: tasks", "view: unknown"));
        v.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("native-tasks-dashboard").is_none());
    assert!(visual.debug_bounds("reader-edit").is_some());
}
