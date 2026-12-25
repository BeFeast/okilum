//! Agent: Queue edit takes the selection of a topic page (#4265). Every
//! selection here is made with the mouse in the page on screen.
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::text::CaretAffinity;
use okilum_core::agent_edit_queue::{
    EMBEDDED_SELECTION, GENERATED_SELECTION, NO_SELECTION, UNPLACED_SELECTION,
};
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use std::{path::Path, time::Duration};

const TOPIC: &str = "state/health/sleep/@index.md";
/// The properties, the note and the generated list have the same words.
const NOTE: &str = "---\ntag: Twice here\n---\n# Sleep\n\nFirst **bold** words.\n\nTwice here.\n\nBetween them.\n\nTwice here.\n\nSee [[embedded]] today.\n\n![[embedded]]\n\nLast line.\n";

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn vault(root: &Path) {
    let layout = include_str!("../../../../../tests/fixtures/lifecycle-vault/.okilum/vault.json");
    write(root, ".okilum/vault.json", layout);
    write(root, TOPIC, NOTE);
    let fresh = "---\ntitle: Twice here\n---\n# Twice here\n";
    write(root, "state/health/sleep/Fresh.md", fresh);
    write(root, "knowledge/embedded.md", "Text of another note.\n");
}

fn open<'a>(temp: &Path, cx: &'a mut TestAppContext) -> (OpenReader, &'a mut VisualTestContext) {
    vault(&temp.join("vault"));
    cx.executor().allow_parking();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(temp.join("vault")),
            note: Some(TOPIC.into()),
            session_directory: Some(temp.join("state")),
            index_dir: Some(temp.join("index")),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(1400.)));
    let mut shown = String::new();
    for _ in 0..200 {
        visual.executor().advance_clock(Duration::from_millis(60));
        visual.run_until_parked();
        let ready = reader.read_with(visual, |reader, cx| {
            let page = reader.topic_page()?;
            let text = page.read(cx).rendered_text();
            shown = text.source().to_owned();
            // The generated list, and the embedded note.
            (text.as_str().matches("Twice here").count() > 2
                && text.source().contains("Text of another note."))
            .then_some(page)
        });
        if let Some(page) = ready {
            // Keeps where text was painted; it changes no layout.
            page.update(visual, |page, cx| page.set_hit_testable(true, cx));
            visual.run_until_parked();
            return (reader, visual);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out: the page is {shown}");
}

/// The `nth` place of `text` in the Markdown of the page.
type Spot<'a> = (&'a str, usize);

/// Drags from the start of `from` to the end of `to`.
fn drag(reader: &OpenReader, from: Spot, to: Spot, visual: &mut VisualTestContext) {
    let (start, end) = reader.read_with(visual, |reader, cx| {
        let page = reader.topic_page().expect("the page is on screen");
        let page = page.read(cx);
        let text = page.rendered_text();
        let at = |(word, nth): Spot| text.source().match_indices(word).nth(nth).unwrap().0;
        let caret = |offset, side| {
            let bounds = page.bounds_for_source_offset(offset, side);
            bounds.expect("the text is painted").center()
        };
        (
            caret(at(from), CaretAffinity::Downstream),
            caret(at(to) + to.0.len(), CaretAffinity::Upstream),
        )
    });
    let none = Modifiers::default();
    visual.simulate_mouse_down(start, MouseButton::Left, none);
    visual.simulate_mouse_move(end, MouseButton::Left, none);
    visual.simulate_mouse_up(end, MouseButton::Left, none);
    visual.run_until_parked();
    reader.read_with(visual, |reader, cx| {
        let page = reader.topic_page().unwrap();
        assert!(
            !page.read(cx).selected_text().is_empty(),
            "control: selected"
        );
    });
}

/// The text that would be queued, after a check that it is at its range.
fn queued(
    reader: &OpenReader,
    visual: &VisualTestContext,
) -> Result<(usize, String), &'static str> {
    let selection = reader.read_with(visual, |reader, _| reader.queue_selection());
    selection.map(|(range, quote)| {
        assert_eq!(&NOTE[range.clone()], quote);
        (range.start, quote)
    })
}

/// Runs Agent: Queue edit. Whether it accepts the selection.
fn asks_for_instruction(reader: &OpenReader, visual: &mut VisualTestContext) -> bool {
    reader.update_visual(visual, |reader| reader.queue_agent_edit());
    visual.run_until_parked();
    // The field takes the focus on the next frame.
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.simulate_next_frame(cx);
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
    visual.debug_bounds("agent-edit-queue-prompt").is_some()
}

fn nth(text: &str, nth: usize) -> usize {
    NOTE.match_indices(text).nth(nth).unwrap().0
}

#[gpui::test]
fn written_text_of_a_topic_page_is_queued_at_its_place(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open(temp.path(), cx);
    assert_eq!(queued(&reader, visual), Err(NO_SELECTION));
    // The words are in the properties and in the generated list too.
    for (on_page, in_note) in [(0, 1), (1, 2)] {
        let spot = ("Twice here.", on_page);
        drag(&reader, spot, spot, visual);
        let at = NOTE.match_indices("Twice here").nth(in_note).unwrap().0;
        assert_eq!(queued(&reader, visual), Ok((at, "Twice here.".into())));
    }
    drag(&reader, ("them", 0), ("them", 0), visual);
    assert_eq!(queued(&reader, visual), Ok((nth("them", 0), "them".into())));
    // Markup, and several paragraphs.
    drag(&reader, ("First", 0), ("Between", 0), visual);
    let text = "First **bold** words.\n\nTwice here.\n\nBetween";
    assert_eq!(queued(&reader, visual), Ok((nth("First", 0), text.into())));
    // The whole way, for the second repeat.
    drag(&reader, ("Twice here.", 1), ("Twice here.", 1), visual);
    assert!(asks_for_instruction(&reader, visual));
    visual.simulate_input("Shorter");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        let queue = reader.agent_queue();
        let [item] = queue.items.as_slice() else {
            panic!("one queued edit: {queue:?}");
        };
        let start = nth("Twice here", 2);
        assert_eq!(
            (item.path.as_str(), item.instruction.as_str()),
            (TOPIC, "Shorter")
        );
        assert_eq!(item.byte_range, [start, start + "Twice here.".len()]);
        let packet = queue.checked_batch(TOPIC, Some(NOTE.as_bytes())).unwrap();
        assert_eq!(packet.items[0].byte_range, item.byte_range);
    });
}

#[gpui::test]
fn generated_text_and_text_of_other_notes_are_refused(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open(temp.path(), cx);
    // The list names a note with words that the topic note has as well.
    let count = reader.read_with(visual, |reader, cx| {
        let text = reader.topic_page().unwrap().read(cx).rendered_text();
        text.source().matches("Twice here").count()
    });
    let listed = ("Twice here", count - 1);
    drag(&reader, listed, listed, visual);
    assert_eq!(queued(&reader, visual), Err(GENERATED_SELECTION));
    drag(&reader, ("Last line", 0), listed, visual);
    assert_eq!(queued(&reader, visual), Err(GENERATED_SELECTION));
    // Across the embedded note.
    drag(&reader, ("today", 0), ("Last line", 0), visual);
    assert_eq!(queued(&reader, visual), Err(EMBEDDED_SELECTION));
    // A rewritten link has no exact bytes in the note.
    drag(&reader, ("See", 0), ("today", 0), visual);
    assert_eq!(queued(&reader, visual), Err(UNPLACED_SELECTION));

    assert!(!asks_for_instruction(&reader, visual));
    reader.read_with(visual, |reader, _| {
        assert!(reader.agent_queue().items.is_empty());
    });
}

/// Escape in the open prompt closes it and queues nothing (#4339).
fn escape_closes_the_prompt(reader: &OpenReader, visual: &mut VisualTestContext) {
    visual.simulate_input("Shorter");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("agent-edit-queue-prompt").is_none());
    reader.read_with(visual, |reader, _| {
        assert!(reader.agent_queue().items.is_empty());
    });
}

#[gpui::test]
fn issue4339_escape_closes_the_prompt_in_read_mode(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open(temp.path(), cx);
    drag(&reader, ("them", 0), ("them", 0), visual);
    assert!(asks_for_instruction(&reader, visual));
    escape_closes_the_prompt(&reader, visual);
    // The page has the focus and keeps its selection.
    let page = reader.read_with(visual, |reader, _| reader.topic_page().unwrap());
    visual.update(|window, cx| {
        assert!(page.read(cx).focus_handle().is_focused(window));
    });
    assert_eq!(queued(&reader, visual), Ok((nth("them", 0), "them".into())));
}

#[gpui::test]
fn issue4339_escape_closes_the_prompt_in_edit_mode(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open(temp.path(), cx);
    reader.update_visual(visual, |reader| reader.toggle_source());
    let mut input = None;
    for _ in 0..200 {
        visual.executor().advance_clock(Duration::from_millis(60));
        visual.run_until_parked();
        input = reader.read_with(visual, |reader, _| reader.editing_input());
        if input.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let input = input.expect("the note is edited");
    let start = nth("them", 0);
    visual.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_selected_range(start..start + "them".len(), cx);
        });
    });
    assert!(asks_for_instruction(&reader, visual));
    escape_closes_the_prompt(&reader, visual);
    // Still in Edit mode, and typing replaces the selection in the note.
    assert!(reader.read_with(visual, |reader, _| reader.editing_input().is_some()));
    visual.simulate_input("us");
    visual.run_until_parked();
    let text = visual.update(|_, cx| input.read(cx).value().to_string());
    assert_eq!(text, NOTE.replacen("Between them", "Between us", 1));
}

/// Presses and releases `key`; a button acts on the release.
fn press(key: &'static str, visual: &mut VisualTestContext) {
    let keystroke = Keystroke::parse(key).unwrap();
    visual.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(KeyUpEvent { keystroke });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

/// The buttons leave with the prompt, so the focus may not stay on them.
#[gpui::test]
fn issue4339_a_focused_button_gives_the_focus_back(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open(temp.path(), cx);
    drag(&reader, ("them", 0), ("them", 0), visual);
    let page = reader.read_with(visual, |reader, _| reader.topic_page().unwrap());
    // One Tab is Queue and two are Cancel, as what they do shows.
    for (tabs, key, queued) in [
        (1, "escape", 0),
        (2, "escape", 0),
        (2, "enter", 0),
        (1, "enter", 1),
    ] {
        let step = format!("{tabs} x Tab, {key}");
        assert!(asks_for_instruction(&reader, visual), "{step}");
        visual.simulate_input("Shorter");
        let mut last = visual.update(|window, cx| window.focused(cx));
        for _ in 0..tabs {
            press("tab", visual);
            let next = visual.update(|window, cx| window.focused(cx));
            assert!(next.is_some() && next != last, "{step}: Tab moves on");
            last = next;
        }
        press(key, visual);
        assert!(
            visual.debug_bounds("agent-edit-queue-prompt").is_none(),
            "{step}: closed"
        );
        let items = reader.read_with(visual, |reader, _| reader.agent_queue().items.len());
        assert_eq!(items, queued, "{step}: queued");
        visual.update(|window, cx| {
            assert!(
                page.read(cx).focus_handle().is_focused(window),
                "{step}: the note has the focus"
            );
        });
    }
}

#[gpui::test]
fn issue4339_focus_outside_the_prompt_stays_there(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open(temp.path(), cx);
    drag(&reader, ("them", 0), ("them", 0), visual);
    assert!(asks_for_instruction(&reader, visual));
    let field = visual.update(|window, cx| window.focused(cx));
    // Reveal in Tree puts the focus in the sidebar.
    visual.simulate_keystrokes("secondary-shift-l");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let tree = visual.update(|window, cx| window.focused(cx));
    assert!(tree.is_some() && tree != field, "control: the tree");
    press("escape", visual);
    assert!(visual.debug_bounds("agent-edit-queue-prompt").is_none());
    assert_eq!(visual.update(|window, cx| window.focused(cx)), tree);
}
