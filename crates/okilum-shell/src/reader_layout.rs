//! Panel layout: the model lives in `okilum_shell_kit::reader_layout` (#3233);
//! its tests drive real Readers and stay here, under the same path.
pub(crate) use okilum_shell_kit::reader_layout::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn maximize_shortcut_button_and_view_action_preserve_editor_and_saved_layout(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::*;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let state = fixture.path().join("state");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n\nKeep reading.\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&state, cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        session_directory: Some(state.clone()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.simulate_resize(size(px(1366.), px(768.)));
        visual.run_until_parked();
        let shortcut = crate::MAXIMIZE_NOTE_KEY;
        for source in [false, true] {
            reader.update_in(visual, |r, window, cx| {
                assert_eq!(
                    r.pane.current_rel, "note.md",
                    "loaded-document positive control"
                );
                r.panels.open(Panel::Notes);
                r.panels.open(Panel::Backlinks);
                if source {
                    r.panels.close(Panel::Notes);
                    r.toggle_source(window, cx);
                }
                r.panel_widths.set(Panel::Notes, 315.);
                r.panel_widths.set(Panel::Backlinks, 287.);
                if let Some(editing) = &r.pane.editing {
                    editing.input().focus_handle(cx).focus(window, cx);
                } else {
                    r.pane
                        .content
                        .read(cx)
                        .focus_handle()
                        .clone()
                        .focus(window, cx);
                }
                cx.notify();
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
            let before = reader.read_with(visual, |r, cx| {
                (
                    r.panels.clone(),
                    r.panel_widths.clone(),
                    r.pane
                        .editing
                        .as_ref()
                        .map(|e| (e.input().entity_id(), e.input().read(cx).source_stamp())),
                )
            });
            visual.simulate_keystrokes(shortcut);
            visual.run_until_parked();
            reader.update_in(visual, |r, window, cx| {
                assert!(
                    r.panels.maximized(),
                    "shortcut must execute in Reader and Source"
                );
                assert_eq!(
                    r.panels.widths(&r.panel_widths, 1366.),
                    Widths {
                        notes: 0.,
                        backlinks: 0.
                    }
                );
                assert_eq!(r.panel_widths, before.1);
                r.record_ui_state(true, cx);
                let (saved, _) = reader_ui_state::layout(&root, cx).unwrap();
                assert_eq!(
                    saved.panels, before.0,
                    "temporary hiding is not a saved preference"
                );
                assert_eq!(saved.widths, before.1);
                assert_eq!(
                    r.pane
                        .editing
                        .as_ref()
                        .map(|e| (e.input().entity_id(), e.input().read(cx).source_stamp())),
                    before.2,
                    "maximizing retains the current editor and canonical source stamp"
                );
                if let Some(editing) = &r.pane.editing {
                    assert!(editing.input().focus_handle(cx).is_focused(window));
                }
            });
            // Escape intentionally leaves Source (existing #483 behavior).
            // Keep this round-trip focused on the maximize/restore controls.
            if !source {
                visual.simulate_keystrokes("escape");
                visual.run_until_parked();
            }
            reader.read_with(visual, |r, _| assert!(r.panels.maximized()));
            let button = visual
                .debug_bounds("reader-maximize-note")
                .expect("restore control remains visible");
            visual.simulate_click(button.center(), Modifiers::default());
            visual.run_until_parked();
            reader.read_with(visual, |r, cx| {
                assert_eq!(r.panels, before.0);
                assert_eq!(r.panel_widths, before.1);
                assert_eq!(r.pane.current_rel, "note.md");
                assert_eq!(
                    r.pane
                        .editing
                        .as_ref()
                        .map(|e| (e.input().entity_id(), e.input().read(cx).source_stamp())),
                    before.2
                );
            });
        }
        visual.update(|window, cx| {
            let item = view_menu(cx)
                .items
                .into_iter()
                .find_map(|item| match item {
                    MenuItem::Action { action, .. } if action.partial_eq(&MaximizeNote) => {
                        Some(action)
                    }
                    _ => None,
                })
                .expect("View menu exposes the same action");
            window.dispatch_action(item, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.panels.maximized()));
    }

    #[gpui::test]
    fn right_panel_has_section_headings_without_a_panel_header(cx: &mut gpui::TestAppContext) {
        use crate::*;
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
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("properties.md".into()),
                        session_directory: Some(fixture.path().join("state")),
                        index_dir: Some(fixture.path().join("index")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        for (path, properties) in [("properties.md", true), ("plain.md", false)] {
            reader.update_in(visual, |r, window, cx| r.open_note(path, None, window, cx));
            visual.run_until_parked();
            for width in [1400., 700.] {
                visual.simulate_resize(size(px(width), px(800.)));
                reader.update(visual, |r, cx| {
                    r.panels.open(Panel::Backlinks);
                    cx.notify();
                });
                visual.run_until_parked();
                reader.read_with(visual, |r, _| {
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
}
