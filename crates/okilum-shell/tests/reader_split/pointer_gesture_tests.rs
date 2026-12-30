//! Real event regressions for a MouseUp consumed by a compositor resize grab.
use ::core::prelude::v1::test;
use gpui::InputEvent as _;
use gpui::{
    div, point, px, size, AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseExitEvent, MouseMoveEvent, ParentElement as _, Pixels, Point, Render,
    Styled as _, TestAppContext, VisualTestContext, Window,
};
use gpui_component::input::{Editor, EditorState};
use gpui_component::Root;
use okilum_shell::reader_split_fixture::{self as harness, GestureReader};
use okilum_shell_kit::reader_layout::DEFAULT_PANEL_WIDTH;

fn with_reader(cx: &mut TestAppContext, check: impl FnOnce(GestureReader, &mut VisualTestContext)) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("start.md"), "Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima.\n\nSecond paragraph with more words.\n").unwrap();
    let (reader, visual) = GestureReader::open(
        vault.clone(),
        "start.md",
        temp.path().join("state"),
        temp.path().join("index"),
        cx,
    );
    visual.simulate_resize(size(px(1200.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    visual.update(|window, _| {
        assert!(
            window.is_window_active(),
            "lifecycle positive control: active window"
        )
    });
    check(reader, visual);
}
fn reader_press_and_drag(
    reader: &GestureReader,
    visual: &mut VisualTestContext,
) -> (Point<Pixels>, String) {
    // Press on the first painted glyph, not at the first block's origin: the
    // document's opening space is part of that block (vendor 0097), so a fixed
    // offset from its origin lands above the text and selects nothing (#1695).
    let start = visual.update(|_, cx| {
        let content = reader.content(cx);
        let content = content.read(cx);
        let (segment, _, _) = content
            .rendered_source_at(None)
            .expect("first paragraph has painted geometry");
        let first_glyph = content
            .rendered_position_for_source(segment, 0)
            .expect("first paragraph start has painted geometry");
        assert!(
            content.bounds().contains(&first_glyph),
            "first glyph lies inside the document: {first_glyph:?}"
        );
        first_glyph + point(px(1.), px(8.))
    });
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        start + point(px(75.), px(0.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let selection = visual.update(|_, cx| {
        let content = reader.content(cx);
        let content = content.read(cx);
        assert!(
            content.is_selecting(),
            "positive control: actual drag began"
        );
        content.selected_text()
    });
    assert!(
        !selection.is_empty() && selection.len() < 60,
        "partial selection: {selection:?}"
    );
    assert!(
        "Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima."
            .contains(selection.trim()),
        "the selected text belongs to the fixture document"
    );
    (start, selection)
}

#[gpui::test]
fn lost_mouse_up_plain_motion_cannot_extend_read_selection(cx: &mut TestAppContext) {
    with_reader(cx, |reader, visual| {
        let (start, selected) = reader_press_and_drag(&reader, visual);
        // Deliberately omit MouseUp, as when the WM/compositor grabs the pointer.
        visual.simulate_mouse_move(start + point(px(180.), px(0.)), None, Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            let content = reader.content(cx);
            let content = content.read(cx);
            assert_eq!(
                content.selected_text(),
                selected,
                "no-button motion must not extend selection"
            );
            assert!(!content.is_selecting());
        });
        // A later held-button move cannot resurrect the cancelled gesture.
        visual.simulate_mouse_move(
            start + point(px(210.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        visual.update(|_, cx| assert_eq!(reader.content(cx).read(cx).selected_text(), selected));
    });
}

#[gpui::test]
fn native_resize_focus_loss_and_pointer_leave_end_read_gestures(cx: &mut TestAppContext) {
    for signal in 0..3 {
        with_reader(cx, |reader, visual| {
            let (start, selected) = reader_press_and_drag(&reader, visual);
            match signal {
                0 => visual.simulate_resize(size(px(1100.), px(650.))),
                1 => visual.deactivate_window(),
                _ => visual.simulate_event(MouseExitEvent {
                    position: start,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }),
            }
            visual.run_until_parked();
            visual.update(|_, cx| {
                let content = reader.content(cx);
                let content = content.read(cx);
                assert!(!content.is_selecting(), "signal {signal} must end drag");
                assert_eq!(
                    content.selected_text(),
                    selected,
                    "signal {signal}: cancellation keeps selected text"
                );
            });
        });
    }
}

#[gpui::test]
fn cancellation_reflow_before_observer_delivery_keeps_selected_text(cx: &mut TestAppContext) {
    with_reader(cx, |reader, visual| {
        visual.update(|window, cx| reader.show_notes_panel(window, cx));
        visual.run_until_parked();
        let (_, selected) = reader_press_and_drag(&reader, visual);
        visual.update(|window, cx| {
            // End uses the same cancellation path as resize/focus loss/leave.
            // Draw the changed layout within this update, before queued
            // SelectionChanged observers can update TextView's mirror flag.
            gpui_base::TextSelection::end(window, cx);
            assert!(
                reader.content(cx).read(cx).is_selecting(),
                "positive control: the observer has not run yet"
            );
            let width = reader.notes_width(cx);
            reader.set_notes_width(width + 160., cx);
            window.refresh();
            window.draw(cx).clear(cx);
            assert_eq!(
                reader.content(cx).read(cx).selected_text(),
                selected,
                "cancellation keeps the exact range even before observer delivery"
            );
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            let content = reader.content(cx);
            let content = content.read(cx);
            assert!(!content.is_selecting());
            assert_eq!(content.selected_text(), selected);
        });
    });
}

#[gpui::test]
fn cancellation_before_the_next_paint_keeps_the_last_drag_range(cx: &mut TestAppContext) {
    with_reader(cx, |reader, visual| {
        let (start, selected) = reader_press_and_drag(&reader, visual);
        visual.simulate_mouse_up(
            start + point(px(75.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        // Direct dispatch in one update prevents a frame between the last
        // held-button move and cancellation of a compositor-consumed release.
        visual.update(|window, cx| {
            window.dispatch_event(
                MouseDownEvent {
                    position: start,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseMoveEvent {
                    position: start + point(px(75.), px(0.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseExitEvent {
                    position: start + point(px(75.), px(0.)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }
                .to_platform_input(),
                cx,
            );
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            let content = reader.content(cx);
            let content = content.read(cx);
            assert!(!content.is_selecting());
            assert_eq!(
                content.selected_text(),
                selected,
                "unpainted cancellation keeps the exact range"
            );
        });
    });
}

struct EditorSurface {
    input: Entity<EditorState>,
}
impl Render for EditorSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(Editor::new(&self.input).size_full())
    }
}

#[gpui::test]
fn lost_mouse_up_and_lifecycle_cancel_the_editor_gesture(cx: &mut TestAppContext) {
    cx.update(harness::test_init);
    for signal in 0..4 {
        let mut input = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| {
                let mut state = EditorState::new(window, cx);
                state.set_value(
                    "Alpha bravo charlie delta echo foxtrot golf hotel",
                    window,
                    cx,
                );
                state
            });
            input = Some(state.clone());
            let view = cx.new(|_| EditorSurface { input: state });
            Root::new(view, window, cx)
        });
        visual.simulate_resize(size(px(800.), px(400.)));
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        visual.update(|window, _| {
            assert!(
                window.is_window_active(),
                "lifecycle positive control: active editor window"
            )
        });
        let input = input.unwrap();
        let start = input.read_with(visual, |state, _| {
            state.range_to_bounds(&(0..1)).unwrap().center()
        });
        let end = input.read_with(visual, |state, _| {
            state.range_to_bounds(&(6..7)).unwrap().center()
        });
        let beyond = input.read_with(visual, |state, _| {
            state.range_to_bounds(&(20..21)).unwrap().center()
        });
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let selected = input.read_with(visual, |state, _| state.selected_value().to_string());
        assert!(
            !selected.is_empty(),
            "positive control: editor selected text"
        );
        match signal {
            0 => visual.simulate_mouse_move(beyond, None, Modifiers::default()),
            1 => visual.simulate_resize(size(px(780.), px(400.))),
            2 => visual.deactivate_window(),
            _ => visual.simulate_event(MouseExitEvent {
                position: end,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
        }
        visual.run_until_parked();
        // A stale selecting flag would resume on this move, even after focus
        // returns. Resize and pointer leave keep focus, so those are independent.
        visual.simulate_mouse_move(beyond, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        input.read_with(visual, |state, _| {
            assert_eq!(
                state.selected_value().as_ref(),
                selected.as_str(),
                "signal {signal}"
            )
        });
    }
}

#[gpui::test]
fn sidebar_resize_lost_mouse_up_does_not_keep_a_toolkit_drag(cx: &mut TestAppContext) {
    with_reader(cx, |reader, visual| {
        visual.update(|window, cx| reader.show_notes_panel(window, cx));
        visual.run_until_parked();
        let handle = visual.update(|_, cx| {
            assert!(
                reader.notes_panel_shown(cx),
                "positive control: sidebar shown"
            );
            let body = reader.body_bounds(cx);
            point(
                body.left() + px(reader.notes_width(cx)) - px(2.),
                body.top() + px(100.),
            )
        });
        visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            handle + point(px(20.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        visual.simulate_mouse_move(
            handle + point(px(70.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        let width = visual.update(|_, cx| {
            assert!(reader.resizing_panel(cx), "actual resize drag began");
            assert!(reader.notes_width(cx) > DEFAULT_PANEL_WIDTH);
            reader.notes_width(cx)
        });
        visual.simulate_mouse_move(handle + point(px(150.), px(0.)), None, Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(reader.notes_width(cx), width);
            assert!(!reader.resizing_panel(cx));
        });
        visual.update(|_, cx| {
            assert!(
                !cx.has_active_drag(),
                "lost release cancels the toolkit drag"
            )
        });
    });
}
