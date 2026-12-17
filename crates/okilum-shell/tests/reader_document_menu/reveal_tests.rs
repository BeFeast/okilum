use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_document_menu_fixture::RevealReader;

fn fixture(cx: &mut TestAppContext) -> (RevealReader, &mut VisualTestContext, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = RevealReader::standard(cx, &temp);
    (reader, visual, temp)
}

#[gpui::test]
fn breadcrumb_reveal_opens_sidebar_and_selects_note_at_wide_and_compact_widths(
    cx: &mut TestAppContext,
) {
    let (reader, visual, _temp) = fixture(cx);
    for width in [1400., 700.] {
        visual.simulate_resize(size(px(width), px(900.)));
        reader.collapse_close_notes(visual);
        let header = visual.debug_bounds("document-header").unwrap();
        let title = visual.debug_bounds("reader-document-root").unwrap();
        let button = visual
            .debug_bounds("reader-reveal-current")
            .expect("REVEAL1756: the note toolbar has Reveal beside its breadcrumb");
        assert!(button.left() >= header.left() && button.right() <= title.left());
        assert!(button.top() >= header.top() && button.bottom() <= header.bottom());
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("sidebar-header").is_some(),
            "positive header control"
        );
        assert!(
            visual.debug_bounds("sidebar-reveal-current").is_none(),
            "Reveal left the sidebar header"
        );
        assert!(reader.notes_visible(width, visual));
        assert_eq!(
            reader.tree_cursor(visual).as_deref(),
            Some("Folder/Sub/Note.md")
        );
        for path in ["Folder", "Folder/Sub"] {
            assert!(reader.tree_row_expanded(path, visual));
        }
        assert!(reader.tree_has_row("Folder/Sub/Note.md", visual));
        assert!(!reader.tree_row_expanded("Other", visual));
    }
}

#[gpui::test]
fn breadcrumb_folder_click_expands_and_selects_that_folder_without_opening_a_note(
    cx: &mut TestAppContext,
) {
    let (reader, visual, _temp) = fixture(cx);
    reader.collapse_close_notes(visual);
    let crumb = visual
        .debug_bounds("reader-crumb-Folder/Sub")
        .expect("folder breadcrumb is an actual clickable control");
    visual.simulate_click(crumb.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(reader.notes_visible(1400., visual));
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("Folder/Sub"));
    assert!(reader.tree_row_expanded("Folder/Sub", visual));
    assert_eq!(reader.selected_file(visual), "Folder/Sub/Note.md");
}

#[gpui::test]
fn breadcrumb_reveal_is_disabled_for_a_document_outside_the_tree(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    reader.set_absent_document(visual);
    let button = visual
        .debug_bounds("reader-reveal-current")
        .expect("REVEAL1756: keep the unavailable action visible");
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        !reader.notes_panel_open(visual),
        "unavailable Reveal cannot open the sidebar"
    );
    assert_ne!(reader.tree_cursor(visual).as_deref(), Some("Absent.md"));
}

#[gpui::test]
fn shared_reveal_action_rejects_missing_and_out_of_scope_documents(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    assert!(reader.leave_source_and_close_notes(visual));
    reader.focus_document_and_dispatch_reveal(visual);
    assert!(
        reader.notes_panel_open(visual),
        "positive action-dispatch control"
    );
    assert_eq!(
        reader.tree_cursor(visual).as_deref(),
        Some("Folder/Sub/Note.md")
    );
    for (path, scope) in [("Absent.md", ""), ("Folder/Sub/Note.md", "Other")] {
        reader.set_document_scope(path, scope, visual);
        reader.focus_document_and_dispatch_reveal(visual);
        assert!(
            !reader.notes_panel_open(visual),
            "SHARED_REVEAL1756: unavailable action opened the sidebar for {path} in {scope}"
        );
        assert_eq!(reader.selected_file(visual), path);
    }
}
