use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{
    bind_keys, install_ui_state, test_init, view_menu, EditorReader, Opts,
};
use okilum_shell_kit::reader_actions::{MaximizeNote, MAXIMIZE_NOTE_KEY};
use okilum_shell_kit::reader_layout::{Panel, Widths};
use okilum_shell_kit::reader_ui_state;

#[gpui::test]
fn maximize_shortcut_button_and_view_action_preserve_editor_and_saved_layout(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let state = fixture.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n\nKeep reading.\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install_ui_state(&state, cx);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1366.), px(768.)));
    visual.run_until_parked();
    let shortcut = MAXIMIZE_NOTE_KEY;
    for source in [false, true] {
        reader.update_in(visual, |r, window| {
            assert_eq!(
                r.view().current_rel(),
                "note.md",
                "loaded-document positive control"
            );
            r.open_panel(Panel::Notes);
            r.open_panel(Panel::Backlinks);
            if source {
                r.close_panel(Panel::Notes);
                r.toggle_source(window);
            }
            r.set_panel_width(Panel::Notes, 315.);
            r.set_panel_width(Panel::Backlinks, 287.);
            r.focus_document(window);
            r.notify();
        });
        visual.run_until_parked();
        // #1909: the document owns maximize beside its width control.
        // A hit in the application titlebar would fail these bounds even
        // if it dispatched the same action successfully.
        let document = visual.debug_bounds("document-header").unwrap();
        let application = visual.debug_bounds("reader-header").unwrap();
        let maximize = visual.debug_bounds("reader-maximize-note").unwrap();
        let width = visual.debug_bounds("note-width").unwrap();
        assert!(maximize.left() >= document.left() && maximize.right() <= document.right());
        assert!(maximize.top() >= document.top() && maximize.bottom() <= document.bottom());
        assert!(maximize.top() >= application.bottom());
        assert_eq!(maximize.center().y, width.center().y);
        assert!(maximize.left() >= width.right() && maximize.left() <= width.right() + px(5.));
        let before = reader.read_with(visual, |r| {
            (r.panels(), r.panel_widths(), r.editing_identity())
        });
        visual.simulate_keystrokes(shortcut);
        visual.run_until_parked();
        reader.update_in(visual, |r, window| {
            assert!(
                r.view().panels_maximized(),
                "shortcut must execute in Reader and Source"
            );
            assert_eq!(
                r.view().panel_layout_widths(1366.),
                Widths {
                    notes: 0.,
                    backlinks: 0.
                }
            );
            assert_eq!(r.view().panel_widths(), before.1);
            r.record_ui_state(true);
            let (saved, _) = reader_ui_state::layout(&root, r.view().cx()).unwrap();
            assert_eq!(
                saved.panels, before.0,
                "temporary hiding is not a saved preference"
            );
            assert_eq!(saved.widths, before.1);
            assert_eq!(
                r.view().editing_identity(),
                before.2,
                "maximizing retains the current editor and canonical source stamp"
            );
            if r.view().is_editing() {
                assert!(r.editing_focused(window));
            }
        });
        // Escape intentionally leaves Source (existing #483 behavior).
        // Keep this round-trip focused on the maximize/restore controls.
        if !source {
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
        }
        reader.read_with(visual, |r| assert!(r.panels_maximized()));
        let button = visual
            .debug_bounds("reader-maximize-note")
            .expect("restore control remains visible");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |r| {
            assert_eq!(r.panels(), before.0);
            assert_eq!(r.panel_widths(), before.1);
            assert_eq!(r.current_rel(), "note.md");
            assert_eq!(r.editing_identity(), before.2);
        });
    }
    visual.update(|window, cx| {
        let item = view_menu(cx)
            .items
            .into_iter()
            .find_map(|item| match item {
                MenuItem::Action { action, .. } if action.partial_eq(&MaximizeNote) => Some(action),
                _ => None,
            })
            .expect("View menu exposes the same action");
        window.dispatch_action(item, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert!(r.panels_maximized()));
}

#[gpui::test]
fn right_panel_has_section_headings_without_a_panel_header(cx: &mut gpui::TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("properties.md"),
        "---\nstatus: active\n---\n# With properties\n",
    )
    .unwrap();
    std::fs::write(root.join("plain.md"), "# Plain\n\n[[properties]]\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("properties.md".into()),
            session_directory: Some(fixture.path().join("state")),
            index_dir: Some(fixture.path().join("index")),
            panel_settings_override: Some(fixture.path().join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    for (path, properties) in [("properties.md", true), ("plain.md", false)] {
        reader.update_in(visual, |r, window| r.open_note(path, window));
        visual.run_until_parked();
        for width in [1400., 700.] {
            visual.simulate_resize(size(px(width), px(800.)));
            reader.update(visual, |r| {
                r.open_panel(Panel::Backlinks);
                r.notify();
            });
            visual.run_until_parked();
            reader.read_with(visual, |r| {
                assert_eq!(r.selected_file(), path);
                assert_eq!(r.has_properties(), properties);
            });
            let panel = visual
                .debug_bounds("reader-backlinks-panel")
                .expect("visible-panel positive control");
            assert!(visual.debug_bounds("right-contents-heading").is_some());
            assert!(visual.debug_bounds("right-linked-from-heading").is_some());
            assert_eq!(
                visual.debug_bounds("properties-section").is_some(),
                properties
            );
            assert!(
                visual.debug_bounds("reader-backlinks-header").is_none(),
                "#1910: no redundant panel header at {width}px"
            );
            let first = visual
                .debug_bounds(if properties {
                    "properties-section"
                } else {
                    "right-contents-heading"
                })
                .unwrap();
            assert!(
                first.top() < panel.top() + px(32.),
                "no empty header-height band"
            );
        }
    }
}
