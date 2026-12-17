use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_tree_follow_fixture::{
    set_tree_auto_reveal, tree_auto_reveal, TreeFollowReader, TREE_WHEEL_QUIET,
};
use std::time::Duration;

fn fixture(
    cx: &mut TestAppContext,
) -> (TreeFollowReader, &mut VisualTestContext, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = TreeFollowReader::standard(cx, &temp);
    (reader, visual, temp)
}

fn open(reader: &TreeFollowReader, visual: &mut VisualTestContext, note: &str) {
    reader.open_note(note, visual);
}

fn expanded(reader: &TreeFollowReader, visual: &VisualTestContext, folder: &str) -> bool {
    reader.tree_expanded(folder, visual)
}

fn cursor(reader: &TreeFollowReader, visual: &VisualTestContext) -> Option<String> {
    reader.tree_cursor(visual)
}

fn set_auto_reveal(visual: &mut VisualTestContext, on: bool) {
    visual.update(|_, cx| set_tree_auto_reveal(on, cx));
    visual.run_until_parked();
}

#[gpui::test]
fn opening_a_note_leaves_the_tree_alone_by_default(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    assert!(!visual.update(|_, cx| tree_auto_reveal(cx)));
    open(&reader, visual, "Other/Else.md");
    assert!(
        !expanded(&reader, visual, "Other"),
        "AUTOREVEAL1762: off by default, opening a note opens no folder"
    );
    assert_eq!(
        cursor(&reader, visual),
        None,
        "an unlisted note selects nothing"
    );
    reader.set_tree_expanded("Other", visual);
    open(&reader, visual, "Folder/Sub/Note.md");
    assert!(!expanded(&reader, visual, "Folder"));
    open(&reader, visual, "Other/Else.md");
    assert_eq!(cursor(&reader, visual).as_deref(), Some("Other/Else.md"));
    open(&reader, visual, "Folder/Sub/Note.md");
    reader.focus_current_folder(visual);
    assert!(expanded(&reader, visual, "Folder") && expanded(&reader, visual, "Folder/Sub"));
    assert_eq!(
        cursor(&reader, visual).as_deref(),
        Some("Folder/Sub/Note.md")
    );
}

#[gpui::test]
fn auto_reveal_opens_folders_and_selects_the_note_without_taking_focus(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    set_auto_reveal(visual, true);
    assert!(expanded(&reader, visual, "Folder") && expanded(&reader, visual, "Folder/Sub"));
    assert_eq!(
        cursor(&reader, visual).as_deref(),
        Some("Folder/Sub/Note.md")
    );
    reader.focus_reader(visual);
    visual.update(|window, cx| {
        assert!(!reader.tree_focused_app(window, cx));
    });
    open(&reader, visual, "Other/Else.md");
    assert!(
        expanded(&reader, visual, "Other"),
        "AUTOREVEAL1762: folders open"
    );
    assert_eq!(cursor(&reader, visual).as_deref(), Some("Other/Else.md"));
    assert!(
        expanded(&reader, visual, "Folder"),
        "folders the user had open stay open"
    );
    visual.update(|window, cx| {
        assert!(
            !reader.tree_focused_app(window, cx),
            "AUTOREVEAL1762: the tree never takes focus from the note"
        );
    });
    reader.focus_current_folder(visual);
    visual.update(|window, cx| assert!(reader.tree_focused_app(window, cx)));
    reader.close_notes_panel(visual);
    open(&reader, visual, "Pad 07/Pad.md");
    visual.update(|_, cx| {
        assert!(!reader.notes_visible_app(1400., cx));
    });
    assert!(expanded(&reader, visual, "Pad 07"));
}

#[gpui::test]
fn auto_reveal_waits_while_the_tree_is_scrolled(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    set_auto_reveal(visual, true);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let tree = visual
        .debug_bounds("sidebar-tree-body")
        .expect("the tree is shown");
    visual.simulate_event(ScrollWheelEvent {
        position: tree.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-80.))),
        ..Default::default()
    });
    visual.run_until_parked();
    assert!(reader.tree_wheel_active(visual));
    open(&reader, visual, "Other/Else.md");
    assert!(
        !expanded(&reader, visual, "Other"),
        "AUTOREVEAL1762: the tree does not move while it is scrolled"
    );
    visual
        .executor()
        .advance_clock(TREE_WHEEL_QUIET + Duration::from_millis(50));
    visual.run_until_parked();
    assert!(
        expanded(&reader, visual, "Other"),
        "the reveal runs once scrolling stops"
    );
    assert_eq!(cursor(&reader, visual).as_deref(), Some("Other/Else.md"));
}

#[gpui::test]
fn auto_reveal_does_not_open_a_large_closed_folder(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    set_auto_reveal(visual, true);
    open(&reader, visual, "Big/Deep/Target.md");
    assert!(
        !expanded(&reader, visual, "Big"),
        "AUTOREVEAL1762: a folder with more entries than the limit stays closed"
    );
    assert_eq!(
        cursor(&reader, visual).as_deref(),
        Some("Big"),
        "the closed folder that holds the note is selected instead"
    );
    reader.set_tree_expanded("Big", visual);
    open(&reader, visual, "Other/Else.md");
    open(&reader, visual, "Big/Deep/Target.md");
    assert!(expanded(&reader, visual, "Big/Deep"));
    assert_eq!(
        cursor(&reader, visual).as_deref(),
        Some("Big/Deep/Target.md")
    );
}
