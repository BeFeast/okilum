//! Back, Forward and a relaunch return to the place on a topic page (#4192).
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::text::TextViewState;
use okilum_shell::reader_open_fixture::reader_ui_state::{
    flush, install, layout, reading_density, set_reading_density, Position,
};
use okilum_shell::reader_open_fixture::{test_init, OpenReader, Opts};
use okilum_shell_kit::reading_density::ReadingDensity::{Comfortable, Compact, Spacious};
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

/// In the last paragraph: Find cannot bring this match to the top of the note,
/// so the page waits for as long as Find is open.
const LAST: &str = "Paragraph 79 of";

/// Leave the topic page at `PLACES[1]` and go Back, with Find open on `term`.
/// Returns as soon as the note stands in for the page.
fn go_back<'a>(
    temp: &Path,
    term: Option<&str>,
    cx: &'a mut TestAppContext,
) -> (OpenReader, &'a mut VisualTestContext) {
    go_back_during(temp, term, None, cx)
}

/// `go_back` while the momentum of a two-finger scroll on the other note goes
/// on, `momentum` pixels in each frame.
fn go_back_during<'a>(
    temp: &Path,
    term: Option<&str>,
    momentum: Option<f32>,
    cx: &'a mut TestAppContext,
) -> (OpenReader, &'a mut VisualTestContext) {
    vault(&temp.join("vault"));
    cx.executor().allow_parking();
    cx.update(test_init);
    let (reader, visual) = open(temp, Some(TOPIC), "index", cx);
    wait("the page", visual, |visual| top(&reader, visual).is_some());
    scroll(&reader, PLACES[1].0, visual);
    reader.update_visual(visual, |reader| reader.open_note(OTHER));
    wait("the other note", visual, |visual| {
        reader.read_with(visual, |reader, _| {
            reader.current_rel() == OTHER && reader.topic_page().is_none()
        })
    });
    if let Some(term) = term {
        reader.update_visual(visual, |reader| reader.find_in_note(term));
        visual.run_until_parked();
    }
    // As macOS sends it: the fingers, and then momentum without a mark.
    if let Some(delta) = momentum {
        for phase in [TouchPhase::Started, TouchPhase::Moved, TouchPhase::Ended] {
            dispatch_scroll(precise(delta), phase, visual);
        }
    }
    let mut frame = 0;
    reader.update_visual(visual, |reader| reader.navigate_history(-1));
    let stands_in = |visual: &mut VisualTestContext| {
        reader.read_with(visual, |reader, cx| {
            let note = reader.written_note();
            let laid_out = note.read(cx).list_state().max_offset_for_scrollbar().y > px(0.);
            reader.current_rel() == TOPIC && reader.note_stands_in() && laid_out
        })
    };
    for _ in 0..100_000 {
        if stands_in(visual) {
            return (reader, visual);
        }
        if !visual.executor().tick() {
            visual.executor().advance_clock(Duration::from_millis(1));
            frame += 1;
            if let Some(delta) = momentum.filter(|_| frame % 16 == 0) {
                dispatch_scroll(precise(delta), TouchPhase::Moved, visual);
            }
        }
    }
    panic!("the note never stood in for its page");
}

/// One scroll event, and nothing that waits in the background.
fn dispatch_scroll(delta: ScrollDelta, touch_phase: TouchPhase, visual: &mut VisualTestContext) {
    let body = visual.debug_bounds("reader-document").unwrap();
    let event = ScrollEvent {
        position: point(body.center().x, body.top() + px(300.)),
        delta,
        touch_phase,
        ..Default::default()
    };
    visual.update(|window, cx| {
        window.dispatch_event(event.to_platform_input(), cx);
    });
}

fn send_scroll(delta: ScrollDelta, touch_phase: TouchPhase, visual: &mut VisualTestContext) {
    dispatch_scroll(delta, touch_phase, visual);
    visual.run_until_parked();
}

fn precise(delta: f32) -> ScrollDelta {
    ScrollDelta::Pixels(point(px(0.), px(delta)))
}

/// Scroll the note that stands in; returns its new place.
fn wheel(reader: &OpenReader, delta: f32, visual: &mut VisualTestContext) -> Position {
    moved(reader, visual, |_, visual| {
        send_scroll(precise(delta), TouchPhase::Moved, visual)
    })
}

/// The place of the note that stands in after `scroll` moved it.
fn moved(
    reader: &OpenReader,
    visual: &mut VisualTestContext,
    scroll: impl FnOnce(&Entity<TextViewState>, &mut VisualTestContext),
) -> Position {
    let note = reader.read_with(visual, |reader, _| reader.written_note());
    let at = |visual: &VisualTestContext| {
        note.read_with(visual, |note, _| note.list_state().logical_scroll_top())
    };
    let before = Position::from(at(visual));
    scroll(&note, visual);
    let place = Position::from(at(visual));
    assert_ne!(place, before, "control: the note scrolled");
    place
}

/// The place on the page once it is shown and no landing is left.
fn settled(reader: &OpenReader, visual: &mut VisualTestContext) -> Position {
    wait("the page", visual, |visual| {
        let landing = reader.read_with(visual, |reader, _| reader.pending_landing());
        top(reader, visual).is_some() && !landing
    });
    visual.executor().advance_clock(Duration::from_millis(500));
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| reader.reading_place())
}

/// The page still waits for Find after a while.
fn held(reader: &OpenReader, visual: &mut VisualTestContext) {
    for _ in 0..20 {
        visual.executor().advance_clock(Duration::from_millis(60));
        visual.run_until_parked();
    }
    reader.read_with(visual, |reader, _| {
        assert!(reader.note_stands_in(), "control: Find holds the page");
    });
}

/// Another version of the note, read while it stands in for its page.
fn refresh(temp: &Path, reader: &OpenReader, visual: &mut VisualTestContext) {
    let path = temp.join("vault").join(TOPIC);
    let text = std::fs::read_to_string(&path).unwrap() + "One more line.\n";
    std::fs::write(path, text).unwrap();
    let old = reader.read_with(visual, |reader, _| reader.written_note());
    reader.update_visual(visual, |reader| reader.refresh_note());
    wait("the refreshed note", visual, |visual| {
        reader.read_with(visual, |reader, cx| {
            let note = reader.written_note();
            let text = note.read(cx).rendered_text();
            note != old && text.as_str().contains("One more line.")
        })
    });
}

#[gpui::test]
fn scrolling_before_the_page_is_ready_gives_up_the_place_of_back(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = go_back(temp.path(), None, cx);
    let place = wheel(&reader, -300., visual);
    assert_eq!(settled(&reader, visual), place);
}

#[gpui::test]
fn closing_find_after_scrolling_keeps_the_place_being_read(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = go_back(temp.path(), Some(LAST), cx);
    // Stop inside the text; the gap is tested in
    // `the_page_and_its_note_have_the_same_reading_density`.
    wheel(&reader, 900., visual);
    let place = wheel(&reader, -12., visual);
    held(&reader, visual);
    reader.update_visual(visual, |reader| reader.close_note_find());
    assert_eq!(settled(&reader, visual), place);
}

/// The height of a paragraph with the gap below it, which is painted or below.
fn height(text: &Entity<TextViewState>, item: usize, visual: &VisualTestContext) -> Pixels {
    text.read_with(visual, |text, _| {
        let bounds = text.list_state().bounds_for_item(item);
        bounds.expect("the paragraph is laid out").size.height
    })
}

#[gpui::test]
fn the_page_and_its_note_have_the_same_reading_density(cx: &mut TestAppContext) {
    const LOW: usize = 79;
    let mut heights = Vec::new();
    for density in [Compact, Comfortable, Spacious] {
        let temp = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            test_init(cx);
            install(&temp.path().join("ui"), cx);
            set_reading_density(density, cx);
            assert_eq!(reading_density(cx), density, "control");
        });
        let (reader, visual) = go_back(temp.path(), Some(LAST), cx);
        held(&reader, visual);
        let note = reader.read_with(visual, |reader, _| reader.written_note());
        let in_note = height(&note, LOW, visual);
        // One pixel above the next paragraph: far down in the gap.
        let place = moved(&reader, visual, |note, visual| {
            note.update(visual, |note, cx| {
                note.list_state().scroll_to(ListOffset {
                    item_ix: 40,
                    offset_in_item: in_note - px(1.),
                });
                cx.notify();
            });
            visual.run_until_parked();
        });
        held(&reader, visual);
        reader.update_visual(visual, |reader| reader.close_note_find());
        let kept = settled(&reader, visual);
        let page = reader.read_with(visual, |reader, _| reader.topic_page().unwrap());
        let (first, _) = top(&reader, visual).unwrap();
        let on_page = height(&page, first + LOW - kept.item, visual);
        assert_eq!(on_page, in_note, "{density:?}");
        assert_eq!(kept, place, "{density:?}");
        heights.push(in_note);
    }
    assert!(heights.is_sorted_by(|a, b| a < b), "control: {heights:?}");
}

#[gpui::test]
fn a_find_step_gives_up_the_place_of_back(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    // Matches paragraphs 7 and 70 to 79; the step goes back to the last one.
    let (reader, visual) = go_back(temp.path(), Some("Paragraph 7"), cx);
    reader.update_visual(visual, |reader| reader.step_note_find(-1));
    held(&reader, visual);
    let note = reader.read_with(visual, |reader, _| reader.written_note());
    let place = note.read_with(visual, |note, _| {
        assert_eq!(note.search_status(), (10, 11));
        Position::from(note.list_state().logical_scroll_top())
    });
    reader.update_visual(visual, |reader| reader.close_note_find());
    assert_eq!(settled(&reader, visual), place);
}

/// Find scrolls the note to its match by itself: that is not the user.
#[gpui::test]
fn find_alone_does_not_give_up_the_place_of_back(cx: &mut TestAppContext) {
    for refreshed in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (reader, visual) = go_back(temp.path(), Some(LAST), cx);
        held(&reader, visual);
        if refreshed {
            refresh(temp.path(), &reader, visual);
            held(&reader, visual);
        }
        let note = reader.read_with(visual, |reader, _| reader.written_note());
        note.read_with(visual, |note, _| {
            assert!(
                note.list_state().logical_scroll_top().item_ix > 40,
                "control"
            );
        });
        reader.update_visual(visual, |reader| reader.close_note_find());
        settled(&reader, visual);
        assert_eq!(top(&reader, visual), Some(PLACES[1].0), "{refreshed}");
    }
}

#[gpui::test]
fn a_refresh_keeps_the_place_scrolled_to_before_the_page_is_ready(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = go_back(temp.path(), Some(LAST), cx);
    let place = wheel(&reader, 900., visual);
    refresh(temp.path(), &reader, visual);
    held(&reader, visual);
    reader.update_visual(visual, |reader| reader.close_note_find());
    assert_eq!(settled(&reader, visual), place);
}

#[gpui::test]
fn momentum_from_the_last_note_does_not_give_up_the_place_of_back(cx: &mut TestAppContext) {
    // Find leaves the note at its end, otherwise it is at its top.
    for (term, delta) in [(None, -60.), (Some(LAST), 60.)] {
        let temp = tempfile::tempdir().unwrap();
        let (reader, visual) = go_back_during(temp.path(), term, Some(delta), cx);
        wheel(&reader, delta, visual);
        if term.is_some() {
            for _ in 0..5 {
                visual.executor().advance_clock(Duration::from_millis(16));
                wheel(&reader, delta, visual);
            }
            held(&reader, visual);
            reader.update_visual(visual, |reader| reader.close_note_find());
        }
        settled(&reader, visual);
        assert_eq!(top(&reader, visual), Some(PLACES[1].0), "{term:?}");
    }
}

#[gpui::test]
fn a_new_scroll_after_momentum_gives_up_the_place_of_back(cx: &mut TestAppContext) {
    type Scroll = fn(&Entity<TextViewState>, &mut VisualTestContext);
    let scrolls: [(&str, Scroll); 4] = [
        ("new gesture", |_, visual| {
            send_scroll(precise(300.), TouchPhase::Started, visual)
        }),
        ("mouse wheel", |_, visual| {
            let lines = ScrollDelta::Lines(point(0., 9.));
            send_scroll(lines, TouchPhase::Moved, visual)
        }),
        ("after a pause", |_, visual| {
            visual.executor().advance_clock(Duration::from_millis(250));
            send_scroll(precise(300.), TouchPhase::Moved, visual)
        }),
        // Keys and the scrollbar move the list without a scroll event.
        ("key or scrollbar", |note, visual| {
            note.update(visual, |note, cx| {
                note.list_state().scroll_by(px(-300.));
                cx.notify();
            })
        }),
    ];
    for (name, scroll) in scrolls {
        let temp = tempfile::tempdir().unwrap();
        let (reader, visual) = go_back_during(temp.path(), Some(LAST), Some(60.), cx);
        wheel(&reader, 600., visual);
        // Long enough for the landing to be given up, if it were.
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.pending_landing(), "{name}: momentum alone");
        });
        let place = moved(&reader, visual, scroll);
        held(&reader, visual);
        reader.update_visual(visual, |reader| reader.close_note_find());
        assert_eq!(settled(&reader, visual), place, "{name}");
        assert_ne!(top(&reader, visual), Some(PLACES[1].0), "{name}: control");
    }
}

/// Wayland sends the same events for fingers that never pause as for momentum.
#[gpui::test]
fn scrolling_on_for_longer_than_momentum_gives_up_the_place_of_back(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = go_back_during(temp.path(), Some(LAST), Some(5.), cx);
    let scroll_for = |frames: usize, visual: &mut VisualTestContext| {
        let mut place = Position::default();
        for _ in 0..frames {
            visual.executor().advance_clock(Duration::from_millis(30));
            place = wheel(&reader, 5., visual);
        }
        let landing = reader.read_with(visual, |reader, _| reader.pending_landing());
        (place, landing)
    };
    let (_, landing) = scroll_for(100, visual);
    assert!(landing, "3 s: this can still be momentum");
    let (place, landing) = scroll_for(20, visual);
    assert!(!landing, "3.6 s: it cannot");
    held(&reader, visual);
    reader.update_visual(visual, |reader| reader.close_note_find());
    assert_eq!(settled(&reader, visual).item, place.item);
    assert_ne!(top(&reader, visual), Some(PLACES[1].0), "control");
}
