use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::{notification::Notification, WindowExt};
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use okilum_shell_platform::reader_toast::{dismiss, error, push, transient, Notice};
use okilum_shell_text::prepared_links;
use std::time::Duration;

#[gpui::test]
fn local_file_links_missing_click_copies_path_without_navigation_or_reflow(
    cx: &mut TestAppContext,
) {
    use okilum_core::document_links::prepared::LinkStatus;
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("start.md"),
        "[Missing JSON](missing.json)\n\nStable paragraph",
    )
    .unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let url = reader.read_with(visual, |r, _| {
        let (url, state) = r
            .prepared_links()
            .iter()
            .find(|(_, s)| s.status == LinkStatus::MissingFile)
            .expect("background missing-file evidence");
        assert_eq!(state.reason, "File not found");
        let p = prepared_links::presentation(url, r.prepared_links());
        assert!(!p.inert && p.style.color.is_some() && p.style.underline.is_some());
        assert!(p
            .tooltip
            .as_deref()
            .unwrap()
            .starts_with("File not found\n"));
        url.clone()
    });
    let before = visual.debug_bounds("reader-document").unwrap();
    let handle_link = reader.update_visual(visual, |r| r.link_handler());
    visual.update(|window, cx| handle_link(&url, window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), "start.md");
        assert!(!r.file_menu_open() && !r.file_preview_open());
    });
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
    let copy = visual
        .debug_bounds("copy-missing-file-path")
        .expect("copy action positive control")
        .center();
    visual.simulate_click(copy, gpui::Modifiers::default());
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().unwrap(),
            root.canonicalize()
                .unwrap()
                .join("missing.json")
                .to_string_lossy()
        )
    });
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
}

/// #930: the «Restore unsaved edits» offer disappears as soon as the
/// note is being edited (startup restores the draft into the editor), and
/// a push deferred past that moment never shows up.
#[gpui::test]
fn recovery_offer_goes_away_when_editing_starts(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "# Stable document\nBody").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let restore_shown = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds("restore-unsaved-edits").is_some()
    };
    let offer = |visual: &mut VisualTestContext| {
        reader.update_visual(visual, |r| {
            r.start_recovery_check();
            r.set_recovery_dismissed(false);
            r.set_recovery_offer(true);
            r.notify();
        });
    };
    // Shown, then editing starts: the offer is removed at once, long
    // before its 4 s lifetime.
    offer(visual);
    visual.run_until_parked();
    assert!(
        restore_shown(visual),
        "positive control: the offer is shown"
    );
    reader.update_visual(visual, |r| r.toggle_source());
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.editing()));
    // Let the removed notice finish its exit transition; still far
    // below the offer's own 4 s lifetime.
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    assert!(!restore_shown(visual), "offer removed when editing starts");
    // Back to Reader with a fresh offer whose push is deferred, and
    // editing starts in the same update: it must never appear.
    reader.update_visual(visual, |r| r.toggle_source());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.set_recovery_offer(true);
        r.set_recovery_dismissed(false);
        r.sync_notice_toast();
        r.toggle_source();
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    assert!(
        !restore_shown(visual),
        "a deferred offer is dropped once editing"
    );
    // A → B → A before the deferred push: only the last one may show.
    reader.update_visual(visual, |r| r.toggle_source());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.set_recovery_offer(true);
        r.sync_notice_toast();
        r.set_recovery_offer(false);
        r.sync_notice_toast();
        r.set_recovery_offer(true);
        r.sync_notice_toast();
    });
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1, "one offer, tracked"));
    reader.read_with(visual, |r, _| assert!(r.recovery_toast()));
}

#[gpui::test]
fn notices_overlay_without_reflow_expire_independently_and_errors_require_dismissal(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "# Stable document\nBody").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let before = visual.debug_bounds("reader-document").unwrap();
    visual.update(|window, cx| {
        push(
            Notification::new().content(|_, _, _| {
                div()
                    .debug_selector(|| "toast-positive-control".into())
                    .child("Moved to Folder")
                    .into_any_element()
            }),
            Some(Duration::from_secs(4)),
            window,
            cx,
        )
    });
    visual.run_until_parked();
    let toast = visual
        .debug_bounds("toast-positive-control")
        .expect("real visible toast");
    visual.update(|window, _| assert!(toast.center().y > window.viewport_size().height / 2.));
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
    visual.executor().advance_clock(Duration::from_secs(3));
    visual.run_until_parked();
    assert!(visual.debug_bounds("toast-positive-control").is_some());
    visual.update(|window, cx| transient("Created Second.md", window, cx));
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert!(visual.debug_bounds("toast-positive-control").is_none());
    visual.update(|window, cx| {
        assert_eq!(
            window.notifications(cx).len(),
            1,
            "old timer leaves new toast alone"
        )
    });
    visual.executor().advance_clock(Duration::from_secs(3));
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    // Errors have eight seconds of reading time; hovering pauses expiry.
    visual.update(|window, cx| error("Could not create the note", window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    visual.executor().advance_clock(Duration::from_secs(7));
    visual.run_until_parked();
    let error_bounds = visual.debug_bounds("reader-error-toast").unwrap();
    visual.simulate_mouse_move(error_bounds.center(), None, gpui::Modifiers::default());
    visual.run_until_parked();
    // Let the stack sample its hover state before advancing the long interval.
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(20));
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    visual.simulate_mouse_move(point(px(10.), px(10.)), None, gpui::Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    // Unclean launch without a newer draft is silent; an actual recovery offer
    // appears in the same overlay without changing document geometry.
    reader.update_visual(visual, |r| {
        r.start_recovery_check();
        r.set_recovery_offer(false);
        r.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
    reader.update_visual(visual, |r| {
        r.set_recovery_offer(true);
        r.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    reader.update_visual(visual, |r| {
        r.set_recovery_offer(false);
        r.set_link_choices(vec![("start.md".into(), None)]);
        r.set_notice("Choose the matching note".into());
        r.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    reader.update_visual(visual, |r| {
        r.set_link_choices(Vec::new());
        r.notify();
    });
    reader.update_visual(visual, |r| {
        r.set_notice("Cannot move: destination exists".into());
        r.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
    visual.executor().advance_clock(Duration::from_secs(20));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.link_notice_ref().is_some()));
    reader.update_visual(visual, |r| r.focus_reader());
    visual.simulate_keystrokes("escape");
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.link_notice_ref().is_none()));
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    assert_eq!(visual.debug_bounds("reader-document").unwrap(), before);
}

#[gpui::test]
fn closing_a_notice_keeps_a_new_occurrence_of_the_same_message(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "# Stable document\nBody").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let message = "Cannot move: destination exists";

    // Positive control: an undisturbed dismissal clears the notice, so the
    // close callback demonstrably runs within the clock advanced below.
    reader.update_visual(visual, |r| {
        r.set_notice(message.into());
        r.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    visual.update(|window, cx| assert!(dismiss(window, cx)));
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.link_notice_ref().is_none()));
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));

    // Display A, start dismissing it, publish a new occurrence of A while
    // the old close transition is still running, then finish that transition.
    reader.update_visual(visual, |r| {
        r.set_notice(message.into());
        r.notify();
    });
    visual.run_until_parked();
    let first = reader.read_with(visual, |r, _| r.link_notice_ref().cloned().unwrap());
    visual.update(|window, cx| assert!(dismiss(window, cx)));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert_eq!(r.link_notice_ref(), Some(&first)));
    let second = Notice::from(message);
    assert_eq!(&*second, &*first, "same message text");
    assert_ne!(second, first, "distinct occurrence");
    reader.update_visual(visual, |r| {
        r.set_notice(second.clone());
        r.notify();
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.link_notice_ref(), Some(&second), "new occurrence remains")
    });
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));

    // The new occurrence still dismisses normally.
    visual.update(|window, cx| assert!(dismiss(window, cx)));
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.link_notice_ref().is_none()));
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
}

#[gpui::test]
fn link_click_notices_expire_and_persistent_notices_survive(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Stable document\nBody").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let save_error = "Cannot move: destination exists";
    reader.update_visual(visual, |r| {
        r.set_notice(save_error.into());
        r.notify();
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.set_link_click_notice("Folder not found. Target: Nope/");
        r.notify();
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.link_notice_ref().map(|n| n.as_ref()), Some(save_error));
    });
    visual.executor().advance_clock(Duration::from_secs(9));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.link_notice_ref().map(|n| n.as_ref()), Some(save_error));
    });
    reader.update_visual(visual, |r| {
        r.set_link_click_notice("Folder not found. Target: Nowhere/");
        r.notify();
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(4));
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.link_notice_ref().map(|n| n.as_ref()), Some(save_error));
    });
}

#[gpui::test]
fn link_click_notice_cleared_on_note_open_and_escape(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# One\n").unwrap();
    std::fs::write(root.join("other.md"), "# Two\n").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.set_link_click_notice("No document matches this link: missing");
        r.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    reader.update_visual(visual, |r| r.open_note("other.md"));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.link_click_notice_ref().is_none()));
    reader.update_visual(visual, |r| r.sync_notice_toast());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    reader.update_visual(visual, |r| {
        r.set_link_click_notice("No document matches this link: again");
        r.notify();
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| r.focus_reader());
    visual.simulate_keystrokes("escape");
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    visual.update(|window, cx| assert!(window.notifications(cx).is_empty()));
}
