use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::WindowExt;
use okilum_shell::reader_open_fixture::reader_ui_state::{
    flush, install, layout, record, Layout, Position, Visit,
};
use okilum_shell::reader_open_fixture::{test_init, OpenReader, Opts};
use okilum_shell_kit::{reader_history, reader_layout, reader_sidebar};
use okilum_shell_platform::launch_marker as reader_recovery;
use std::{collections::BTreeSet, time::Duration};

#[gpui::test]
fn restoring_closed_note_keeps_the_vault_window_open(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note").unwrap();
    let directory = fixture.path().join("state");
    reader_history::ReadingHistory::record_usable_document(&directory, &root, "").unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(&directory, cx);
        record(&root, Layout::default(), true, cx);
        flush(cx);
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root),
            session_directory: Some(directory),
            index_dir: Some(fixture.path().join("index")),
            panel_settings_override: Some(fixture.path().join("legacy-widths.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.read_with(visual, |reader, cx| {
        assert!(
            reader.ui_ready(),
            "positive control: vault state was restored"
        );
        assert!(reader.current_rel().is_empty());
        assert_eq!(
            cx.windows().len(),
            1,
            "empty selection is not a close-window action"
        );
    });
}

#[gpui::test]
fn restored_reader_keeps_panels_sections_folders_history_and_scroll(cx: &mut TestAppContext) {
    restored_document_state(cx, false, false);
}

#[gpui::test]
fn restored_source_hides_preview_until_source_viewport_is_ready(cx: &mut TestAppContext) {
    restored_document_state(cx, true, false);
}

#[gpui::test]
fn restores_live_preview_and_recovered_draft(cx: &mut TestAppContext) {
    restored_document_state(cx, true, true);
}

fn restored_document_state(cx: &mut TestAppContext, source: bool, live_preview: bool) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(root.join("Folder")).unwrap();
    std::fs::write(
        root.join("Folder/note.md"),
        (0..40)
            .map(|i| format!("## Heading {i}\n\nParagraph {i}.\n\n"))
            .collect::<String>(),
    )
    .unwrap();
    std::fs::write(root.join("other.md"), "# Other").unwrap();
    for i in 0..100 {
        std::fs::write(root.join(format!("tree-{i:03}.md")), "# Tree entry").unwrap();
    }
    // Legacy history disagrees with the newer UI snapshot (e.g. an early
    // quit while its independent background write was still pending).
    let directory = fixture.path().join("state");
    reader_history::ReadingHistory::record_usable_document(&directory, &root, "other.md").unwrap();
    let saved = Layout {
        panels: reader_layout::Panels {
            notes: true,
            backlinks: false,
            active: reader_layout::Panel::Notes,
            ..Default::default()
        },
        widths: reader_layout::Widths {
            notes: 355.,
            backlinks: 330.,
        },
        collapsed: BTreeSet::from([
            reader_sidebar::Section::Recent,
            reader_sidebar::Section::Pinned,
        ]),
        folders: BTreeSet::new(),
        tree_cursor: Some("Folder".into()),
        tree_scroll: -840.,
        source,
        live_preview,
        source_scroll: [0., -400.],
        note: "Folder/note.md".into(),
        position: Position {
            item: 14,
            offset: 0.,
            generated: None,
        },
        history: vec![
            Visit {
                note: "other.md".into(),
                position: Position::default(),
            },
            Visit {
                note: "Folder/note.md".into(),
                position: Position {
                    item: 14,
                    offset: 0.,
                    generated: None,
                },
            },
        ],
        history_index: 1,
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(&directory, cx);
        record(&root, saved.clone(), true, cx);
        flush(cx);
        install(&directory, cx);
    });
    if live_preview {
        let path = root.join("Folder/note.md");
        let mut draft =
            okilum_core::file_editor::FileEditor::open(&path, &directory.join("editor-drafts"))
                .unwrap();
        let text = format!("{}\nUnsaved draft sentinel\n", draft.text());
        draft.set_text(text).unwrap();
        cx.update(|cx| cx.set_global(reader_recovery::RecoveryStartup(true)));
    }
    let (release_search, hold_search) = async_channel::bounded(1);
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: None,
            preparation_hold: Some(hold_search),
            session_directory: Some(directory.clone()),
            index_dir: Some(fixture.path().join("index")),
            panel_settings_override: Some(fixture.path().join("legacy-widths.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    if !source {
        reader.read_with(visual, |reader, _| {
            assert!(reader.ui_ready(), "positive control: publication completed");
            assert_eq!(
                reader.scroll_position().item_ix,
                14,
                "saved position must be installed before any landing timer"
            );
        });
    }
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    {
        // Search preparation is deliberately held indefinitely. The
        // published source document must still reach its saved viewport.
        for _ in 0..5 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.executor().advance_clock(Duration::from_millis(20));
            visual.run_until_parked();
        }
        reader.read_with(visual, |reader, cx| {
            let (active, published) = reader.load_status();
            assert!(active && published, "search remains unfinished");
            if source {
                assert!(reader.editing(), "source must not wait for search");
                assert!(
                    !reader.restoring_source(),
                    "source viewport must be visible"
                );
                assert_eq!(reader.source_live_preview(), live_preview);
                if !live_preview {
                    assert_eq!(reader.source_scroll_offset().unwrap().y, px(-400.));
                }
            } else {
                assert_eq!(reader.scroll_position().item_ix, 14);
                assert!(
                    !reader.pending_landing(),
                    "first reader frame is positioned without a timer"
                );
            }
            assert_eq!(
                layout(&root, cx).unwrap().0.position.item,
                14,
                "unpainted preview position must survive persisted source restoration"
            );
        });
        {
            assert_eq!(
                visual
                    .debug_bounds("document-header-viewport")
                    .unwrap()
                    .size
                    .height,
                px(48.),
                "restoration must keep breadcrumbs visible at a mid-note position"
            );
        }
        release_search.try_send(()).unwrap();
        visual.run_until_parked();
    }
    reader.update_visual(visual, |reader| {
        // Native startup can publish state between sync_tree's reveal and
        // the list's first layout. Exercise that ordering explicitly.
        assert!(reader.view().vault().inventory_scanned);
        reader.restore_tree(saved.clone());
    });
    for _ in 0..5 {
        reader.read_with(visual, |reader, _| {
            if source && reader.ui_ready() && !reader.editing() {
                assert!(reader.restoring_source(), "preview must remain hidden");
            }
        });
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.executor().advance_clock(Duration::from_millis(20));
        visual.run_until_parked();
    }
    reader.read_with(visual, |reader, _| {
        assert!(
            reader.document_ready(),
            "positive control: actual document loaded"
        );
        assert_eq!(reader.panels(), &saved.panels);
        assert_eq!(
            reader.panel_widths(),
            &saved.widths,
            "legacy async defaults cannot overwrite saved widths"
        );
        assert_eq!(reader.collapsed(), &saved.collapsed);
        assert_eq!(reader.expanded_paths(), &saved.folders);
        assert_eq!(
            reader.tree_offset(),
            px(saved.tree_scroll),
            "saved tree scroll must survive the initial selected-note reveal"
        );
        if source {
            assert!(reader.editing(), "positive control: source mounted");
            assert!(
                !reader.restoring_source(),
                "restored source must become visible"
            );
            assert_eq!(reader.source_live_preview(), live_preview);
            if live_preview {
                let input = reader.editor_text();
                assert!(input.contains("Unsaved draft sentinel"));
                assert!(!std::fs::read_to_string(root.join("Folder/note.md"))
                    .unwrap()
                    .contains("Unsaved draft sentinel"));
            } else {
                assert_eq!(reader.source_scroll_offset().unwrap().y, px(-400.));
            }
        }
        assert_eq!(reader.navigation_history(), ["other.md", "Folder/note.md"]);
        assert_eq!(reader.history_index(), 1);
        assert_eq!(
            if source {
                reader.source_reader_position()
            } else {
                reader.scroll_position().item_ix
            },
            14
        );
    });
    if live_preview {
        visual.update(|window, cx| {
            assert!(
                !window.notifications(cx).is_empty(),
                "positive control: restored draft announces itself"
            );
            // #930: the draft is already applied, so the offer to
            // restore it must not appear and push the notice away.
            assert_eq!(window.notifications(cx).len(), 1, "one recovery notice");
            window.draw(cx).clear(cx);
        });
        assert!(
            visual.debug_bounds("restore-unsaved-edits").is_none(),
            "no «Restore unsaved edits» for an already restored draft"
        );
        // #930: «Unsaved changes restored» stays readable for most of
        // its 4 s lifetime; nothing pushes it away early.
        visual.executor().advance_clock(Duration::from_secs(3));
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(
                window.notifications(cx).len(),
                1,
                "the restored notice is still shown after 3 s"
            );
            window.draw(cx).clear(cx);
        });
        assert!(
            visual.debug_bounds("restore-unsaved-edits").is_none(),
            "and it is not the offer to restore"
        );
        visual.executor().advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(
                window.notifications(cx).is_empty(),
                "successful recovery notice must expire even while edits remain unsaved"
            )
        });
        reader.read_with(visual, |reader, _| {
            assert!(reader.link_notice_ref().is_none());
            assert!(reader.source_is_dirty());
        });
        reader.update_visual(visual, |reader| {
            reader.open_source_find();
            reader.record_ui_state(true);
            assert!(
                layout(&root, reader.app()).unwrap().0.live_preview,
                "temporary Source during Find must not overwrite the saved choice"
            );
        });
    }
    {
        for _ in 0..2 {
            let before = reader.read_with(visual, |reader, _| {
                let position = reader.scroll_position();
                (
                    reader.source_scroll_offset(),
                    position.item_ix,
                    position.offset_in_item,
                )
            });
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let body = visual.debug_bounds("reader-document").unwrap();
            visual.simulate_event(ScrollEvent {
                position: point(body.center().x, body.top() + px(130.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-24.))),
                ..Default::default()
            });
            visual.run_until_parked();
            let after = reader.read_with(visual, |reader, _| {
                let position = reader.scroll_position();
                (
                    reader.source_scroll_offset(),
                    position.item_ix,
                    position.offset_in_item,
                )
            });
            assert_ne!(before, after, "positive control: restored content scrolls");
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(
                visual
                    .debug_bounds("document-header-viewport")
                    .unwrap()
                    .size
                    .height,
                px(48.),
                "restored header stays pinned during explicit scrolling"
            );
        }
    }
    // Release the dirty editor before its temporary vault disappears.
    drop(reader);
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}
