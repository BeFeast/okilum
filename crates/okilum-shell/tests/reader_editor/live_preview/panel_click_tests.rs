//! A press on a panel over a Live Preview note stays with the panel (#4260).
use super::tests::{block_draw, live_fixture, viewport};
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use okilum_shell::reader_editor_live_preview_fixture::LivePreviewReader;
use okilum_shell::reader_open_fixture::HOLD_DELAY;
use std::ops::Range;

/// What a press beneath a panel could change.
#[derive(Debug, PartialEq)]
struct Observed {
    text: String,
    selection: Range<usize>,
    note: String,
    windows: usize,
    focus: Option<FocusHandle>,
}

struct Live<'a> {
    reader: LivePreviewReader,
    input: Entity<EditorState>,
    visual: &'a mut VisualTestContext,
    text: String,
    _files: tempfile::TempDir,
}

/// The rows a panel covers: every one of them acts on a press.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rows {
    Text,
    Link,
    Task,
}

impl Rows {
    fn note(self) -> String {
        let row = match self {
            Rows::Text => "cedar forest trail along the quiet river bank",
            Rows::Link => "[cedar forest trail along the quiet river](target.md)",
            Rows::Task => "- [ ] cedar forest trail along the river",
        };
        format!("Top\n\n{}", format!("{row}\n").repeat(40))
    }

    fn modifiers(self) -> Modifiers {
        match self {
            Rows::Link => Modifiers {
                control: cfg!(not(target_os = "macos")),
                platform: cfg!(target_os = "macos"),
                ..Default::default()
            },
            Rows::Text | Rows::Task => Modifiers::default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Panel {
    Switcher,
    QuickOpen,
}

/// `text` in Live Preview, the caret at its start, with a second recent note.
fn open<'a>(text: &str, cx: &'a mut TestAppContext) -> Live<'a> {
    let (reader, _, visual, files) = live_fixture(cx, text);
    for note in ["target.md", "note.md"] {
        reader.update_in(visual, |r, window| r.open_note(note, window));
        visual.run_until_parked();
    }
    reader.update_in(visual, |r, window| {
        if !r.is_editing() {
            r.toggle_source(window);
        }
        r.set_live_preview(true, window);
        window.activate_window();
    });
    // Narrow, so that a panel covers the whole width of the rows.
    visual.simulate_resize(size(px(660.), px(760.)));
    let input = reader.read_with(visual, |r, _| r.editing_input());
    input.update_in(visual, |input, window, cx| {
        input.focus(window, cx);
        input.set_selected_range(0..0, cx);
    });
    block_draw(visual);
    let live = Live {
        reader,
        input,
        visual,
        text: text.into(),
        _files: files,
    };
    live.reader.read_with(live.visual, |r, _| {
        assert_eq!(r.current_rel(), "note.md");
        assert!(r.live_preview_enabled());
    });
    live
}

impl Live<'_> {
    fn observe(&mut self) -> Observed {
        let note = self
            .reader
            .read_with(self.visual, |r, _| r.current_rel().to_owned());
        let (text, selection) = self.input.read_with(self.visual, |input, _| {
            (input.value().to_string(), input.selected_range())
        });
        let (windows, focus) = self
            .visual
            .update(|window, cx| (cx.windows().len(), window.focused(cx)));
        Observed {
            text,
            selection,
            note,
            windows,
            focus,
        }
    }

    fn show(&mut self, panel: Panel) -> Bounds<Pixels> {
        let name = match panel {
            Panel::Switcher => {
                self.visual.simulate_modifiers_change(Modifiers {
                    control: true,
                    ..Default::default()
                });
                self.visual.simulate_keystrokes("ctrl-tab");
                self.visual.run_until_parked();
                self.visual.executor().advance_clock(HOLD_DELAY);
                "recent-switcher"
            }
            Panel::QuickOpen => {
                self.visual
                    .simulate_keystrokes(if cfg!(target_os = "macos") {
                        "cmd-k"
                    } else {
                        "ctrl-k"
                    });
                "quick-open"
            }
        };
        block_draw(self.visual);
        self.visual
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("{name} is on screen"))
    }

    fn hide(&mut self, panel: Panel) {
        let (key, name) = match panel {
            Panel::Switcher => ("ctrl-escape", "recent-switcher"),
            Panel::QuickOpen => ("escape", "quick-open"),
        };
        self.visual.simulate_keystrokes(key);
        self.visual.simulate_modifiers_change(Modifiers::default());
        block_draw(self.visual);
        assert!(self.visual.debug_bounds(name).is_none(), "{name} closed");
    }

    /// The point that acts in each row drawn now, top to bottom.
    fn targets(&mut self, rows: Rows) -> Vec<Point<Pixels>> {
        let starts: Vec<_> = self
            .text
            .match_indices('\n')
            .map(|(at, _)| at + 1)
            .filter(|at| self.text[*at..].contains("cedar"))
            .filter(|at| !self.text[*at..].starts_with('\n'))
            .collect();
        starts
            .into_iter()
            .filter_map(|start| {
                let range = match rows {
                    // The checkbox is drawn in the middle of `- [ ]`.
                    Rows::Task => start..start + 5,
                    Rows::Text | Rows::Link => start + 8..start + 12,
                };
                viewport::range_to_bounds(&self.reader, self.visual, &range)
            })
            .map(|bounds| bounds.center())
            .collect()
    }
}

/// The parts of a panel that have no control of their own.
fn quiet_bands(panel: Panel, bounds: Bounds<Pixels>) -> Vec<(&'static str, Range<Pixels>)> {
    let (top, bottom) = (bounds.top(), bounds.bottom());
    match panel {
        Panel::Switcher => vec![("the switcher", top + px(4.)..bottom - px(4.))],
        // The hint lies over the note's header, not its rows; see
        // `a_press_on_quick_opens_hint_leaves_a_scrolled_note`.
        Panel::QuickOpen => vec![("the footer", bottom - px(30.)..bottom - px(2.))],
    }
}

fn check(panel: Panel, rows: Rows, cx: &mut TestAppContext) {
    let mut live = open(&rows.note(), cx);
    let targets = live.targets(rows);
    let bounds = live.show(panel);
    for (name, band) in quiet_bands(panel, bounds) {
        let at = *targets
            .iter()
            .find(|at| band.contains(&at.y) && bounds.contains(at))
            .unwrap_or_else(|| panic!("no row under {name}: {band:?} {bounds:?} {targets:?}"));
        let before = live.observe();
        assert_eq!(before.selection, 0..0);
        live.visual.simulate_click(at, rows.modifiers());
        block_draw(live.visual);
        assert_eq!(
            live.observe(),
            before,
            "a press on {name} reached the {rows:?} beneath"
        );
        live.hide(panel);

        // Control: the same press acts once the panel is gone.
        let before = live.observe();
        assert_eq!(before.selection, 0..0);
        live.visual.simulate_click(at, rows.modifiers());
        block_draw(live.visual);
        let after = live.observe();
        match rows {
            Rows::Text => assert_ne!(after.selection, before.selection, "under {name}"),
            Rows::Link => assert_eq!(after.note, "target.md", "under {name}"),
            Rows::Task => assert_eq!(
                after.text.matches("- [x]").count(),
                1,
                "under {name}: {}",
                after.text
            ),
        }
        if rows == Rows::Link {
            return;
        }
        live.input.update_in(live.visual, |input, window, cx| {
            input.set_value(rows.note(), window, cx);
            input.set_selected_range(0..0, cx);
        });
        block_draw(live.visual);
        live.show(panel);
    }
}

#[gpui::test]
fn a_press_on_the_switcher_leaves_the_text_beneath(cx: &mut TestAppContext) {
    check(Panel::Switcher, Rows::Text, cx);
}

#[gpui::test]
fn a_press_on_the_switcher_leaves_the_link_beneath(cx: &mut TestAppContext) {
    check(Panel::Switcher, Rows::Link, cx);
}

#[gpui::test]
fn a_press_on_the_switcher_leaves_the_task_beneath(cx: &mut TestAppContext) {
    check(Panel::Switcher, Rows::Task, cx);
}

#[gpui::test]
fn a_press_on_quick_open_leaves_the_text_beneath(cx: &mut TestAppContext) {
    check(Panel::QuickOpen, Rows::Text, cx);
}

#[gpui::test]
fn a_press_on_quick_open_leaves_the_link_beneath(cx: &mut TestAppContext) {
    check(Panel::QuickOpen, Rows::Link, cx);
}

#[gpui::test]
fn a_press_on_quick_open_leaves_the_task_beneath(cx: &mut TestAppContext) {
    check(Panel::QuickOpen, Rows::Task, cx);
}

/// A scrolled note reaches up behind its header, where Quick Open's hint is.
#[gpui::test]
fn a_press_on_quick_opens_hint_leaves_a_scrolled_note(cx: &mut TestAppContext) {
    let mut live = open(&Rows::Text.note(), cx);
    viewport::set_scroll_offset(&live.reader, live.visual, point(px(0.), px(-300.)));
    block_draw(live.visual);
    let panel = live.show(Panel::QuickOpen);
    let scrolled = viewport::scroll_offset(&live.reader, live.visual).y;
    assert!(scrolled < px(-200.), "the note is scrolled: {scrolled:?}");
    let before = live.observe();
    let hint = point(panel.left() + px(100.), panel.top() + px(18.));
    live.visual.simulate_click(hint, Modifiers::default());
    block_draw(live.visual);
    assert_eq!(live.observe(), before);
}

/// A selection drag belongs to the note it began in, wherever it goes; one
/// that began on a panel selects nothing.
#[gpui::test]
fn a_drag_from_the_note_selects_over_a_panel_and_outside(cx: &mut TestAppContext) {
    let mut live = open(&Rows::Text.note(), cx);
    let targets = live.targets(Rows::Text);
    let panel = live.show(Panel::Switcher);
    let below = *targets
        .iter()
        .find(|at| at.y > panel.bottom() + px(30.))
        .expect("a row below the panel");
    let under = *targets
        .iter()
        .find(|at| panel.contains(at))
        .expect("a row under the panel");
    let left = Some(MouseButton::Left);
    let none = Modifiers::default();

    live.visual
        .simulate_mouse_down(under, MouseButton::Left, none);
    live.visual.simulate_mouse_move(below, left, none);
    live.visual
        .simulate_mouse_up(below, MouseButton::Left, none);
    block_draw(live.visual);
    assert_eq!(live.observe().selection, 0..0, "a drag from the panel");

    live.visual
        .simulate_mouse_down(below, MouseButton::Left, none);
    let pressed = live.observe().selection;
    assert!(pressed.is_empty() && pressed.start > 0, "{pressed:?}");
    live.visual.simulate_mouse_move(under, left, none);
    let over_panel = live.observe().selection;
    assert_eq!(over_panel.end, pressed.start);
    assert!(
        live.text[over_panel.clone()].matches('\n').count() >= 2,
        "the drag selects rows up to the panel's: {over_panel:?}"
    );
    // Above the editor, over the window's own header.
    live.visual
        .simulate_mouse_move(point(under.x, px(1.)), left, none);
    let outside = live.observe().selection;
    assert!(outside.start < over_panel.start, "{outside:?}");
    live.visual.simulate_mouse_move(under, left, none);
    live.visual
        .simulate_mouse_up(under, MouseButton::Left, none);
    assert_eq!(live.observe().selection, over_panel);

    // The release over the panel ended the drag.
    live.visual.simulate_mouse_move(below, left, none);
    assert_eq!(live.observe().selection, over_panel);
    assert_eq!(live.observe().text, live.text);
}

/// The formula card floats over the rows below its formula.
#[gpui::test]
fn a_press_on_the_formula_card_leaves_the_text_beneath(cx: &mut TestAppContext) {
    let note = format!("Area $x^2$ here\n{}", "cedar forest trail\n".repeat(20));
    let mut live = open(&note, cx);
    let formula = note.find("x^2").unwrap();
    let place = |live: &mut Live<'_>, at: usize| {
        live.input.update(live.visual, |input, cx| {
            input.set_selected_range(at..at, cx)
        });
        block_draw(live.visual);
    };
    place(&mut live, formula);
    let card = live
        .visual
        .debug_bounds("math-preview-card")
        .expect("the caret in a formula shows its card");
    let before = live.observe();
    live.visual
        .simulate_click(card.center(), Modifiers::default());
    block_draw(live.visual);
    assert_eq!(live.observe(), before);
    assert!(live.visual.debug_bounds("math-preview-card").is_some());

    place(&mut live, 0);
    assert!(live.visual.debug_bounds("math-preview-card").is_none());
    live.visual
        .simulate_click(card.center(), Modifiers::default());
    block_draw(live.visual);
    let selection = live.observe().selection;
    assert!(selection.start > formula, "control: {selection:?}");
}
