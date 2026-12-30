//! #4440: a move, its undo and the other actions on a note's file look at the
//! editors of every pane of every window, not only at the active pane.
use ::core::prelude::v1::test;
use gpui::{px, size, TestAppContext, VisualTestContext};
use okilum_core::file_editor::FileEditor;
use okilum_shell::{
    reader_editor_note_open_mode_fixture::{init, NoteOpenMode},
    reader_pane_fixture::PaneReader,
};
use std::path::{Path, PathBuf};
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
            ("Ref.md", "See [[A]].\n"),
            ("F/D.md", "# D\n\nBody D.\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        Self { dir, root }
    }

    /// A window with `left` in one pane and `right`, the active one, beside it.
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

    /// Everywhere the text of a note could be, for a failure's message.
    fn trace(
        &self,
        reader: &PaneReader,
        visual: &mut VisualTestContext,
        paths: [&str; 2],
    ) -> String {
        let drafts = self.dir.path().join("state/editor-drafts");
        let draft = |rel: &str| {
            FileEditor::unsaved_draft_text(&self.root.join(rel), &drafts)
                .map_err(|error| format!("{error:#}"))
        };
        format!(
            "files {:?}; drafts {:?}; active {} {:?}; other {} {:?}; notice {:?}",
            paths.map(|rel| (rel, self.file(rel))),
            paths.map(draft),
            reader.current_rel(visual),
            reader.editing_value(visual),
            reader.other_rel(visual),
            reader.other_editing_value(visual),
            reader.shown_notice(visual),
        )
    }

    /// The inactive pane's note went from `from` to `to` with `text`, and what
    /// is typed there next is saved at `to`.
    fn assert_followed(
        &self,
        reader: &PaneReader,
        visual: &mut VisualTestContext,
        [from, to]: [&str; 2],
        text: &str,
    ) {
        let trace = self.trace(reader, visual, [from, to]);
        assert_eq!(self.file(to).as_deref(), Some(text), "{trace}");
        assert_eq!(self.file(from), None, "{trace}");
        assert_eq!(reader.other_rel(visual), to, "{trace}");
        assert_eq!(reader.shown_notice(visual), None, "{trace}");
        reader.focus_other_pane(visual);
        settle(visual);
        let trace = self.trace(reader, visual, [from, to]);
        assert_eq!(
            reader.editing_value(visual).as_deref(),
            Some(text),
            "the editor is at the new place: {trace}"
        );
        reader.type_text(visual, "later ");
        settle(visual);
        settle(visual);
        let trace = self.trace(reader, visual, [from, to]);
        assert_eq!(self.file(to), Some(format!("later {text}")), "{trace}");
        assert_eq!(self.file(from), None, "the old file stays gone: {trace}");
        assert_eq!(reader.shown_notice(visual), None, "{trace}");
    }
}

fn settle(visual: &mut VisualTestContext) {
    for _ in 0..12 {
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
    }
}

/// `typed` goes into the pane that is not active, which is left right after.
fn edit_other(reader: &PaneReader, visual: &mut VisualTestContext, typed: &str) {
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, typed);
    reader.focus_other_pane(visual);
}

/// The save of the edited pane is waiting, running or over when the move
/// starts, for a rename and for a move of its folder.
#[gpui::test]
fn issue4440_an_edited_note_of_the_other_pane_is_saved_and_followed(cx: &mut TestAppContext) {
    for (note, from, to, moved) in [
        ("A.md", "A.md", "Moved.md", "Moved.md"),
        ("F/D.md", "F", "G", "G/D.md"),
    ] {
        for wait in ["none", "typed twice", "unanswered", "over"] {
            let case = Case::new();
            let (reader, visual) = case.window(cx, note, "B.md");
            let mut text = format!("one {}", case.file(note).unwrap());
            if wait == "none" {
                edit_other(&reader, visual, "one ");
            } else {
                reader.focus_other_pane(visual);
                settle(visual);
                reader.start_editing(visual, "one ");
            }
            if wait == "typed twice" {
                reader.save_type_save_and_leave(visual, Some("two "));
                text = format!("two {text}");
            } else if wait != "none" {
                // Saved with its pane active, or when it lost the focus;
                // either way the editor is told even while inactive (#4438).
                visual.run_until_parked();
                if wait == "over" {
                    settle(visual);
                }
                reader.focus_other_pane(visual);
                settle(visual);
                assert_eq!(case.file(note).as_ref(), Some(&text), "control: saved");
                assert!(reader.other_is_clean(visual), "control: clean");
            }
            reader.move_note(visual, from, to);
            settle(visual);
            eprintln!(
                "{from}, {wait}: {}",
                case.trace(&reader, visual, [note, moved])
            );
            assert_eq!(reader.current_rel(visual), "B.md");
            assert!(reader.editing_value(visual).is_none(), "B is only read");
            let drawn = reader.other_drawn(visual); // #4514
            assert!(drawn.contains("one "), "{wait}: {drawn}");
            case.assert_followed(&reader, visual, [note, moved], &text);
            visual.update(|window, _| window.remove_window());
        }
    }
}

/// "Open notes in: Edit" opens an editor that owns nothing until it is typed
/// in, so no lock stops the move of its note.
#[gpui::test]
fn issue4440_an_editor_opened_by_default_follows_its_note(cx: &mut TestAppContext) {
    let case = Case::new();
    let state = case.dir.path().join("state");
    cx.update(|cx| init(&state, Some(NoteOpenMode::Edit), cx));
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    assert_eq!(
        reader.other_editing_value(visual).as_deref(),
        Some(A),
        "control: an editor nobody typed in"
    );
    reader.move_note(visual, "A.md", "Moved.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    let trace = case.trace(&reader, visual, ["A.md", "Moved.md"]);
    reader.type_text(visual, "later ");
    settle(visual);
    settle(visual);
    let after = case.trace(&reader, visual, ["A.md", "Moved.md"]);
    assert_eq!(
        case.file("Moved.md"),
        Some(format!("later {A}")),
        "moved: {trace}; typed: {after}"
    );
    assert_eq!(case.file("A.md"), None, "{after}");
    assert_eq!(reader.shown_notice(visual), None, "{after}");
}

/// The moved note is only read; the note that links to it is edited beside it.
#[gpui::test]
fn issue4440_links_are_rewritten_in_an_edited_note_of_the_other_pane(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "Ref.md", "A.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    let drawn = reader.other_drawn(visual);
    assert!(
        drawn.contains("one See") && !drawn.contains("Moved"),
        "{drawn}"
    );
    reader.move_note(visual, "A.md", "Moved.md");
    settle(visual);
    let drawn = reader.other_drawn(visual);
    assert!(
        drawn.contains("one See") && drawn.contains("Moved"),
        "{drawn}"
    ); // #4514
    let trace = case.trace(&reader, visual, ["Ref.md", "Moved.md"]);
    assert_eq!(case.file("Moved.md").as_deref(), Some(A), "{trace}");
    assert_eq!(reader.current_rel(visual), "Moved.md", "{trace}");
    let text = "one See [[Moved]].\n";
    assert_eq!(case.file("Ref.md").as_deref(), Some(text), "{trace}");
    assert_eq!(reader.other_editing_value(visual).as_deref(), Some(text));
    assert_eq!(reader.shown_notice(visual), None, "{trace}");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.type_text(visual, "two ");
    settle(visual);
    assert_eq!(case.file("Ref.md"), Some(format!("two {text}")));
}

/// #4514: the edited note is moved first, which takes its editor away, and then
/// the note it links to. The pane without the focus shows both.
#[gpui::test]
fn issue4514_two_moves_show_the_saved_links_in_the_other_pane(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "Ref.md", "A.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.move_note(visual, "Ref.md", "Other.md");
    settle(visual);
    let drawn = reader.other_drawn(visual);
    assert!(
        drawn.contains("one See") && !drawn.contains("Moved"),
        "{drawn}"
    );
    reader.move_note(visual, "A.md", "Moved.md");
    settle(visual);
    let text = "one See [[Moved]].\n";
    assert_eq!(case.file("Other.md").as_deref(), Some(text), "control");
    assert_eq!(reader.other_rel(visual), "Other.md");
    let drawn = reader.other_drawn(visual);
    assert!(
        drawn.contains("one See") && drawn.contains("Moved"),
        "{drawn}"
    );
}

/// The same note in both panes: edited in one, moved from the other.
#[gpui::test]
fn issue4440_a_note_open_in_both_panes_moves_in_both(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "A.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.move_note(visual, "A.md", "Moved.md");
    settle(visual);
    assert_eq!(reader.current_rel(visual), "Moved.md");
    let text = format!("one {A}");
    case.assert_followed(&reader, visual, ["A.md", "Moved.md"], &text);
    assert_eq!(reader.other_rel(visual), "Moved.md");
}

/// The edited note is in the inactive pane of another window. Undo brings the
/// note, its editor and the text back.
#[gpui::test]
fn issue4440_the_other_pane_of_another_window_follows_there_and_back(cx: &mut TestAppContext) {
    let case = Case::new();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let (mover, other) = case.window(&mut second, "C.md", "Ref.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    mover.move_note(other, "A.md", "Moved.md");
    settle(other);
    let text = format!("one {A}");
    case.assert_followed(&reader, visual, ["A.md", "Moved.md"], &text);
    reader.focus_other_pane(visual);
    settle(visual);
    let text = format!("later {text}");
    // The file changed since the move, so the core refuses to undo it.
    let refused = mover.undo_move(other).unwrap_err().to_string();
    settle(other);
    assert!(refused.contains("Moved.md"), "{refused}");
    assert_eq!(case.file("Moved.md"), Some(text.clone()));
    assert_eq!(reader.other_rel(visual), "Moved.md");
    std::fs::write(case.root.join("Moved.md"), format!("one {A}")).unwrap();
    settle(other);
    mover.undo_move(other).unwrap();
    settle(other);
    let text = format!("one {A}");
    case.assert_followed(&reader, visual, ["Moved.md", "A.md"], &text);
    assert_eq!(case.file("Ref.md").as_deref(), Some("See [[A]].\n"));
}

/// The note cannot be saved: nothing moves, and the notice names it.
#[gpui::test]
fn issue4440_a_conflict_in_the_other_pane_stops_the_move(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "Ref.md");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, "mine ");
    std::fs::write(case.root.join("A.md"), "theirs").unwrap();
    reader.focus_other_pane(visual);
    settle(visual);
    let mine = format!("mine {A}");
    for (from, to) in [("A.md", "Moved.md"), ("Ref.md", "Moved.md")] {
        reader.move_note(visual, from, to);
        settle(visual);
        let trace = case.trace(&reader, visual, ["A.md", to]);
        if from == "Ref.md" {
            assert_eq!(case.file(to).as_deref(), Some("See [[A]].\n"), "{trace}");
            break;
        }
        assert_eq!(case.file("A.md").as_deref(), Some("theirs"), "{trace}");
        assert_eq!(case.file(to), None, "{trace}");
        assert_eq!(reader.other_editing_value(visual).as_ref(), Some(&mine));
        let notice = reader.shown_notice(visual).expect("a notice");
        assert!(notice.contains("“A.md”"), "{trace}");
        assert!(notice.contains("the other pane"), "{trace}");
    }
    let copies = std::fs::read_dir(&case.root)
        .unwrap()
        .filter(|entry| {
            std::fs::read_to_string(entry.as_ref().unwrap().path()).is_ok_and(|text| text == mine)
        })
        .count();
    assert_eq!(copies, 0, "a move is not a Save: no conflict copy");
}

/// Typing goes on in another window while the move looks for links.
#[gpui::test]
fn issue4440_text_typed_while_the_move_is_prepared_stops_it(cx: &mut TestAppContext) {
    let case = Case::new();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    let (mover, other) = case.window(&mut second, "C.md", "Ref.md");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.start_editing(visual, "one ");
    settle(visual);
    mover.move_note(other, "A.md", "Moved.md");
    assert!(mover.moving(other).0);
    reader.type_text(visual, "two ");
    reader.focus_other_pane(visual);
    settle(other);
    let text = format!("two one {A}");
    let trace = case.trace(&reader, visual, ["A.md", "Moved.md"]);
    let notice = mover.shown_notice(other).expect("refused");
    assert!(notice.contains("“A.md”"), "{notice}; {trace}");
    assert!(notice.contains("another window"), "{notice}");
    assert_eq!(case.file("Moved.md"), None, "{trace}");
    assert_eq!(reader.other_editing_value(visual).as_ref(), Some(&text));
    // Tried again, it goes through.
    mover.move_note(other, "A.md", "Moved.md");
    settle(other);
    case.assert_followed(&reader, visual, ["A.md", "Moved.md"], &text);
}

/// The move fails after the links are rewritten and is taken back.
#[cfg(unix)]
#[gpui::test]
fn issue4440_a_move_refused_half_way_leaves_the_other_pane_as_it_was(cx: &mut TestAppContext) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let case = Case::new();
    let locked = case.root.join("Locked");
    std::fs::create_dir(&locked).unwrap();
    let (reader, visual) = case.window(cx, "Ref.md", "A.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o555)).unwrap();
    if std::fs::write(locked.join("probe"), "").is_ok() {
        return; // Permissions do not bind this account.
    }
    let inode = || std::fs::metadata(case.root.join("Ref.md")).unwrap().ino();
    let before = inode();
    reader.move_note(visual, "A.md", "Locked/Moved.md");
    settle(visual);
    std::fs::set_permissions(&locked, PermissionsExt::from_mode(0o755)).unwrap();
    let trace = case.trace(&reader, visual, ["Ref.md", "Locked/Moved.md"]);
    let text = "one See [[A]].\n";
    assert_ne!(inode(), before, "control: rewritten and restored: {trace}");
    assert_eq!(reader.moving(visual), (false, false), "{trace}");
    assert!(reader.shown_notice(visual).is_some(), "{trace}");
    assert_eq!(case.file("A.md").as_deref(), Some(A), "{trace}");
    assert_eq!(case.file("Ref.md").as_deref(), Some(text), "{trace}");
    assert_eq!(reader.other_editing_value(visual).as_deref(), Some(text));
    reader.focus_other_pane(visual);
    settle(visual);
    reader.type_text(visual, "two ");
    settle(visual);
    assert_eq!(case.file("Ref.md"), Some(format!("two {text}")), "{trace}");
}

/// The panes change places while the files are being moved.
#[gpui::test]
fn issue4440_a_pane_switch_during_the_move_keeps_every_editor_in_its_pane(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "Ref.md", "A.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    reader.start_editing(visual, "mine ");
    settle(visual);
    reader.switch_during_move(visual);
    reader.move_note(visual, "A.md", "Moved.md");
    settle(visual);
    let trace = case.trace(&reader, visual, ["Ref.md", "Moved.md"]);
    let text = "one See [[Moved]].\n";
    assert_eq!(reader.current_rel(visual), "Ref.md", "{trace}");
    assert_eq!(case.file("Ref.md").as_deref(), Some(text), "{trace}");
    assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
    let moved = format!("mine {A}");
    case.assert_followed(&reader, visual, ["A.md", "Moved.md"], &moved);
}

/// The other callers of the same check: a version from the note's history,
/// as text and as bytes, and the undo of a move.
#[gpui::test]
fn issue4440_history_and_undo_name_the_edited_note(cx: &mut TestAppContext) {
    let case = Case::new();
    let mut second = cx.clone();
    let (reader, visual) = case.window(cx, "B.md", "A.md");
    let (mover, other) = case.window(&mut second, "C.md", "A.md");
    mover.move_note(other, "A.md", "Moved.md");
    settle(other);
    assert_eq!(
        reader.current_rel(visual),
        "Moved.md",
        "control: both follow"
    );
    reader.start_editing(visual, "one ");
    reader.focus_other_pane(visual);
    for (action, result) in [
        ("text", mover.restore(other, false)),
        ("bytes", mover.restore(other, true)),
        ("undo", mover.undo_move(other)),
    ] {
        let error = format!("{:#}", result.expect_err(action));
        assert!(error.contains("“Moved.md”"), "{action}: {error}");
        assert!(error.contains("another window"), "{action}: {error}");
    }
    settle(visual);
    assert_eq!(case.file("Moved.md"), Some(format!("one {A}")));
    assert!(!Path::new(&case.root.join("A.md")).exists());
}

/// A code file is shown and edited over the moved note. Undo of the move does
/// not touch that file, so its editor and the text in it stay.
#[gpui::test]
fn issue4440_undo_keeps_the_editor_of_a_file_shown_over_the_note(cx: &mut TestAppContext) {
    for inactive in [false, true] {
        let case = Case::new();
        std::fs::write(case.root.join("X.rs"), "fn x() {}\n").unwrap();
        let (reader, visual) = case.window(cx, "B.md", "A.md");
        reader.move_note(visual, "A.md", "Moved.md");
        settle(visual);
        assert_eq!(reader.current_rel(visual), "Moved.md", "control");
        reader.show_file(visual, "X.rs");
        settle(visual);
        reader.start_editing(visual, "// one\n");
        let text = "// one\nfn x() {}\n";
        if inactive {
            reader.focus_other_pane(visual);
        }
        assert_eq!(
            case.file("X.rs").as_deref(),
            Some("fn x() {}\n"),
            "control: not saved yet"
        );
        reader.undo_move(visual).unwrap();
        if inactive {
            let value = reader.other_editing_value(visual);
            assert_eq!(value.as_deref(), Some(text), "the other pane");
            assert_eq!(reader.other_rel(visual), "A.md");
            reader.focus_other_pane(visual);
        }
        assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
        assert_eq!(reader.selected_file(visual), "X.rs");
        assert_eq!(reader.current_rel(visual), "A.md");
        settle(visual);
        settle(visual);
        assert_eq!(case.file("X.rs").as_deref(), Some(text));
        assert_eq!(case.file("A.md").as_deref(), Some(A));
        visual.update(|window, _| window.remove_window());
    }
}

/// The folder of a file shown in the inactive pane moves twice before that
/// pane is active again, and another file takes the place in between.
#[gpui::test]
fn issue4440_a_file_view_follows_two_moves_of_its_folder(cx: &mut TestAppContext) {
    let case = Case::new();
    std::fs::write(case.root.join("F/X.rs"), "fn x() {}\n").unwrap();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    reader.focus_other_pane(visual);
    settle(visual);
    reader.show_file(visual, "F/X.rs");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    for (from, to) in [("F", "G"), ("G", "H")] {
        reader.move_note(visual, from, to);
        settle(visual);
        assert_eq!(reader.shown_notice(visual), None, "{from} to {to}");
    }
    assert!(case.file("H/X.rs").is_some(), "control: moved twice");
    std::fs::create_dir(case.root.join("G")).unwrap();
    std::fs::write(case.root.join("G/X.rs"), "fn other() {}\n").unwrap();
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.selected_file(visual), "H/X.rs");
    reader.start_editing(visual, "// one\n");
    settle(visual);
    settle(visual);
    let text = "// one\nfn x() {}\n";
    assert_eq!(case.file("H/X.rs").as_deref(), Some(text));
    assert_eq!(case.file("G/X.rs").as_deref(), Some("fn other() {}\n"));
}

#[gpui::test]
fn issue4464_header_rename_returns_the_pane_shortcut(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "B.md", "C.md");
    visual.simulate_keystrokes("f2");
    visual.simulate_input("Renamed");
    visual.simulate_keystrokes("enter");
    settle(visual);
    assert_eq!(reader.current_rel(visual), "Renamed.md");
    visual.simulate_keystrokes("secondary-alt-left");
    assert_eq!(reader.current_rel(visual), "B.md");
}

/// After Escape, the same name or a new one the keys reach the editor again.
/// After a refusal they go on correcting the name, never into the note.
#[gpui::test]
fn issue4464_keys_after_a_header_rename_go_where_they_are_expected(cx: &mut TestAppContext) {
    for (name, key, refused) in [
        ("Unused", "escape", false),
        ("C", "enter", false),
        ("New", "enter", false),
        ("B", "enter", true),
        (" ", "enter", true),
    ] {
        let case = Case::new();
        let (reader, visual) = case.window(cx, "B.md", "C.md");
        reader.start_editing(visual, "before ");
        settle(visual);
        visual.simulate_keystrokes("f2");
        visual.simulate_input(name);
        visual.simulate_keystrokes(key);
        settle(visual);
        let expected = if name == "New" { "New.md" } else { "C.md" };
        assert_eq!(reader.current_rel(visual), expected, "{name:?}");
        let text = "before # C\n\nBody C.\n";
        assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
        visual.simulate_input("after");
        settle(visual);
        let value = reader.editing_value(visual).unwrap();
        assert_eq!(value.contains("after"), !refused, "{name:?}: {value:?}");
        if refused {
            visual.simulate_keystrokes("enter");
            settle(visual);
            let corrected = format!("{name}after.md");
            assert_eq!(reader.current_rel(visual), corrected, "{name:?}");
            assert_eq!(reader.editing_value(visual).as_deref(), Some(text));
        }
        assert_eq!(case.file("B.md").unwrap(), "# B\n\nBody B.\n");
        visual.update(|window, _| window.remove_window());
    }
}

#[gpui::test]
fn issue4465_listed_note_follows_a_move_and_later_typing(cx: &mut TestAppContext) {
    let case = Case::new();
    let (reader, visual) = case.window(cx, "A.md", "B.md");
    edit_other(&reader, visual, "one ");
    settle(visual);
    assert_eq!(reader.listed_notes(visual), ["A.md"]);
    reader.move_note(visual, "A.md", "Moved.md");
    settle(visual);
    case.assert_followed(&reader, visual, ["A.md", "Moved.md"], &format!("one {A}"));
    assert_eq!(reader.listed_notes(visual), ["Moved.md"]);
}

#[gpui::test]
fn issue4465_folder_move_and_undo_follow_only_listed_files_in_another_window(
    cx: &mut TestAppContext,
) {
    let case = Case::new();
    let mut second = cx.clone();
    for name in ["E", "Missing"] {
        std::fs::write(case.root.join(format!("F/{name}.md")), format!("# {name}")).unwrap();
    }
    let (reader, visual) = case.window(cx, "B.md", "F/D.md");
    for next in ["F/E.md", "F/Missing.md", "C.md"] {
        reader.start_editing(visual, "typed ");
        settle(visual);
        reader.toggle_source(visual);
        settle(visual);
        reader.open_note(visual, next);
        settle(visual);
    }
    let original = ["F/Missing.md", "F/E.md", "F/D.md"];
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
    let (mover, other) = case.window(&mut second, "A.md", "B.md");
    mover.move_note(other, "F", "G");
    settle(other);
    assert!(case.root.join("G/D.md").is_file());
    assert_eq!(
        reader.listed_notes(visual),
        ["F/Missing.md", "G/E.md", "G/D.md"]
    );
    assert_eq!(recovery(), "only surviving copy");
    mover.undo_move(other).unwrap();
    settle(other);
    assert_eq!(reader.listed_notes(visual), original);
    assert_eq!(recovery(), "only surviving copy");
}
