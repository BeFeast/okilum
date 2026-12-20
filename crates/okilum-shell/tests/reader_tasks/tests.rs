use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::tasks::Query;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use okilum_shell_text::reader_tasks::today;
use std::{sync::Arc, time::Duration};

/// #912: task titles and note headings keep descenders (g p q y j) and
/// Hebrew inside their own line box; a truncated label clips to it.
#[gpui::test]
fn task_labels_fit_descenders(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("Dashboard.md"),
        "# Tasks\n\n```tasks\nnot done\n```\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Weekly yoga plan.md"),
        "- [ ] Jumpy query: buy grapes שלום\n",
    )
    .unwrap();
    let (_reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("Dashboard.md".into()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    let font = visual.update(|window, _| window.rem_size()) * 0.875;
    let mut measured = 0;
    for id in ["task-text-9-0", "task-group-label-9-0"] {
        let Some(bounds) = visual.debug_bounds(id) else {
            continue;
        };
        measured += 1;
        assert!(
            bounds.size.height >= font * 1.3,
            "{id}: line box {:?} clips glyphs of a {font:?} font",
            bounds.size.height
        );
    }
    assert_eq!(
        measured, 2,
        "positive control: title and note heading rendered"
    );
}

#[gpui::test]
fn native_queries_refresh_incrementally_and_open_source_without_writes(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    let dashboard = "# Tasks\n\n```tasks\nnot done\n```\n\n```tasks\ndone\n```\n\n```tasks\nunknown filter\n```\n\n```dataview\nTABLE file.name\n```\n";
    let task_source =
        "# Work\n\n- [ ] First task 🔼 📅 2026-10-06\n- [ ] \n- [ ] 🔼 📅2026-10-06\n";
    std::fs::write(root.join("Dashboard.md"), dashboard).unwrap();
    std::fs::write(root.join("Work.md"), task_source).unwrap();
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("Dashboard.md".into()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    let open_source = "task-title-9-0";
    let done_source = "task-title-32-0";
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(open_source).is_some(),
        "positive control: a real query result rendered"
    );
    assert!(visual.debug_bounds("tasks-count-1").is_some());
    assert!(visual.debug_bounds("tasks-count-0").is_none());
    assert!(visual.debug_bounds("tasks-unsupported").is_some());
    let heading = visual.debug_bounds("tasks-section-heading").unwrap();
    let badge = visual.debug_bounds("tasks-count-1").unwrap();
    assert!(badge.origin.x >= heading.origin.x + heading.size.width);
    assert!((badge.center().y - heading.center().y).abs() < px(12.));
    assert!(
        visual.debug_bounds("task-source-9-0").is_none(),
        "grouped source is not repeated"
    );
    assert!(visual.debug_bounds("task-group-9-0").is_some());
    let group_label = visual.debug_bounds("task-group-label-9-0").unwrap();
    let task_title = visual.debug_bounds(open_source).unwrap();
    let priority = visual.debug_bounds("task-priority").unwrap();
    assert!(
        priority.size.height >= group_label.size.height * 0.8,
        "priority is comparable to backlink text"
    );
    assert!(
        (group_label.origin.x - task_title.origin.x).abs() <= px(2.),
        "group label aligns with the task column"
    );
    assert!(
        task_title.origin.y - (group_label.origin.y + group_label.size.height) <= px(8.),
        "group stays close to its tasks"
    );
    let toggle = visual.debug_bounds("dataview-toggle").unwrap();
    assert!(visual.debug_bounds("dataview-source").is_none());
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("dataview-source").is_some(),
        "positive control: source expands"
    );
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("dataview-source").is_none());
    let button = visual.debug_bounds(open_source).unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_eq!(r.current_rel(), "Work.md");
        assert_eq!(r.content().search_status().1, 1);
        assert!(!r.is_editing(), "read-only navigation");
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Work.md")).unwrap(),
        task_source
    );
    reader.update_in(visual, |r, window| r.open_note("Dashboard.md", window));
    visual.run_until_parked();
    // A prose edit leaves query rows identical but must publish fresh
    // revision evidence. An action retained from the old render must fail.
    let shown_index = reader.read_with(visual, |r| r.tasks_index().cloned().unwrap());
    let shown_rows = shown_index.query(&Query::parse("not done", today()));
    let prose_changed = format!("{task_source}\nNew prose\n");
    std::fs::write(root.join("Work.md"), &prose_changed).unwrap();
    reader.update_in(visual, |r, window| {
        r.start_incremental(
            okilum_core::Changes {
                changed: ["Work.md".into()].into_iter().collect(),
                ..Default::default()
            },
            window,
        );
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        let fresh_index = r.tasks_index().unwrap();
        assert!(!Arc::ptr_eq(&shown_index, fresh_index));
        assert_eq!(
            fresh_index.query(&Query::parse("not done", today())),
            shown_rows
        );
        assert!(shown_index
            .edit_target(&shown_rows[0], &prose_changed)
            .is_err());
        assert!(fresh_index
            .edit_target(&shown_rows[0], &prose_changed)
            .is_ok());
    });
    std::fs::write(
        root.join("Work.md"),
        "# Work\n\n- [x] Finished ✅ 2026-10-06\n",
    )
    .unwrap();
    reader.update_in(visual, |r, window| {
        let changes = okilum_core::Changes {
            changed: ["Work.md".into()].into_iter().collect(),
            ..Default::default()
        };
        r.start_incremental(changes, window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        let index = r.tasks_index().unwrap();
        assert!(index.query(&Query::parse("not done", today())).is_empty());
        assert_eq!(index.query(&Query::parse("done", today())).len(), 1);
    });
    assert!(
        visual.debug_bounds(done_source).is_some(),
        "completed query now renders its result"
    );
    // Changing only the query must refresh its adjacent badge even though
    // the heading's own Markdown and the projected task index are unchanged.
    std::fs::write(
        root.join("Dashboard.md"),
        dashboard.replace("not done", "done    "),
    )
    .unwrap();
    reader.update_in(visual, |r, window| {
        r.start_incremental(
            okilum_core::Changes {
                changed: ["Dashboard.md".into()].into_iter().collect(),
                ..Default::default()
            },
            window,
        );
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(open_source).is_some());
    assert!(
        visual.debug_bounds("tasks-count-0").is_none(),
        "heading badge follows query-only edits"
    );
    let refreshed_badge = visual.debug_bounds("tasks-section-count-1").unwrap();
    let refreshed_heading = visual.debug_bounds("tasks-section-heading").unwrap();
    assert!(
        (refreshed_badge.center().y - refreshed_heading.center().y).abs() < px(12.),
        "query-only edits restore the nonzero badge beside the heading"
    );
    std::fs::write(root.join("Dashboard.md"), dashboard).unwrap();
    reader.update_in(visual, |r, window| {
        r.start_incremental(
            okilum_core::Changes {
                changed: ["Dashboard.md".into()].into_iter().collect(),
                ..Default::default()
            },
            window,
        );
    });
    visual.run_until_parked();
    std::fs::remove_file(root.join("Work.md")).unwrap();
    reader.update_in(visual, |r, window| {
        r.start_incremental(
            okilum_core::Changes {
                removed: ["Work.md".into()].into_iter().collect(),
                ..Default::default()
            },
            window,
        )
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(done_source).is_none(),
        "removal invalidates visible results"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Dashboard.md")).unwrap(),
        dashboard
    );
    reader.update(visual, |r| {
        r.set_tasks_index(None);
        assert!(!r.loading_active() && !r.incremental_initializing());
        r.set_link_notice("The document did not finish rendering at the requested position.");
        r.land_task_text("missing");
        r.notify();
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    assert!(visual.debug_bounds("tasks-unavailable").is_some());
    assert!(visual.debug_bounds("tasks-indexing").is_none());
    reader.read_with(visual, |r| {
        assert_eq!(
            r.link_notice().as_deref(),
            Some("The document did not finish rendering at the requested position.")
        )
    });
}
