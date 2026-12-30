//! #4317: in every state of Now the keyboard focus is on something drawn, so
//! the window shortcuts work without a click. The tabs are clicked and every
//! key is a real keystroke through the rendered window.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::issue2957_focus_kept_fixture::{
    self as harness, FocusReader, Panel, BACKLINKS_KEY,
};
use okilum_shell::reader_workbench_fixture::WorkbenchReader;
use std::path::PathBuf;
use std::time::Duration;

const EMPTY_FEED: &str = r#"{"version":2,"generated_at":"2026-11-27T18:05:00Z","groups":[]}"#;
/// One case to decide: its row has a text field.
const CASE_FEED: &str = r#"{"version":2,"generated_at":"2026-11-27T18:05:00Z","groups":[
    {"id":"answer","items":[{"id":"case","group":"answer","kind":"question","area":"lab",
        "title":"Release channel","source_path":"state/lab/case.md","overdue":false,
        "answer_target":{"kind":"case","path":"state/lab/case.md"}}]}]}"#;

struct Fixture {
    reader: FocusReader,
    feed: PathBuf,
    _temp: tempfile::TempDir,
}

/// A vault shown on its note, with `feed` as the snapshot file of Now.
fn open<'a>(
    cx: &'a mut TestAppContext,
    feed: Option<&str>,
) -> (Fixture, &'a mut VisualTestContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    std::fs::create_dir_all(root.join("state/lab")).unwrap();
    std::fs::create_dir_all(root.join("@views/out")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("state/lab/@index.md"), "# Lab\n\n## Intentions\n").unwrap();
    let case =
        "---\ntype: case\ncase_status: needs-decision\n---\n# Release channel\n\n## History\n";
    std::fs::write(root.join("state/lab/case.md"), case).unwrap();
    std::fs::write(root.join("Feed.md"), "# Morning briefing\n").unwrap();
    std::fs::write(root.join("Other.md"), "# Field notebook\n").unwrap();
    let path = root.join("@views/out/now.json");
    if let Some(feed) = feed {
        std::fs::write(&path, feed).unwrap();
    }
    cx.update(|cx| harness::init(&state, cx));
    let index = temp.path().join("index");
    let (reader, visual) = FocusReader::open(cx, root, "Feed.md", state, index);
    visual.simulate_resize(size(px(1366.), px(768.)));
    settle(visual);
    visual.update(|_, cx| reader.open_panel(Panel::Notes, cx));
    settle(visual);
    let fixture = Fixture {
        reader,
        feed: path,
        _temp: temp,
    };
    (fixture, visual)
}

/// Frames are drawn explicitly: lost focus is only detected while drawing.
fn settle(visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.run_until_parked();
}

fn press(visual: &mut VisualTestContext, keys: &str) {
    visual.simulate_keystrokes(keys);
    settle(visual);
}

fn drawn(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    visual.debug_bounds(selector).is_some()
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    settle(visual);
}

/// From the first heading past the second one to the case, then into its field.
fn focus_the_decision_field(visual: &mut VisualTestContext) {
    press(visual, "down down tab");
    visual.simulate_input("draft");
    settle(visual);
    visual.update(|window, _| {
        let typing = window.context_stack();
        assert!(
            typing.iter().any(|context| context.contains("Input")),
            "control: Tab puts the focus in the Decision field"
        );
    });
}

/// Quick Open opens, closes with Escape, and opens again without a click.
fn assert_quick_open(visual: &mut VisualTestContext, state: &str) {
    for attempt in ["first", "second"] {
        press(visual, "secondary-k");
        assert!(drawn(visual, "quick-open"), "{state}: {attempt} Quick Open");
        press(visual, "escape");
        assert!(!drawn(visual, "quick-open"), "{state}: Escape closes it");
    }
}

fn assert_shortcuts(fixture: &Fixture, visual: &mut VisualTestContext, state: &str) {
    assert_quick_open(visual, state);
    let panel = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| fixture.reader.visible(Panel::Backlinks, cx))
    };
    let before = panel(visual);
    press(visual, BACKLINKS_KEY);
    assert_ne!(panel(visual), before, "{state}: the right panel toggles");
    press(visual, BACKLINKS_KEY);
    assert_eq!(panel(visual), before, "{state}: and toggles back");
    // Find belongs to the document; it must not take the keys away from Now.
    press(visual, "secondary-f");
    press(visual, "escape");
    assert_quick_open(visual, state);
}

fn now_then_tree(cx: &mut TestAppContext, feed: Option<&str>, state: &str, shown: &'static str) {
    let (fixture, visual) = open(cx, feed);
    assert_quick_open(visual, "control: on the note");
    click(visual, "left-mode-now");
    assert!(drawn(visual, shown), "{state}: {shown} is drawn");
    assert_shortcuts(&fixture, visual, state);
    click(visual, "left-mode-tree");
    assert!(!drawn(visual, "now-feed-pane"), "{state}: back to the note");
    assert_shortcuts(&fixture, visual, "Tree");
}

#[gpui::test]
fn issue4317_shortcuts_work_in_now_without_a_feed(cx: &mut TestAppContext) {
    now_then_tree(cx, None, "no feed", "now-heading-active");
}

#[gpui::test]
fn issue4317_shortcuts_work_in_now_with_an_invalid_feed(cx: &mut TestAppContext) {
    now_then_tree(cx, Some("{"), "invalid feed", "now-heading-active");
}

#[gpui::test]
fn issue4317_shortcuts_work_in_now_with_a_ready_feed(cx: &mut TestAppContext) {
    now_then_tree(cx, Some(EMPTY_FEED), "ready feed", "now-feed-empty");
}

#[gpui::test]
fn issue4317_shortcuts_work_while_now_is_prepared(cx: &mut TestAppContext) {
    let (_reader, visual, _temp) = WorkbenchReader::open(cx);
    settle(visual);
    click(visual, "left-mode-tree");
    click(visual, "left-mode-now");
    assert!(!drawn(visual, "now-feed-pane"), "Now is still prepared");
    assert_quick_open(visual, "loading");
}

#[gpui::test]
fn issue4317_shortcuts_work_after_the_shown_feed_disappears(cx: &mut TestAppContext) {
    // With the focus on the feed itself, then in a field of the feed.
    for in_field in [false, true] {
        let feed = if in_field { CASE_FEED } else { EMPTY_FEED };
        let (fixture, visual) = open(cx, Some(feed));
        click(visual, "left-mode-now");
        assert!(drawn(visual, "now-feed-pane"));
        if in_field {
            focus_the_decision_field(visual);
        }
        std::fs::remove_file(&fixture.feed).unwrap();
        visual.update(|_, cx| fixture.reader.refresh_now_feed(cx));
        settle(visual);
        assert!(drawn(visual, "now-heading-active"), "the feed is gone");
        assert_shortcuts(&fixture, visual, "feed gone");
        // The feed comes back and takes its own keys again.
        std::fs::write(&fixture.feed, feed).unwrap();
        visual.update(|_, cx| fixture.reader.refresh_now_feed(cx));
        settle(visual);
        assert!(drawn(visual, "now-feed-pane"), "the feed is back");
        assert_shortcuts(&fixture, visual, "feed back");
    }
}

#[gpui::test]
fn issue4317_shortcuts_work_after_a_field_of_now_is_left_for_tree(cx: &mut TestAppContext) {
    let (fixture, visual) = open(cx, Some(CASE_FEED));
    click(visual, "left-mode-now");
    focus_the_decision_field(visual);
    visual.update(|window, cx| fixture.reader.toggle_left_mode(window, cx));
    settle(visual);
    assert!(!drawn(visual, "now-feed-pane"), "back to the note");
    assert_shortcuts(&fixture, visual, "Tree from a field");
}

#[gpui::test]
fn issue4317_a_note_opened_from_now_takes_the_focus(cx: &mut TestAppContext) {
    let (fixture, visual) = open(cx, None);
    click(visual, "left-mode-now");
    press(visual, "secondary-k");
    visual.simulate_input("Other");
    settle(visual);
    press(visual, "enter");
    assert!(!drawn(visual, "now-feed-pane"), "the note replaced Now");
    visual.update(|window, cx| {
        assert!(
            fixture.reader.content_focused(window, cx),
            "the note has the focus"
        );
    });
    assert_shortcuts(&fixture, visual, "note from Now");
}

#[gpui::test]
fn issue4540_now_feed_letter_jump_uses_k_and_task_prefix_without_opening_note(
    cx: &mut TestAppContext,
) {
    let feed = r#"{"version":2,"generated_at":"2026-11-27T18:05:00Z","groups":[
        {"id":"urgent","items":[
            {"id":"alpha","group":"urgent","kind":"task","area":"lab","title":"Alpha briefing","source_path":"Feed.md","overdue":false},
            {"id":"kiwi","group":"urgent","kind":"task","area":"lab","title":"Kiwi review","source_path":"Other.md","overdue":false},
            {"id":"tangerine","group":"urgent","kind":"task","area":"lab","title":"Tangerine sync","source_path":"Feed.md","overdue":false},
            {"id":"tasks","group":"urgent","kind":"task","area":"lab","title":"Tasks triage","source_path":"Other.md","overdue":false}
        ]}]}"#;
    let (fixture, visual) = open(cx, Some(feed));
    click(visual, "left-mode-now");
    assert!(drawn(visual, "now-feed-pane"));

    // Pressing 'k' in Now feed selects "Kiwi review" without opening a note.
    press(visual, "k");
    assert!(
        drawn(visual, "now-feed-pane"),
        "plain 'k' in Now feed must not leave the feed to open another note"
    );
    press(visual, "enter");
    assert!(!drawn(visual, "now-feed-pane"));
    assert_eq!(
        visual.update(|_, cx| fixture.reader.current_rel(cx)),
        "Other.md",
        "Enter after 'k' must open the Kiwi review item"
    );

    // Return to Now feed and type "task" quickly: selects "Tasks triage" without opening a note.
    click(visual, "left-mode-now");
    assert!(drawn(visual, "now-feed-pane"));
    visual.executor().advance_clock(Duration::from_secs(2));
    for key in ["t", "a", "s", "k"] {
        press(visual, key);
    }
    assert!(
        drawn(visual, "now-feed-pane"),
        "typing 'task' in Now feed must not open a note before Enter"
    );
    press(visual, "enter");
    assert!(!drawn(visual, "now-feed-pane"));
    assert_eq!(
        visual.update(|_, cx| fixture.reader.current_rel(cx)),
        "Other.md",
        "Enter after 'task' must open the Tasks triage item"
    );
}
