use ::core::prelude::v1::test;
use gpui::{
    point, px, Bounds, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext,
};
use okilum_shell::reader_reminder_fixture::{
    arm_editor_request, date_at, date_at_caret, date_label, load_reminder_note_setting,
    menu_builds, take_editor_action, EditorReminderAction, Harness, Hooks, ReminderReader,
    MAX_DATE_BYTES, NOTE,
};
use std::path::Path;
use std::time::Duration;

const SOURCE: &str = "# Winter\r\n\r\n1 November 2027\r\n";
const LINE: &str = "- [ ] 1 November 2027 [[Source.md#Winter]] 📅 2027-11-01\n";
const DASHBOARD: &str =
    "---\nview: tasks\n---\n## Reminders\n```tasks\nnot done\nsort by path\n```\n";
fn date() -> time::Date {
    time::macros::date!(2027 - 11 - 01)
}

fn mount<'a>(
    cx: &'a mut TestAppContext,
    temp: &tempfile::TempDir,
) -> (ReminderReader, &'a mut VisualTestContext) {
    ReminderReader::mount(cx, temp, SOURCE, DASHBOARD)
}
async fn ready(reader: &ReminderReader, visual: &mut VisualTestContext) {
    reader.ready(visual).await;
}
fn select_date(reader: &ReminderReader, visual: &mut VisualTestContext) -> Point<Pixels> {
    visual.run_until_parked();
    let origin = reader.paragraph_origin(visual, 1);
    let start = origin + point(px(2.), px(10.));
    let end = origin + point(px(400.), px(10.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        reader.selected_text(visual).trim(),
        "1 November 2027",
        "painted date drag positive control"
    );
    origin + point(px(20.), px(10.))
}
fn open_menu(reader: &ReminderReader, visual: &mut VisualTestContext) {
    let at = select_date(reader, visual);
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_some(),
        "real selection context menu offers the resolved reminder"
    );
    assert_eq!(reader.reminder_for_selection(visual).unwrap().1, date());
    assert_eq!(date_label(date()), "Mon, 1 Nov 2027");
}
fn confirm_dialog_if_open(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    if let Some(submit) = visual.debug_bounds("remind-confirm-submit") {
        visual.simulate_mouse_move(submit.center(), None, Modifiers::default());
        visual.simulate_click(submit.center(), Modifiers::default());
        visual.run_until_parked();
    }
}
fn click_item(visual: &mut VisualTestContext) {
    let bounds = visual.debug_bounds("remind-me-item").unwrap();
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_none(),
        "the actual menu dismisses after its action"
    );
    confirm_dialog_if_open(visual);
}
async fn added(
    reader: &ReminderReader,
    visual: &mut VisualTestContext,
    root: &Path,
    note: &str,
    count: usize,
    tasks: usize,
) {
    visual.update(|_, cx| {
        assert_eq!(
            cx.global::<Harness>().attempts.last(),
            Some(&true),
            "actual menu/action reached the writer with current retained source authority"
        );
    });
    reader.wait_added(visual, root, note, count, tasks).await;
}
fn click_undo(visual: &mut VisualTestContext) {
    std::thread::sleep(Duration::from_millis(450));
    visual.update(|window, _| window.refresh());
    visual.executor().advance_clock(Duration::from_millis(400));
    visual.run_until_parked();
    let undo = visual
        .debug_bounds("undo-reminder")
        .expect("current actual reminder receipt Undo");
    visual.update(|window, _| {
        assert!(Bounds::new(point(px(0.), px(0.)), window.viewport_size()).contains(&undo.center()))
    });
    visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
async fn reminder_724_read_menu_create_append_undo_updates_tasks_and_preserves_source(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;
    // A non-date selection offers nothing; the same mounted menu below is its positive control.
    reader.select_all_content(visual);
    visual.run_until_parked();
    let at = reader.paragraph_origin(visual, 1) + point(px(20.), px(10.));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("remind-me-item").is_none());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    open_menu(&reader, visual);
    click_item(visual);
    added(&reader, visual, &root, NOTE, 1, 1).await;
    assert_eq!(std::fs::read_to_string(root.join(NOTE)).unwrap(), LINE);
    click_undo(visual);
    reader.wait_undone(visual, &[true], Some((NOTE, 0))).await;
    assert_eq!(
        std::fs::read_to_string(root.join(NOTE)).unwrap(),
        "",
        "exclusive-create Undo keeps the safe empty note"
    );
    let prelude = "\u{feff}# Existing reminders שלום\r\n";
    let crlf_line = LINE.replace('\n', "\r\n");
    std::fs::write(root.join(NOTE), prelude).unwrap();
    for count in [2, 3] {
        open_menu(&reader, visual);
        click_item(visual);
        added(&reader, visual, &root, NOTE, count, count - 1).await;
    }
    assert_eq!(
        std::fs::read_to_string(root.join(NOTE)).unwrap(),
        format!("{prelude}\r\n{crlf_line}\r\n{crlf_line}")
    );
    click_undo(visual);
    reader
        .wait_undone(visual, &[true, true], Some((NOTE, 1)))
        .await;
    assert_eq!(
        std::fs::read_to_string(root.join(NOTE)).unwrap(),
        format!("{prelude}\r\n{crlf_line}")
    );
    reader.open_note_and_wait(visual, "Dashboard.md").await;
    visual.run_until_parked();
    assert!(visual.debug_bounds("native-tasks-dashboard").is_some());
    assert!(
        visual.debug_bounds("task-text-5-0").is_some(),
        "real dashboard paints the reminder row"
    );
    assert_eq!(reader.note_task_due(visual, NOTE, 0), Some(date()));
    assert_eq!(
        std::fs::read_to_string(root.join("Source.md")).unwrap(),
        SOURCE
    );
}

fn editor_action(reader: &ReminderReader, visual: &mut VisualTestContext) -> EditorReminderAction {
    arm_editor_request();
    let input = reader.editor_input(visual);
    visual.run_until_parked();
    let at = input.read_with(visual, |state, _| {
        assert_eq!(
            state.selected_text().to_string(),
            "1 November 2027",
            "actual editor selection before right-click"
        );
        state
            .range_to_bounds(&state.selected_range())
            .expect("selected date has painted editor geometry")
            .center()
    });
    let (mirrored_date, has_request) = reader.editor_menu_facts_state(visual);
    assert_eq!(
        mirrored_date,
        Some(date()),
        "the observer mirrored the actual selected date"
    );
    assert!(
        has_request,
        "captured request exists before menu construction"
    );
    let before = menu_builds();
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        menu_builds(),
        before + 1,
        "actual editor context builder ran"
    );
    let action = take_editor_action()
        .expect("actual menu retained the date request outside the input update");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    input.update_in(visual, |state, window, cx| state.focus(window, cx));
    action
}

#[gpui::test]
async fn reminder_724_editor_menu_captures_original_selection_and_unsaved_source(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;
    reader.toggle_source(visual);
    visual.run_until_parked();
    let input = reader.editor_input(visual);
    let unsaved = "# Unsaved heading\r\n\r\nMeet 1 November 2027 in Jerusalem.\r\n";
    input.update_in(visual, |state, window, cx| {
        state.focus(window, cx);
        state.set_selected_range(0..SOURCE.len(), cx);
    });
    visual.simulate_input(unsaved);
    visual.run_until_parked();
    let authored_snapshot = input.read_with(visual, |state, _| state.value().to_string());
    input.update(visual, |state, cx| {
        let at = state.value().find("1 November 2027").unwrap();
        state.set_selected_range(at..at + "1 November 2027".len(), cx);
    });
    visual.run_until_parked();
    let action = editor_action(&reader, visual);
    action.dispatch(visual);
    confirm_dialog_if_open(visual);
    added(&reader, visual, &root, NOTE, 1, 1).await;
    assert_eq!(
        std::fs::read_to_string(root.join(NOTE)).unwrap(),
        "- [ ] Meet 1 November 2027 in Jerusalem. [[Source.md#Unsaved heading]] 📅 2027-11-01\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Source.md")).unwrap(),
        SOURCE,
        "reminder never saves the dirty source editor"
    );
    input.read_with(visual, |state, _| {
        assert_eq!(state.value().as_str(), authored_snapshot)
    });
    assert!(reader.source_is_dirty(visual));
}

#[gpui::test]
async fn reminder_724_stale_reader_and_editor_menu_refuse_without_retarget(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;
    open_menu(&reader, visual);
    reader.bump_navigation_generation(visual);
    click_item(visual);
    assert!(!root.join(NOTE).exists());
    assert!(visual.debug_bounds("reader-error-toast").is_some());
    open_menu(&reader, visual);
    click_item(visual);
    added(&reader, visual, &root, NOTE, 1, 1).await;
    reader.toggle_source(visual);
    visual.run_until_parked();
    let input = reader.editor_input(visual);
    let at = input.read_with(visual, |state, _| {
        state.value().find("1 November 2027").unwrap()
    });
    input.update(visual, |state, cx| {
        state.set_selected_range(at..at + "1 November 2027".len(), cx)
    });
    visual.run_until_parked();
    let stale = editor_action(&reader, visual);
    input.update(visual, |state, cx| state.set_selected_range(0..1, cx));
    visual.run_until_parked();
    stale.dispatch(visual);
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join(NOTE)).unwrap(),
        LINE,
        "old label never retargets a new editor selection"
    );
    input.update(visual, |state, cx| {
        state.set_selected_range(at..at + "1 November 2027".len(), cx)
    });
    visual.run_until_parked();
    let fresh = editor_action(&reader, visual);
    fresh.dispatch(visual);
    confirm_dialog_if_open(visual);
    added(&reader, visual, &root, NOTE, 2, 2).await;
    assert_eq!(
        std::fs::read_to_string(root.join("Source.md")).unwrap(),
        SOURCE
    );
}

#[gpui::test]
async fn reminder_724_held_worker_and_completion_refuse_rebound_owner(cx: &mut TestAppContext) {
    for phase in ["before", "after"] {
        let temp = tempfile::tempdir().unwrap();
        let (reader, visual) = mount(cx, &temp);
        let root = temp.path().join("vault");
        ready(&reader, visual).await;
        let (release, held) = async_channel::bounded(1);
        let (entered, boundary) = async_channel::bounded(1);
        visual.update(|_, cx| {
            cx.global_mut::<Harness>().queued.insert(
                root.clone(),
                Hooks {
                    before: (phase == "before").then_some(held.clone()),
                    after: (phase == "after").then_some(held),
                    entered: Some(entered),
                },
            );
        });
        open_menu(&reader, visual);
        click_item(visual);
        visual.update(|_, cx| {
            assert_eq!(
                cx.global::<Harness>().attempts.last(),
                Some(&true),
                "held-boundary action must have reached the current request"
            )
        });
        match futures::future::select(
            Box::pin(boundary.recv()),
            Box::pin(visual.executor().timer(Duration::from_secs(3))),
        )
        .await
        {
            futures::future::Either::Left((result, _)) => {
                result.expect("owned worker entered the held boundary")
            }
            futures::future::Either::Right(_) => panic!(
                "real {phase}-write boundary was not reached; refusing an unbounded fixture wait"
            ),
        }
        if phase == "after" {
            assert_eq!(std::fs::read_to_string(root.join(NOTE)).unwrap(), LINE);
        } else {
            assert!(!root.join(NOTE).exists());
        }
        reader.rebind_vault_root(visual, temp.path().join("replacement"));
        visual.run_until_parked();
        release.try_send(()).unwrap();
        reader.wait_completed(visual, &root, 1).await;
        visual.update(|_, cx| assert!(!cx.global::<Harness>().completed[&root][0].1));
        assert!(
            visual.debug_bounds("undo-reminder").is_none(),
            "stale completion publishes no receipt in the new owner"
        );
        reader.rebind_vault_root(visual, root.clone());
        visual.run_until_parked();
        open_menu(&reader, visual);
        click_item(visual);
        added(
            &reader,
            visual,
            &root,
            NOTE,
            2,
            if phase == "after" { 2 } else { 1 },
        )
        .await;
        visual.update(|_, cx| assert_eq!(cx.global::<Harness>().completed[&root][1], (true, true)));
        assert_eq!(
            std::fs::read_to_string(root.join("Source.md")).unwrap(),
            SOURCE
        );
    }
}

#[gpui::test]
async fn reminder_724_readonly_missing_vault_and_storage_errors_keep_source(
    cx: &mut TestAppContext,
) {
    use std::os::unix::fs::PermissionsExt;
    for problem in ["readonly", "missing vault", "no storage"] {
        let temp = tempfile::tempdir().unwrap();
        let (reader, visual) = mount(cx, &temp);
        let root = temp.path().join("vault");
        ready(&reader, visual).await;
        let note = root.join(NOTE);
        let moved = temp.path().join("moved-vault");
        match problem {
            "readonly" => {
                std::fs::write(&note, "Existing prose\n").unwrap();
                std::fs::set_permissions(&note, std::fs::Permissions::from_mode(0o444)).unwrap();
            }
            "no storage" => reader.set_session_directory(visual, None),
            _ => {}
        }
        open_menu(&reader, visual);
        if problem == "missing vault" {
            std::fs::rename(&root, &moved).unwrap();
        }
        click_item(visual);
        if problem != "no storage" {
            reader.wait_completed(visual, &root, 1).await;
        }
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-error-toast").is_some(),
            "{problem} refusal is visible"
        );
        assert!(visual.debug_bounds("undo-reminder").is_none());
        match problem {
            "readonly" => {
                assert_eq!(std::fs::read_to_string(&note).unwrap(), "Existing prose\n");
                std::fs::set_permissions(&note, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            "missing vault" => {
                assert!(!root.exists());
                assert!(!moved.join(NOTE).exists());
                std::fs::rename(&moved, &root).unwrap();
            }
            _ => {
                assert!(!note.exists());
                reader.set_session_directory(visual, Some(temp.path().join("state")));
            }
        }
        open_menu(&reader, visual);
        click_item(visual);
        added(
            &reader,
            visual,
            &root,
            NOTE,
            if problem == "no storage" { 1 } else { 2 },
            1,
        )
        .await;
        assert_eq!(
            std::fs::read_to_string(root.join("Source.md")).unwrap(),
            SOURCE
        );
    }
}

#[gpui::test]
async fn reminder_724_configured_path_and_revision_checked_undo_preserve_recovery(
    cx: &mut TestAppContext,
) {
    for interference in ["dirty draft", "external revision"] {
        let temp = tempfile::tempdir().unwrap();
        let (reader, visual) = mount(cx, &temp);
        let root = temp.path().join("vault");
        ready(&reader, visual).await;
        std::fs::create_dir(root.join("Inbox")).unwrap();
        reader.set_reminder_note_prefs(visual, "Inbox/Reminders.md");
        open_menu(&reader, visual);
        click_item(visual);
        added(&reader, visual, &root, "Inbox/Reminders.md", 1, 1).await;
        assert!(!root.join(NOTE).exists());
        assert_eq!(
            load_reminder_note_setting(&temp.path().join("state"), &root),
            "Inbox/Reminders.md",
            "existing Settings persistence selects the central note"
        );
        let note = root.join("Inbox/Reminders.md");
        let drafts = temp.path().join("state/editor-drafts");
        let changed = format!("{LINE}Retained text\n");
        if interference == "dirty draft" {
            let mut editor = okilum_core::file_editor::FileEditor::open(&note, &drafts).unwrap();
            editor.set_text(changed.clone()).unwrap();
            drop(editor);
        } else {
            std::fs::write(&note, &changed).unwrap();
        }
        click_undo(visual);
        reader.wait_undone(visual, &[false], None).await;
        assert!(visual.debug_bounds("reader-error-toast").is_some());
        if interference == "dirty draft" {
            assert_eq!(std::fs::read_to_string(&note).unwrap(), LINE);
            let editor = okilum_core::file_editor::FileEditor::open(&note, &drafts).unwrap();
            assert!(editor.dirty());
            assert_eq!(editor.text(), changed);
        } else {
            assert_eq!(std::fs::read_to_string(&note).unwrap(), changed);
        }
        assert_eq!(
            std::fs::read_to_string(root.join("Source.md")).unwrap(),
            SOURCE
        );
    }
}

#[test]
fn cursor_date_uses_hit_span_and_preserves_explicit_years() {
    let now = time::macros::date!(2026 - 11 - 02);
    for (spelling, expected) in [
        ("1 November", time::macros::date!(2027 - 11 - 01)),
        ("November 1, 2025", time::macros::date!(2025 - 11 - 01)),
        ("1 ноября", time::macros::date!(2027 - 11 - 01)),
        ("1 בנובמבר", time::macros::date!(2027 - 11 - 01)),
        ("01.11", time::macros::date!(2027 - 11 - 01)),
        ("2027-11-01", date()),
        ("01.11.2027", date()),
    ] {
        let text = format!("Before ({spelling}). After 2028-01-03.");
        let start = text.find(spelling).unwrap();
        for (at, ch) in spelling
            .char_indices()
            .filter(|(_, ch)| ch.is_alphanumeric())
        {
            let (span, resolved) =
                date_at(&text, start + at, now).unwrap_or_else(|| panic!("hit {ch} in {spelling}"));
            assert_eq!(&text[span], spelling);
            assert_eq!(resolved, expected);
        }
        assert!(date_at(&text, 0, now).is_none(), "no nearby-date guess");
        assert!(date_at(&text, text.len(), now).is_none());
    }
    for invalid in [
        "31 February",
        "1 November 20277",
        "1 November 0000",
        "2027-02-30",
    ] {
        assert!(date_at(invalid, 0, now).is_none(), "{invalid}");
    }
    assert!(date_at("1\nNovember", 0, now).is_none());
    assert!(date_at("נובמבר", 1, now).is_none(), "UTF-8 interior");
}

#[test]
fn caret_date_reads_a_bounded_rope_window() {
    use gpui_component::input::projection::SourceText;
    let now = time::macros::date!(2026 - 11 - 02);
    let far = "x".repeat(10 * MAX_DATE_BYTES);
    let source = format!("{far}\nПеревести часы 1 ноября 2027 года.\n{far}");
    let text = SourceText::from(source.clone());
    let caret = source.find("ноября").unwrap() + "но".len();
    assert_eq!(
        date_at_caret(&text, caret, now),
        Some(("1 ноября 2027".to_owned(), date()))
    );
    // Not a date under the caret: no nearby-date guess.
    let caret = source.find("часы").unwrap();
    assert_eq!(date_at_caret(&text, caret, now), None);
    // A caret inside a UTF-8 character is not a press offset.
    assert_eq!(date_at_caret(&text, caret + 1, now), None);
    // The window edge never clips a long numeric token into a day.
    let source = format!("{}1 November", "0".repeat(4 * MAX_DATE_BYTES));
    let text = SourceText::from(source.clone());
    let caret = source.find("November").unwrap();
    assert_eq!(date_at_caret(&text, caret, now), None);
    let source = format!("{}1 November", "x ".repeat(4 * MAX_DATE_BYTES));
    let text = SourceText::from(source.clone());
    let caret = source.find("November").unwrap();
    assert_eq!(
        date_at_caret(&text, caret, now),
        Some(("1 November".to_owned(), date()))
    );
}

#[gpui::test]
async fn reminder_724_editor_cursor_right_press_retains_revision_and_writes_once(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;
    reader.toggle_source(visual);
    visual.run_until_parked();
    let input = reader.editor_input(visual);
    let at = input.read_with(visual, |state, _| {
        let start = state.value().find("November").unwrap();
        state.range_to_bounds(&(start..start + 1)).unwrap().center()
    });
    input.update(visual, |state, cx| state.set_selected_range(0..0, cx));
    visual.run_until_parked();
    arm_editor_request();
    let before = menu_builds();
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(menu_builds(), before + 1, "real menu positive control");
    input.read_with(visual, |state, _| {
        assert!(state.selected_range().is_empty());
        assert!(state.cursor() > 0, "right press moved the actual caret");
    });
    let action = take_editor_action().expect("date under actual press offered");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    input.update_in(visual, |state, window, cx| state.focus(window, cx));
    action.dispatch(visual);
    confirm_dialog_if_open(visual);
    added(&reader, visual, &root, NOTE, 1, 1).await;
    assert_eq!(std::fs::read_to_string(root.join(NOTE)).unwrap(), LINE);
    assert_eq!(
        std::fs::read_to_string(root.join("Source.md")).unwrap(),
        SOURCE
    );
    // A retained empty-selection request may not retarget after source changes.
    visual.simulate_input("changed");
    visual.run_until_parked();
    action.dispatch(visual);
    visual.run_until_parked();
    assert_eq!(std::fs::read_to_string(root.join(NOTE)).unwrap(), LINE);
    visual.update(|_, cx| assert_eq!(cx.global::<Harness>().attempts.last(), Some(&false)));
}

#[gpui::test]
async fn reminder_724_read_cursor_without_selection_appends_configured_note_and_undoes(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;
    let destination = "Calendar.md";
    let before = "\u{feff}# Existing\r\n";
    std::fs::write(root.join(destination), before).unwrap();
    reader.set_reminder_note_only(visual, destination);
    let heading = reader.paragraph_origin(visual, 0) + point(px(10.), px(10.));
    visual.simulate_mouse_down(heading, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(heading, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_none(),
        "non-date under actual pointer"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(reader.selected_text(visual).is_empty());
    let at = reader.paragraph_origin(visual, 1) + point(px(30.), px(10.));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_some(),
        "actual hit without selection offers date"
    );
    assert!(reader.selected_text(visual).is_empty());
    click_item(visual);
    added(&reader, visual, &root, destination, 1, 1).await;
    assert_eq!(
        std::fs::read_to_string(root.join(destination)).unwrap(),
        format!("{before}\r\n{}", LINE.replace('\n', "\r\n"))
    );
    assert!(!root.join(NOTE).exists(), "uses configured destination");
    click_undo(visual);
    reader.wait_undone(visual, &[true], None).await;
    assert_eq!(
        std::fs::read_to_string(root.join(destination)).unwrap(),
        before
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Source.md")).unwrap(),
        SOURCE
    );
}

#[test]
fn cursor_date_refuses_overlapping_dates_and_window_truncated_tokens() {
    let now = time::macros::date!(2026 - 11 - 02);
    let ambiguous = "November 1 December";
    assert!(date_at(ambiguous, ambiguous.find('1').unwrap(), now).is_none());
    // Each independent date is a positive control for that refusal.
    assert_eq!(
        date_at("November 1", 9, now).unwrap().1,
        time::macros::date!(2027 - 11 - 01)
    );
    assert_eq!(
        date_at("1 December", 0, now).unwrap().1,
        time::macros::date!(2026 - 12 - 01)
    );

    let text = format!(
        "1 November {}2027bad",
        " ".repeat(MAX_DATE_BYTES - "1 November ".len() - 4)
    );
    assert_eq!(
        &text[..MAX_DATE_BYTES],
        format!(
            "1 November {}2027",
            " ".repeat(MAX_DATE_BYTES - "1 November ".len() - 4)
        )
    );
    assert!(
        date_at(&text, 0, now).is_none(),
        "bounded window cannot clip a malformed year to 2027"
    );
    let text = format!("{}1 November", "0".repeat(MAX_DATE_BYTES));
    let at = text.find("November").unwrap();
    assert!(
        date_at(&text, at, now).is_none(),
        "bounded window cannot clip a long numeric token to day 1"
    );
}

#[gpui::test]
async fn reminder_724_read_cursor_rejects_changed_displayed_revision(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;
    let at = reader.paragraph_origin(visual, 1) + point(px(30.), px(10.));
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_some(),
        "actual cursor menu positive control"
    );
    assert!(reader.selected_text(visual).is_empty());
    reader.replace_displayed_content(visual, "# Replacement\n\n1 December 2028\n");
    visual.run_until_parked();
    click_item(visual);
    visual.update(|_, cx| assert_eq!(cx.global::<Harness>().attempts.last(), Some(&false)));
    assert!(
        !root.join(NOTE).exists(),
        "old cursor packet may not retarget a new displayed date"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Source.md")).unwrap(),
        SOURCE
    );
}

#[gpui::test]
async fn reminder_724_confirm_dialog_escape_cancels_and_enter_confirms(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;

    // Open menu -> click item -> dialog opens -> Escape cancels without writing.
    open_menu(&reader, visual);
    let bounds = visual.debug_bounds("remind-me-item").unwrap();
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-confirm-dialog").is_some(),
        "clicking Remind me opens the lightweight confirmation dialog"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-confirm-dialog").is_none(),
        "Escape closes the confirmation dialog"
    );
    assert!(
        !root.join(NOTE).exists(),
        "cancelling the confirmation dialog writes nothing"
    );

    // Reopen -> press Enter -> confirms and writes the Tasks reminder line.
    open_menu(&reader, visual);
    let bounds = visual.debug_bounds("remind-me-item").unwrap();
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("remind-confirm-dialog").is_some());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-confirm-dialog").is_none(),
        "Enter closes the confirmation dialog"
    );
    added(&reader, visual, &root, NOTE, 1, 1).await;
    assert_eq!(std::fs::read_to_string(root.join(NOTE)).unwrap(), LINE);
}

#[gpui::test]
async fn reminder_724_read_only_archive_hides_menu_and_refuses_direct_apply(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mount(cx, &temp);
    let root = temp.path().join("vault");
    ready(&reader, visual).await;

    reader.set_archive_state(visual);
    visual.run_until_parked();

    let at = select_date(&reader, visual);
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("remind-me-item").is_none(),
        "read-only archive vault hides the Remind me context menu item"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    reader.add_reminder(visual, "1 November 2027", date());
    visual.run_until_parked();
    assert!(
        !root.join(NOTE).exists(),
        "read-only archive vault refuses direct reminder writes"
    );
    assert!(visual.debug_bounds("reader-error-toast").is_some());
}
