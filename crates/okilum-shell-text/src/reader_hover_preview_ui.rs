//! The note hover preview frame: header, open/create action and body slot
//! (epic #3241). The app crate keeps the hover state, its body and handlers.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use gpui_base::ElementExt as _;
use std::rc::Rc;

pub type Click = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct HoverPreviewProps {
    pub anchor: Point<Pixels>,
    pub width: Pixels,
    pub height: Pixels,
    pub bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
    pub title: String,
    pub missing: bool,
    /// The Create note button, only for a missing note.
    pub create: Option<AnyElement>,
    /// Opens the note; only for an existing note.
    pub on_open: Option<Click>,
    pub on_hover: Rc<dyn Fn(&bool, &mut Window, &mut App)>,
    pub body: AnyElement,
}

pub fn render_hover_preview(props: HoverPreviewProps, cx: &App) -> AnyElement {
    let HoverPreviewProps {
        anchor,
        width,
        height,
        bounds,
        title,
        missing,
        create,
        on_open,
        on_hover,
        body,
    } = props;
    let palette = brand::palette(cx);
    anchored()
        .position(anchor + point(px(12.), px(18.)))
        .snap_to_window_with_margin(px(12.))
        .child(
            v_flex()
                .id("note-hover-preview")
                .debug_selector(|| "note-hover-preview".into())
                .occlude()
                .on_prepaint(gpui_base::GlobalState::record_native_overlay)
                .relative()
                .child(
                    canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                )
                .w(width)
                .h(height)
                .rounded_lg()
                .overflow_hidden()
                .bg(palette.surface)
                .text_color(palette.text)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .on_hover(move |active, window, cx| on_hover(active, window, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    h_flex()
                        .id("note-hover-header")
                        .debug_selector(|| "note-hover-header".into())
                        .flex_none()
                        .min_h(px(44.))
                        .text_sm()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .border_b_1()
                        .border_color(palette.border)
                        .child(
                            div()
                                .debug_selector(|| "note-hover-title".into())
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(title),
                        )
                        .when(missing, |row| row.children(create))
                        .when_some(on_open.filter(|_| !missing), |row, on_open| {
                            row.child(
                                Button::new("open-hover-note")
                                    .debug_selector(|| "open-hover-note".into())
                                    .label("↗")
                                    .ghost()
                                    .small()
                                    .tooltip("Open note")
                                    .on_click(move |event, window, cx| on_open(event, window, cx)),
                            )
                        }),
                )
                .child(body),
        )
        .into_any_element()
}
