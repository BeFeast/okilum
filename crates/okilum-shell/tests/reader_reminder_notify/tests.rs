use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::reminder_append::write;
use okilum_core::reminder_schedule::{self as schedule, Policy};
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use okilum_shell::reader_open_fixture::{
    install_notifications as install, new_reader, root_view, set_notification_time,
};
use okilum_shell::reader_reminder_fixture as reader_reminder;
use okilum_shell_text::{
    reader_reminder_settings::{self, ledger_path, load_ledger as load, vault_key as key},
    reader_tasks,
};
use std::{path::Path, time::Duration};
use time::macros::datetime;

fn at(now: time::PrimitiveDateTime) {
    set_notification_time(Some(now));
}

fn mount<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    state: &Path,
) -> (OpenReader, &'a mut VisualTestContext) {
    cx.update(|cx| {
        // The order of the application: gpui-component's own response handler
        // is registered after ours, which is what lost the click (#961).
        install(cx);
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.to_owned()),
            note: Some("start.md".into()),
            session_directory: Some(state.to_owned()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    (reader, visual)
}

/// Open one more window on the vault; its context is independent of `cx`.
fn open(cx: &mut TestAppContext, root: &Path, state: &Path) -> (OpenReader, VisualTestContext) {
    let mut reader = None;
    let window = cx.add_window(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.to_owned()),
                note: Some("start.md".into()),
                session_directory: Some(state.to_owned()),
                ..Default::default()
            },
            window,
            cx,
        );
        let root = root_view(&view, window, cx);
        reader = Some(view);
        root
    });
    let visual = VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    (reader.unwrap(), visual)
}

/// GPUI's one-shot toast animation uses wall time, unlike the test executor's
/// lifetime clock: let it finish before looking at the toast's bounds.
fn settle_toasts(visual: &mut VisualTestContext) {
    std::thread::sleep(Duration::from_millis(450));
    visual.update(|window, _| window.refresh());
    visual.executor().advance_clock(Duration::from_millis(400));
    visual.run_until_parked();
}

fn tick(reader: &OpenReader, visual: &mut VisualTestContext) {
    reader.update_visual(visual, |reader| reader.reminder_tick());
    visual.run_until_parked();
}

/// Reflect an external edit of the reminders note in the task index.
fn reindex(reader: &OpenReader, visual: &mut VisualTestContext) {
    reader.update_visual(visual, |reader| {
        let mut changes = okilum_core::Changes::default();
        changes.changed.insert(reader_reminder::NOTE.into());
        reader.apply_vault_changes(changes);
    });
    visual.run_until_parked();
}

#[gpui::test]
fn first_import_is_silent_then_one_notification_at_nine_and_never_again(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("okilum-notify-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    std::fs::write(
        root.join(reader_reminder::NOTE),
        "- [ ] Old overdue [[start.md]] 📅 2026-09-01\n- [ ] Existing [[start.md]] 📅 2026-11-02\n",
    )
    .unwrap();
    at(datetime!(2026-10-01 12:00));
    let (reader, visual) = mount(cx, &root, &state);
    tick(&reader, visual);

    // The first evaluation imports what is already there without a word.
    assert!(visual.shown_system_notifications().is_empty());
    let ledger_file = ledger_path(&state, &root);
    let saved = std::fs::read_to_string(&ledger_file).expect("ledger is written");
    assert!(!saved.contains("Old overdue") && !saved.contains("start.md"));

    // A reminder added afterwards is new: it fires, once, at its time.
    let drafts = state.join("editor-drafts");
    let line = "- [ ] Call Dana [[start.md]] 📅 2026-11-02\n";
    write::add(&root, &drafts, reader_reminder::NOTE, line).unwrap();
    reindex(&reader, visual);
    at(datetime!(2026-11-02 08:59));
    tick(&reader, visual);
    assert!(
        visual.shown_system_notifications().is_empty(),
        "not before 09:00"
    );
    at(datetime!(2026-11-02 09:00));
    tick(&reader, visual);
    let shown = visual.shown_system_notifications();
    assert_eq!(shown.len(), 1, "positive control: a notification is shown");
    assert_eq!(shown[0].title.as_ref(), "Call Dana");
    assert!(
        shown[0].tag.contains(&key(&root)),
        "one notification per vault: {}",
        shown[0].tag
    );
    at(datetime!(2026-11-02 09:30));
    tick(&reader, visual);
    assert_eq!(
        visual.shown_system_notifications().len(),
        1,
        "never repeated"
    );
    // A reminder due today is not a missed one: no in-app "Show" toast.
    settle_toasts(visual);
    assert!(visual.debug_bounds("missed-reminders-show").is_none());

    // Delivery is recorded before and independently of the window: what a
    // restarted app reads is exactly what this one believes.
    let on_disk = load(&ledger_file);
    assert_eq!(
        Some(&on_disk),
        reader
            .read_with(visual, |r, _| r.reminder_ledger())
            .as_ref()
    );
    let mut replay = on_disk.clone();
    let reminders = schedule::reminders(&okilum_core::tasks::parse(
        reader_reminder::NOTE,
        &std::fs::read_to_string(root.join(reader_reminder::NOTE)).unwrap(),
    ));
    assert!(schedule::evaluate(
        &reminders,
        &mut replay,
        datetime!(2026-11-02 10:00),
        &Policy::default()
    )
    .is_none());

    // Clicking the notification opens the reminders note in the owner window.
    visual.simulate_system_notification_response(SystemNotificationResponse {
        tag: shown[0].tag.clone(),
        action_id: None,
    });
    visual.run_until_parked();
    assert_eq!(
        reader.read_with(visual, |r, _| r.current_rel()),
        reader_reminder::NOTE
    );
    assert!(
        reader.read_with(visual, |r, _| r.reminders_lens().is_some()),
        "the click shows the reminders note in the native Tasks view"
    );
    set_notification_time(None);
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn configured_time_and_note_are_used_and_switching_notes_is_silent(cx: &mut TestAppContext) {
    use reader_reminder_settings::{load as load_prefs, Preferences};
    let temp = std::env::temp_dir().join(format!("okilum-notify-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(root.join("Inbox")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    // A note that already holds an overdue task, to be chosen later.
    std::fs::write(
        root.join("Old.md"),
        "- [ ] Ancient [[start.md]] 📅 2026-09-01\n",
    )
    .unwrap();
    at(datetime!(2026-10-01 12:00));
    let (reader, visual) = mount(cx, &root, &state);
    tick(&reader, visual);

    let chosen = Preferences {
        note: "Inbox/Remind.md".into(),
        notify_at: time::Time::from_hms(17, 30, 0).unwrap(),
    };
    reader.update_visual(visual, |r| r.set_reminder_prefs(chosen.clone()));
    visual.run_until_parked();
    assert_eq!(load_prefs(&state, &root), chosen, "persisted per vault");

    let drafts = state.join("editor-drafts");
    write::add(
        &root,
        &drafts,
        &chosen.note,
        "- [ ] Call Dana [[start.md]] 📅 2026-11-02\n",
    )
    .unwrap();
    assert!(
        !root.join(reader_reminder::NOTE).exists(),
        "default note untouched"
    );
    reader.update_visual(visual, |r| {
        let mut changes = okilum_core::Changes::default();
        changes.changed.insert(chosen.note.clone());
        r.apply_vault_changes(changes);
    });
    visual.run_until_parked();
    at(datetime!(2026-11-02 09:00));
    tick(&reader, visual);
    assert!(
        visual.shown_system_notifications().is_empty(),
        "09:00 is no longer the time"
    );
    at(datetime!(2026-11-02 17:29));
    tick(&reader, visual);
    assert!(visual.shown_system_notifications().is_empty());
    at(datetime!(2026-11-02 17:30));
    tick(&reader, visual);
    let shown = visual.shown_system_notifications();
    assert_eq!(
        shown.len(),
        1,
        "positive control: the chosen note and time fire"
    );
    assert_eq!(shown[0].title.as_ref(), "Call Dana");

    // Choosing a note full of old tasks must not sound like news.
    at(datetime!(2026-11-02 18:00));
    let switched = Preferences {
        note: "Old.md".into(),
        ..chosen
    };
    reader.update_visual(visual, |r| r.set_reminder_prefs(switched));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        let mut changes = okilum_core::Changes::default();
        changes.changed.insert("Old.md".into());
        r.apply_vault_changes(changes);
    });
    visual.run_until_parked();
    at(datetime!(2026-11-03 09:00));
    tick(&reader, visual);
    assert_eq!(
        visual.shown_system_notifications().len(),
        1,
        "no overdue summary appeared"
    );
    set_notification_time(None);
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn the_reminders_view_lists_only_this_notes_overdue_tasks_and_ends_on_navigation(
    cx: &mut TestAppContext,
) {
    use okilum_core::typed_view::layout;
    let temp = std::env::temp_dir().join(format!("okilum-notify-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(root.join("Sub")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    std::fs::write(
        root.join(reader_reminder::NOTE),
        "- [ ] Late one [[start.md]] 📅 2020-01-01\n- [ ] Far future [[start.md]] 📅 2099-01-01\n- [x] Done one [[start.md]] 📅 2020-01-02\n",
    )
    .unwrap();
    // The same file name elsewhere, with more overdue tasks: a substring
    // filter would let these in and add rows.
    std::fs::write(
        root.join("Sub").join(reader_reminder::NOTE),
        "- [ ] Elsewhere A 📅 2020-01-01\n- [ ] Elsewhere B 📅 2020-01-01\n",
    )
    .unwrap();
    at(datetime!(2026-10-01 12:00));
    let (reader, visual) = mount(cx, &root, &state);
    visual.simulate_resize(size(px(1400.), px(960.)));
    reader.update_visual(visual, |r| r.show_reminders_view());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("native-tasks-dashboard").is_some(),
        "positive control: the existing native view is shown"
    );
    let source = schedule::reminders_dashboard(reader_reminder::NOTE).unwrap();
    let offset = layout::parse(&source, reader_tasks::today(), layout::Defaults::default())
        .unwrap()
        .sections[0]
        .source_line;
    let row = |ix: usize| -> &'static str {
        Box::leak(format!("task-title-{offset}-{ix}").into_boxed_str())
    };
    assert!(
        visual.debug_bounds(row(0)).is_some(),
        "the overdue task is listed"
    );
    assert!(
        visual.debug_bounds(row(1)).is_none(),
        "no future, done or other-folder task is listed"
    );

    // Any way of leaving the note ends the view, history included; coming
    // back shows the plain note, not the view.
    reader.update_visual(visual, |r| r.history_move(-1));
    visual.run_until_parked();
    assert_eq!(reader.read_with(visual, |r, _| r.current_rel()), "start.md");
    assert!(visual.debug_bounds("native-tasks-dashboard").is_none());
    assert!(!reader.read_with(visual, |r, _| r.reminders_view()));
    reader.update_visual(visual, |r| r.history_move(1));
    visual.run_until_parked();
    assert_eq!(
        reader.read_with(visual, |r, _| r.current_rel()),
        reader_reminder::NOTE,
        "positive control: the reminders note is open again"
    );
    assert!(visual.debug_bounds("native-tasks-dashboard").is_none());
    set_notification_time(None);
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn missed_reminders_get_one_toast_whose_show_opens_the_view(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("okilum-notify-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    at(datetime!(2026-10-01 12:00));
    let (reader, visual) = mount(cx, &root, &state);
    visual.simulate_resize(size(px(1400.), px(960.)));
    tick(&reader, visual);
    let drafts = state.join("editor-drafts");
    write::add(
        &root,
        &drafts,
        reader_reminder::NOTE,
        "- [ ] Slept through [[start.md]] 📅 2026-10-05\n",
    )
    .unwrap();
    reindex(&reader, visual);
    // The app was not running when it came due; it is found overdue now.
    at(datetime!(2026-10-06 09:00));
    tick(&reader, visual);
    let shown = visual.shown_system_notifications();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].title.as_ref(), "1 task overdue");
    settle_toasts(visual);
    let show = visual
        .debug_bounds("missed-reminders-show")
        .expect("the in-app toast offers Show");
    assert!(reader.read_with(visual, |r, _| r.reminders_lens().is_none()));
    visual.simulate_mouse_move(show.center(), None, Modifiers::default());
    visual.simulate_click(show.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        reader.read_with(visual, |r, _| r.reminders_lens().is_some()),
        "Show opens the reminders note in the native Tasks view"
    );
    set_notification_time(None);
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn quiet_hours_hold_back_and_a_second_window_never_doubles_a_notification(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("okilum-notify-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    at(datetime!(2026-10-01 12:00));
    cx.update(|cx| {
        install(cx);
        test_init(cx);
        bind_keys(cx);
    });
    let (first, mut first_visual) = open(cx, &root, &state);
    let visual = &mut first_visual;
    tick(&first, visual);
    let drafts = state.join("editor-drafts");
    write::add(
        &root,
        &drafts,
        reader_reminder::NOTE,
        "- [ ] Night owl [[start.md]] 📅 2026-10-05\n",
    )
    .unwrap();
    reindex(&first, visual);

    // A second window of the same vault must not act while the first lives.
    let (second, mut second_visual) = open(cx, &root, &state);
    let second_visual = &mut second_visual;

    at(datetime!(2026-10-05 08:00));
    tick(&first, visual);
    assert!(
        visual.shown_system_notifications().is_empty(),
        "quiet hours hold it back"
    );
    at(datetime!(2026-10-05 21:30));
    tick(&first, visual);
    assert!(
        visual.shown_system_notifications().is_empty(),
        "still quiet at night"
    );
    // 09:00 next day: due date has passed, so it is delivered as overdue.
    at(datetime!(2026-10-06 09:00));
    tick(&second, second_visual);
    reindex(&second, second_visual);
    tick(&second, second_visual);
    assert!(
        visual.shown_system_notifications().is_empty(),
        "the non-owner window stays quiet"
    );
    tick(&first, visual);
    let shown = visual.shown_system_notifications();
    assert_eq!(shown.len(), 1, "the owner delivers once");
    assert_eq!(shown[0].title.as_ref(), "1 task overdue");
    assert_eq!(shown[0].body.as_ref(), "Night owl");
    set_notification_time(None);
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn missed_reminders_banner_shows_on_launch_and_opens_or_dismisses(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("okilum-banner-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\nBody.\n").unwrap();
    std::fs::write(
        root.join(reader_reminder::NOTE),
        "- [ ] Renew passport [[start.md]] 📅 2025-01-15\n",
    )
    .unwrap();
    at(datetime!(2026-10-08 02:00));
    let (reader, visual) = mount(cx, &root, &state);
    reindex(&reader, visual);

    assert!(
        visual.debug_bounds("missed-reminders-banner").is_some(),
        "overdue unchecked reminder surfaces the non-modal banner on launch even during quiet hours"
    );

    let dismiss = visual
        .debug_bounds("missed-reminders-banner-dismiss")
        .expect("banner has a dismiss button");
    visual.simulate_click(dismiss.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("missed-reminders-banner").is_none(),
        "dismiss hides the banner for the current overdue set"
    );

    // Resetting (as on vault reopen) brings the banner back, and Show opens the reminders view.
    reader.update_visual(visual, |r| r.reset_reminder_banner());
    visual.run_until_parked();
    let show = visual
        .debug_bounds("missed-reminders-banner-show")
        .expect("banner has a Show button");
    visual.simulate_click(show.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.reminders_view());
        assert_eq!(r.current_rel(), reader_reminder::NOTE);
    });
    assert!(
        visual.debug_bounds("missed-reminders-banner").is_none(),
        "banner hides while the reminders view itself is open"
    );
    set_notification_time(None);
    std::fs::remove_dir_all(temp).unwrap();
}
