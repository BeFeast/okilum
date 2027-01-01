//! Note-pane text zoom HUD overlay: step buttons, exact entry, reset (epic #3241).
//! The app crate owns zoom state and applies changes; this module builds GPUI only.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use std::rc::Rc;

pub type HudWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct TextZoomHudProps {
    pub zoom: f32,
    pub exact_input: Option<Entity<InputState>>,
    pub on_hover: Rc<dyn Fn(bool, &mut Window, &mut App)>,
    /// When true, the escape action was handled and propagation should stop.
    pub on_escape: Rc<dyn Fn(&mut Window, &mut App) -> bool>,
    pub on_open_exact: HudWindowAction,
    pub on_step: Rc<dyn Fn(f32, &mut Window, &mut App)>,
    pub on_reset: HudWindowAction,
    pub zoom_out_hint: SharedString,
    pub zoom_in_hint: SharedString,
    pub reset_hint: SharedString,
}

fn window_click(on: &HudWindowAction) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let on = on.clone();
    move |_, window, cx| on(window, cx)
}

/// Built only while shown, in its own frame: the window composition calls the
/// app hook on every Reader draw (#2825).
#[inline(never)]
pub fn render_hud_overlay(props: TextZoomHudProps, cx: &App) -> AnyElement {
    let TextZoomHudProps {
        zoom,
        exact_input,
        on_hover,
        on_escape,
        on_open_exact,
        on_step,
        on_reset,
        zoom_out_hint,
        zoom_in_hint,
        reset_hint,
    } = props;
    let theme = cx.theme();
    let (surface, foreground, border) = (theme.popover, theme.popover_foreground, theme.border);
    let value = match exact_input {
        Some(input) => div()
            .w(px(64.))
            .debug_selector(|| "note-zoom-hud-input".into())
            .child(Input::new(&input).small())
            .into_any_element(),
        None => hud_value_button(zoom, on_open_exact),
    };
    let out = hud_step_button(
        "note-zoom-hud-out",
        IconName::Minus,
        zoom_out_hint,
        -1.,
        on_step.clone(),
        cx,
    );
    let into = hud_step_button(
        "note-zoom-hud-in",
        IconName::Plus,
        zoom_in_hint,
        1.,
        on_step,
        cx,
    );
    let reset = hud_reset_button(zoom, reset_hint, on_reset);
    let hover = on_hover.clone();
    h_flex()
        .id("note-zoom-hud")
        .debug_selector(|| "note-zoom-hud".into())
        .absolute()
        .right(px(24.))
        .bottom(px(20.))
        .occlude()
        .gap_0p5()
        .p_1()
        .rounded(px(10.))
        .bg(surface)
        .text_color(foreground)
        .text_size(px(13.))
        .border_1()
        .border_color(border)
        .shadow_lg()
        .on_hover(move |hovered, window, cx| hover(*hovered, window, cx))
        .capture_action({
            let on_escape = on_escape.clone();
            move |_: &gpui_component::input::Escape, window, cx| {
                if on_escape(window, cx) {
                    cx.stop_propagation();
                }
            }
        })
        .child(out)
        .child(value)
        .child(into)
        .child(reset)
        .into_any_element()
}

#[inline(never)]
fn hud_value_button(zoom: f32, on_open: HudWindowAction) -> AnyElement {
    Button::new("note-zoom-hud-value")
        .ghost()
        .tab_stop(false)
        .label(okilum_shell_kit::reader_text_zoom::format_percent_label(
            zoom,
        ))
        .tooltip("Set exact zoom")
        .w(px(56.))
        .h(px(28.))
        .rounded(px(6.))
        .debug_selector(|| "note-zoom-hud-value".into())
        .on_click(window_click(&on_open))
        .into_any_element()
}

#[inline(never)]
fn hud_step_button(
    id: &'static str,
    icon: IconName,
    tip: SharedString,
    direction: f32,
    on_step: Rc<dyn Fn(f32, &mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    okilum_shell_kit::reader_chrome::reader_icon_button(id, icon, tip, cx)
        .tab_stop(false)
        .debug_selector(move || id.into())
        .on_click({
            let on_step = on_step.clone();
            move |_, window, cx| on_step(direction, window, cx)
        })
        .into_any_element()
}

#[inline(never)]
fn hud_reset_button(zoom: f32, tip: SharedString, on_reset: HudWindowAction) -> AnyElement {
    Button::new("note-zoom-hud-reset")
        .ghost()
        .tab_stop(false)
        .label("Reset")
        .tooltip(tip)
        .disabled(okilum_shell_kit::reader_text_zoom::is_default_zoom(zoom))
        .h(px(28.))
        .rounded(px(6.))
        .debug_selector(|| "note-zoom-hud-reset".into())
        .on_click(window_click(&on_reset))
        .into_any_element()
}
