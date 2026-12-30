//! #2957: after Maximize note or a panel hide in a read-only file viewer,
//! keyboard focus must stay in the drawn document so the next chord works
//! without a click. Every step dispatches the real platform keystroke
//! through the rendered window.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::issue2957_focus_kept_fixture::{
    self as harness, FocusReader, Panel, BACKLINKS_KEY, MAXIMIZE_NOTE_KEY, NOTE_WIDTH_KEY,
};
use std::time::Duration;

/// Synthetic JSON, opened in the Formatted (read-only) code viewer.
const TEST_JSON: &str =
    "{\n  \"name\": \"sample\",\n  \"items\": [1, 2, 3],\n  \"nested\": {\"flag\": true}\n}\n";

struct Fixture {
    reader: FocusReader,
    _temp: tempfile::TempDir,
}

fn open_json(cx: &mut TestAppContext, width: f32) -> (Fixture, &mut VisualTestContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("test1.json"), TEST_JSON).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n\nSynthetic.\n").unwrap();
    cx.update(|cx| harness::init(&state, cx));
    let (reader, visual) = FocusReader::open(
        cx,
        root,
        "test1.json",
        state.clone(),
        temp.path().join("index"),
    );
    visual.simulate_resize(size(px(width), px(768.)));
    settle(visual);
    visual.update(|_, cx| reader.assert_formatted_code_loaded(cx));
    (
        Fixture {
            reader,
            _temp: temp,
        },
        visual,
    )
}

fn settle(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(130));
    visual.run_until_parked();
}

fn press(visual: &mut VisualTestContext, keys: &str) {
    visual.simulate_keystrokes(keys);
    settle(visual);
}

/// A real click into the drawn document, as in the QA steps.
fn click_document(fixture: &Fixture, visual: &mut VisualTestContext) {
    let bounds = visual
        .debug_bounds("reader-code-file")
        .expect("the code viewer is drawn");
    visual.simulate_click(
        point(bounds.left() + px(60.), bounds.top() + px(40.)),
        Modifiers::default(),
    );
    settle(visual);
    visual.update(|window, cx| {
        assert!(
            fixture.reader.code_contains_focus(window, cx),
            "positive control: the click put focus in the document"
        );
    });
}

fn visible(fixture: &Fixture, visual: &mut VisualTestContext, panel: Panel) -> bool {
    visual.update(|_, cx| fixture.reader.visible(panel, cx))
}

#[gpui::test]
fn issue2957_maximize_chord_twice_in_formatted_json_restores_panels_and_keeps_shortcuts(
    cx: &mut TestAppContext,
) {
    let (fixture, visual) = open_json(cx, 1366.);
    visual.update(|_, cx| {
        fixture.reader.open_panel(Panel::Notes, cx);
        fixture.reader.open_panel(Panel::Backlinks, cx);
    });
    settle(visual);
    assert!(visible(&fixture, visual, Panel::Notes));
    assert!(visible(&fixture, visual, Panel::Backlinks));
    click_document(&fixture, visual);

    press(visual, MAXIMIZE_NOTE_KEY);
    visual.update(|window, cx| {
        assert!(fixture.reader.maximized(cx), "first press maximizes");
        assert!(
            fixture.reader.code_contains_focus(window, cx),
            "focus stays in the JSON viewer, so its keyboard scrolling and selection keep working"
        );
    });
    assert!(!visible(&fixture, visual, Panel::Notes));
    assert!(!visible(&fixture, visual, Panel::Backlinks));

    // Ctrl+Shift+W (Windows) / ⌥⌘W / Ctrl+Alt+W, still without a click.
    let full_width = visual.update(|_, cx| harness::full_note_width(cx));
    press(visual, NOTE_WIDTH_KEY);
    assert_ne!(
        visual.update(|_, cx| harness::full_note_width(cx)),
        full_width,
        "the note width chord works right after Maximize"
    );

    press(visual, MAXIMIZE_NOTE_KEY);
    visual.update(|_, cx| {
        assert!(!fixture.reader.maximized(cx), "second press restores");
    });
    assert!(visible(&fixture, visual, Panel::Notes));
    assert!(visible(&fixture, visual, Panel::Backlinks));

    // Ctrl/Cmd+E switches to Edit without a click.
    press(visual, "secondary-e");
    visual.update(|_, cx| {
        assert!(
            fixture.reader.editing(cx),
            "the Edit chord works after restore"
        );
    });
    // Edit keeps working as before: Maximize twice from the editor.
    press(visual, MAXIMIZE_NOTE_KEY);
    visual.update(|window, cx| {
        assert!(fixture.reader.maximized(cx));
        assert!(
            fixture.reader.edit_input_focused(window, cx),
            "Edit keeps its editor focused"
        );
    });
    press(visual, MAXIMIZE_NOTE_KEY);
    visual.update(|_, cx| assert!(!fixture.reader.maximized(cx)));
}

#[gpui::test]
fn issue2957_right_panel_chord_twice_in_formatted_json_docked(cx: &mut TestAppContext) {
    let (fixture, visual) = open_json(cx, 1366.);
    visual.update(|_, cx| fixture.reader.open_panel(Panel::Backlinks, cx));
    settle(visual);
    assert!(visible(&fixture, visual, Panel::Backlinks));
    click_document(&fixture, visual);

    press(visual, BACKLINKS_KEY);
    assert!(
        !visible(&fixture, visual, Panel::Backlinks),
        "first press hides"
    );
    press(visual, BACKLINKS_KEY);
    assert!(
        visible(&fixture, visual, Panel::Backlinks),
        "second press shows the panel again without a click"
    );
    press(visual, BACKLINKS_KEY);
    assert!(!visible(&fixture, visual, Panel::Backlinks));
    press(visual, "secondary-e");
    visual.update(|_, cx| {
        assert!(
            fixture.reader.editing(cx),
            "the Edit chord works after a hide"
        );
    });
}

#[gpui::test]
fn issue2957_right_panel_chord_and_backdrop_in_formatted_json_overlay(cx: &mut TestAppContext) {
    let (fixture, visual) = open_json(cx, 700.);
    assert!(
        visual.update(|_, cx| fixture.reader.is_overlay_layout(cx)),
        "positive control: 700 px uses the overlay layout"
    );
    visual.update(|_, cx| {
        fixture.reader.close_panel(Panel::Notes, cx);
        fixture.reader.close_panel(Panel::Backlinks, cx);
    });
    settle(visual);
    assert!(!visible(&fixture, visual, Panel::Backlinks));
    click_document(&fixture, visual);

    press(visual, BACKLINKS_KEY);
    assert!(visible(&fixture, visual, Panel::Backlinks), "opens");
    press(visual, BACKLINKS_KEY);
    assert!(!visible(&fixture, visual, Panel::Backlinks), "hides");
    press(visual, BACKLINKS_KEY);
    assert!(
        visible(&fixture, visual, Panel::Backlinks),
        "the chord works again after the overlay hid, without a click"
    );

    // A click on the backdrop dismisses the overlay; the chord still works.
    let backdrop = visual
        .debug_bounds("reader-panel-backdrop")
        .expect("overlay backdrop is drawn");
    visual.simulate_click(
        point(backdrop.left() + px(30.), backdrop.center().y),
        Modifiers::default(),
    );
    settle(visual);
    assert!(
        !visible(&fixture, visual, Panel::Backlinks),
        "backdrop dismisses"
    );
    press(visual, BACKLINKS_KEY);
    assert!(
        visible(&fixture, visual, Panel::Backlinks),
        "the chord works after a backdrop dismissal"
    );
}

/// No note selected: the main area draws the empty vault page, not the note's
/// TextView, so focus must go to the Reader itself.
#[gpui::test]
fn issue2957_maximize_and_right_panel_chords_twice_with_no_note_selected(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("Fresh");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    cx.update(|cx| harness::init(&state, cx));
    let (reader, visual) =
        FocusReader::open_empty(cx, root, state.clone(), temp.path().join("index"));
    visual.simulate_resize(size(px(1366.), px(768.)));
    settle(visual);
    let fixture = Fixture {
        reader,
        _temp: temp,
    };
    visual.update(|window, cx| {
        assert!(
            fixture.reader.selected_file_is_empty(cx),
            "no note is selected"
        );
        assert!(
            fixture.reader.showing_now_feed(cx),
            "fresh vaults start on Now (#3671)"
        );
        fixture.reader.set_now_enabled(false, window, cx);
        fixture.reader.open_panel(Panel::Notes, cx);
        fixture.reader.open_panel(Panel::Backlinks, cx);
        // Where a click on the empty page puts focus: the Reader's own handle.
        fixture.reader.focus_reader(window, cx);
    });
    settle(visual);
    assert!(
        visual.debug_bounds("reader-empty-vault").is_some(),
        "positive control: the empty vault page is drawn"
    );
    assert!(visible(&fixture, visual, Panel::Notes));
    assert!(visible(&fixture, visual, Panel::Backlinks));

    press(visual, MAXIMIZE_NOTE_KEY);
    visual.update(|_, cx| {
        assert!(fixture.reader.maximized(cx), "first press maximizes");
    });
    press(visual, MAXIMIZE_NOTE_KEY);
    visual.update(|_, cx| {
        assert!(
            !fixture.reader.maximized(cx),
            "second press restores without a click"
        );
    });
    assert!(visible(&fixture, visual, Panel::Backlinks));

    press(visual, BACKLINKS_KEY);
    assert!(
        !visible(&fixture, visual, Panel::Backlinks),
        "first press hides"
    );
    press(visual, BACKLINKS_KEY);
    assert!(
        visible(&fixture, visual, Panel::Backlinks),
        "second press shows the panel again without a click"
    );
}
