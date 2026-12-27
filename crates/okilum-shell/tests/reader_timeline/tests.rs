use ::core::prelude::v1::test;
use gpui::*;
#[cfg(unix)]
use gpui_component::WindowExt;
use okilum_core::source_history;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use okilum_shell_platform::reader_toast;
use std::time::Duration;

#[cfg(unix)]
#[gpui::test]
fn timeline_preview_keyboard_restore_and_stale_guard(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let directory = std::env::temp_dir().join(format!("okilum-timeline-{}", uuid::Uuid::new_v4()));
    let root = directory.join("notes");
    std::fs::create_dir_all(&root).unwrap();
    let old = "# Previous Привет\r\n\r\nExact bytes e\u{301}\r\n";
    let middle = "# Middle\n";
    let current = "# Current\n";
    std::fs::write(root.join("note.md"), old).unwrap();
    std::fs::write(root.join("other.md"), "# Other").unwrap();
    {
        let mut editor = okilum_core::file_editor::FileEditor::open(
            &root.join("note.md"),
            &directory.join("state/editor-drafts"),
        )
        .unwrap();
        editor.set_text(middle.into()).unwrap();
        editor.save().unwrap();
        editor.set_text(current.into()).unwrap();
        editor.save().unwrap();
    }
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("note.md")),
            index_dir: Some(directory.join("index")),
            session_directory: Some(directory.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        assert_eq!(r.view().current_rel(), "note.md");
        r.source_history(false);
        assert!(!r.has_active_dialog());
    });
    visual.run_until_parked();
    let index = reader.read_with(visual, |r, _| {
        let t = r.timeline().unwrap();
        assert!(!t.loading);
        assert!(t.versions.len() >= 2);
        t.versions.iter().position(|v| v.text == old).unwrap()
    });
    reader.update_visual(visual, |r| r.select_timeline_version(index));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        let t = r.timeline().unwrap();
        assert!(!t.loading);
        assert!(t.content.is_some());
        assert_eq!(t.source.as_deref().unwrap(), old);
        assert!(r.note_source().contains("Current"));
        assert!(!r.editing());
    });
    visual.update(|w, cx| w.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-save").is_none());
    let preview = visual.debug_bounds("history-preview").unwrap();
    let live_offset = reader.read_with(visual, |r, _| r.scroll_offset());
    visual.simulate_event(ScrollEvent {
        position: point(preview.center().x, preview.top() + px(160.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
        ..Default::default()
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        let offset = r.scroll_offset();
        assert_eq!(
            (offset.item_ix, offset.offset_in_item),
            (live_offset.item_ix, live_offset.offset_in_item)
        );
    });
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(
            r.timeline().unwrap().selected,
            Some(index.saturating_sub(1))
        )
    });
    visual.simulate_keystrokes("escape");
    reader.read_with(visual, |r, _| {
        assert!(r.timeline().unwrap().selected.is_none())
    });
    reader.update_visual(visual, |r| r.select_timeline_version(index));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.show_timeline_changes();
        assert!(r.timeline().unwrap().changes);
        r.toggle_timeline_source();
        r.toggle_timeline_source();
        assert_eq!(r.timeline().unwrap().source.as_deref().unwrap(), old);
        std::fs::write(root.join("note.md"), "external").unwrap();
        r.restore_timeline();
        assert!(r
            .timeline()
            .unwrap()
            .message
            .as_ref()
            .unwrap()
            .contains("Cannot restore"));
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            "external"
        );
    });
    visual.run_until_parked();
    visual.update(|w, cx| assert_eq!(w.notifications(cx).len(), 1));
    visual.update(|w, cx| {
        reader_toast::dismiss(w, cx);
    });
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.timeline().unwrap().message.is_none())
    });
    // Retrying the identical failure must show it again after dismissal.
    reader.update_visual(visual, |r| r.restore_timeline());
    visual.run_until_parked();
    visual.update(|w, cx| assert_eq!(w.notifications(cx).len(), 1));
    reader.update_visual(visual, |r| {
        std::fs::write(root.join("note.md"), current).unwrap();
        r.restore_timeline();
        assert!(!r.has_timeline());
        assert!(!r.has_active_dialog());
    });
    visual.run_until_parked();
    assert_eq!(std::fs::read(root.join("note.md")).unwrap(), old.as_bytes());
    assert!(
        source_history::list(&directory.join("state/editor-drafts"), &root)
            .unwrap()
            .versions
            .iter()
            .any(|v| v.text == current)
    );
    // Exercise the actual eight-second Undo action, not a direct restore call.
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let undo = visual
        .debug_bounds("history-undo")
        .expect("Restore must offer Undo");
    std::fs::write(root.join("note.md"), "external after restore").unwrap();
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        "external after restore"
    );
    // The actionable error is the front toast. Dismiss it before retrying
    // the still-available Undo against the exact reviewed bytes.
    reader.read_with(visual, |r, _| {
        assert!(r.notice().as_ref().unwrap().contains("Cannot undo restore"))
    });
    visual.simulate_keystrokes("escape");
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.notice().is_none()));
    std::fs::write(root.join("note.md"), old).unwrap();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let undo = visual.debug_bounds("history-undo").unwrap();
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        current
    );
    // A dirty live editor stays intact while historical content is shown.
    reader.update_visual(visual, |r| r.toggle_source());
    visual.run_until_parked();
    visual.simulate_input("dirty ");
    reader.update_visual(visual, |r| r.open_timeline());
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        let index = r
            .timeline()
            .unwrap()
            .versions
            .iter()
            .position(|v| v.text == old)
            .unwrap();
        r.select_timeline_version(index);
    });
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-save").is_none());
    reader.update_visual(visual, |r| r.request_source_save());
    visual.executor().advance_clock(Duration::from_millis(2500));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            current
        );
        r.restore_timeline();
        assert!(r
            .timeline()
            .unwrap()
            .message
            .as_ref()
            .unwrap()
            .contains("Cannot restore"));
        r.back_from_timeline();
    });
    // Its autosave timer ran while the old version was on screen (#4430).
    visual.executor().advance_clock(Duration::from_millis(1200));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        assert!(std::fs::read_to_string(root.join("note.md"))
            .unwrap()
            .contains("dirty "));
        r.toggle_source();
    });
    visual.run_until_parked();
    std::fs::remove_file(root.join("note.md")).unwrap();
    reader.update_visual(visual, |r| r.open_timeline());
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        let t = r.timeline().unwrap();
        assert!(!t.versions.is_empty());
        assert!(t.current.is_none());
        r.select_timeline_version(0);
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.show_timeline_changes();
        let t = r.timeline().unwrap();
        assert!(t.content.is_some());
        assert!(t.current.is_none());
        assert!(!t.changes);
    });
    reader.update_visual(visual, |r| {
        r.open_timeline();
        r.show_empty_vault();
        assert!(r.has_active_dialog());
        assert_eq!(r.view().current_rel(), "note.md");
        assert!(r.timeline().is_some());
    });
    visual.run_until_parked();
    // #2375 protects the displayed version after external deletion, even
    // when closing from history. Explicitly decline saving before leaving.
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let dont_save = visual
        .debug_bounds("deleted-note-dont-save")
        .expect("deleted displayed note requires a leave decision");
    visual.simulate_click(dont_save.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.current_rel().is_empty());
        assert!(r.timeline().is_none());
    });
    assert!(
        !root.join("note.md").exists(),
        "Don't Save never restores it"
    );
    std::fs::remove_dir_all(directory).unwrap();
}
#[cfg(unix)]
#[gpui::test]
fn issue2045_sync_history_uses_native_restore_and_deleted_recovery(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("notes");
    std::fs::create_dir_all(root.join(".stversions")).unwrap();
    let root = root.canonicalize().unwrap();
    let old = b"\xef\xbb\xbf# Sync preimage\r\n";
    std::fs::write(root.join("note.md"), b"# Current").unwrap();
    std::fs::write(root.join(".stversions/note~20261102-120000.md"), old).unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("note.md")),
            index_dir: Some(directory.path().join("index")),
            session_directory: Some(directory.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_visual(visual, |r| r.source_history(false));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        let t = r.timeline().unwrap();
        assert_eq!(
            t.versions.len(),
            1,
            "Sync archive must enter ordinary Note history"
        );
        assert_eq!(t.versions[0].bytes(), old);
        r.select_timeline_version(0);
    });
    visual.run_until_parked();
    std::fs::write(root.join("note.md"), b"newer local edit").unwrap();
    reader.update_visual(visual, |r| {
        r.restore_timeline();
        assert!(r
            .timeline()
            .unwrap()
            .message
            .as_ref()
            .unwrap()
            .contains("changed"));
        r.select_timeline_version(0);
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| r.restore_timeline());
    assert_eq!(std::fs::read(root.join("note.md")).unwrap(), old);
    visual.run_until_parked();
    std::fs::remove_file(root.join("note.md")).unwrap();
    reader.update_visual(visual, |r| r.source_history(false));
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        let index = r
            .timeline()
            .unwrap()
            .versions
            .iter()
            .position(|v| v.bytes() == old)
            .unwrap();
        r.select_timeline_version(index);
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| r.restore_timeline());
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let button = visual
        .debug_bounds("recover-source-original")
        .expect("deleted note Restore action");
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let confirm = visual
        .debug_bounds("confirm-action")
        .expect("Restore asks before creating the note (#2568)");
    // A file appearing after the confirmation opened is never overwritten.
    std::fs::write(root.join("note.md"), b"racing local creation").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        std::fs::read(root.join("note.md")).unwrap(),
        b"racing local creation"
    );
    std::fs::remove_file(root.join("note.md")).unwrap();
    reader.update_visual(visual, |r| {
        let listing = source_history::sync::list(&root, None).unwrap();
        r.preview_source_version(listing.versions[0].clone(), root.clone());
    });
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let button = visual.debug_bounds("recover-source-original").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let confirm = visual.debug_bounds("confirm-action").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(std::fs::read(root.join("note.md")).unwrap(), old);
    assert_eq!(
        std::fs::read(root.join(".stversions/note~20261102-120000.md")).unwrap(),
        old
    );
}
/// #2568: a Sync archive under an old path may belong to a note renamed on
/// another computer. Its preview names that possibility and the exact
/// destination, Restore writes nothing until confirmed, and Cancel leaves
/// the vault untouched. A same-content note elsewhere changes nothing.
#[cfg(unix)]
#[gpui::test]
fn issue2568_restore_names_destination_and_waits_for_confirmation(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("notes");
    std::fs::create_dir_all(root.join(".stversions/Projects")).unwrap();
    std::fs::create_dir_all(root.join("Projects")).unwrap();
    let root = root.canonicalize().unwrap();
    let old = b"# Plan\nShared text\n";
    std::fs::write(
        root.join(".stversions/Projects/Plan~20261102-120000.md"),
        old,
    )
    .unwrap();
    // The renamed note and an independent note carry the same bytes.
    std::fs::write(root.join("Projects/Renamed.md"), old).unwrap();
    std::fs::write(root.join("Independent.md"), old).unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("Independent.md")),
            index_dir: Some(directory.path().join("index")),
            session_directory: Some(directory.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let listing = source_history::sync::list(&root, None).unwrap();
    assert_eq!(
        listing.versions.len(),
        1,
        "only the archived old path is recoverable"
    );
    let version = listing.versions[0].clone();
    let notice = source_history::restore_notice(&root, &version).unwrap();
    assert_eq!(notice.destination, "Projects/Plan.md");
    let text = notice.lines.join("\n");
    assert!(text.contains("renamed or moved") && text.contains("second, separate copy"));
    assert!(!text.contains("Renamed") && !text.contains("Independent"));
    reader.update_visual(visual, |r| {
        r.preview_source_version(version.clone(), root.clone())
    });
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("recover-restore-notice").is_some(),
        "the preview explains a possible rename before Restore"
    );
    let button = visual.debug_bounds("recover-source-original").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        !root.join("Projects/Plan.md").exists(),
        "Restore must not create the note before confirmation"
    );
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let cancel = visual
        .debug_bounds("cancel-confirm")
        .expect("Restore confirmation");
    visual.simulate_click(cancel.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        !root.join("Projects/Plan.md").exists(),
        "Cancel writes nothing"
    );
    // Cancel returns to the read-only preview with its notice.
    visual.update(|w, cx| w.draw(cx).clear(cx));
    assert!(visual.debug_bounds("recover-restore-notice").is_some());
    let button = visual.debug_bounds("recover-source-original").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
    let confirm = visual.debug_bounds("confirm-action").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(std::fs::read(root.join("Projects/Plan.md")).unwrap(), old);
    assert_eq!(
        std::fs::read(root.join("Projects/Renamed.md")).unwrap(),
        old
    );
    assert_eq!(std::fs::read(root.join("Independent.md")).unwrap(), old);
    assert_eq!(
        std::fs::read(root.join(".stversions/Projects/Plan~20261102-120000.md")).unwrap(),
        old,
        "the archive is retained"
    );
}
