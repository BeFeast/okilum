use gpui::{
    canvas, div, px, App, Bounds, Context, Div, ElementId, InteractiveElement as _, IntoElement,
    MouseButton, MouseExitEvent, MouseMoveEvent, ParentElement as _, Pixels, SharedString,
    Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{PopupMenu, PopupMenuItem},
    Icon,
};

use crate::{brand, reader_ui_state};

/// Measure a toolbar label at the reader chrome font size.
pub fn toolbar_text_width(text: &str, weight: gpui::FontWeight, window: &Window) -> f32 {
    let mut font = window.text_style().font();
    font.weight = weight;
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(
            text.to_owned().into(),
            px(brand::READER_CHROME_FONT_SIZE),
            &[run],
            None,
        )
        .width()
        .as_f32()
}

/// A run of header controls. The standalone header lives inside the window's
/// TitleBar, which starts a window move on press and zooms on double-click;
/// the controls handle their press first, then keep it from reaching the bar.
pub fn header_controls() -> Div {
    h_flex()
        .flex_none()
        .gap(px(2.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Icon-only Reader control (docs/design/reader.md §Icons): 28px, ghost, tooltip.
pub fn reader_icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
    _cx: &App,
) -> Button {
    Button::new(id)
        .ghost()
        .icon(icon)
        .tooltip(tooltip)
        .w(px(28.))
        .h(px(28.))
        .rounded(px(6.))
}

// Only Reader presentation controls opt in; document and search clicks retain
// ordinary toolkit selection behavior.
pub fn preserve_reader_selection(id: &'static str, control: impl IntoElement) -> Div {
    div()
        .relative()
        .debug_selector(move || id.into())
        .child(control)
        .child(
            canvas(
                |_, _, _| (),
                |bounds, _, window, cx| {
                    gpui_base::TextSelection::preserve_on_pointer_down(bounds, window, cx);
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
}

pub fn notes_menu(menu: PopupMenu, _: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let enabled = reader_ui_state::notes_auto_hide(cx);
    menu.item(
        PopupMenuItem::new("Auto-hide Notes")
            .checked(enabled)
            .on_click(move |_, _, cx| reader_ui_state::set_notes_auto_hide(!enabled, cx)),
    )
}

pub fn track_notes_pointer(
    bounds: Bounds<Pixels>,
    shown_width: f32,
    window: &mut Window,
    update: impl Fn(bool, &mut Window, &mut App) + Clone + 'static,
) {
    let hover = update.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase.capture() && event.pressed_button.is_none() {
            let edge = if shown_width > 0. {
                // Include the resize handle's overhang.
                shown_width + 4.
            } else {
                8.
            };
            hover(
                bounds.contains(&event.position) && event.position.x < bounds.left() + px(edge),
                window,
                cx,
            );
        }
    });
    window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
        if phase.capture() {
            update(false, window, cx);
        }
    });
}
