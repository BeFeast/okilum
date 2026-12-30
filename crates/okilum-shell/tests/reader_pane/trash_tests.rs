//! #4463: moving a note to the Trash looks at the editors of every pane of
//! every window, not only at the active pane.
use ::core::prelude::v1::test;
use gpui::{px, size, Modifiers, TestAppContext, VisualTestContext};
use okilum_core::file_editor::FileEditor;
use okilum_shell::{
    reader_editor_note_open_mode_fixture::{init, NoteOpenMode},
    reader_pane_fixture::PaneReader,
};
use std::path::PathBuf;
use std::time::Duration;

const A: &str = "# A\n\nBody A.\n";

struct Case {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Case {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("notes");
        std::fs::create_dir_all(root.join("F")).unwrap();
        for (name, text) in [
            ("A.md", A),
            ("B.md", "# B\n\nBody B.\n"),
            ("C.md", "# C\n\nBody C.\n"),
            ("F/D.md", "# D\n\nBody D.\n"),
            ("F/E.md", "# E\n\nBody E.\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        Self { dir, root }
    }

    fn window<'a>(
        &self,
        cx: &'a mut TestAppContext,
        left: &str,
        right: &str,
    ) -> (PaneReader, &'a mut VisualTestContext) {
        let (reader, visual) = PaneReader::open(
            cx,
            self.root.clone(),
            Some(left.into()),
            self.dir.path().join("state"),
            self.dir.path().join("index"),
            true,
        );
        visual.simulate_resize(size(px(1200.), px(800.)));
        settle(visual);
        reader.open_beside(visual, right);
        settle(visual);
        assert_eq!(reader.other_rel(visual), left);
        assert_eq!(reader.current_rel(visual), right);
        (reader, visual)
    }

    fn file(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(rel)).ok()
    }

    fn trace(&self, reader: &PaneReader, visual: &mut VisualTestContext, path: &str) -> String {
        let drafts = self.dir.path().join("state/editor-drafts");
        format!(
            "file {:?}; draft {:?}; active {} {:?}; other {} {:?}; notice {:?}",
            self.file(path),
            FileEditor::unsaved_draft_text(&self.root.join(path), &drafts)
                .map_err(|error| format!("{error:#}")),
            reader.current_rel(visual),
            reader.editing_value(visual),
            reader.other_rel(visual),
            reader.other_editing_value(visual),
            reader.shown_notice(visual),
        )
    }
}

fn settle(visual: &mut VisualTestContext) {
    for _ in 0..12 {
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
    }
}

fn wait_confirm(visual: &mut VisualTestContext) {
    for _ in 0..40 {
        visual.executor().advance_clock(Duration::from_millis(50));
        visual.run_until_parked();
        if visual.debug_bounds("confirm-trash").is_some() {
            return;
        }
    }
    panic!("incoming links require confirmation");
}

fn click_confirm(visual: &mut VisualTestContext) {
    let bounds = visual
        .debug_bounds("confirm-trash")
        .expect("incoming links require confirmation");
    visual.simulate_click(bounds.center(), Modifiers::default());
}

fn edit_other(reader: &PaneReader, visual: &mut VisualTestContext, typed: &str) {
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, typed);
    reader.focus_other_pane(visual);
}

/// The other pane edited the note: Trash saves it, closes that editor, and
/// Undo brings the saved text back so the pane can edit again.
#[gpui::test]
fn issue4463_an_edited_note_of_the_other_pane_is_saved_and_trashed(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    let text = format!("one {A}");
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
    assert_eq!(reader.other_rel(visual), "", "{trace}");
    assert_eq!(reader.current_rel(visual), "B.md", "{trace}");
    reader.undo_last_trash(visual);
    settle(visual);
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md").as_deref(), Some(text.as_str()), "{trace}");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.open_note(visual, "A.md");
    settle(visual);
    if reader.editing_value(visual).is_none() {
        reader.toggle_source(visual);
    }
    reader.type_text(visual, "later ");
    settle(visual);
    settle(visual);
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), Some(format!("later {text}")), "{trace}");
}

/// "Open notes in: Edit" and nothing typed: no lock, so Trash must still close
/// the editor that would otherwise stay at a path without a file.
#[gpui::test]
fn issue4463_an_editor_opened_by_default_closes_when_its_note_is_trashed(cx: &mut TestAppContext) {
    let case = Case::new();
    let state = case.dir.path().join("state");
    cx.update(|cx| init(&state, Some(NoteOpenMode::Edit), cx));
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    assert_eq!(
        reader.other_editing_value(visual).as_deref(),
        Some(A),
        "control: an editor nobody typed in"
    );
    reader.delete_path(visual, "A.md");
    settle(visual);
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
    reader.undo_last_trash(visual);
    settle(visual);
    assert_eq!(case.file("A.md").as_deref(), Some(A), "{trace}");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.open_note(visual, "A.md");
    settle(visual);
    reader.type_text(visual, "later ");
    settle(visual);
    settle(visual);
    let after = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), Some(format!("later {A}")), "{after}");
}

/// A note that is only read in the other pane does not block Trash.
#[gpui::test]
fn issue4463_a_note_only_read_in_the_other_pane_does_not_block(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    assert!(
        reader.other_editing_value(visual).is_none(),
        "control: read"
    );
    reader.delete_path(visual, "A.md");
    settle(visual);
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(reader.shown_notice(visual), None, "{trace}");
}

/// The same note in both panes: edited on the left, deleted from the right.
#[gpui::test]
fn issue4463_the_same_note_in_both_panes_is_trashed_from_the_other(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "A.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    let text = format!("one {A}");
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(reader.editing_value(visual), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
    assert_eq!(reader.current_rel(visual), "", "{trace}");
    assert_eq!(reader.other_rel(visual), "", "{trace}");
    reader.undo_last_trash(visual);
    settle(visual);
    assert_eq!(case.file("A.md").as_deref(), Some(text.as_str()), "{trace}");
}

/// A folder with several notes open in the two panes.
#[gpui::test]
fn issue4463_a_folder_with_open_notes_in_both_panes_is_trashed(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "F/D.md", "F/E.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.start_editing(visual, "two ");
    settle(visual);
    reader.delete_path(visual, "F");
    settle(visual);
    let trace = case.trace(&reader, visual, "F/D.md");
    assert_eq!(case.file("F/D.md"), None, "{trace}");
    assert_eq!(case.file("F/E.md"), None, "{trace}");
    assert_eq!(reader.editing_value(visual), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
    reader.undo_last_trash(visual);
    settle(visual);
    assert_eq!(case.file("F/D.md").as_deref(), Some("one # D\n\nBody D.\n"));
    assert_eq!(case.file("F/E.md").as_deref(), Some("two # E\n\nBody E.\n"));
}

/// A file that is not Markdown, edited over a note in the other pane.
#[gpui::test]
fn issue4463_a_non_markdown_file_edited_in_the_other_pane_is_trashed(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("X.rs"), "fn x() {}\n").unwrap();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.show_file(visual, "X.rs");
    settle(visual);
    reader.start_editing(visual, "// one\n");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.delete_path(visual, "X.rs");
    settle(visual);
    let text = "// one\nfn x() {}\n";
    assert_eq!(
        case.file("X.rs"),
        None,
        "{}",
        case.trace(&reader, visual, "X.rs")
    );
    assert_eq!(reader.other_editing_value(visual), None);
    reader.undo_last_trash(visual);
    settle(visual);
    assert_eq!(case.file("X.rs").as_deref(), Some(text));
}

/// The note cannot be saved: nothing is deleted, and the notice names it.
#[gpui::test]
fn issue4463_a_conflict_in_the_other_pane_stops_the_trash(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, "mine ");
    std::fs::write(case.root.join("A.md"), "theirs").unwrap();
    reader.focus_other_pane(visual);
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    let mine = format!("mine {A}");
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md").as_deref(), Some("theirs"), "{trace}");
    assert_eq!(reader.other_editing_value(visual).as_ref(), Some(&mine));
    let notice = reader.shown_notice(visual).expect("a notice");
    assert!(notice.contains("“A.md”"), "{trace}");
    assert!(notice.contains("the other pane"), "{trace}");
}

/// The edited note is in the inactive pane of another window.
#[gpui::test]
fn issue4463_the_other_pane_of_another_window_is_saved_and_trashed(cx: &mut TestAppContext) {
    let case = Case::new();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let (trasher, other) = case.window(&mut second, "C.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    trasher.delete_path(other, "A.md");
    settle(other);
    let text = format!("one {A}");
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
    trasher.undo_last_trash(other);
    settle(other);
    settle(visual);
    assert_eq!(case.file("A.md").as_deref(), Some(text.as_str()), "{trace}");
}

/// Redo of Trash uses the same guarded path.
#[gpui::test]
fn issue4463_redo_saves_and_closes_the_other_panes_editor(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    reader.undo_last_trash(visual);
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    reader.open_note(visual, "A.md");
    settle(visual);
    if reader.editing_value(visual).is_none() {
        reader.toggle_source(visual);
    }
    reader.type_text(visual, "two ");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.redo_last_trash(visual);
    settle(visual);
    let text = format!("two one {A}");
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
    reader.undo_last_trash(visual);
    settle(visual);
    assert_eq!(case.file("A.md").as_deref(), Some(text.as_str()), "{trace}");
}

/// Undo of a creation uses the same guarded path.
#[gpui::test]
fn issue4463_undo_of_creation_closes_the_other_panes_editor(cx: &mut TestAppContext) {
    let case = Case::new();
    let created = "# New\n";
    std::fs::write(case.root.join("New.md"), created).unwrap();
    let state = case.dir.path().join("state");
    cx.update(|cx| init(&state, Some(NoteOpenMode::Edit), cx));
    let (reader, visual) = case.window(cx, "New.md", "B.md");
    assert_eq!(
        reader.other_editing_value(visual).as_deref(),
        Some(created),
        "control: an editor nobody typed in"
    );
    reader.delete_path(visual, "New.md");
    settle(visual);
    let trace = case.trace(&reader, visual, "New.md");
    assert_eq!(case.file("New.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
}

/// A batch of items: each move to the Trash uses the same guarded path.
#[gpui::test]
fn issue4463_a_batch_saves_and_closes_editors_of_the_other_pane(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    reader.delete_path(visual, "C.md");
    settle(visual);
    let trace = case.trace(&reader, visual, "A.md");
    assert_eq!(case.file("A.md"), None, "{trace}");
    assert_eq!(case.file("C.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual), None, "{trace}");
}

/// Text typed in another window while the link question is open must keep
/// the note and stay in that editor.
#[gpui::test]
fn issue4463_text_typed_during_the_link_question_is_kept(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("Ref.md"), "See [[A]].\n").unwrap();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let (trasher, other) = case.window(&mut second, "C.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    settle(other);
    trasher.delete_path(other, "A.md");
    wait_confirm(other);
    reader.focus_other_pane(visual);
    settle(visual);
    reader.type_text(visual, "during ");
    click_confirm(other);
    other.run_until_parked();
    let notice = trasher.shown_notice(other).expect("a notice");
    assert!(notice.contains("“A.md”"), "{notice}");
    settle(other);
    settle(visual);
    let kept = format!("during one {A}");
    let trace = case.trace(&reader, visual, "A.md");
    assert!(case.file("A.md").is_some(), "{trace}");
    assert_eq!(
        reader.editing_value(visual).as_deref(),
        Some(kept.as_str()),
        "{trace}"
    );
}

/// `X.rs` edited over `A.md` stays when `A.md` goes to the Trash.
#[gpui::test]
fn issue4463_a_file_shown_over_the_trashed_note_keeps_its_editor(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("X.rs"), "fn x() {}\n").unwrap();
    let (reader, visual) = case.window(cx, "B.md", "A.md");
    reader.show_file(visual, "X.rs");
    settle(visual);
    reader.start_editing(visual, "// keep\n");
    settle(visual);
    assert_eq!(reader.selected_file(visual), "X.rs");
    assert_eq!(reader.current_rel(visual), "A.md");
    reader.delete_path(visual, "A.md");
    settle(visual);
    let text = "// keep\nfn x() {}\n";
    assert_eq!(case.file("A.md"), None);
    assert_eq!(case.file("X.rs").as_deref(), Some(text));
    assert_eq!(reader.selected_file(visual), "X.rs");
    assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
    assert_ne!(reader.current_rel(visual), "A.md");
}

/// The same overlay in the inactive pane.
#[gpui::test]
fn issue4463_a_file_shown_over_the_note_in_the_other_pane_keeps_its_editor(
    cx: &mut TestAppContext,
) {
    let case = Case::new();
    std::fs::write(case.root.join("X.rs"), "fn x() {}\n").unwrap();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.show_file(visual, "X.rs");
    settle(visual);
    reader.start_editing(visual, "// keep\n");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    let text = "// keep\nfn x() {}\n";
    assert_eq!(case.file("A.md"), None);
    assert_eq!(reader.other_editing_value(visual).as_deref(), Some(text));
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.selected_file(visual), "X.rs");
    assert_ne!(reader.current_rel(visual), "A.md");
}

/// The overlay in another window keeps its editor when this window trashes the note.
#[gpui::test]
fn issue4463_a_file_shown_over_the_note_in_another_window_keeps_its_editor(
    cx: &mut TestAppContext,
) {
    let case = Case::new();
    std::fs::write(case.root.join("X.rs"), "fn x() {}\n").unwrap();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "B.md", "A.md");
    let (trasher, other) = case.window(&mut second, "C.md", "B.md");
    reader.show_file(visual, "X.rs");
    settle(visual);
    reader.start_editing(visual, "// keep\n");
    settle(visual);
    trasher.delete_path(other, "A.md");
    settle(other);
    settle(visual);
    let text = "// keep\nfn x() {}\n";
    assert_eq!(case.file("A.md"), None);
    assert_eq!(reader.selected_file(visual), "X.rs");
    assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
    assert_ne!(reader.current_rel(visual), "A.md");
}

/// A refused Trash leaves the overlay editor where it is.
#[gpui::test]
fn issue4463_a_refused_trash_keeps_the_overlay_editor(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("X.rs"), "fn x() {}\n").unwrap();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "B.md", "A.md");
    let (editor, other) = case.window(&mut second, "A.md", "C.md");
    reader.show_file(visual, "X.rs");
    settle(visual);
    reader.start_editing(visual, "// keep\n");
    settle(visual);
    editor.focus_other_pane(other);
    settle(other);
    editor.start_editing(other, "mine ");
    std::fs::write(case.root.join("A.md"), "theirs").unwrap();
    reader.delete_path(visual, "A.md");
    settle(visual);
    settle(other);
    let text = "// keep\nfn x() {}\n";
    assert_eq!(case.file("A.md").as_deref(), Some("theirs"));
    assert_eq!(reader.selected_file(visual), "X.rs");
    assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
}

/// A retained deleted note in the other pane stays the only copy of its text.
#[gpui::test]
fn issue4463_a_retained_deleted_note_in_the_other_pane_is_kept(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let old = A;
    reader.focus_other_pane(visual);
    settle(visual);
    std::fs::remove_file(case.root.join("A.md")).unwrap();
    assert!(reader.track_deleted_note(visual));
    std::fs::write(case.root.join("A.md"), "# A\n\nreturned.\n").unwrap();
    assert!(reader.track_deleted_note(visual));
    assert_eq!(reader.note_source(visual), old);
    reader.focus_other_pane(visual);
    settle(visual);
    reader.delete_path(visual, "A.md");
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert!(
        visual.debug_bounds("deleted-note-cancel").is_none(),
        "no question about a note that is not the active one"
    );
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert_eq!(reader.note_source(visual), old);
    assert!(reader.deleted_current(visual));
}

/// Closing the inactive pane leaves the title and Contents of the active note.
#[gpui::test]
fn issue4463_the_active_note_keeps_its_title_and_contents(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let title = reader.title_note(visual);
    let headings = reader.outline_list_count(visual);
    assert!(title.is_some(), "control: the window shows a title");
    assert!(headings > 0, "control: Contents lists the heading");
    reader.delete_path(visual, "A.md");
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert_eq!(reader.other_rel(visual), "");
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(reader.title_note(visual), title);
    assert_eq!(reader.outline_len(visual), headings);
    assert_eq!(reader.outline_list_count(visual), headings);
}

/// A note with damaged UTF-8 keeps its banner when the note beside it goes.
#[gpui::test]
fn issue4463_a_damaged_active_note_keeps_its_banner(cx: &mut TestAppContext) {
    let case = Case::new();
    let damaged = b"# B\n\nBody \xff B.\n";
    std::fs::write(case.root.join("B.md"), damaged).unwrap();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let banner = "note-encoding-notice";
    assert!(visual.debug_bounds(banner).is_some(), "control: the banner");
    reader.delete_path(visual, "A.md");
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert!(visual.debug_bounds(banner).is_some());
    reader.toggle_source(visual);
    settle(visual);
    assert_eq!(reader.editing_value(visual), None);
    assert_eq!(std::fs::read(case.root.join("B.md")).unwrap(), damaged);
}

/// A move that fails after the editors were taken gives them back, in this
/// window and in another one.
#[gpui::test]
fn issue4463_a_failed_trash_gives_the_editors_back(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("Ref.md"), "See [[F/D]].\n").unwrap();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "F/D.md", "B.md");
    let (editor, other) = case.window(&mut second, "F/E.md", "C.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    edit_other(&editor, other, "two ");
    settle(other);
    settle(visual);
    let d = reader
        .other_editing_value(visual)
        .expect("control: D edited");
    let e = editor
        .other_editing_value(other)
        .expect("control: E edited");
    reader.delete_path(visual, "F");
    wait_confirm(visual);
    std::fs::write(case.root.join("F/New.md"), "new\n").unwrap();
    click_confirm(visual);
    settle(visual);
    settle(other);
    assert_eq!(case.file("F/D.md"), Some(d.clone()));
    assert_eq!(case.file("F/E.md"), Some(e.clone()));
    assert_eq!(reader.other_editing_value(visual), Some(d));
    assert_eq!(editor.other_editing_value(other), Some(e));
    reader.focus_other_pane(visual);
    settle(visual);
    reader.type_text(visual, "more ");
    settle(visual);
    assert!(case.file("F/D.md").unwrap().contains("more "));
}

/// An editor closed while the link question is open no longer protects its
/// note, so the move has to: another program editing it stops the Trash.
#[gpui::test]
fn issue4463_a_note_closed_during_the_link_question_is_reserved(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("Ref.md"), "See [[F/D]].\n").unwrap();
    let (reader, visual) = case.window(cx, "F/D.md", "F/E.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.start_editing(visual, "two ");
    settle(visual);
    let d = reader.other_editing_value(visual);
    assert!(d.is_some(), "control: D is edited");
    reader.delete_path(visual, "F");
    wait_confirm(visual);
    reader.toggle_source(visual);
    visual.run_until_parked();
    assert_eq!(reader.editing_value(visual), None, "control: E is closed");
    let drafts = case.dir.path().join("state/editor-drafts");
    let lock = FileEditor::reserve_destination(&case.root.join("F/E.md"), &drafts)
        .expect("control: the closed editor released its lock");
    click_confirm(visual);
    settle(visual);
    assert!(case.file("F/E.md").is_some(), "another program edits E");
    assert_eq!(reader.other_editing_value(visual), d);
    drop(lock);
}

fn list_notes(reader: &PaneReader, visual: &mut VisualTestContext, paths: &[&str]) {
    for &path in paths {
        reader.open_note(visual, path);
        settle(visual);
        reader.start_editing(visual, "edited ");
        settle(visual);
        reader.toggle_source(visual);
        settle(visual);
    }
}

/// #4484: a trashed note leaves Open / Drafts and comes back on Undo (and Redo).
#[gpui::test]
fn issue4484_trashed_note_leaves_open_drafts_and_returns_on_undo(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    reader.delete_path(visual, "A.md");
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert!(reader.listed_notes(visual).is_empty());
    reader.undo_last_trash(visual);
    settle(visual);
    assert!(case.file("A.md").is_some());
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    reader.redo_last_trash(visual);
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert!(reader.listed_notes(visual).is_empty());
    reader.undo_last_trash(visual);
    settle(visual);
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
}

/// #4484: trashing a folder removes every trashed note under it, keeps an
/// already-missing child with a recovery draft untouched on disk and listed,
/// and Undo brings the trashed rows back.
#[gpui::test]
fn issue4484_trashed_folder_updates_open_drafts_and_keeps_recovery_draft(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("F/Missing.md"), "# Missing\n").unwrap();
    let (reader, visual) = case.window(cx, "B.md", "C.md");
    list_notes(
        &reader,
        visual,
        &["B.md", "F/D.md", "F/E.md", "F/Missing.md"],
    );
    reader.open_note(visual, "C.md");
    settle(visual);
    let original = ["F/Missing.md", "F/E.md", "F/D.md", "B.md"];
    assert_eq!(reader.listed_notes(visual), original);
    let missing = case.root.join("F/Missing.md");
    let drafts = case.dir.path().join("state/editor-drafts");
    {
        let mut draft = FileEditor::open(&missing, &drafts).unwrap();
        draft.set_text("only surviving copy".into()).unwrap();
    }
    std::fs::remove_file(&missing).unwrap();
    let recovery = || {
        FileEditor::waiting_draft_text(&missing, &drafts)
            .unwrap()
            .unwrap()
    };
    assert_eq!(recovery(), "only surviving copy");
    reader.delete_path(visual, "F");
    settle(visual);
    assert_eq!(case.file("F/D.md"), None);
    assert_eq!(case.file("F/E.md"), None);
    assert_eq!(reader.listed_notes(visual), ["F/Missing.md", "B.md"]);
    assert_eq!(recovery(), "only surviving copy");
    reader.undo_last_trash(visual);
    settle(visual);
    assert!(case.file("F/D.md").is_some());
    assert!(case.file("F/E.md").is_some());
    assert_eq!(reader.listed_notes(visual), original);
    assert_eq!(recovery(), "only surviving copy");
}

/// #4484: trashing a note removes its row in another window that lists it, and
/// Undo restores the row in both windows.
#[gpui::test]
fn issue4484_trashed_note_updates_open_drafts_in_second_window_and_undo(cx: &mut TestAppContext) {
    let case = Case::new();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let (trasher, other) = case.window(&mut second, "C.md", "B.md");
    list_notes(&reader, visual, &["B.md", "A.md"]);
    reader.open_note(visual, "C.md");
    settle(visual);
    list_notes(&trasher, other, &["C.md", "A.md"]);
    trasher.open_note(other, "B.md");
    settle(other);
    assert_eq!(reader.listed_notes(visual), ["A.md", "B.md"]);
    assert_eq!(trasher.listed_notes(other), ["A.md", "C.md"]);
    trasher.delete_path(other, "A.md");
    settle(other);
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert_eq!(reader.listed_notes(visual), ["B.md"]);
    assert_eq!(trasher.listed_notes(other), ["C.md"]);
    trasher.undo_last_trash(other);
    settle(other);
    settle(visual);
    assert!(case.file("A.md").is_some());
    assert_eq!(reader.listed_notes(visual), ["A.md", "B.md"]);
    assert_eq!(trasher.listed_notes(other), ["A.md", "C.md"]);
}

/// #4484: a retained copy of a deleted note keeps its Open / Drafts row in the
/// window that still shows it, while another window drops the trashed row.
#[gpui::test]
fn issue4484_retained_deleted_note_keeps_its_open_drafts_row(cx: &mut TestAppContext) {
    let case = Case::new();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let (trasher, other) = case.window(&mut second, "C.md", "B.md");
    list_notes(&trasher, other, &["A.md"]);
    trasher.open_note(other, "B.md");
    settle(other);
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, "one ");
    settle(visual);
    reader.toggle_source(visual);
    settle(visual);
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    assert_eq!(trasher.listed_notes(other), ["A.md"]);
    std::fs::remove_file(case.root.join("A.md")).unwrap();
    assert!(reader.track_deleted_note(visual));
    std::fs::write(case.root.join("A.md"), "# A\n\nreturned.\n").unwrap();
    assert!(reader.track_deleted_note(visual));
    reader.focus_other_pane(visual);
    settle(visual);
    trasher.delete_path(other, "A.md");
    settle(other);
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    assert!(trasher.listed_notes(other).is_empty());
    reader.focus_other_pane(visual);
    settle(visual);
    assert!(reader.deleted_current(visual));
}

/// #4484: a refused or partly failed Trash removes only the rows of notes that
/// actually moved to Trash.
#[gpui::test]
fn issue4484_refused_and_partly_failed_trash_removes_only_trashed_rows(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "B.md", "C.md");
    list_notes(&reader, visual, &["A.md", "B.md"]);
    reader.open_note(visual, "C.md");
    settle(visual);
    assert_eq!(reader.listed_notes(visual), ["B.md", "A.md"]);
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, "mine ");
    std::fs::write(case.root.join("B.md"), "theirs").unwrap();
    reader.focus_other_pane(visual);
    settle(visual);
    // Refused Trash: B.md has a conflict, so neither disk nor Open / Drafts changes.
    reader.delete_path(visual, "B.md");
    settle(visual);
    assert_eq!(case.file("B.md").as_deref(), Some("theirs"));
    assert_eq!(reader.listed_notes(visual), ["B.md", "A.md"]);
    // Partly failed sequence: A.md succeeds, B.md is still refused.
    reader.delete_path(visual, "A.md");
    settle(visual);
    reader.delete_path(visual, "B.md");
    settle(visual);
    assert_eq!(case.file("A.md"), None);
    assert_eq!(case.file("B.md").as_deref(), Some("theirs"));
    assert_eq!(reader.listed_notes(visual), ["B.md"]);
}

fn click_dont_save(visual: &mut VisualTestContext) {
    for _ in 0..40 {
        visual.executor().advance_clock(Duration::from_millis(50));
        visual.run_until_parked();
        if let Some(bounds) = visual.debug_bounds("deleted-note-dont-save") {
            visual.simulate_click(bounds.center(), Modifiers::default());
            settle(visual);
            return;
        }
    }
    panic!("expected Save this note's contents? dialog with Don't Save");
}

/// #4495: leaving a retained Read copy with Don't Save removes its Open / Drafts
/// row when the file is gone and no recovery draft exists.
#[gpui::test]
fn issue4495_dont_save_retained_read_copy_removes_open_drafts_row(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "B.md", "A.md");
    list_notes(&reader, visual, &["A.md"]);
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    assert_eq!(reader.editing_value(visual), None, "control: Read mode");
    std::fs::remove_file(case.root.join("A.md")).unwrap();
    assert!(reader.track_deleted_note(visual));
    std::fs::write(case.root.join("A.md"), "# A\n\nreturned.\n").unwrap();
    assert!(reader.track_deleted_note(visual));
    reader.delete_path(visual, "A.md");
    click_dont_save(visual);
    assert_eq!(case.file("A.md"), None);
    assert!(!reader.deleted_current(visual));
    assert!(
        reader.listed_notes(visual).is_empty(),
        "row should go after Don't Save leaves no file or recovery draft"
    );
}

/// #4495: leaving a retained copy with Don't Save keeps its Open / Drafts row
/// when an editor's recovery draft is kept, and also when the file is still on disk.
#[gpui::test]
fn issue4495_dont_save_retained_editor_with_recovery_draft_keeps_open_drafts_row(
    cx: &mut TestAppContext,
) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "B.md", "A.md");
    reader.start_editing(visual, "unsaved ");
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    std::fs::remove_file(case.root.join("A.md")).unwrap();
    assert!(reader.track_deleted_note(visual));
    reader.open_note(visual, "C.md");
    click_dont_save(visual);
    let drafts = case.dir.path().join("state/editor-drafts");
    assert!(
        FileEditor::waiting_draft_text(&case.root.join("A.md"), &drafts)
            .unwrap()
            .is_some(),
        "control: recovery draft is kept on disk"
    );
    assert_eq!(
        reader.listed_notes(visual),
        ["A.md"],
        "row stays while a recovery draft is kept"
    );

    // Control: a Read copy whose replacement file is still on disk (Disk::Different)
    // keeps its row after Don't Save.
    if reader.editing_value(visual).is_none() {
        reader.toggle_source(visual);
        settle(visual);
    }
    reader.type_text(visual, "edited ");
    settle(visual);
    reader.toggle_source(visual);
    settle(visual);
    assert_eq!(reader.listed_notes(visual), ["C.md", "A.md"]);
    std::fs::remove_file(case.root.join("C.md")).unwrap();
    assert!(reader.track_deleted_note(visual));
    std::fs::write(case.root.join("C.md"), "# C\n\nreturned.\n").unwrap();
    assert!(reader.track_deleted_note(visual));
    reader.open_note(visual, "B.md");
    click_dont_save(visual);
    assert!(
        case.file("C.md").is_some(),
        "control: file is still on disk"
    );
    assert_eq!(reader.listed_notes(visual), ["C.md", "A.md"]);
}

/// #4495: when an item reaches Trash but Undo is unavailable (typed error),
/// its Open / Drafts rows still go, for both a single note and a folder.
#[gpui::test]
fn issue4495_trash_without_undo_removes_open_drafts_rows_for_note_and_folder(
    cx: &mut TestAppContext,
) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            okilum_shell_platform::reader_trash_fs::INJECT_NO_UNDO_RECEIPT.with(|v| v.set(false));
        }
    }
    let case = Case::new();
    let (reader, visual) = case.window(cx, "B.md", "C.md");
    list_notes(&reader, visual, &["B.md", "A.md", "F/D.md", "F/E.md"]);
    reader.open_note(visual, "C.md");
    settle(visual);
    assert_eq!(
        reader.listed_notes(visual),
        ["F/E.md", "F/D.md", "A.md", "B.md"]
    );
    okilum_shell_platform::reader_trash_fs::INJECT_NO_UNDO_RECEIPT.with(|v| v.set(true));
    let _reset = Reset;

    reader.delete_path(visual, "A.md");
    settle(visual);
    assert_eq!(case.file("A.md"), None, "control: A.md reached Trash");
    assert_eq!(
        reader.listed_notes(visual),
        ["F/E.md", "F/D.md", "B.md"],
        "A.md row should go even without an Undo receipt"
    );

    reader.delete_path(visual, "F");
    settle(visual);
    assert_eq!(case.file("F/D.md"), None, "control: F/D.md reached Trash");
    assert_eq!(case.file("F/E.md"), None, "control: F/E.md reached Trash");
    assert_eq!(
        reader.listed_notes(visual),
        ["B.md"],
        "folder rows should go even without an Undo receipt"
    );
}
