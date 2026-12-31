//! The Read/Source/Live Preview choice across file switches, Edit mode
//! selection shortcuts and typing without Reader re-renders (#4093, epic #3241).
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{
    self as harness, rendered_open_drafts, EditorReader, EditorRef, Opts, RenderedOpenDraftRow,
};
use std::rc::Rc;
use std::time::Duration;

fn fixture(cx: &mut TestAppContext) -> (EditorReader, &mut VisualTestContext, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    for (path, text) in [
        ("first.md", "# First\r\n\r\n**one** e\u{301} 🧠\r\n"),
        ("second.md", "# Second\n\n[[first|one]]\n"),
        ("third.md", "# Third\n\n| a | b |\n| - | - |\n| c | d |\n"),
        ("plain.txt", "Plain text follows the chosen editing mode.\n"),
        ("table.csv", "a,b\n1,2\n"),
        ("tool.py", "print('code follows the chosen editing mode')\n"),
    ] {
        std::fs::write(root.join(path), text).unwrap();
    }
    // Neither text nor code: always a read-only preview.
    std::fs::write(root.join("asset.bin"), [0u8, 159, 146, 150]).unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("first.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    (reader, visual, temp)
}

fn assert_mode(reader: &EditorRef<'_>, expected: &str, live: Option<bool>) {
    assert_eq!(
        reader.selected_file(),
        expected,
        "actual selected file positive control"
    );
    match live {
        None => assert!(!reader.is_editing(), "explicit Read must remain Read"),
        Some(live) => {
            assert!(
                reader.is_editing(),
                "chosen editing mode must survive the real file-switch pipeline"
            );
            assert_eq!(reader.source_live_preview(), live);
            assert_eq!(reader.store_path(), reader.vault_root().join(expected));
            assert_eq!(
                reader.input().read(reader.cx()).value().as_ref(),
                std::fs::read_to_string(reader.store_path()).unwrap()
            );
        }
    }
}

#[gpui::test]
fn new_note_keeps_read_mode_for_later_file_choices(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(cx);
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "first.md", None);
        r.new_note(window);
    });
    visual.run_until_parked();
    visual.simulate_input("Created from Read");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "Created from Read.md", Some(true));
        assert!(r.view().input().focus_handle(r.cx()).is_focused(window));
        r.open_note("second.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "second.md", None));
    reader.update_in(visual, |r, window| {
        r.open_note("third.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", None));
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/Created from Read.md")).unwrap(),
        "# Created from Read\n"
    );
}

#[gpui::test]
fn sidebar_mode_reopen_keeps_rename_keys_out_of_editor(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(860.)));
    reader.update_in(visual, |r, window| {
        r.toggle_source(window);
        r.set_live_preview(false, window);
        r.reveal_in_tree("second.md", window);
    });
    visual.run_until_parked();
    let before = std::fs::read_to_string(temp.path().join("vault/second.md")).unwrap();
    let row = visual.debug_bounds("tree-row-second.md").unwrap();
    visual.simulate_click(
        point(row.left() + px(70.), row.center().y),
        Modifiers::default(),
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "second.md", Some(false));
        assert!(
            r.tree_focused(window),
            "async reopen must retain tree focus"
        );
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.renaming(), "Enter reaches the actual rename action");
        assert_eq!(r.input().read(r.cx()).value().as_ref(), before);
        assert!(!r.source_is_dirty(), "tree keys must not edit the note");
    });
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/second.md")).unwrap(),
        before
    );
}

#[gpui::test]
fn selected_mode_follows_real_file_choices_and_latest_request(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    reader.read_with(visual, |r| assert_mode(r, "first.md", None));
    reader.update_in(visual, |r, window| {
        r.toggle_source(window); // Actual explicit Source choice.
        r.set_live_preview(false, window);
        assert_mode(&r.view(), "first.md", Some(false));
        r.open_note("second.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "second.md", Some(false)));
    reader.update_in(visual, |r, window| {
        r.set_live_preview(true, window); // Actual explicit LP choice.
        r.open_note("third.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", Some(true)));
    reader.update_in(visual, |r, window| r.open_note("third.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", Some(true)));
    reader.update_in(visual, |r, window| r.toggle_source(window)); // Explicit Read.
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", None));
    reader.update_in(visual, |r, window| r.open_note("first.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "first.md", None));
    reader.update_in(visual, |r, window| {
        r.toggle_source(window);
        r.set_live_preview(false, window);
        r.open_note("second.md", window);
        r.open_note("third.md", window); // Supersedes before the first worker is polled.
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", Some(false)));
}

#[gpui::test]
fn selected_mode_keeps_preview_fallback_and_failed_target_without_forced_editing(
    cx: &mut TestAppContext,
) {
    let (reader, visual, temp) = fixture(cx);
    reader.update_in(visual, |r, window| {
        r.open_live_preview(window);
        assert_mode(&r.view(), "first.md", Some(true));
        r.open_note("asset.bin", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_mode(r, "asset.bin", None);
        assert!(
            r.file_preview(),
            "actual unsupported-Markdown preview fallback"
        );
    });
    reader.update_in(visual, |r, window| r.open_note("second.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "second.md", Some(true)));
    reader.update_in(visual, |r, window| {
        r.set_live_preview(false, window);
        r.open_note("missing.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_eq!(r.current_rel(), "second.md");
        assert!(
            r.link_notice().is_some(),
            "failed prepare reports absence rather than fabricating an editor"
        );
        assert!(!r.is_editing());
    });
    reader.update_in(visual, |r, window| r.open_note("third.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", Some(false)));
    assert!(!temp.path().join("vault/missing.md").exists());
}
/// GitHub #6: a file chosen from the list kept Read for text, CSV and
/// code files, so the chosen editing mode was lost on the way.
#[gpui::test]
fn chosen_editing_mode_carries_to_editable_files_and_back(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    reader.update_in(visual, |r, window| {
        r.toggle_source(window);
        r.set_live_preview(true, window);
        assert_mode(&r.view(), "first.md", Some(true));
        r.open_note("plain.txt", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(r.file_preview(), "positive control: a file view");
        assert_mode(r, "plain.txt", Some(false));
    });
    reader.update_in(visual, |r, window| r.open_note("table.csv", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "table.csv", Some(false)));
    reader.update_in(visual, |r, window| r.open_note("tool.py", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert!(
            r.file_preview_code(),
            "positive control: the code view, which loads asynchronously"
        );
        assert_mode(r, "tool.py", Some(false));
    });
    // Back to a note: Live Preview, not the code editor's plain Source.
    reader.update_in(visual, |r, window| r.open_note("second.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "second.md", Some(true)));
    reader.update_in(visual, |r, window| {
        r.set_live_preview(false, window);
        r.open_note("plain.txt", window);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "plain.txt", Some(false));
        r.open_note("third.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "third.md", Some(false)));
    // Explicit Read on a file is kept for the next files and notes.
    reader.update_in(visual, |r, window| r.open_note("table.csv", window));
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "table.csv", Some(false));
        r.toggle_source(window);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "table.csv", None);
        r.open_note("plain.txt", window);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "plain.txt", None);
        r.open_note("tool.py", window);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "tool.py", None);
        r.open_note("first.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "first.md", None));
}

/// Leaving a text file's editor must not replace the notes' Live Preview
/// choice with that editor's plain Source.
#[gpui::test]
fn text_file_editor_keeps_note_live_preview_choice(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = fixture(cx);
    reader.update_in(visual, |r, window| {
        r.open_live_preview(window);
        assert_mode(&r.view(), "first.md", Some(true));
        r.toggle_source(window); // Explicit Read.
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "first.md", None);
        r.open_note("plain.txt", window);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "plain.txt", None);
        r.toggle_source(window); // Explicit Edit of the text file.
        assert_mode(&r.view(), "plain.txt", Some(false));
        r.open_note("second.md", window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| assert_mode(r, "second.md", Some(true)));
}

#[gpui::test]
fn tree_choice_of_text_file_keeps_mode_and_tree_focus(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(860.)));
    reader.update_in(visual, |r, window| {
        r.toggle_source(window);
        r.set_live_preview(false, window);
        r.reveal_in_tree("plain.txt", window);
    });
    visual.run_until_parked();
    let row = visual.debug_bounds("tree-row-plain.txt").unwrap();
    visual.simulate_click(
        point(row.left() + px(70.), row.center().y),
        Modifiers::default(),
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_mode(&r.view(), "plain.txt", Some(false));
        assert!(
            r.tree_focused(window),
            "the reopened editor must not take tree keys"
        );
        assert!(!r.view().source_is_dirty());
    });
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/plain.txt")).unwrap(),
        "Plain text follows the chosen editing mode.\n"
    );
}

/// #3287: Edit mode keyboard selection shortcuts (word, line, page,
/// document, select-all) and viewport auto-scroll when extending a
/// selection past the top or bottom edge, in both Source and Live Preview.
#[gpui::test]
fn edit_keyboard_selection_shortcuts_and_autoscroll(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let root = std::env::temp_dir().join(format!("okilum-sel3287-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let mut source = String::from("FirstWord SecondWord ThirdWord\n");
    for i in 2..=60 {
        source.push_str(&format!("Line {i:02} body text\n"));
    }
    source.push_str("FinalBottomLine");
    std::fs::write(root.join("long.md"), &source).unwrap();

    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("long.md".into()),
            session_directory: Some(root.join("state")),
            ..Opts::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1200.), px(440.)));
    visual.run_until_parked();
    reader.update_in(visual, |v, window| v.toggle_source(window));
    visual.run_until_parked();

    let input = reader.read_with(visual, |v| v.input());

    let word_left = if cfg!(target_os = "macos") {
        "alt-shift-left"
    } else {
        "ctrl-shift-left"
    };
    let word_right = if cfg!(target_os = "macos") {
        "alt-shift-right"
    } else {
        "ctrl-shift-right"
    };
    let doc_start = if cfg!(target_os = "macos") {
        "cmd-shift-up"
    } else {
        "ctrl-shift-home"
    };
    let doc_end = if cfg!(target_os = "macos") {
        "cmd-shift-down"
    } else {
        "ctrl-shift-end"
    };
    let select_all_key = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };

    let assert_cursor_visible = |visual: &mut VisualTestContext, label: &str| {
        visual.run_until_parked();
        visual.update(|w, cx| w.draw(cx).clear(cx));
        let (cursor, len) = input.read_with(visual, |v, _| (v.cursor(), v.value().len()));
        let probe = if cursor < len {
            cursor..cursor + 1
        } else {
            cursor.saturating_sub(1)..cursor
        };
        let bounds = reader
            .range_to_bounds(visual, &probe)
            .unwrap_or_else(|| panic!("{label}: cursor at {cursor} not in visible layout"));
        let view = reader.input_bounds(visual);
        assert!(
            bounds.top() >= view.top() - px(2.) && bounds.bottom() <= view.bottom() + px(2.),
            "{label}: cursor bounds {bounds:?} outside viewport {view:?}"
        );
    };

    for live_preview in [false, true] {
        let mode = if live_preview {
            "live-preview"
        } else {
            "source"
        };
        reader.update_in(visual, |v, window| {
            v.set_live_preview(live_preview, window);
            let input = v.view().input();
            input.update(v.cx(), |i, cx| {
                i.focus_handle(cx).focus(window, cx);
                i.set_selected_range(0..0, cx);
            });
        });
        visual.run_until_parked();
        visual.update(|w, cx| w.draw(cx).clear(cx));

        // 1. Word selection forward, then shrink backward by one word.
        visual.simulate_keystrokes(&format!("{word_right} {word_right}"));
        visual.run_until_parked();
        let after_two_words = input.read_with(visual, |i, _| i.selected_range());
        assert_eq!(
            &source[after_two_words.clone()],
            "FirstWord SecondWord",
            "{mode}: two word-right selections"
        );
        visual.simulate_keystrokes(word_left);
        visual.run_until_parked();
        let after_one_back = input.read_with(visual, |i, _| i.selected_range());
        assert_eq!(
            &source[after_one_back.clone()],
            "FirstWord ",
            "{mode}: word-left shrinks forward selection from active cursor"
        );

        // 2. Shift+End and Shift+Home.
        input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
        visual.run_until_parked();
        visual.simulate_keystrokes("shift-end");
        visual.run_until_parked();
        assert_eq!(
            &source[input.read_with(visual, |i, _| i.selected_range())],
            "FirstWord SecondWord ThirdWord",
            "{mode}: shift-end selects to end of line"
        );
        visual.simulate_keystrokes("end shift-home");
        visual.run_until_parked();
        assert_eq!(
            &source[input.read_with(visual, |i, _| i.selected_range())],
            "FirstWord SecondWord ThirdWord",
            "{mode}: shift-home selects to start of line"
        );

        // 3. Shift+PageDown and Shift+PageUp scroll viewport and extend selection.
        input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
        visual.run_until_parked();
        visual.update(|w, cx| w.draw(cx).clear(cx));
        let top_y = reader.scroll_offset(visual).y;
        visual.simulate_keystrokes("shift-pagedown shift-pagedown");
        assert_cursor_visible(visual, &format!("{mode} shift-pagedown"));
        let after_pgdn_y = reader.scroll_offset(visual).y;
        assert!(
            after_pgdn_y < top_y - px(50.),
            "{mode}: shift-pagedown must scroll down (was {top_y:?}, now {after_pgdn_y:?})"
        );
        assert!(
            !input
                .read_with(visual, |i, _| i.selected_range())
                .is_empty(),
            "{mode}: shift-pagedown selects text"
        );

        visual.simulate_keystrokes("shift-pageup shift-pageup");
        assert_cursor_visible(visual, &format!("{mode} shift-pageup"));
        let after_pgup_y = reader.scroll_offset(visual).y;
        assert!(
            after_pgup_y > after_pgdn_y + px(50.),
            "{mode}: shift-pageup must scroll back up (was {after_pgdn_y:?}, now {after_pgup_y:?})"
        );

        // 4. Ctrl+Shift+End / Home (Cmd+Shift+Down / Up on macOS) select to doc edges & scroll.
        input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
        visual.run_until_parked();
        visual.update(|w, cx| w.draw(cx).clear(cx));
        visual.simulate_keystrokes(doc_end);
        assert_cursor_visible(visual, &format!("{mode} {doc_end}"));
        assert_eq!(
            input.read_with(visual, |i, _| i.selected_range()),
            0..source.len(),
            "{mode}: {doc_end} selects to end of document"
        );
        assert!(
            reader.scroll_offset(visual).y < px(-200.),
            "{mode}: {doc_end} scrolls to bottom"
        );

        // Place caret at end, then select to start of document.
        input.update(visual, |i, cx| {
            let end = i.value().len();
            i.set_selected_range(end..end, cx);
        });
        visual.run_until_parked();
        visual.update(|w, cx| w.draw(cx).clear(cx));
        visual.simulate_keystrokes(doc_start);
        assert_cursor_visible(visual, &format!("{mode} {doc_start}"));
        assert_eq!(
            input.read_with(visual, |i, _| i.selected_range()),
            0..source.len(),
            "{mode}: {doc_start} selects to start of document"
        );
        assert!(
            reader.scroll_offset(visual).y >= px(-10.),
            "{mode}: {doc_start} scrolls back to top"
        );

        // 5. Shift+Down past bottom edge auto-scrolls viewport with active cursor.
        input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
        visual.run_until_parked();
        visual.update(|w, cx| w.draw(cx).clear(cx));
        for _ in 0..35 {
            visual.simulate_keystrokes("shift-down");
        }
        assert_cursor_visible(visual, &format!("{mode} shift-down"));
        assert!(
            reader.scroll_offset(visual).y < px(-100.),
            "{mode}: shift-down past viewport bottom must scroll"
        );

        // 6. Ctrl+A / Cmd+A selects all.
        input.update(visual, |i, cx| i.set_selected_range(5..5, cx));
        visual.run_until_parked();
        visual.simulate_keystrokes(select_all_key);
        visual.run_until_parked();
        assert_eq!(
            input.read_with(visual, |i, _| i.selected_range()),
            0..source.len(),
            "{mode}: {select_all_key} selects entire document"
        );
    }
}

#[gpui::test]
fn issue3564_typing_does_not_synchronously_rerender_reader(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
    });
    // Removed on drop where the OS allows it: Windows refuses to delete files
    // that the Reader still holds open at the end of the test (#4357).
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().to_path_buf();
    let vault = directory.join("vault");
    let state = directory.join("state");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(vault.join("tiny.md"), "Title\n\nBody paragraph.\n").unwrap();

    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            open_path: Some(vault.join("tiny.md")),
            index_dir: Some(directory.join("index")),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    // Production default has the Notes sidebar open.
    reader.update_in(visual, |reader, window| {
        reader.set_notes_panel(true);
        reader.toggle_source(window);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    let input = reader.read_with(visual, |reader| {
        assert!(reader.notes_panel());
        reader.input()
    });

    let reader_notifies = Rc::new(std::cell::Cell::new(0usize));
    let notifies_counter = reader_notifies.clone();
    let _watch = reader.observe(visual, move || {
        notifies_counter.set(notifies_counter.get() + 1);
    });
    let drafts_notifies = Rc::new(std::cell::Cell::new(0usize));
    let drafts_counter = drafts_notifies.clone();
    let _watch_drafts = reader.observe_open_drafts(visual, move || {
        drafts_counter.set(drafts_counter.get() + 1);
    });

    // First edit (clean -> dirty + line-0 title change) with Notes panel open:
    // must record the open draft immediately, without synchronously notifying
    // the root Reader view on the hot typing frame.
    input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(0..0), "x", window, cx);
    });
    assert_eq!(
        reader_notifies.get(),
        0,
        "first keystroke must not synchronously notify Reader"
    );
    reader.read_with(visual, |reader| {
        assert!(reader.has_open_vault_notes());
    });

    // Second edit on line 0: still 0 synchronous Reader notifications.
    input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(1..1), "y", window, cx);
    });
    assert_eq!(
        reader_notifies.get(),
        0,
        "line-0 typing must not synchronously notify Reader"
    );

    // Positive control: once the throttle window elapses, the Open drafts
    // sub-view refreshes and renders the updated title and dirty marker
    // without notifying the root Reader view.
    visual.executor().advance_clock(Duration::from_millis(150));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        reader_notifies.get(),
        0,
        "sidebar open-drafts refresh must not notify the root Reader view"
    );
    assert!(
        drafts_notifies.get() > 0,
        "OpenDraftsView must be notified after throttle window"
    );
    assert_eq!(
        rendered_open_drafts(reader.entity_id()),
        vec![RenderedOpenDraftRow {
            label: "xyTitle".into(),
            dirty: true,
        }],
        "rendered Open drafts row must reflect updated title and dirty marker"
    );

    // Unrelated Reader notifies must not invalidate or re-render OpenDraftsView.
    let before_unrelated = drafts_notifies.get();
    reader.update(visual, |r| r.notify());
    visual.run_until_parked();
    assert_eq!(
        drafts_notifies.get(),
        before_unrelated,
        "unrelated Reader notify must not notify OpenDraftsView"
    );
}

#[gpui::test]
fn issue3564_continuous_typing_throttles_open_drafts_row(cx: &mut TestAppContext) {
    struct RestorePanelCache;
    impl Drop for RestorePanelCache {
        fn drop(&mut self) {
            harness::set_panel_cache(false);
        }
    }
    harness::set_panel_cache(true);
    let _restore_cache = RestorePanelCache;

    cx.update(|cx| {
        harness::test_init(cx);
    });
    // Removed on drop where the OS allows it: Windows refuses to delete files
    // that the Reader still holds open at the end of the test (#4357).
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().to_path_buf();
    let vault = directory.join("vault");
    let state = directory.join("state");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(vault.join("tiny.md"), "Title\n\nBody paragraph.\n").unwrap();

    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            open_path: Some(vault.join("tiny.md")),
            index_dir: Some(directory.join("index")),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        cx,
    );
    let reader_id = reader.entity_id();
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| {
        reader.set_notes_panel(true);
        reader.toggle_source(window);
    });
    visual.run_until_parked();
    // Let startup background timers (poll_vault 250 ms, workbench 500 ms)
    // settle before measuring typing notifications.
    visual.executor().advance_clock(Duration::from_millis(600));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        rendered_open_drafts(reader_id).is_empty(),
        "clean note has no Open drafts row before typing"
    );

    let input = reader.read_with(visual, |reader| {
        assert!(reader.notes_panel());
        reader.input()
    });

    let reader_notifies = Rc::new(std::cell::Cell::new(0usize));
    let notifies_counter = reader_notifies.clone();
    let _watch_reader = reader.observe(visual, move || {
        notifies_counter.set(notifies_counter.get() + 1);
    });
    let drafts_notifies = Rc::new(std::cell::Cell::new(0usize));
    let drafts_counter = drafts_notifies.clone();
    let _watch_drafts = reader.observe_open_drafts(visual, move || {
        drafts_counter.set(drafts_counter.get() + 1);
    });

    // Type continuously: 8 keys spaced 50 ms apart (350 ms total > 300 ms,
    // every gap < 100 ms) into the first line (non-heading so outline stays
    // unchanged and only the open-drafts view refreshes).
    let keys = ["a", "b", "c", "d", "e", "f", "g", "h"];
    for (i, ch) in keys.iter().enumerate() {
        if i > 0 {
            visual.executor().advance_clock(Duration::from_millis(50));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        let elapsed_ms = i * 50;
        if elapsed_ms == 100 {
            assert_eq!(
                rendered_open_drafts(reader_id),
                vec![RenderedOpenDraftRow {
                    label: "abTitle".into(),
                    dirty: true,
                }],
                "Open drafts row must refresh within 100 ms during continuous typing"
            );
        } else if elapsed_ms == 300 {
            assert_eq!(
                rendered_open_drafts(reader_id),
                vec![RenderedOpenDraftRow {
                    label: "abcdefTitle".into(),
                    dirty: true,
                }],
                "Open drafts row must keep refreshing during continuous typing"
            );
        }

        let pos = i;
        input.update_in(visual, |input, window, cx| {
            input.replace_text_in_range(Some(pos..pos), ch, window, cx);
        });
        assert_eq!(
            reader_notifies.get(),
            0,
            "keystroke {i} must not notify Reader"
        );
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    assert_eq!(
        reader_notifies.get(),
        0,
        "continuous typing and Open drafts throttle must never notify Reader"
    );
    assert!(
        drafts_notifies.get() > 0 && drafts_notifies.get() < keys.len(),
        "throttle must coalesce OpenDraftsView notifies during continuous typing (got {} for {} keys)",
        drafts_notifies.get(),
        keys.len()
    );

    // Trailing flush on pause: after typing stops, the final characters
    // (`g`, `h`) must appear in the rendered Open drafts row without
    // notifying the root Reader view.
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        reader_notifies.get(),
        0,
        "trailing flush on pause must not notify Reader"
    );
    assert_eq!(
        rendered_open_drafts(reader_id),
        vec![RenderedOpenDraftRow {
            label: "abcdefghTitle".into(),
            dirty: true,
        }],
        "trailing flush on pause must render the final Open drafts title"
    );
}

/// The open-note watch rereads the note about 300 ms after Edit opens it. The
/// reread finds the same bytes and no conflict copies, so the root Reader view
/// has nothing to redraw in the middle of a typing pause (#4359).
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue4359_unchanged_reread_in_a_typing_pause_does_not_notify_reader(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture(cx);
    // The first vault poll, 250 ms after opening, looks up agent proposals and
    // redraws once. It is not part of the reread, so let it pass.
    visual.executor().advance_clock(Duration::from_millis(250));
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| reader.toggle_source(window));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    let input = reader.read_with(visual, |reader| reader.input());
    let notifies = Rc::new(std::cell::Cell::new(0usize));
    let counter = notifies.clone();
    let _watch = reader.observe(visual, move || counter.set(counter.get() + 1));
    let rereads = harness::unchanged_rereads();
    input.update_in(visual, |input, window, cx| {
        // In the paragraph: an edited heading changes the outline.
        input.replace_text_in_range(Some(11..11), "x", window, cx);
    });
    // Edit gets a new watch on the next 250 ms tick. Its reread is due 300 ms
    // later, so it runs on the 750 ms tick, before autosave at 1 s.
    for _ in 0..16 {
        visual.executor().advance_clock(Duration::from_millis(50));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert_eq!(
        harness::unchanged_rereads() - rereads,
        1,
        "the reread must have finished before its notifications are counted"
    );
    assert_eq!(
        notifies.get(),
        0,
        "rereading an unchanged note must not notify Reader"
    );

    // Positive control: the same watch does redraw for a conflict copy. Its
    // event comes from the operating system, so wait for it.
    std::fs::write(
        temp.path()
            .join("vault/first.sync-conflict-20261225-123456-ABC2345.md"),
        "other version",
    )
    .unwrap();
    let start = std::time::Instant::now();
    while visual.debug_bounds("sync-conflict-banner").is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the open-note watch must report a conflict copy"
        );
        std::thread::sleep(Duration::from_millis(25));
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(notifies.get() > 0, "Reader notifications are observed");
}

#[gpui::test]
fn unrelated_reader_notify_does_not_bypass_open_drafts_typing_throttle(cx: &mut TestAppContext) {
    struct RestorePanelCache;
    impl Drop for RestorePanelCache {
        fn drop(&mut self) {
            harness::set_panel_cache(false);
        }
    }
    harness::set_panel_cache(true);
    let _restore_cache = RestorePanelCache;
    cx.update(|cx| {
        harness::test_init(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().to_path_buf();
    let vault = directory.join("vault");
    let state = directory.join("state");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(vault.join("tiny.md"), "Title\n\nBody paragraph.\n").unwrap();

    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            open_path: Some(vault.join("tiny.md")),
            index_dir: Some(directory.join("index")),
            session_directory: Some(state),
            ..Default::default()
        },
        cx,
    );
    let reader_id = reader.entity_id();
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| {
        reader.set_notes_panel(true);
        reader.toggle_source(window);
    });
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(600));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        rendered_open_drafts(reader_id).is_empty(),
        "clean note has no Open drafts row before typing"
    );

    let input = reader.read_with(visual, |reader| reader.input());
    let drafts_notifies = Rc::new(std::cell::Cell::new(0usize));
    let drafts_counter = drafts_notifies.clone();
    let _watch_drafts = reader.observe_open_drafts(visual, move || {
        drafts_counter.set(drafts_counter.get() + 1);
    });

    // First keystroke arms the 100 ms OpenDraftsView throttle.
    input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(0..0), "a", window, cx);
    });
    // An unrelated Reader notify before the throttle expires must not flush
    // OpenDraftsView onto the hot first-key frame (#3564).
    reader.update_in(visual, |reader, _| reader.notify());
    visual.run_until_parked();
    assert_eq!(
        drafts_notifies.get(),
        0,
        "unrelated Reader notify must not bypass the armed OpenDraftsView throttle"
    );

    // Positive control: once the 100 ms throttle expires, OpenDraftsView flushes.
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        drafts_notifies.get() >= 1,
        "OpenDraftsView must notify when the 100 ms throttle expires"
    );
    assert_eq!(
        rendered_open_drafts(reader_id),
        vec![RenderedOpenDraftRow {
            label: "aTitle".into(),
            dirty: true,
        }]
    );
}
