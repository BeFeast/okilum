use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_reminder_fixture::{menu_builds, selected_date, ReminderReader, NOTE};

#[gpui::test]
fn selected_date_survives_right_click_and_becomes_one_undoable_task(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        root.join("start.md"),
        "2026-11-01\n\nA second paragraph that is not a date.\n",
    )
    .unwrap();
    let (reader, visual) = ReminderReader::mount_visual(cx, &root, &state);

    let origin = reader.paragraph_origin(visual, 0);
    // A selection that is more than a date must not offer the action. The
    // positive case below proves this probe would see the item if present.
    reader.select_all_content(visual);
    let at = origin + point(px(20.), px(10.));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("remind-me-item").is_none());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Positive control: a real drag selects exactly the date line.
    let start = origin + point(px(2.), px(10.));
    let end = origin + point(px(400.), px(10.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let selected = reader.selected_text(visual);
    assert_eq!(selected.trim(), "2026-11-01", "drag precondition");

    // The right click that opens the menu must not discard the selection.
    let inside = origin + point(px(20.), px(10.));
    visual.simulate_mouse_down(inside, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(inside, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_some(),
        "the context menu offers the reminder for a selected date"
    );
    let offered = reader.reminder_for_selection(visual);
    let (selection, date) = offered.expect("the date selection offers a reminder");
    assert_eq!(selection.trim(), "2026-11-01");
    assert_eq!(date, time::macros::date!(2026 - 11 - 01));

    reader.add_reminder(visual, &selection, date);
    visual.run_until_parked();
    let note = root.join(NOTE);
    let expected = "- [ ] 2026-11-01 [[start.md]] 📅 2026-11-01\n";
    assert_eq!(std::fs::read_to_string(&note).unwrap(), expected);
    assert_eq!(
        okilum_core::tasks::parse(NOTE, expected).len(),
        1,
        "the line is an ordinary Tasks item"
    );

    let receipt = reader
        .receipt(visual)
        .expect("a successful save issues an Undo receipt");
    reader.undo_reminder(visual, &receipt, &root, &state.join("editor-drafts"));
    visual.run_until_parked();
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "");
    assert!(reader.receipt(visual).is_none());

    // Negative control: a selection that is more than a date offers nothing.
    reader.select_all_content(visual);
    visual.run_until_parked();
    let everything = reader.selected_text(visual);
    assert!(everything.contains("second paragraph"), "{everything:?}");
    assert!(reader.reminder_for_selection(visual).is_none());
}

/// #943: with a date selected, a right-click on a link opens only the
/// link's menu; the reminder entry stays with the selection.
#[gpui::test]
fn right_click_on_a_link_opens_one_menu_while_a_date_is_selected(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("other.md"), "# Other\n").unwrap();
    std::fs::write(
        root.join("start.md"),
        "2026-11-01\n\n[Other note](other.md) and more words after the link.\n",
    )
    .unwrap();
    let (reader, visual) = ReminderReader::mount_visual(cx, &root, &state);
    let bounds = reader.content_bounds(visual);
    let origin = reader.paragraph_origin(visual, 0);
    let start = origin + point(px(2.), px(10.));
    let end = origin + point(px(400.), px(10.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let selected = reader.selected_text(visual);
    assert_eq!(selected.trim(), "2026-11-01", "drag precondition");
    // Find the link by real hover events, not by guessed coordinates.
    let link = (20..200).step_by(4).find_map(|y| {
        let at = bounds.origin + point(px(20.), px(y as f32));
        visual.simulate_mouse_move(at, None, Modifiers::default());
        visual.run_until_parked();
        reader.pointer_on_link(visual).then_some(at)
    });
    let link = link.expect("positive control: hovering the link is reported");
    visual.simulate_mouse_down(link, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(link, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_none(),
        "no reminder menu for a right-click on a link"
    );
    assert!(reader.has_file_menu(visual), "the link's own menu opened");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // A link left under the pointer by navigation is stale (review).
    reader.shift_preparation(visual, 1);
    assert!(!reader.pointer_on_link(visual));
    reader.shift_preparation(visual, -1);
    // Positive control: on the selection the reminder is still offered.
    let inside = origin + point(px(20.), px(10.));
    visual.simulate_mouse_move(inside, None, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_down(inside, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(inside, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_some(),
        "the selection still offers the reminder"
    );
}

#[gpui::test]
fn add_reminder_writes_to_the_configured_note_not_the_default(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(root.join("Inbox")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "2026-11-01\n").unwrap();
    let (reader, visual) = ReminderReader::mount_visual(cx, &root, &state);
    reader.set_reminder_note_prefs(visual, "Inbox/Remind.md");
    reader.add_reminder(visual, "2026-11-01", time::macros::date!(2026 - 11 - 01));
    visual.run_until_parked();
    let line = std::fs::read_to_string(root.join("Inbox/Remind.md")).unwrap();
    assert!(
        line.starts_with("- [ ] 2026-11-01 [[start.md]] 📅 2026-11-01"),
        "{line}"
    );
    assert!(!root.join(NOTE).exists(), "the default note is not created");
}

/// #955: Editor::context_menu runs its builder while the editor's own state
/// is being updated (the vendor defers it with `defer_in`), so the builder
/// must not read that state. Right-click it for real, once per app: the menu
/// stays open afterwards and would swallow a second click.
fn right_click_in_the_source_editor(
    cx: &mut TestAppContext,
    range: std::ops::Range<usize>,
    date: Option<time::Date>,
) {
    let temp = crate::reader_temp::directory(cx);
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "Winter 2026-11-01 time\n").unwrap();
    let (reader, visual) = ReminderReader::mount_visual(cx, &root, &state);
    visual.simulate_resize(size(px(1400.), px(960.)));
    reader.toggle_source(visual);
    visual.run_until_parked();
    let input = reader.editor_input(visual);
    let bounds = input.read_with(visual, |i, _| i.input_bounds());
    assert!(
        bounds.size.width > px(100.),
        "the editor is laid out: {bounds:?}"
    );
    input.update(visual, |i, cx| i.set_selected_range(range, cx));
    visual.run_until_parked();
    let mirrored = reader.editor_menu_facts_state(visual).0;
    assert_eq!(mirrored, date, "the snapshot follows the selection");
    let before = menu_builds();
    let at = bounds.origin + point(px(40.), px(12.));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        menu_builds() - before,
        1,
        "positive control: the real builder ran for the right-click"
    );
}

#[gpui::test]
fn right_click_on_a_selected_date_reaches_the_menu_builder_without_panicking(
    cx: &mut TestAppContext,
) {
    right_click_in_the_source_editor(cx, 7..17, Some(time::macros::date!(2026 - 11 - 01)));
}

#[gpui::test]
fn right_click_with_nothing_selected_reaches_the_menu_builder_without_panicking(
    cx: &mut TestAppContext,
) {
    right_click_in_the_source_editor(cx, 0..0, None);
}

#[gpui::test]
fn source_editor_action_writes_the_selected_date_and_leaves_the_note_alone(
    cx: &mut TestAppContext,
) {
    let temp = crate::reader_temp::directory(cx);
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let note = "Winter time starts 2026-11-01 in Israel.\n";
    std::fs::write(root.join("start.md"), note).unwrap();
    let (reader, visual) = ReminderReader::mount_visual(cx, &root, &state);
    reader.toggle_source(visual);
    visual.run_until_parked();
    let input = reader.editor_input(visual);

    // The menu builder sees the same selection the action will use.
    let offered = |visual: &mut VisualTestContext, range: std::ops::Range<usize>| {
        input.update(visual, |i, cx| i.set_selected_range(range, cx));
        visual.update(|_, cx| selected_date(&input, cx))
    };
    assert!(offered(visual, 0..6).is_none(), "plain words offer nothing");
    let (selection, date) = offered(visual, 19..29).expect("a whole date is offered");
    assert_eq!(
        (selection.as_str(), date),
        ("2026-11-01", time::macros::date!(2026 - 11 - 01))
    );

    // Dispatching the menu's action writes one task and touches nothing else.
    input.update_in(visual, |i, window, cx| i.focus(window, cx));
    reader.dispatch_editor_request(visual);
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    let submit = visual
        .debug_bounds("remind-confirm-submit")
        .expect("confirm dialog submit button");
    visual.simulate_mouse_move(submit.center(), None, Modifiers::default());
    visual.simulate_click(submit.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join(NOTE)).unwrap(),
        "- [ ] Winter time starts 2026-11-01 in Israel. [[start.md]] 📅 2026-11-01\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        note
    );
    assert!(!reader.source_is_dirty(visual));

    // Without a date selection the same action does nothing.
    std::fs::remove_file(root.join(NOTE)).unwrap();
    input.update(visual, |i, cx| i.set_selected_range(0..6, cx));
    reader.dispatch_editor_request(visual);
    visual.run_until_parked();
    assert!(!root.join(NOTE).exists());
}
