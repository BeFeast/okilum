//! Back, Forward and a relaunch return to the place on a topic page (#4192).
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_open_fixture::reader_ui_state::{flush, install, layout};
use okilum_shell::reader_open_fixture::{test_init, OpenReader, Opts};
use std::{path::Path, time::Duration};

const TOPIC: &str = "state/health/sleep/@index.md";
const OTHER: &str = "knowledge/other.md";

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn vault(root: &Path) {
    let layout = include_str!("../../../../../tests/fixtures/lifecycle-vault/.okilum/vault.json");
    write(root, ".okilum/vault.json", layout);
    let body: String = (0..80)
        .map(|n| format!("Paragraph {n} of the sleep topic.\n\n"))
        .collect();
    write(root, TOPIC, &format!("# Sleep\n\n{body}"));
    write(root, "state/health/sleep/Fresh.md", "# Fresh note\n");
    write(root, OTHER, "# Other\n\nPlain text.\n");
}

fn open<'a>(
    temp: &Path,
    note: Option<&str>,
    index: &str,
    cx: &'a mut TestAppContext,
) -> (OpenReader, &'a mut VisualTestContext) {
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(temp.join("vault")),
            note: note.map(Into::into),
            session_directory: Some(temp.join("state")),
            index_dir: Some(temp.join(index)),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(700.)));
    (reader, visual)
}

type Top = (usize, Pixels);

/// The top of the topic page, once it was made with the vault's index.
fn top(reader: &OpenReader, visual: &VisualTestContext) -> Option<Top> {
    reader.read_with(visual, |reader, cx| {
        let page = reader.topic_page()?;
        let state = page.read(cx);
        let ready = state.rendered_text().as_str().contains("Fresh note");
        let top = state.list_state().logical_scroll_top();
        ready.then_some((top.item_ix, top.offset_in_item))
    })
}

fn wait(
    what: &str,
    visual: &mut VisualTestContext,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..200 {
        visual.executor().advance_clock(Duration::from_millis(60));
        visual.run_until_parked();
        if done(visual) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out: {what}");
}

fn scroll(reader: &OpenReader, (item_ix, offset_in_item): Top, visual: &mut VisualTestContext) {
    let page = reader.read_with(visual, |reader, _| reader.topic_page().unwrap());
    page.update(visual, |state, cx| {
        assert!(state.scroll_to_prepared_position(
            ListOffset {
                item_ix,
                offset_in_item
            },
            cx
        ));
    });
    visual.run_until_parked();
}

/// A generated block under the title, and a paragraph of the note below them.
const PLACES: [(Top, bool); 2] = [((2, px(3.)), true), ((50, px(4.)), false)];

#[gpui::test]
fn back_and_forward_return_to_the_place_on_a_topic_page(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    vault(&temp.path().join("vault"));
    cx.executor().allow_parking();
    cx.update(test_init);
    let (reader, visual) = open(temp.path(), Some(TOPIC), "index", cx);
    wait("the page", visual, |visual| top(&reader, visual).is_some());
    for (place, _) in PLACES {
        scroll(&reader, place, visual);
        assert_eq!(top(&reader, visual), Some(place), "control: scrolled");
        reader.update_visual(visual, |reader| reader.open_note(OTHER));
        wait("the other note", visual, |visual| {
            reader.read_with(visual, |reader, _| {
                reader.current_rel() == OTHER && reader.topic_page().is_none()
            })
        });
        reader.update_visual(visual, |reader| reader.navigate_history(-1));
        wait("the place after Back", visual, |visual| {
            top(&reader, visual) == Some(place)
        });
        // Leave by Forward and return again.
        reader.update_visual(visual, |reader| reader.navigate_history(1));
        wait("the other note again", visual, |visual| {
            reader.read_with(visual, |reader, _| reader.current_rel() == OTHER)
        });
        reader.update_visual(visual, |reader| reader.navigate_history(-1));
        wait("the place after the second Back", visual, |visual| {
            top(&reader, visual) == Some(place)
        });
    }
}

#[gpui::test]
fn a_relaunch_returns_to_the_place_on_a_topic_page(cx: &mut TestAppContext) {
    for (n, (place, generated)) in PLACES.into_iter().enumerate() {
        let temp = tempfile::tempdir().unwrap();
        let (root, state) = (temp.path().join("vault"), temp.path().join("state"));
        vault(&root);
        cx.executor().allow_parking();
        cx.update(|cx| {
            if n == 0 {
                test_init(cx);
            }
            install(&state, cx);
        });
        let (reader, visual) = open(temp.path(), Some(TOPIC), "index", cx);
        wait("the page", visual, |visual| top(&reader, visual).is_some());
        scroll(&reader, place, visual);
        reader.update_visual(visual, |reader| reader.record_ui_state(true));
        visual.update(|window, cx| {
            flush(cx);
            let saved = layout(&root, cx).unwrap().0.position;
            assert_eq!(saved.generated.is_some(), generated, "{saved:?}");
            window.remove_window();
        });
        visual.run_until_parked();
        drop(reader);
        cx.update(|cx| install(&state, cx));
        // An empty index directory: the first page is made without the index.
        let (reader, visual) = open(temp.path(), None, "cold-index", cx);
        wait("the place after a relaunch", visual, |visual| {
            top(&reader, visual) == Some(place)
        });
    }
}
