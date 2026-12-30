use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use okilum_shell_text::external_edit::POLL;
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

// -----------------------------------------------------------------------
// In a note editor.

struct Note {
    reader: EditorReader,
    input: Entity<EditorState>,
    root: PathBuf,
}

fn open<'a>(cx: &'a mut TestAppContext, text: &str) -> (Note, &'a mut VisualTestContext) {
    cx.update(|cx| {
        // Notification animation uses the display clock, not the poll timer.
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let directory = crate::reader_temp::directory(cx);
    let root = directory.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), text).unwrap();
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("note.md")),
            index_dir: Some(directory.join("index")),
            session_directory: Some(directory.join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |r| r.input());
    input.update_in(visual, |input, window, cx| {
        input.focus_handle(cx).focus(window, cx)
    });
    (
        Note {
            reader,
            input,
            root,
        },
        visual,
    )
}

fn caret(note: &Note, visual: &mut VisualTestContext, offset: usize) {
    note.input
        .update(visual, |i, cx| i.set_selected_range(offset..offset, cx));
    visual.run_until_parked();
}

fn value(note: &Note, visual: &mut VisualTestContext) -> String {
    note.input.read_with(visual, |i, _| i.value().to_string())
}

/// Open the caret's block with a stand-in editor; the file it got.
fn start(note: &Note, visual: &mut VisualTestContext) -> (u64, PathBuf) {
    let opened = Rc::new(std::cell::RefCell::new(None));
    let record = opened.clone();
    let id = note
        .reader
        .update_in(visual, |r, window| {
            r.start_external_block(
                move |path| {
                    *record.borrow_mut() = Some(path.to_path_buf());
                    Ok("Test Editor".into())
                },
                window,
            )
        })
        .expect("the caret is in a code block");
    visual.run_until_parked();
    let path = opened.borrow().clone().expect("the editor got a file");
    (id, path)
}

/// The editor saves: the poll that follows picks it up.
fn save(visual: &mut VisualTestContext, path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    poll(visual);
}

fn poll(visual: &mut VisualTestContext) {
    visual.executor().advance_clock(POLL * 2);
    visual.run_until_parked();
}

fn shown_fact(note: &Note, visual: &mut VisualTestContext) -> Option<bool> {
    note.reader.read_with(visual, |r| r.code_block())
}

/// A toast's control once the toast has slid into place.
fn toast_control(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    poll(visual);
    // The test clock alone does not deliver the toast animation frames.
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
    let bounds = visual.debug_bounds(selector).expect(selector);
    let viewport = visual.update(|window, _| window.viewport_size());
    assert!(
        bounds.bottom() <= viewport.height,
        "{selector} is on screen"
    );
    bounds
}

fn sessions(note: &Note, visual: &mut VisualTestContext) -> usize {
    note.reader.read_with(visual, |r| r.external_sessions())
}

const NOTE: &str = "# Plan\n\n```rs\nfn main() {}\n```\n\nAfter.\n";

/// #1993: a save in the editor comes back into the block only, as one
/// Undo step, and the note's usual autosave writes it to disk.
#[gpui::test]
fn a_save_in_the_editor_comes_back_into_the_block(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, NOTE);
    caret(&note, visual, NOTE.find("main").unwrap());
    let (_, path) = start(&note, visual);
    assert_eq!(path.extension().unwrap(), "rs", "the alias map's extension");
    assert!(!path.starts_with(&note.root), "outside the vault");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "fn main() {}\n");
    // Positive control: nothing changes until the editor saves.
    poll(visual);
    assert_eq!(value(&note, visual), NOTE);

    save(
        visual,
        &path,
        "fn main() {\n    diagnostic_println!(\"hi\");\n}\n",
    );
    let edited =
        "# Plan\n\n```rs\nfn main() {\n    diagnostic_println!(\"hi\");\n}\n```\n\nAfter.\n";
    assert_eq!(value(&note, visual), edited);
    assert!(
        visual.debug_bounds("external-block-undo").is_some(),
        "the toast offers Undo"
    );
    // The usual autosave, not a separate writer.
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(note.root.join("note.md")).unwrap(),
        edited
    );

    // A second save keeps following the same block.
    save(visual, &path, "fn main() {}\n");
    assert_eq!(value(&note, visual), NOTE);
    save(visual, &path, "fn main() { run() }\n");
    let again = NOTE.replace("fn main() {}", "fn main() { run() }");
    assert_eq!(value(&note, visual), again);
    // The editor's Undo takes the write-back back in one step.
    visual.dispatch_action(gpui_component::input::Undo);
    visual.run_until_parked();
    assert_eq!(value(&note, visual), NOTE);
}

/// The toast's Undo restores the block's previous code.
#[gpui::test]
fn the_toast_undo_restores_the_previous_code(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, NOTE);
    caret(&note, visual, NOTE.find("main").unwrap());
    let (_, path) = start(&note, visual);
    save(visual, &path, "fn main() { 1 }\n");
    assert_eq!(value(&note, visual), NOTE.replace("{}", "{ 1 }"));
    let undo = toast_control(visual, "external-block-undo");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(value(&note, visual), NOTE);
    // The block is still followed after the toast's Undo.
    save(visual, &path, "fn main() { 2 }\n");
    assert_eq!(value(&note, visual), NOTE.replace("{}", "{ 2 }"));
}

/// When the block changed in Okilum meanwhile, the save is not applied,
/// the Okilum edit stays, and the edited code can be copied.
#[gpui::test]
fn a_block_changed_in_okilum_meanwhile_is_a_conflict(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, NOTE);
    caret(&note, visual, NOTE.find("main").unwrap());
    let (_, path) = start(&note, visual);
    let at = NOTE.find("{}").unwrap() + 1;
    note.input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(at..at), " local ", window, cx)
    });
    visual.run_until_parked();
    let local = NOTE.replace("{}", "{ local }");
    assert_eq!(
        value(&note, visual),
        local,
        "positive control: the Okilum edit"
    );
    save(visual, &path, "fn main() { external }\n");
    assert_eq!(value(&note, visual), local, "the save is not applied");
    assert!(visual.debug_bounds("external-block-undo").is_none());
    // The conflict is said, with the edited code to copy.
    let copy = toast_control(visual, "external-block-copy");
    visual.simulate_click(copy.center(), Modifiers::default());
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("fn main() { external }")
        )
    });
    assert_eq!(sessions(&note, visual), 1);
}

/// Changing only the fence locally must not let an external save turn
/// code into prose through validation against the old, longer fence.
#[gpui::test]
fn a_local_fence_edit_conflicts_without_losing_source_or_undo(cx: &mut TestAppContext) {
    let original = "# Plan\n\n````rs\nfn main() {}\n````\n\nAfter.\n";
    let (note, visual) = open(cx, original);
    caret(&note, visual, original.find("main").unwrap());
    let (_, path) = start(&note, visual);
    let end = original.rfind("````").unwrap();
    let start = original.find("````").unwrap();
    note.input.update_in(visual, |input, window, cx| {
        assert!(input.replace_source_edits(
            &[
                (start..start + 1, String::new()),
                (end..end + 1, String::new())
            ],
            start..start,
            window,
            cx,
        ));
    });
    visual.run_until_parked();
    let local = original.replace("````", "```");
    assert_eq!(value(&note, visual), local, "local fence edit took effect");
    save(visual, &path, "fn main() {}\n```\nexternal prose\n");
    assert_eq!(value(&note, visual), local, "external save is refused");
    assert!(visual.debug_bounds("external-block-copy").is_some());
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(note.root.join("note.md")).unwrap(),
        local
    );
    visual.dispatch_action(gpui_component::input::Undo);
    visual.run_until_parked();
    assert_eq!(
        value(&note, visual),
        original,
        "the local edit remains undoable"
    );
    save(visual, &path, "fn main() { safe }\n");
    assert_eq!(value(&note, visual), original.replace("{}", "{ safe }"));
    visual.dispatch_action(gpui_component::input::Undo);
    visual.run_until_parked();
    assert_eq!(
        value(&note, visual),
        original,
        "write-back remains one Undo"
    );
}

/// Cancelling: an editor closed without saving changes nothing; Stop and
/// leaving the note editor end the session, remove its file, and a later
/// save there changes nothing.
#[gpui::test]
fn cancelling_leaves_the_note_alone(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, NOTE);
    caret(&note, visual, NOTE.find("main").unwrap());
    let (_, path) = start(&note, visual);
    // Closed without saving, or saved unchanged: nothing happens.
    poll(visual);
    save(visual, &path, "fn main() {}\n");
    assert_eq!(value(&note, visual), NOTE);
    assert!(visual.debug_bounds("external-block-undo").is_none());

    note.reader
        .update_in(visual, |r, window| r.stop_block_externally(window));
    visual.run_until_parked();
    assert_eq!(sessions(&note, visual), 0);
    assert!(!path.exists(), "the temporary file is removed");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    save(visual, &path, "fn main() { late }\n");
    assert_eq!(
        value(&note, visual),
        NOTE,
        "a save after Stop changes nothing"
    );

    // Leaving the editor ends the session the same way.
    let (_, path) = start(&note, visual);
    assert_eq!(sessions(&note, visual), 1);
    note.reader
        .update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    assert!(note.reader.read_with(visual, |r| !r.is_editing()));
    assert!(!path.exists());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    save(visual, &path, "fn main() { late }\n");
    assert_eq!(
        std::fs::read_to_string(note.root.join("note.md")).unwrap(),
        NOTE
    );
}

/// Outside a code block the command does nothing but say so; a block is
/// opened only once at a time.
#[gpui::test]
fn only_a_code_block_opens_and_reopening_restarts_it(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, NOTE);
    caret(&note, visual, NOTE.find("After").unwrap());
    let none = note.reader.update_in(visual, |r, window| {
        r.start_external_block(|_| panic!("no editor outside a block"), window)
    });
    assert_eq!(none, None);
    assert_eq!(shown_fact(&note, visual), None, "no menu entry in prose");
    caret(&note, visual, NOTE.find("main").unwrap());
    assert_eq!(shown_fact(&note, visual), Some(false), "«Open block in …»");
    let (first, old) = start(&note, visual);
    assert_eq!(
        shown_fact(&note, visual),
        Some(true),
        "and «Stop external editing»"
    );
    let (second, new) = start(&note, visual);
    assert_ne!(first, second);
    assert_eq!(sessions(&note, visual), 1);
    assert!(!old.exists() && new.exists());
    // Text typed above moves the block; it is still the open one.
    note.input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(0..0), "Intro\n", window, cx)
    });
    caret(&note, visual, NOTE.find("main").unwrap() + "Intro\n".len());
    assert_eq!(shown_fact(&note, visual), Some(true));
    note.reader
        .update_in(visual, |r, window| r.stop_block_externally(window));
    visual.run_until_parked();
    assert_eq!(shown_fact(&note, visual), Some(false));
}
