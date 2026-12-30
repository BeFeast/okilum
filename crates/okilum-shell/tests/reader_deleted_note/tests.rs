//! Deleted-note detection, restore, reload and leave-confirmation regressions (#1986, #4086).
use ::core::prelude::v1::test;
use gpui::{App, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::WindowExt as _;
use okilum_shell::reader_deleted_note_fixture::{
    save_new_copy, DeletedNoteReader, Disk, MOVED_OR_DELETED_NOTICE,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const START: &str = "# Start\n\nonly copy of these words\n";

/// Real time for the OS watcher, test time for the Reader's timers,
/// until `done` holds or ~15 s are up.
fn settle(
    visual: &mut VisualTestContext,
    reader: &DeletedNoteReader,
    what: &str,
    done: impl Fn(&DeletedNoteReader, &App) -> bool,
) {
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(100));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        if visual.read(|cx| done(reader, cx)) {
            return;
        }
    }
    panic!("not reached after 15 s: {what}");
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    state: &Path,
) -> (DeletedNoteReader, &'a mut VisualTestContext) {
    DeletedNoteReader::open_kind(cx, root, state, false)
}

fn open_kind<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    state: &Path,
    folder: bool,
) -> (DeletedNoteReader, &'a mut VisualTestContext) {
    DeletedNoteReader::open_kind(cx, root, state, folder)
}

fn vault() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), START).unwrap();
    std::fs::write(root.join("Other.md"), "# Other\n\notherword\n").unwrap();
    let root = root.canonicalize().unwrap();
    (temp, root)
}

fn draw(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    draw(visual);
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is on screen"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn deletion_is_shown_and_restore_writes_the_contents_back(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    draw(visual);
    assert!(visual.debug_bounds("deleted-note-notice").is_none());
    assert!(visual.debug_bounds("reader-document-deleted").is_none());

    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deletion seen", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert!(reader.note_source(cx).contains("only copy"), "still shown");
        assert!(
            !reader
                .link_notice(cx)
                .as_deref()
                .is_some_and(|n| n.contains("no longer available")),
            "the deleted notice replaces the generic one: {:?}",
            reader.link_notice(cx)
        );
    });
    draw(visual);
    assert!(visual.debug_bounds("deleted-note-notice").is_some());
    assert!(visual.debug_bounds("reader-document-deleted").is_some());

    click(visual, "deleted-note-restore");
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        START,
        "restored byte for byte at its own place"
    );
    visual.read(|cx| assert!(!reader.deleted_current_is_some(cx)));
    // The watcher sees the restored file as the same note; nothing returns.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(100));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
    }
    visual.read(|cx| {
        assert!(!reader.deleted_current_is_some(cx));
        assert!(reader.note_source(cx).contains("only copy"));
    });
    draw(visual);
    assert!(visual.debug_bounds("deleted-note-notice").is_none());
    assert!(visual.debug_bounds("reader-document-deleted").is_none());
}

#[gpui::test]
fn a_file_back_unchanged_clears_and_a_changed_one_offers_reload(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());

    // Back with the same contents (a branch switch there and back).
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deletion seen", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    std::fs::write(root.join("Start.md"), START).unwrap();
    settle(visual, &reader, "same file back", |r, cx| {
        !r.deleted_current_is_some(cx)
    });

    // Back with other contents: kept on screen until Reload.
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "second deletion seen", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    std::fs::write(root.join("Start.md"), "# Start\n\nthe branch version\n").unwrap();
    settle(visual, &reader, "different file back", |r, cx| {
        r.disk(cx) == Some(Disk::Different)
    });
    visual.read(|cx| {
        assert!(
            reader.note_source(cx).contains("only copy"),
            "not replaced silently"
        );
    });
    draw(visual);
    assert!(visual.debug_bounds("deleted-note-notice").is_some());
    assert!(
        visual.debug_bounds("reader-document-deleted").is_none(),
        "a file is there again: not marked deleted"
    );
    click(visual, "deleted-note-reload");
    settle(visual, &reader, "reloaded", |r, cx| {
        r.note_source(cx).contains("branch version") && !r.deleted_current_is_some(cx)
    });
}

#[gpui::test]
fn leaving_a_deleted_note_asks_and_save_as_keeps_its_contents(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deletion seen", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });

    // Cancel stays on the deleted note.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    assert!(
        visual.update(|window, cx| window.has_active_dialog(cx)),
        "asks"
    );
    click(visual, "deleted-note-cancel");
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert!(reader.note_source(cx).contains("only copy"));
        assert_eq!(reader.disk(cx), Some(Disk::Missing));
    });

    // Save As… writes the contents, then the navigation goes on.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    assert!(visual.did_prompt_for_new_path(), "asks where to save");
    let saved = root.join("Kept.md");
    visual.simulate_new_path_selection({
        let saved = saved.clone();
        move |_| Some(saved)
    });
    visual.run_until_parked();
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), START);
    settle(visual, &reader, "navigation continued", |r, cx| {
        r.current_rel(cx) == "Other.md" && r.note_source(cx).contains("otherword")
    });
    visual.read(|cx| assert!(!reader.deleted_note_is_some(cx)));
}

#[gpui::test]
fn dont_save_leaves_without_writing(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    // Positive control: an ordinary note opens without a question.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    settle(visual, &reader, "plain navigation", |r, cx| {
        r.current_rel(cx) == "Other.md"
    });
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    visual.update(|window, cx| reader.open_note("Start.md", window, cx));
    settle(visual, &reader, "back", |r, cx| {
        r.current_rel(cx) == "Start.md" && r.note_source(cx).contains("only copy")
    });

    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deletion seen", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-dont-save");
    settle(visual, &reader, "left", |r, cx| {
        r.current_rel(cx) == "Other.md"
    });
    assert!(!root.join("Start.md").exists(), "nothing written");
    visual.read(|cx| assert!(!reader.deleted_note_is_some(cx)));
}

fn restore_editor_buffer(cx: &mut TestAppContext, live: bool) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let edited = "# Start\n\nonly copy of these words, edited\n";
    visual.update(|window, cx| {
        reader.set_live_preview(live, window, cx);
        reader.set_editing_value(edited, window, cx);
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deletion seen while editing", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.read(|cx| {
        assert!(reader.editing_is_some(cx), "the editor stays open");
        assert!(
            !reader
                .link_notice(cx)
                .as_deref()
                .is_some_and(|n| n == MOVED_OR_DELETED_NOTICE),
            "one notice, not two: {:?}",
            reader.link_notice(cx)
        );
    });
    click(visual, "deleted-note-restore");
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        edited
    );
    visual.read(|cx| {
        assert!(!reader.deleted_current_is_some(cx));
        assert!(
            reader.editing_is_some(cx),
            "still editing the restored note"
        );
    });
    // The restored file is the editor's base: a later save just works.
    let more = "# Start\n\nonly copy of these words, edited twice\n";
    visual.update(|window, cx| {
        reader.set_editing_value(more, window, cx);
        assert!(reader.save_source(cx), "{:?}", reader.link_notice(cx));
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        more
    );
}

#[gpui::test]
fn the_editor_buffer_is_what_restore_writes(cx: &mut TestAppContext) {
    restore_editor_buffer(cx, false);
}

#[gpui::test]
fn live_restore_preserves_current_buffer_and_later_save(cx: &mut TestAppContext) {
    restore_editor_buffer(cx, true);
}

fn editor_leave_confirmation(cx: &mut TestAppContext, live: bool, folder: bool) {
    let (temp, root) = vault();
    let (reader, visual) = open_kind(cx, &root, temp.path(), folder);
    let edited = "# Start\n\nlatest unsaved editor contents\n";
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.set_live_preview(live, window, cx);
        reader.set_editing_value(edited, window, cx);
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "editor deletion", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.read(|cx| {
        assert_eq!(
            reader.source_live_preview(cx),
            live,
            "positive control: mode"
        );
        assert_eq!(reader.source_text(cx).as_deref(), Some(edited));
    });

    // Cancel leaves the editor and latest bytes intact.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
    click(visual, "deleted-note-cancel");
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.source_text(cx).as_deref(), Some(edited));
        assert!(reader.editing_is_some(cx));
    });

    // Cancelling the path picker is also Cancel, not permission to leave.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    assert!(visual.did_prompt_for_new_path());
    visual.simulate_new_path_selection(|_| None);
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.source_text(cx).as_deref(), Some(edited));
        assert_eq!(reader.disk(cx), Some(Disk::Missing));
    });

    // A failed write cannot authorize navigation or consume the draft.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    let invalid = root.join("absent/Kept.md");
    visual.simulate_new_path_selection(move |_| Some(invalid));
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.source_text(cx).as_deref(), Some(edited));
        assert!(reader.deleted_current_is_some(cx));
    });

    // A destination appearing while the picker is open is never clobbered.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    let existing = root.join("Existing.md");
    std::fs::write(&existing, "external bytes").unwrap();
    visual.simulate_new_path_selection(move |_| Some(existing));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("Existing.md")).unwrap(),
        "external bytes"
    );
    visual.read(|cx| assert_eq!(reader.current_rel(cx), "Start.md"));

    // Successful Save As writes the editor buffer, then continues once.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    let saved = root.join("Kept.md");
    visual.simulate_new_path_selection(move |_| Some(saved));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("Kept.md")).unwrap(),
        edited
    );
    settle(visual, &reader, "saved editor navigation", |r, cx| {
        r.current_rel(cx) == "Other.md"
    });
    assert!(!root.join("Start.md").exists());
}

#[gpui::test]
fn source_mode_confirms_and_save_as_preserves_latest_buffer(cx: &mut TestAppContext) {
    editor_leave_confirmation(cx, false, false);
}

#[gpui::test]
fn live_mode_confirms_and_save_as_preserves_latest_buffer(cx: &mut TestAppContext) {
    editor_leave_confirmation(cx, true, false);
}

fn editor_dont_save_keeps_recovery(cx: &mut TestAppContext, live: bool) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    let edited = "# Start\n\nrecover this unsaved text\n";
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.set_live_preview(live, window, cx);
        reader.set_editing_value(edited, window, cx);
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deleted", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-dont-save");
    settle(visual, &reader, "discard navigation", |r, cx| {
        r.current_rel(cx) == "Other.md"
    });
    assert!(!root.join("Start.md").exists());
    assert!(okilum_core::file_editor::FileEditor::has_unsaved_draft(
        &root.join("Start.md"),
        &temp.path().join("state/editor-drafts")
    )
    .unwrap());
}

#[gpui::test]
fn source_dont_save_keeps_recovery_without_recreating_deleted_source(cx: &mut TestAppContext) {
    editor_dont_save_keeps_recovery(cx, false);
}

#[gpui::test]
fn live_dont_save_keeps_recovery_without_recreating_deleted_source(cx: &mut TestAppContext) {
    editor_dont_save_keeps_recovery(cx, true);
}

#[gpui::test]
fn save_as_rejects_changed_buffer_and_retry_keeps_latest_contents(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    visual.update(|window, cx| reader.toggle_source(window, cx));
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deleted", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    assert!(
        visual.did_prompt_for_new_path(),
        "positive control: picker opened"
    );
    let latest = "# Start\n\nchanged behind the path picker\n";
    visual.update(|window, cx| reader.set_editing_value(latest, window, cx));
    let stale = root.join("OldBuffer.md");
    visual.simulate_new_path_selection(move |_| Some(stale));
    visual.run_until_parked();
    assert!(
        !root.join("OldBuffer.md").exists(),
        "no stale copy published"
    );
    visual.read(|cx| {
        assert_eq!(
            reader.current_rel(cx),
            "Start.md",
            "no pending navigation replay"
        );
        assert_eq!(reader.source_text(cx).as_deref(), Some(latest));
        assert_eq!(reader.disk(cx), Some(Disk::Missing));
    });
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-save-as");
    let latest_path = root.join("Latest.md");
    visual.simulate_new_path_selection(move |_| Some(latest_path));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("Latest.md")).unwrap(),
        latest
    );
    settle(
        visual,
        &reader,
        "latest copy saved and navigation resumed",
        |r, cx| r.current_rel(cx) == "Other.md",
    );
    assert!(!root.join("Start.md").exists());
}

#[gpui::test]
fn old_dialog_and_picker_cannot_apply_after_same_path_is_reopened(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deleted", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
    // Same path/root after a new document request is a different document.
    visual.update(|_, cx| reader.bump_preparation_generation(cx));
    click(visual, "deleted-note-dont-save");
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.disk(cx), Some(Disk::Missing));
    });
    visual.update(|window, cx| reader.save_deleted_note_as(window, cx));
    visual.run_until_parked();
    assert!(visual.did_prompt_for_new_path());
    visual.update(|_, cx| reader.bump_preparation_generation(cx));
    let path = root.join("StaleGeneration.md");
    visual.simulate_new_path_selection(move |_| Some(path));
    visual.run_until_parked();
    assert!(!root.join("StaleGeneration.md").exists());
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.disk(cx), Some(Disk::Missing));
    });
}

#[gpui::test]
fn stale_dialog_and_picker_cannot_navigate_or_write_for_another_document(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deleted", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    visual.update(|_, cx| reader.set_current_rel("NewIdentity.md", cx));
    click(visual, "deleted-note-dont-save");
    visual.read(|cx| assert_eq!(reader.current_rel(cx), "NewIdentity.md"));

    visual.update(|window, cx| {
        reader.set_current_rel("Start.md", cx);
        reader.save_deleted_note_as(window, cx);
    });
    visual.run_until_parked();
    assert!(visual.did_prompt_for_new_path());
    visual.update(|_, cx| reader.set_current_rel("NewIdentity.md", cx));
    let saved = root.join("Stale.md");
    visual.simulate_new_path_selection(move |_| Some(saved));
    visual.run_until_parked();
    assert!(!root.join("Stale.md").exists());
    visual.read(|cx| assert_eq!(reader.current_rel(cx), "NewIdentity.md"));
}

#[gpui::test]
fn folder_source_confirms_and_save_as_preserves_dirty_contents(cx: &mut TestAppContext) {
    editor_leave_confirmation(cx, false, true);
}

#[gpui::test]
fn folder_live_confirms_and_save_as_preserves_dirty_contents(cx: &mut TestAppContext) {
    editor_leave_confirmation(cx, true, true);
}

fn returned_editor(cx: &mut TestAppContext, folder: bool, live: bool, dirty: bool) {
    let (temp, root) = vault();
    let (reader, visual) = open_kind(cx, &root, temp.path(), folder);
    let retained = if dirty { "# Unsaved contents\n" } else { START };
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.set_live_preview(live, window, cx);
        if dirty {
            reader.set_editing_value(retained, window, cx);
        }
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "editor deletion", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    assert!(
        !visual.update(|window, cx| window.has_active_dialog(cx)),
        "deletion is nonmodal"
    );
    visual.read(|cx| assert_eq!(reader.source_text(cx).as_deref(), Some(retained)));
    std::fs::write(root.join("Start.md"), "# Returned version\n").unwrap();
    settle(visual, &reader, "returned editor version", |r, cx| {
        r.disk(cx) == Some(Disk::Different)
    });
    // Exercise the shared-publication path as well as the direct refresh,
    // after the watcher has positively detected both filesystem changes.
    visual.update(|window, cx| {
        // Stale inventory still containing the old bytes is not a proof
        // that the returned file matches the retained buffer.
        let stale = HashMap::from([("Start.md".into(), retained.into())]);
        assert!(reader.track_deleted_note_with(&stale, cx));
        assert_eq!(reader.disk(cx), Some(Disk::Different));
        reader.refresh_source_from_disk(window, cx);
        reader.reconcile_published_document(window, cx);
        assert_eq!(reader.source_text(cx).as_deref(), Some(retained));
    });
    visual.run_until_parked();
    draw(visual);
    assert!(
        visual.debug_bounds("reader-document-deleted").is_none(),
        "returned file is no longer marked deleted"
    );
    assert!(visual.debug_bounds("deleted-note-reload").is_some());
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-cancel");
    visual.read(|cx| assert_eq!(reader.source_text(cx).as_deref(), Some(retained)));
    click(visual, "deleted-note-reload");
    visual.read(|cx| {
        assert_eq!(
            reader.source_text(cx).as_deref(),
            Some("# Returned version\n")
        );
        assert!(!reader.deleted_current_is_some(cx));
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        "# Returned version\n"
    );
}

#[gpui::test]
fn clean_source_survives_deletion_and_different_return(cx: &mut TestAppContext) {
    returned_editor(cx, false, false, false);
}

#[gpui::test]
fn dirty_live_survives_deletion_and_different_return(cx: &mut TestAppContext) {
    returned_editor(cx, false, true, true);
}

#[gpui::test]
fn folder_clean_live_survives_deletion_and_different_return(cx: &mut TestAppContext) {
    returned_editor(cx, true, true, false);
}

#[gpui::test]
fn folder_dirty_source_survives_deletion_and_different_return(cx: &mut TestAppContext) {
    returned_editor(cx, true, false, true);
}

#[gpui::test]
fn navigation_before_watcher_and_close_both_ask(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    std::fs::remove_file(root.join("Start.md")).unwrap();
    // No watcher tick: the navigation itself must discover the absence.
    visual.update(|window, cx| reader.preview_file("asset.txt", window, cx));
    visual.run_until_parked();
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
    click(visual, "deleted-note-cancel");
    visual.update(|window, cx| reader.close_note(window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-cancel");
    visual.read(|cx| assert_eq!(reader.current_rel(cx), "Start.md"));
    visual.update(|window, cx| reader.close_note(window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-dont-save");
    visual.read(|cx| assert!(reader.current_rel(cx).is_empty()));
}

#[test]
fn copy_publication_never_overwrites_a_returned_file_or_symlink() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("copy.md");
    save_new_copy(&path, START).unwrap();
    assert!(save_new_copy(&path, "replacement").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), START);
    #[cfg(unix)]
    {
        let link = temp.path().join("link.md");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(save_new_copy(&link, "replacement").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), START);
    }
}

#[gpui::test]
fn folder_read_return_restore_and_attachment_navigation(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    std::fs::write(root.join("asset.txt"), "attachment").unwrap();
    let (reader, visual) = open_kind(cx, &root, temp.path(), true);
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "folder deletion", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    std::fs::write(root.join("Start.md"), START).unwrap();
    settle(visual, &reader, "unchanged return", |r, cx| {
        r.disk(cx).is_none()
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "second deletion", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    std::fs::write(root.join("Start.md"), "# Returned version\n").unwrap();
    settle(visual, &reader, "changed return", |r, cx| {
        r.disk(cx) == Some(Disk::Different)
    });
    visual.read(|cx| assert!(reader.note_source(cx).contains("only copy")));
    click(visual, "deleted-note-reload");
    settle(visual, &reader, "explicit reload", |r, cx| {
        r.note_source(cx).contains("Returned version") && r.disk(cx).is_none()
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "third deletion", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    click(visual, "deleted-note-restore");
    assert_eq!(
        std::fs::read_to_string(root.join("Start.md")).unwrap(),
        "# Returned version\n"
    );
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "fourth deletion", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    visual.update(|window, cx| reader.preview_file("asset.txt", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-cancel");
    visual.read(|cx| assert!(reader.file_preview_rel(cx).is_none()));
    visual.update(|window, cx| reader.preview_file("asset.txt", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-dont-save");
    visual.read(|cx| assert_eq!(reader.file_preview_rel(cx).as_deref(), Some("asset.txt")));
    assert!(!root.join("Start.md").exists());
}

// Keep the open lock file and its parent in place: Windows refuses to
// rename that parent. Block only the atomic journal publication instead.
fn block_recovery_journal(visual: &mut VisualTestContext, state: &Path, expected: &str) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(301));
    visual.run_until_parked();
    let journals = std::fs::read_dir(state.join("state/editor-drafts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    assert_eq!(journals.len(), 1, "the active note has a durable journal");
    let journal = &journals[0];
    let saved = std::fs::read(journal).unwrap();
    let draft: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(draft["text"].as_str(), Some(expected));
    std::fs::rename(journal, state.join("saved-draft.json")).unwrap();
    std::fs::create_dir(journal).unwrap();
    assert!(journal.is_dir(), "positive control: publication is blocked");
    assert_eq!(
        std::fs::read(state.join("saved-draft.json")).unwrap(),
        saved
    );
}

#[gpui::test]
fn window_mode_switch_keeps_deleted_editor_on_cancel_and_failed_recovery(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    let latest = "# Latest unsaved mode-switch draft\n";
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.set_editing_value(latest, window, cx);
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    // Do not deliver the watcher: the transition itself must detect deletion.
    visual.update(|window, cx| reader.switch_window_mode(window, cx));
    visual.run_until_parked();
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
    click(visual, "deleted-note-cancel");
    visual.read(|cx| {
        assert!(!reader.single_file(cx));
        assert_eq!(reader.source_text(cx).as_deref(), Some(latest));
    });
    block_recovery_journal(visual, temp.path(), latest);
    visual.update(|window, cx| reader.switch_window_mode(window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-dont-save");
    visual.read(|cx| {
        assert!(!reader.single_file(cx));
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.source_text(cx).as_deref(), Some(latest));
        assert!(reader.editing_is_some(cx));
        assert!(reader
            .link_notice(cx)
            .as_deref()
            .unwrap()
            .starts_with("Cannot protect this draft:"));
    });
    assert!(!root.join("Start.md").exists());
}

#[gpui::test]
fn dont_save_cannot_leave_when_latest_recovery_write_fails(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.set_editing_value("# Unsaved draft\n", window, cx);
    });
    std::fs::remove_file(root.join("Start.md")).unwrap();
    settle(visual, &reader, "deleted", |r, cx| {
        r.disk(cx) == Some(Disk::Missing)
    });
    block_recovery_journal(visual, temp.path(), "# Unsaved draft\n");
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-dont-save");
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert_eq!(reader.source_text(cx).as_deref(), Some("# Unsaved draft\n"));
        assert!(reader.deleted_current_is_some(cx));
        assert!(reader
            .link_notice(cx)
            .as_deref()
            .unwrap()
            .starts_with("Cannot protect this draft:"));
    });
    assert!(!root.join("Start.md").exists());
}

#[gpui::test]
fn deletion_during_preparation_and_same_note_reopen_keep_the_retained_copy(
    cx: &mut TestAppContext,
) {
    let (temp, root) = vault();
    let (reader, visual) = open(cx, &root, temp.path());
    std::fs::remove_file(root.join("Start.md")).unwrap();
    visual.update(|window, cx| reader.accept_prepared_note("Other.md", window, cx));
    visual.run_until_parked();
    click(visual, "deleted-note-cancel");
    visual.read(|cx| {
        assert_eq!(reader.current_rel(cx), "Start.md");
        assert!(reader.note_source(cx).contains("only copy"));
    });
    visual.update(|window, cx| reader.open_note("Start.md", window, cx));
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(reader.disk(cx), Some(Disk::Missing));
        assert!(reader.note_source(cx).contains("only copy"));
    });
    // Choosing another target while the dialog is open cannot bypass it.
    visual.update(|window, cx| reader.open_note("Other.md", window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| reader.show_empty_vault(window, cx));
    click(visual, "deleted-note-cancel");
    visual.read(|cx| assert_eq!(reader.current_rel(cx), "Start.md"));
}
