//! Real native-close callback and application Quit regressions (#2651).
use ::core::prelude::v1::test;
use gpui::{AnyWindowHandle, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::WindowExt as _;
use okilum_shell::reader_deleted_note_fixture::DeletedNoteReader;
use std::path::{Path, PathBuf};

const START: &str = "# Start\n\nonly copy of these words\n";
const EDITED: &str = "# Start\r\n\r\nonly copy, edited café 雪\r\n";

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

fn open(
    cx: &mut TestAppContext,
    root: &Path,
    state: &Path,
    mode: Option<bool>,
) -> (DeletedNoteReader, VisualTestContext, AnyWindowHandle) {
    DeletedNoteReader::open(cx, root, state, mode.map(|live| (live, EDITED)))
}

fn assert_choices(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    for selector in [
        "deleted-note-cancel",
        "deleted-note-dont-save",
        "deleted-note-save-as",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "visible choice: {selector}"
        );
    }
}

fn close_choices(cx: &mut TestAppContext, mode: Option<bool>) {
    let (temp, root) = vault();
    let state = temp.path().join("state");
    let (reader, mut visual, handle) = open(cx, &root, &state, mode);
    // GPUI's simulator invokes the production callback and returns its verdict;
    // it does not remove the window on a true verdict. When there are no unsaved
    // edits (Read mode), close succeeds synchronously; dirty editors defer (#4436).
    if mode.is_none() {
        assert!(
            visual.simulate_close(),
            "positive control: ordinary close allowed"
        );
    }
    std::fs::remove_file(root.join("Start.md")).unwrap();
    // No watcher/clock wait: close itself must notice a just-deleted file.
    assert!(
        !visual.simulate_close(),
        "deleted note blocks unchosen close"
    );
    visual.run_until_parked();
    assert_choices(&mut visual);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_choices(&mut visual);
    assert!(cx.update(|cx| cx.windows().contains(&handle)));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    assert!(cx.update(|cx| cx.windows().contains(&handle)));
    cx.update(|cx| {
        assert_eq!(
            reader.deleted_contents(cx).as_deref(),
            Some(if mode.is_some() { EDITED } else { START })
        );
    });

    assert!(!visual.simulate_close());
    visual.run_until_parked();
    click(&mut visual, "deleted-note-cancel");
    assert!(cx.update(|cx| cx.windows().contains(&handle)));
    assert!(!visual.simulate_close());
    visual.run_until_parked();
    click(&mut visual, "deleted-note-dont-save");
    assert!(
        !cx.update(|cx| cx.windows().contains(&handle)),
        "explicit choice closes"
    );
    assert!(
        !root.join("Start.md").exists(),
        "deleted source never recreated"
    );
    if mode.is_some() {
        assert!(
            okilum_core::file_editor::FileEditor::has_unsaved_draft(
                &root.join("Start.md"),
                &state.join("editor-drafts")
            )
            .unwrap(),
            "edited contents remain recoverable"
        );
    }
}

#[gpui::test]
fn read_close_offers_choices_and_only_explicit_discard_closes(cx: &mut TestAppContext) {
    close_choices(cx, None);
}

#[gpui::test]
fn source_close_offers_choices_and_preserves_the_draft(cx: &mut TestAppContext) {
    close_choices(cx, Some(false));
}

#[gpui::test]
fn live_close_offers_choices_and_preserves_the_draft(cx: &mut TestAppContext) {
    close_choices(cx, Some(true));
}

#[gpui::test]
fn close_save_as_cancellation_and_collision_stay_open_then_exact_copy_closes(
    cx: &mut TestAppContext,
) {
    let (temp, root) = vault();
    let (reader, mut visual, handle) = open(cx, &root, &temp.path().join("state"), Some(true));
    std::fs::remove_file(root.join("Start.md")).unwrap();
    let existing = temp.path().join("existing.md");
    std::fs::write(&existing, "do not replace").unwrap();
    for destination in [None, Some(existing.clone())] {
        assert!(!visual.simulate_close());
        visual.run_until_parked();
        click(&mut visual, "deleted-note-save-as");
        assert!(visual.did_prompt_for_new_path());
        visual.simulate_new_path_selection(move |_| destination);
        visual.run_until_parked();
        assert!(cx.update(|cx| cx.windows().contains(&handle)));
        cx.update(|cx| {
            assert_eq!(reader.deleted_contents(cx).as_deref(), Some(EDITED));
        });
        assert!(!root.join("Start.md").exists());
        assert_eq!(
            std::fs::read_to_string(&existing).unwrap(),
            "do not replace"
        );
    }
    assert!(!visual.simulate_close());
    visual.run_until_parked();
    click(&mut visual, "deleted-note-save-as");
    let saved = temp.path().join("saved.md");
    let selected = saved.clone();
    visual.simulate_new_path_selection(move |_| Some(selected));
    visual.run_until_parked();
    assert_eq!(std::fs::read(&saved).unwrap(), EDITED.as_bytes());
    assert!(!cx.update(|cx| cx.windows().contains(&handle)));
    assert!(!root.join("Start.md").exists());
}

#[gpui::test]
fn close_dont_save_refuses_a_failed_recovery_write(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let state = temp.path().join("state");
    let (reader, mut visual, handle) = open(cx, &root, &state, Some(false));
    std::fs::remove_file(root.join("Start.md")).unwrap();
    assert!(!visual.simulate_close());
    visual.run_until_parked();
    // The new close guard asks before the lifecycle save, so no journal need
    // exist yet. First persist a real recoverable snapshot, then obstruct its
    // next write; do not depend on the recovery debounce firing by chance.
    visual.update(|_, cx| {
        assert!(!reader.save_source_for_close(cx));
    });
    assert!(okilum_core::file_editor::FileEditor::has_unsaved_draft(
        &root.join("Start.md"),
        &state.join("editor-drafts")
    )
    .unwrap());
    // Keep the editor's live lock in place: Windows does not permit renaming
    // its directory. A directory at the JSON destination fails real journal
    // publication on both platforms, independently of user permissions.
    let journal = std::fs::read_dir(state.join("editor-drafts"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    let previous = std::fs::read(&journal).unwrap();
    std::fs::remove_file(&journal).unwrap();
    std::fs::create_dir(&journal).unwrap();
    visual.update(|window, cx| {
        reader.set_editing_value("newer unprotected contents", window, cx);
    });
    click(&mut visual, "deleted-note-dont-save");
    assert!(cx.update(|cx| cx.windows().contains(&handle)));
    cx.update(|cx| {
        assert!(reader.editing_is_some(cx));
        assert_eq!(
            reader.deleted_contents(cx).as_deref(),
            Some("newer unprotected contents")
        );
    });
    assert!(!root.join("Start.md").exists());
    std::fs::remove_dir(&journal).unwrap();
    std::fs::write(&journal, previous).unwrap();
    assert!(!visual.simulate_close());
    visual.run_until_parked();
    click(&mut visual, "deleted-note-dont-save");
    assert!(!cx.update(|cx| cx.windows().contains(&handle)));
}

fn quit_choices(cx: &mut TestAppContext, mode: Option<bool>) {
    let (temp, root) = vault();
    let (reader, mut visual, _) = open(cx, &root, &temp.path().join("state"), mode);
    std::fs::remove_file(root.join("Start.md")).unwrap();
    visual.simulate_keystrokes("secondary-q");
    visual.run_until_parked();
    assert_choices(&mut visual);
    click(&mut visual, "deleted-note-cancel");
    cx.update(|cx| {
        assert!(reader.deleted_current_is_some(cx));
        assert_eq!(
            reader.deleted_contents(cx).as_deref(),
            Some(if mode.is_some() { EDITED } else { START })
        );
    });
    visual.simulate_keystrokes("secondary-q");
    visual.run_until_parked();
    assert_choices(&mut visual);
    click(&mut visual, "deleted-note-dont-save");
    // TestPlatform::quit is a no-op; verify the real continuation crossed the
    // save guard without a fresh prompt or a canonical recreation.
    cx.update(|cx| {
        assert!(!reader.editing_is_some(cx));
        assert!(!reader.deleted_note_is_some(cx));
        assert!(!reader.deleted_note_asking(cx));
    });
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    assert!(!root.join("Start.md").exists());
}

#[gpui::test]
fn read_keyboard_quit_offers_choices(cx: &mut TestAppContext) {
    quit_choices(cx, None);
}

#[gpui::test]
fn source_keyboard_quit_offers_choices(cx: &mut TestAppContext) {
    quit_choices(cx, Some(false));
}

#[gpui::test]
fn live_keyboard_quit_offers_choices(cx: &mut TestAppContext) {
    quit_choices(cx, Some(true));
}

#[gpui::test]
fn quit_asks_each_window_and_cancelling_the_second_keeps_its_contents(cx: &mut TestAppContext) {
    let (first_temp, first_root) = vault();
    let (second_temp, second_root) = vault();
    let (first, mut first_visual, first_window) = open(
        cx,
        &first_root,
        &first_temp.path().join("state"),
        Some(false),
    );
    let (second, mut second_visual, second_window) = open(
        cx,
        &second_root,
        &second_temp.path().join("state"),
        Some(true),
    );
    std::fs::remove_file(first_root.join("Start.md")).unwrap();
    std::fs::remove_file(second_root.join("Start.md")).unwrap();
    second_visual.simulate_keystrokes("secondary-q");
    first_visual.run_until_parked();
    assert_choices(&mut first_visual);
    assert!(!second_visual.update(|window, cx| window.has_active_dialog(cx)));
    click(&mut first_visual, "deleted-note-dont-save");
    second_visual.run_until_parked();
    assert_choices(&mut second_visual);
    click(&mut second_visual, "deleted-note-cancel");
    assert!(
        cx.update(
            |cx| cx.windows().contains(&first_window) && cx.windows().contains(&second_window)
        )
    );
    cx.update(|cx| {
        assert!(!first.editing_is_some(cx));
        assert_eq!(second.deleted_contents(cx).as_deref(), Some(EDITED));
    });
    assert!(okilum_core::file_editor::FileEditor::has_unsaved_draft(
        &first_root.join("Start.md"),
        &first_temp.path().join("state/editor-drafts")
    )
    .unwrap());
    assert!(!first_root.join("Start.md").exists());
    assert!(!second_root.join("Start.md").exists());
}

/// #773: Start is edited in a pane that becomes inactive, then deleted on
/// disk. Opens Other beside it and returns the reader with Start inactive.
fn split_with_deleted_inactive(
    cx: &mut TestAppContext,
    root: &Path,
    state: &Path,
) -> (DeletedNoteReader, VisualTestContext, AnyWindowHandle) {
    let (reader, mut visual, handle) = open(cx, root, state, Some(false));
    visual.update(|window, cx| reader.open_beside("Other.md", window, cx));
    reader.settle_rel_ready(&mut visual, "Other.md", "Other opened beside");
    std::fs::remove_file(root.join("Start.md")).unwrap();
    cx.update(|cx| {
        assert_eq!(
            reader.inactive_pane_current_rel(cx),
            "Start.md",
            "Start is the inactive pane"
        );
        assert!(
            reader.inactive_pane_editing_is_some(cx),
            "positive control: Start keeps its editor"
        );
    });
    (reader, visual, handle)
}

#[gpui::test]
fn close_asks_about_a_deleted_note_in_the_inactive_pane(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let state = temp.path().join("state");
    let (reader, mut visual, handle) = split_with_deleted_inactive(cx, &root, &state);
    assert!(
        !visual.simulate_close(),
        "the inactive pane's deleted note blocks an unchosen close"
    );
    visual.run_until_parked();
    assert_choices(&mut visual);
    cx.update(|cx| {
        assert_eq!(
            reader.current_rel(cx),
            "Start.md",
            "the dialog's note is focused"
        );
        assert!(reader.split_is_some(cx), "the layout stays split");
    });
    click(&mut visual, "deleted-note-cancel");
    assert!(
        cx.update(|cx| cx.windows().contains(&handle)),
        "Cancel keeps the window"
    );
    cx.update(|cx| {
        assert_eq!(
            reader.deleted_contents(cx).as_deref(),
            Some(EDITED),
            "contents kept"
        );
    });
    assert!(!visual.simulate_close(), "asks again after Cancel");
    visual.run_until_parked();
    click(&mut visual, "deleted-note-dont-save");
    assert!(
        !cx.update(|cx| cx.windows().contains(&handle)),
        "an explicit choice closes"
    );
    assert!(
        !root.join("Start.md").exists(),
        "deleted source never recreated"
    );
    assert!(
        okilum_core::file_editor::FileEditor::has_unsaved_draft(
            &root.join("Start.md"),
            &state.join("editor-drafts")
        )
        .unwrap(),
        "the edited contents remain recoverable"
    );
}

#[gpui::test]
fn the_active_pane_does_not_clear_the_inactive_panes_deleted_note(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let state = temp.path().join("state");
    let (reader, mut visual, _) = split_with_deleted_inactive(cx, &root, &state);
    visual.update(|window, cx| {
        // Each pane records its own deletion.
        reader.focus_other_pane(window, cx);
        assert!(reader.track_deleted_note(cx), "Start is gone");
        assert!(reader.deleted_note_is_some(cx));
        reader.focus_other_pane(window, cx);
        assert_eq!(reader.current_rel(cx), "Other.md");
        assert!(!reader.track_deleted_note(cx), "Other is on disk");
        assert!(
            reader.inactive_pane_deleted_note_is_some(cx),
            "Start's record survives while Other is active"
        );
    });
}

#[gpui::test]
fn quit_asks_about_a_deleted_note_in_the_inactive_pane(cx: &mut TestAppContext) {
    let (temp, root) = vault();
    let state = temp.path().join("state");
    let (reader, mut visual, _) = split_with_deleted_inactive(cx, &root, &state);
    visual.simulate_keystrokes("secondary-q");
    visual.run_until_parked();
    assert_choices(&mut visual);
    cx.update(|cx| {
        assert_eq!(
            reader.current_rel(cx),
            "Start.md",
            "the dialog's note is focused"
        );
    });
    click(&mut visual, "deleted-note-dont-save");
    cx.update(|cx| {
        assert!(!reader.editing_is_some(cx));
        assert!(!reader.deleted_note_is_some(cx));
        assert!(!reader.deleted_note_asking(cx));
    });
    assert!(!root.join("Start.md").exists());
}
