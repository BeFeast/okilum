use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::document_link_landing_fixture::{self as harness, Launch};
use okilum_shell_kit::reader_layout;

#[gpui::test]
fn document_keys_scroll_after_click_and_compact_sidebar_selection(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Start.md"), "# Start").unwrap();
    std::fs::write(
        root.join("Long.md"),
        (0..200)
            .map(|i| format!("Paragraph {i}. Enough text to scroll.\n\n"))
            .collect::<String>(),
    )
    .unwrap();
    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("Long.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Launch::default()
        },
    );
    let position = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| {
            let top = r.list_state().logical_scroll_top();
            (top.item_ix, f32::from(top.offset_in_item))
        })
    };
    for width in [1400., 664.] {
        visual.simulate_resize(size(px(width), px(800.)));
        visual.run_until_parked();
        if width < 1000. {
            reader.update(visual, |r| r.open_note("Start.md", None));
            visual.run_until_parked();
            reader.update(visual, |r| {
                r.reveal_in_tree("Long.md");
                let row = r
                    .tree()
                    .rows
                    .iter()
                    .find(|row| row.path == "Long.md")
                    .unwrap()
                    .clone();
                r.activate_tree_row(&row);
            });
            visual.run_until_parked();
            reader.update(visual, |r| {
                assert!(!r.panels().visible(reader_layout::Panel::Notes, width));
                assert!(r.content_focused());
            });
        } else {
            let content = reader.read_with(visual, |r| r.content());
            let bounds = content.read_with(visual, |c, _| c.bounds());
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
        }
        let before = position(visual);
        // The action itself must reject another focus owner, even when
        // dispatched directly instead of through its narrow key context.
        reader.update(visual, |r| {
            r.focus_tree();
            r.scroll_reader_key(1., true);
            r.focus_content();
        });
        visual.run_until_parked();
        assert_eq!(
            before,
            position(visual),
            "tree focus cannot scroll the note"
        );
        visual.simulate_keystrokes("down");
        visual.run_until_parked();
        let after_line = position(visual);
        assert_ne!(before, after_line, "Down scrolls at width {width}");
        visual.simulate_keystrokes("pagedown");
        visual.run_until_parked();
        let after_page = position(visual);
        assert_ne!(after_line, after_page, "Page Down scrolls at width {width}");
        visual.simulate_keystrokes("pageup");
        visual.run_until_parked();
        assert_ne!(after_page, position(visual));
    }
}

#[gpui::test]
fn read_space_and_shift_space_scroll_page_and_keep_controls(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let body: String = (0..180)
        .map(|i| format!("Paragraph {i:03}. Enough reading text to fill many pages.\n\n"))
        .collect();
    std::fs::write(root.join("Long.md"), format!("# Long\n\n{body}")).unwrap();
    std::fs::write(root.join("Second.md"), format!("# Second\n\n{body}")).unwrap();

    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("Long.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Launch::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();

    let position = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| {
            let top = r.list_state().logical_scroll_top();
            (top.item_ix, f32::from(top.offset_in_item))
        })
    };

    reader.update(visual, |r| r.focus_content());
    visual.run_until_parked();
    let at_top = position(visual);

    // Shift+Space at top does nothing.
    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    assert_eq!(at_top, position(visual), "Shift+Space at top must not move");

    // Space pages down.
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    let after_down = position(visual);
    assert!(
        after_down.0 > at_top.0 || after_down.1 > at_top.1,
        "Space in Read must scroll down: before={at_top:?}, after={after_down:?}"
    );

    // Shift+Space pages back up.
    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    let after_up = position(visual);
    assert!(
        after_up.0 < after_down.0 || (after_up.0 == after_down.0 && after_up.1 < after_down.1),
        "Shift+Space in Read must scroll up: before={after_down:?}, after={after_up:?}"
    );

    // Control: tree focus must not scroll Read when Space is pressed.
    let before_tree = position(visual);
    reader.update(visual, |r| r.focus_tree());
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(
        before_tree,
        position(visual),
        "Space in tree must not scroll Read"
    );

    // Control: Source mode still types a space.
    reader.update(visual, |r| r.toggle_source());
    visual.run_until_parked();
    let before_source = reader.read_with(visual, |r| {
        r.editing_input().unwrap().read(r.cx()).value().to_string()
    });
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    let after_source = reader.read_with(visual, |r| {
        r.editing_input().unwrap().read(r.cx()).value().to_string()
    });
    assert_eq!(
        after_source.len(),
        before_source.len() + 1,
        "Space in Source must insert a space character"
    );

    // Control: Live Preview still types a space.
    reader.update(visual, |r| r.toggle_live_preview());
    visual.run_until_parked();
    let before_live = reader.read_with(visual, |r| {
        r.editing_input().unwrap().read(r.cx()).value().to_string()
    });
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    let after_live = reader.read_with(visual, |r| {
        r.editing_input().unwrap().read(r.cx()).value().to_string()
    });
    assert_eq!(
        after_live.len(),
        before_live.len() + 1,
        "Space in Live Preview must insert a space character"
    );

    // Control: Find-in-note input keeps Space instead of scrolling Read.
    reader.update(visual, |r| r.toggle_source());
    visual.run_until_parked();
    reader.update(visual, |r| r.focus_content());
    visual.run_until_parked();
    let before_find = position(visual);
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-f");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-f");
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(
        before_find,
        position(visual),
        "Space in Find-in-note must not scroll Read"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
}

#[gpui::test]
fn tree_letter_jump_selects_cycles_and_keeps_controls(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    for folder in [
        "Alpha",
        "Beta",
        "Bravo",
        "Kiwi",
        "Maple",
        "Meadow",
        "Tangerine",
        "Tasks",
        "Заметки",
        "שלום",
    ] {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("child.md"), format!("# {folder} child\n")).unwrap();
    }
    std::fs::write(root.join("Quarry.md"), "# Quarry\n").unwrap();

    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("Alpha/child.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Launch::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();

    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha");
        r.tree_mut().cursor = Some("Alpha".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    assert!(
        reader.read_with(visual, |r| r.tree().rows.len() >= 7),
        "tree rows must be visible before testing type-ahead"
    );

    let cursor = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| r.tree().cursor.clone())
    };
    let open_rel = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| r.current_rel().to_owned())
    };

    // Single letter jumps to next matching folder without opening or expanding.
    visual.simulate_keystrokes("b");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Beta"));
    assert_eq!(open_rel(visual), "Alpha/child.md");
    assert!(
        !reader.read_with(visual, |r| r.tree().expanded_paths().contains("Beta")),
        "letter jump must not expand matched folder"
    );

    // Repeating the same letter cycles to the next match and wraps around.
    visual.simulate_keystrokes("b");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Bravo"));
    visual.simulate_keystrokes("b");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Beta"));

    // Fast prefix jumps past Maple to Meadow.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_keystrokes("m");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Maple"));
    visual.simulate_keystrokes("e");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Meadow"));

    // Fallback to note when no folder matches, without opening it.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_keystrokes("q");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Quarry.md"));
    assert_eq!(open_rel(visual), "Alpha/child.md");

    // Cyrillic and Hebrew via produced layout character (key_char).
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::none(),
            key: "p".into(),
            key_char: Some("з".into()),
        },
        is_held: false,
        prefer_character_input: false,
    });
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Заметки"));

    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::none(),
            key: "a".into(),
            key_char: Some("ש".into()),
        },
        is_held: false,
        prefer_character_input: false,
    });
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("שלום"));

    // Control: when Read content has focus, typing a letter does not move tree cursor.
    reader.update(visual, |r| r.focus_content());
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_keystrokes("b");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("שלום"));

    // In the tree, 'k' selects "Kiwi" without changing the open note.
    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha");
        r.tree_mut().cursor = Some("Alpha".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    let before_k = open_rel(visual);
    visual.simulate_keystrokes("k");
    visual.run_until_parked();
    assert_eq!(
        cursor(visual).as_deref(),
        Some("Kiwi"),
        "plain 'k' in tree must jump to Kiwi"
    );
    assert_eq!(
        open_rel(visual),
        before_k,
        "plain 'k' in tree must not open another note"
    );

    // Typing "task" quickly in the tree selects "Tasks" and opens nothing.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    for key in ["t", "a", "s", "k"] {
        visual.simulate_keystrokes(key);
        visual.run_until_parked();
    }
    assert_eq!(
        cursor(visual).as_deref(),
        Some("Tasks"),
        "typing 'task' quickly in tree must jump to Tasks"
    );
    assert_eq!(
        open_rel(visual),
        before_k,
        "typing 'task' in tree must not open another note"
    );

    // Control: with focus on the Read page, 'j' and 'k' still open next / previous note.
    reader.update(visual, |r| r.focus_content());
    visual.run_until_parked();
    visual.simulate_keystrokes("j");
    visual.run_until_parked();
    let after_page_j = open_rel(visual);
    assert_ne!(
        after_page_j, before_k,
        "'j' on the Read page must still open the next note"
    );
    visual.simulate_keystrokes("k");
    visual.run_until_parked();
    assert_eq!(
        open_rel(visual),
        before_k,
        "'k' on the Read page must still open the previous note"
    );

    // Control: Quick Open search field keeps typed letters instead of jumping the tree.
    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha");
        r.tree_mut().cursor = Some("Alpha".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    assert!(
        reader.read_with(visual, |r| r.tree().rows.len() >= 7),
        "tree rows must be visible before testing type-ahead"
    );
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-k");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-k");
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_keystrokes("b");
    visual.run_until_parked();
    assert_eq!(
        cursor(visual).as_deref(),
        Some("Alpha"),
        "Quick Open search field must keep typed letters"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Control: inline rename (F2) keeps typed letters instead of jumping the tree.
    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha");
        r.tree_mut().cursor = Some("Alpha".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    assert!(
        reader.read_with(visual, |r| r.tree().rows.len() >= 7),
        "tree rows must be visible before testing type-ahead"
    );
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_keystrokes("b");
    visual.run_until_parked();
    assert_eq!(
        cursor(visual).as_deref(),
        Some("Alpha"),
        "inline rename must keep typed letters"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
}

#[gpui::test]
fn tree_space_and_shift_space_scroll_open_read_note_and_keep_controls(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    for folder in ["Folder", "Maple", "Meadow"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("inside.md"), format!("# {folder}\n")).unwrap();
    }
    let body: String = (0..180)
        .map(|i| format!("Paragraph {i:03}. Enough reading text to fill many pages.\n\n"))
        .collect();
    std::fs::write(root.join("Alpha.md"), format!("# Alpha\n\n{body}")).unwrap();
    std::fs::write(root.join("Beta.md"), format!("# Beta\n\n{body}")).unwrap();
    std::fs::write(root.join("blob.bin"), b"binary attachment").unwrap();

    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root.clone()),
            note: Some("Alpha.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Launch::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();

    let position = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| {
            let top = r.list_state().logical_scroll_top();
            (top.item_ix, f32::from(top.offset_in_item))
        })
    };
    let open_rel = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| r.current_rel().to_owned())
    };
    let cursor = |visual: &mut gpui::VisualTestContext| {
        reader.read_with(visual, |r| r.tree().cursor.clone())
    };

    // Focus tree on the open Read note: Space scrolls down, Shift+Space scrolls up,
    // and focus stays in the tree.
    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha.md");
        r.focus_tree();
    });
    visual.run_until_parked();
    let at_top = position(visual);
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    let after_down = position(visual);
    assert!(
        after_down.0 > at_top.0 || after_down.1 > at_top.1,
        "Space on open Read note in tree must scroll down"
    );
    assert!(
        reader.update(visual, |r| r.tree_focused()),
        "focus must stay in the tree after Space"
    );

    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    let after_up = position(visual);
    assert!(
        after_up.0 < after_down.0 || (after_up.0 == after_down.0 && after_up.1 < after_down.1),
        "Shift+Space on open Read note in tree must scroll up"
    );
    assert!(
        reader.update(visual, |r| r.tree_focused()),
        "focus must stay in the tree after Shift+Space"
    );

    // Shift+Space on another row does nothing and neither resets nor feeds type-ahead.
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    visual.simulate_keystrokes("m");
    visual.run_until_parked();
    assert_eq!(cursor(visual).as_deref(), Some("Maple"));
    let pos_before_other = position(visual);
    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    assert_eq!(position(visual), pos_before_other);
    assert_eq!(cursor(visual).as_deref(), Some("Maple"));
    visual.simulate_keystrokes("e");
    visual.run_until_parked();
    assert_eq!(
        cursor(visual).as_deref(),
        Some("Meadow"),
        "Shift+Space must not reset or feed tree type-ahead"
    );

    // Folder: Space expands/collapses as before; Shift+Space does nothing.
    reader.update(visual, |r| {
        r.tree_mut().cursor = Some("Folder".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    assert!(!reader.read_with(visual, |r| r.tree().expanded_paths().contains("Folder")));
    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    assert!(!reader.read_with(visual, |r| r.tree().expanded_paths().contains("Folder")));
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert!(reader.read_with(visual, |r| r.tree().expanded_paths().contains("Folder")));

    // Attachment: Shift+Space does nothing; Space previews as before (and closes on second Space).
    reader.update(visual, |r| {
        r.tree_mut().cursor = Some("blob.bin".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    assert_eq!(open_rel(visual), "Alpha.md");
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(open_rel(visual), "Alpha.md");

    // Multiple selection: Space does not scroll Read.
    reader.update(visual, |r| {
        r.tree_mut().select_click("Alpha.md", false, false);
        r.tree_mut().select_click("Beta.md", true, false);
        r.tree_mut().cursor = Some("Alpha.md".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    let pos_before_multi = position(visual);
    visual.simulate_keystrokes("shift-space");
    visual.run_until_parked();
    assert_eq!(position(visual), pos_before_multi);
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(
        position(visual),
        pos_before_multi,
        "Space with multiple selection must not scroll Read"
    );

    // Inline rename: Space types a space into rename field and does not scroll Read.
    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha.md");
        r.focus_tree();
    });
    visual.run_until_parked();
    let pos_before_rename = position(visual);
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(position(visual), pos_before_rename);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // Same note in Source and Live Preview: Space and Shift+Space in tree leave text
    // and scroll position unchanged.
    for live in [false, true] {
        reader.update(visual, |r| {
            if live {
                r.toggle_live_preview();
            } else {
                r.toggle_source();
            }
        });
        visual.run_until_parked();
        let before_text = reader.read_with(visual, |r| {
            r.editing_input().unwrap().read(r.cx()).value().to_string()
        });
        let before_edit_scroll = reader.read_with(visual, |r| {
            r.editing_input().unwrap().read(r.cx()).scroll_offset().y
        });
        reader.update(visual, |r| {
            r.reveal_in_tree("Alpha.md");
            r.focus_tree();
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("space");
        visual.run_until_parked();
        visual.simulate_keystrokes("shift-space");
        visual.run_until_parked();
        let after_text = reader.read_with(visual, |r| {
            r.editing_input().unwrap().read(r.cx()).value().to_string()
        });
        let after_edit_scroll = reader.read_with(visual, |r| {
            r.editing_input().unwrap().read(r.cx()).scroll_offset().y
        });
        assert_eq!(after_text, before_text, "editing text must be unchanged");
        assert_eq!(
            after_edit_scroll, before_edit_scroll,
            "editing scroll must be unchanged"
        );
    }
    reader.update(visual, |r| r.toggle_source());
    visual.run_until_parked();

    // Another note: Space opens it as before.
    reader.update(visual, |r| {
        r.tree_mut().cursor = Some("Beta.md".into());
        r.focus_tree();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    assert_eq!(open_rel(visual), "Beta.md");

    // Two panes: the pane whose note is the open one scrolls, the other does not.
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-\\");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-\\");
    visual.run_until_parked();
    reader.update(visual, |r| r.open_note("Alpha.md", None));
    visual.run_until_parked();
    let alpha_before = position(visual);
    reader.update(visual, |r| {
        r.reveal_in_tree("Alpha.md");
        r.focus_tree();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("space");
    visual.run_until_parked();
    let alpha_after = position(visual);
    assert!(
        alpha_after.0 > alpha_before.0 || alpha_after.1 > alpha_before.1,
        "active pane showing Alpha.md must scroll"
    );
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-alt-left");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-alt-left");
    visual.run_until_parked();
    assert_eq!(open_rel(visual), "Beta.md");
    assert_eq!(
        position(visual),
        (0, 0.0),
        "other pane showing Beta.md must not scroll"
    );
}
