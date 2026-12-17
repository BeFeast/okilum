//! #2817: Settings → Editor → Open notes in (Read or Edit), through the real
//! Reader open pipeline.
use ::core::prelude::v1::test;
use gpui::{px, size, App, EntityInputHandler, Focusable, Task, TestAppContext, VisualTestContext};
use okilum_shell::reader_editor_note_open_mode_fixture::{
    self as app, NoteOpenMode, NoteOpenModeReader,
};
use std::path::Path;
use std::sync::Arc;

fn fixture(
    mode: Option<NoteOpenMode>,
    cx: &mut TestAppContext,
) -> (
    NoteOpenModeReader,
    &mut VisualTestContext,
    tempfile::TempDir,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    for (path, text) in [
        ("first.md", "# First\n\nOne.\n"),
        ("second.md", "# Second\n\n[[first|one]]\n"),
        ("third.md", "# Third\n\nThree.\n"),
        ("plain.txt", "Plain text has its own Read/Edit.\n"),
        ("table.csv", "a,b\n1,2\n"),
        ("tool.py", "print('code has its own Read/Edit')\n"),
    ] {
        std::fs::write(root.join(path), text).unwrap();
    }
    // Not UTF-8: the Reader shows it, the editor refuses it.
    std::fs::write(root.join("damaged.md"), b"# Damaged\n\n\xff\xfe broken\n").unwrap();
    let state = temp.path().join("state");
    std::fs::create_dir(&state).unwrap();
    cx.update(|cx| app::init(&state, mode, cx));
    let (reader, visual) = window(&temp, Some("first.md"), cx);
    (reader, visual, temp)
}

/// One more Reader window on the fixture's vault and state, as after a
/// relaunch: `None` restores the saved note instead of naming one.
fn window<'a>(
    temp: &tempfile::TempDir,
    note: Option<&str>,
    cx: &'a mut TestAppContext,
) -> (NoteOpenModeReader, &'a mut VisualTestContext) {
    NoteOpenModeReader::open(
        temp.path().join("vault"),
        note,
        temp.path().join("index"),
        temp.path().join("state"),
        cx,
    )
}

fn drafts(temp: &tempfile::TempDir) -> std::path::PathBuf {
    temp.path().join("state/editor-drafts")
}

fn open(reader: &NoteOpenModeReader, visual: &mut VisualTestContext, rel: &str) {
    reader.open_note(rel, visual);
}

/// `true`: the editor holds exactly this file; `false`: Read.
fn assert_open(reader: &NoteOpenModeReader, visual: &mut VisualTestContext, rel: &str, edit: bool) {
    assert_eq!(
        reader.selected_file(visual),
        rel,
        "positive control: the chosen file"
    );
    match reader.editing_snapshot(visual) {
        Some(editing) if edit => {
            assert_eq!(editing.path, reader.vault_root(visual).join(rel));
            assert_eq!(
                editing.value,
                std::fs::read_to_string(&editing.path).unwrap()
            );
        }
        Some(_) => panic!("{rel} must open in Read"),
        None if edit => panic!("{rel} must open in Edit"),
        None => {}
    }
}

#[gpui::test]
fn default_is_read_and_unchanged(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(None, cx);
    visual.update(|_, cx| {
        assert_eq!(app::note_open_mode(cx), NoteOpenMode::Read);
    });
    assert_open(&reader, visual, "first.md", false);
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", false);
    open(&reader, visual, "plain.txt");
    assert_open(&reader, visual, "plain.txt", false);
    // Today's per-window choice still carries: explicit Edit, then notes.
    reader.toggle_source(visual);
    open(&reader, visual, "third.md");
    assert_open(&reader, visual, "third.md", true);
}

#[gpui::test]
fn read_setting_opens_notes_in_read(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(Some(NoteOpenMode::Read), cx);
    assert_open(&reader, visual, "first.md", false);
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", false);
}

#[gpui::test]
fn edit_setting_opens_notes_in_edit_and_files_in_read(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(Some(NoteOpenMode::Edit), cx);
    // The window's first note, published before its state was restored.
    assert_open(&reader, visual, "first.md", true);
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", true);
    for file in ["plain.txt", "table.csv", "tool.py"] {
        open(&reader, visual, file);
        assert!(
            reader.has_file_preview(visual),
            "positive control: {file} is a file view"
        );
        assert_open(&reader, visual, file, false);
    }
    open(&reader, visual, "third.md");
    assert_open(&reader, visual, "third.md", true);
}

#[gpui::test]
fn edit_setting_keeps_live_preview_choice(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(Some(NoteOpenMode::Edit), cx);
    assert!(reader.editing_snapshot(visual).is_some());
    reader.set_live_preview(true, visual);
    open(&reader, visual, "second.md");
    assert!(reader.source_live_preview(visual));
    reader.set_live_preview(false, visual);
    open(&reader, visual, "third.md");
    assert!(reader.editing_snapshot(visual).is_some());
    assert!(!reader.source_live_preview(visual), "Source is kept too");
}

#[gpui::test]
fn explicit_read_wins_on_that_note_until_another_note_opens(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(Some(NoteOpenMode::Edit), cx);
    assert_open(&reader, visual, "first.md", true);
    reader.toggle_source(visual); // Read.
    visual.run_until_parked();
    // The rebuilt Reader view of this note is not reopened by the default.
    assert_open(&reader, visual, "first.md", false);
    open(&reader, visual, "first.md");
    assert_open(&reader, visual, "first.md", false);
    // The next note gets the default again.
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", true);
    open(&reader, visual, "first.md");
    assert_open(&reader, visual, "first.md", true);
}

#[gpui::test]
fn changed_setting_applies_to_the_next_note(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(None, cx);
    assert_open(&reader, visual, "first.md", false);
    visual.update(|_, cx| app::set_note_open_mode(NoteOpenMode::Edit, cx));
    visual.run_until_parked();
    assert_open(&reader, visual, "first.md", false);
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", true);
    // Switching back to Read: the next note opens in Read again.
    visual.update(|_, cx| app::set_note_open_mode(NoteOpenMode::Read, cx));
    open(&reader, visual, "third.md");
    assert_open(&reader, visual, "third.md", false);
}

#[gpui::test]
fn note_that_cannot_be_edited_stays_in_read_without_notice(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(Some(NoteOpenMode::Edit), cx);
    open(&reader, visual, "damaged.md");
    assert_eq!(reader.current_rel(visual), "damaged.md");
    assert!(
        reader.editing_snapshot(visual).is_none(),
        "an uneditable note stays readable"
    );
    assert!(
        reader.link_notice(visual).is_none(),
        "the default asked for nothing"
    );
    // Positive control: an explicit Edit of the same note reports why.
    reader.toggle_source(visual);
    assert!(reader.editing_snapshot(visual).is_none());
    assert!(
        reader.link_notice(visual).is_some(),
        "explicit Edit explains the refusal"
    );
    // The default still applies to the next editable note.
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", true);
}

fn assert_new_note_is_editable(mode: NoteOpenMode, cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(mode), cx);
    reader.new_note(visual);
    visual.run_until_parked();
    visual.simulate_input("Created");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        reader.source_live_preview(visual),
        "{mode:?}: a new note opens in Live Preview"
    );
    assert_open(&reader, visual, "Created.md", true);
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/Created.md")).unwrap(),
        "# Created\n"
    );
}

#[gpui::test]
fn new_note_is_editable_with_read_setting(cx: &mut TestAppContext) {
    assert_new_note_is_editable(NoteOpenMode::Read, cx);
}

#[gpui::test]
fn new_note_is_editable_with_edit_setting(cx: &mut TestAppContext) {
    assert_new_note_is_editable(NoteOpenMode::Edit, cx);
}

#[gpui::test]
fn automatic_edit_owns_nothing_until_the_first_edit(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    visual.run_until_parked();
    let editing = reader
        .editing_snapshot(visual)
        .expect("positive control: Edit by default");
    assert!(!editing.owns_lock, "opening is not editing");
    assert!(!editing.dirty && !editing.has_pending_revision);
    assert!(!editing.save_pending && !editing.autosaving);
    assert!(!editing.recovery_pending);
    // Another window (or process) can still edit the note.
    let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
    drop(other);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
    assert!(
        std::fs::read_dir(drafts(&temp)).unwrap().all(|entry| entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|e| e == "lock")),
        "no recovery journal was written"
    );
    // Typing takes ownership.
    visual.simulate_input("x");
    visual.run_until_parked();
    let editing = reader.editing_snapshot(visual).unwrap();
    assert!(editing.owns_lock, "the first edit takes the note");
    assert!(okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).is_err());
}

#[gpui::test]
fn first_edit_after_another_window_took_the_note_returns_to_read(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    assert!(reader.editing_snapshot(visual).is_some());
    let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
    visual.simulate_input("lost");
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "first.md");
    assert!(reader.editing_snapshot(visual).is_none(), "back to Read");
    let notice = reader.link_notice(visual).expect("the reason is shown");
    assert!(notice.contains("being edited"), "{notice}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# First\n\nOne.\n");
    drop(other);
}

#[gpui::test]
fn note_another_window_edits_opens_in_read_with_notice(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/second.md");
    let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
    open(&reader, visual, "second.md");
    assert_eq!(reader.current_rel(visual), "second.md");
    assert!(reader.editing_snapshot(visual).is_none());
    let notice = reader
        .link_notice(visual)
        .expect("being edited elsewhere is shown");
    assert!(notice.contains("being edited"), "{notice}");
    drop(other);
    open(&reader, visual, "second.md");
    assert_open(&reader, visual, "second.md", true);
}

#[gpui::test]
fn automatic_edit_is_not_saved_as_the_session_mode(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    assert_open(&reader, visual, "first.md", true);
    let root = reader.vault_root(visual);
    visual.update(|_, cx| {
        let (note, source) = app::saved_layout(&root, cx);
        assert_eq!(note, "first.md");
        assert!(!source, "an automatic Edit is not a choice to restore");
    });
    // Relaunch: the saved note opens by the setting, and a code, data or
    // text file opened next stays in Read.
    let (relaunched, visual) = window(&temp, None, cx);
    assert_open(&relaunched, visual, "first.md", true);
    for file in ["tool.py", "table.csv", "plain.txt"] {
        open(&relaunched, visual, file);
        assert_open(&relaunched, visual, file, false);
    }
}

#[cfg(unix)]
#[gpui::test]
fn read_only_note_opens_in_read_quietly(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let folder = temp.path().join("vault");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let writable = rustix::fs::access(&folder, rustix::fs::Access::WRITE_OK).is_ok();
    open(&reader, visual, "second.md");
    let state = (
        reader.current_rel(visual),
        reader.editing_snapshot(visual).is_some(),
        reader.link_notice(visual).is_some(),
    );
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if writable {
        return; // Running as a user that ignores permissions.
    }
    assert_eq!(
        state,
        ("second.md".into(), false, false),
        "Read, without a notice"
    );
    open(&reader, visual, "third.md");
    assert_open(&reader, visual, "third.md", true);
}

/// What runs in the same UI turn as the first keystroke, before the input's
/// own mutation event reaches the Reader.
#[derive(Clone, Copy, Debug)]
enum Before {
    Blur,
    WatcherRefresh,
}

/// Insert `text` at the start and run `before` in the same update, so the
/// capture path runs before the SourceMutation subscriber (#2817 review).
fn type_then(
    reader: &NoteOpenModeReader,
    visual: &mut VisualTestContext,
    text: &str,
    before: Before,
) {
    match before {
        Before::Blur => reader.type_then_blur(text, visual),
        Before::WatcherRefresh => reader.type_then_watcher_refresh(text, visual),
    }
}

fn settle(visual: &mut VisualTestContext) {
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(3));
    visual.run_until_parked();
}

fn assert_refused(
    reader: &NoteOpenModeReader,
    visual: &mut VisualTestContext,
    path: &Path,
    typed: &str,
) {
    assert_eq!(reader.current_rel(visual), "first.md");
    let editing = reader.editing_snapshot(visual);
    assert!(
        editing.is_none(),
        "the refused editor returns to Read: {:?}",
        editing.map(|e| (e.owns_lock, e.value))
    );
    let notice = reader.link_notice(visual).expect("the reason is shown");
    assert!(notice.contains("being edited"), "{notice}");
    assert!(
        !reader.note_source_contains(typed, visual),
        "the refused keystroke is not shown"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "# First\n\nOne.\n");
}

#[gpui::test]
fn first_edit_captured_by_blur_or_refresh_first_takes_ownership(cx: &mut TestAppContext) {
    for before in [Before::Blur, Before::WatcherRefresh] {
        let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
        let path = temp.path().join("vault/first.md");
        type_then(&reader, visual, "mine ", before);
        let editing = reader
            .editing_snapshot(visual)
            .expect("{before:?}: still editing");
        assert!(editing.owns_lock, "{before:?}: captured only once owned");
        assert!(
            !editing.save_failed,
            "{before:?}: recovery accepted the edit"
        );
        reader.save_source_in_background(visual);
        settle(visual);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "mine # First\n\nOne.\n",
            "{before:?}: the edit is saved"
        );
    }
}

#[gpui::test]
fn first_edit_captured_by_blur_or_refresh_first_is_refused_when_taken(cx: &mut TestAppContext) {
    for before in [Before::Blur, Before::WatcherRefresh] {
        let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
        let path = temp.path().join("vault/first.md");
        let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
        type_then(&reader, visual, "mine ", before);
        assert_refused(&reader, visual, &path, "mine");
        drop(other);
    }
}

fn ime_commit(reader: &NoteOpenModeReader, visual: &mut VisualTestContext) {
    let input = reader.editing_input(visual).unwrap();
    visual.update(|window, cx| input.focus_handle(cx).focus(window, cx));
    visual.run_until_parked();
    input.update_in(visual, |i, window, cx| {
        i.replace_and_mark_text_in_range(Some(0..0), "か", Some(1..1), window, cx)
    });
    visual.run_until_parked();
    input.update_in(visual, |i, window, cx| {
        let marked = i.marked_text_range(window, cx);
        if marked.is_some() {
            i.replace_text_in_range(marked, "漢", window, cx)
        }
    });
    visual.run_until_parked();
}

/// The test clipboard, read the way the note editor's exact provider reads
/// the system clipboard (the platform clipboard is not reachable in tests).
struct Clipboard(&'static str);
impl gpui_component::input::clipboard::ExactClipboardProvider for Clipboard {
    fn read_text_now(
        &self,
        _: &App,
    ) -> Option<Result<Option<String>, gpui_component::input::clipboard::ClipboardReadError>> {
        Some(Ok(Some(self.0.into())))
    }
    fn read_text(
        &self,
        _: gpui_component::input::clipboard::ClipboardReadRequest,
        _: &App,
    ) -> Task<Result<Option<String>, gpui_component::input::clipboard::ClipboardReadError>> {
        Task::ready(Ok(Some(self.0.into())))
    }
}

fn paste(reader: &NoteOpenModeReader, visual: &mut VisualTestContext) {
    let input = reader.editing_input(visual).unwrap();
    input.update_in(visual, |input, window, cx| {
        input.set_exact_clipboard_provider(Some(Arc::new(Clipboard("pasted "))), cx);
        input.set_selected_range(0..0, cx);
        input.focus_handle(cx).focus(window, cx);
        window.activate_window();
    });
    visual.dispatch_action(gpui_component::input::Paste);
    visual.run_until_parked();
}

#[gpui::test]
fn ime_commit_or_paste_as_first_input_takes_ownership(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    ime_commit(&reader, visual);
    assert!(
        reader.editing_snapshot(visual).unwrap().owns_lock,
        "IME composition owns"
    );
    reader.save_source_in_background(visual);
    settle(visual);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "漢# First\n\nOne.\n"
    );

    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    paste(&reader, visual);
    let editing = reader.editing_snapshot(visual).unwrap();
    assert!(
        editing.value.contains("pasted"),
        "positive control: the paste reached the editor: {:?}",
        editing.value
    );
    assert!(editing.owns_lock, "paste owns");
    reader.save_source_in_background(visual);
    settle(visual);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "pasted # First\n\nOne.\n"
    );
}

#[gpui::test]
fn ime_commit_or_paste_as_first_input_is_refused_when_taken(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
    ime_commit(&reader, visual);
    assert_refused(&reader, visual, &path, "か");
    drop(other);

    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
    paste(&reader, visual);
    assert_refused(&reader, visual, &path, "pasted");
    drop(other);
}

#[gpui::test]
fn refused_first_edit_keeps_the_place_in_read(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    visual.simulate_resize(size(px(1000.), px(600.)));
    let long: String = (1..=200).map(|n| format!("Paragraph {n}.\n\n")).collect();
    std::fs::write(
        temp.path().join("vault/long.md"),
        format!("# Long\n\n{long}"),
    )
    .unwrap();
    let path = temp.path().join("vault/long.md");
    open(&reader, visual, "long.md");
    let input = reader.editing_input(visual).expect("Edit by default");
    input.update(visual, |input, cx| {
        // Caret and view far down: typing keeps the caret in view.
        let at = input.value().find("Paragraph 150.").unwrap();
        input.set_selected_range(at..at, cx);
        input.scroll_line_to_top(300, cx);
    });
    visual.run_until_parked();
    let top = input.read_with(visual, |input, _| input.top_visible_line().unwrap());
    assert!(
        top > 200,
        "positive control: the editor scrolled to line {top}"
    );
    let other = okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).unwrap();
    visual.simulate_input("x");
    visual.run_until_parked();
    assert!(reader.editing_snapshot(visual).is_none());
    let block = reader.read_scroll_block(visual);
    assert!(
        block > 80,
        "Read opens near the editor's place, block {block}"
    );
    assert!(reader.link_notice(visual).unwrap().contains("being edited"));
    assert!(!std::fs::read_to_string(&path).unwrap().contains('x'));
    drop(other);
}

fn assert_untouched(reader: &NoteOpenModeReader, visual: &mut VisualTestContext, why: &str) {
    let editing = reader.editing_snapshot(visual).expect("still in Edit");
    assert!(!editing.owns_lock, "{why}: no ownership");
    assert!(!editing.dirty, "{why}: not dirty");
    assert!(!editing.has_pending_revision, "{why}: no pending revision");
    assert!(!editing.recovery_pending, "{why}: no recovery scheduled");
    assert!(
        !editing.autosaving && !editing.save_pending,
        "{why}: no autosave scheduled"
    );
}

#[gpui::test]
fn watcher_adoption_of_equal_text_keeps_an_untouched_editor_clean(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    assert_untouched(&reader, visual, "positive control after open");
    // The watcher's clean adoption replaces the native buffer with the same
    // bytes in a new revision.
    let text = std::fs::read_to_string(&path).unwrap();
    reader.replace_clean_source(text, visual);
    visual.run_until_parked();
    assert_untouched(&reader, visual, "after an equal-text watcher adoption");
    reader.save_source_in_background(visual);
    settle(visual);
    assert_untouched(&reader, visual, "after blur");
}

#[gpui::test]
fn equal_text_input_takes_nothing(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(Some(NoteOpenMode::Edit), cx);
    let path = temp.path().join("vault/first.md");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    // Input events that leave the text equal: a character replaced by
    // itself, and an empty insertion (as an Undo with nothing to undo).
    for (range, text) in [(2..3, "F"), (0..0, "")] {
        reader.replace_text_and_save(range, text, visual);
        visual.run_until_parked();
        assert_eq!(
            reader.editing_snapshot(visual).unwrap().value,
            "# First\n\nOne.\n",
            "positive control: the input event left the text equal"
        );
        assert_untouched(&reader, visual, "equal-text input");
    }
    assert!(okilum_core::file_editor::FileEditor::open(&path, &drafts(&temp)).is_ok());
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
}
