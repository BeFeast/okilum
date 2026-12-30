//! Pure pinned-file data, labels, and strip UI shared by the pin row (#3238, epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, Context, Div, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use gpui_component::{
    h_flex,
    menu::{ContextMenuExt as _, PopupMenu},
    Icon, IconName, Sizable as _,
};
use okilum_shell_kit::{brand, quick_open::NavEntry};
use std::rc::Rc;

/// Height of the single horizontal pin row above the note/file pane.
pub const PIN_ROW_HEIGHT: f32 = 34.;

/// A long name is cut so several pins share the row.
const PIN_MAX_WIDTH: f32 = 220.;

/// One persisted pin in the current vault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedFile {
    pub path: String,
    pub label: String,
    /// Moved or deleted outside Okilum: not in the complete inventory.
    pub missing: bool,
}

/// The menu label for `rel`'s pin.
pub fn pin_label(pinned: bool) -> &'static str {
    if pinned {
        "Unpin"
    } else {
        "Pin"
    }
}

pub type PinOpenAction = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type PinUnpinAction = Rc<dyn Fn(&str, &mut App)>;
pub type PinHoverWrapper = Rc<dyn Fn(Stateful<Div>, NavEntry) -> AnyElement>;
pub type PinMenuBuilder =
    Rc<dyn Fn(PopupMenu, &str, bool, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Render the horizontal row of pinned files, or `None` when empty.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn render_pin_row(
    pins: Vec<(PinnedFile, NavEntry)>,
    current: &str,
    wrap_hover: PinHoverWrapper,
    on_open: PinOpenAction,
    on_unpin: PinUnpinAction,
    build_menu: PinMenuBuilder,
    cx: &App,
) -> Option<AnyElement> {
    if pins.is_empty() {
        return None;
    }
    let p = brand::palette(cx);
    let reader_palette = brand::reader_palette(cx);
    let mut list = h_flex()
        .id("reader-pin-row-scroll")
        .flex_1()
        .min_w_0()
        .h_full()
        .gap_1()
        .overflow_x_scroll();
    for (index, (pin, entry)) in pins.into_iter().enumerate() {
        let is_current = pin.path == current;
        let group = SharedString::from(format!("reader-pin-group-{index}"));
        let selector = format!("reader-pin-{}", pin.path);
        let close_selector = format!("reader-unpin-{}", pin.path);
        let (open_path, close_path, menu_path) =
            (pin.path.clone(), pin.path.clone(), pin.path.clone());
        let on_open = on_open.clone();
        let on_unpin = on_unpin.clone();
        let build_menu = build_menu.clone();
        let missing = pin.missing;
        let close = div()
            .id(SharedString::from(format!("reader-unpin-{index}")))
            .debug_selector(move || close_selector.clone())
            .flex_none()
            .rounded(px(4.))
            .opacity(if is_current || missing { 1. } else { 0. })
            .group_hover(group.clone(), |s| s.opacity(1.))
            .hover(move |s| s.bg(reader_palette.hover))
            .child(
                Icon::new(IconName::Close)
                    .xsmall()
                    .text_color(reader_palette.text_faint),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                on_unpin(&close_path, cx);
            })
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(if missing { "Remove pin" } else { "Unpin" })
                    .build(window, cx)
            });
        let label = div()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .child(pin.label)
            .when(missing, |label| label.line_through());
        let chip = h_flex()
            .id(SharedString::from(format!("reader-pin-{index}")))
            .debug_selector(move || selector.clone())
            .group(group)
            .flex_none()
            .max_w(px(PIN_MAX_WIDTH))
            .h(px(26.))
            .px_2()
            .gap_1()
            .rounded(px(6.))
            .text_size(px(13.))
            .cursor_pointer()
            .text_color(if missing {
                p.text_muted
            } else if is_current {
                p.text
            } else {
                p.text_muted
            })
            .when(is_current, |chip| chip.bg(p.selected))
            .hover(move |chip| chip.bg(reader_palette.hover).text_color(p.text))
            .child(
                Icon::default()
                    .path(brand::READER_PIN_ICON)
                    .xsmall()
                    .text_color(if is_current {
                        p.accent
                    } else {
                        reader_palette.text_faint
                    }),
            )
            .child(label)
            .child(close)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| on_open(&open_path, window, cx));
        list = list.child(
            div()
                .id(("pin-menu", index))
                .flex_none()
                .child(wrap_hover(chip, entry))
                .context_menu(move |menu, window, cx| {
                    build_menu(menu, &menu_path, missing, window, cx)
                }),
        );
    }
    Some(
        h_flex()
            .id("reader-pin-row")
            .debug_selector(|| "reader-pin-row".into())
            .flex_none()
            .w_full()
            .min_w_0()
            .h(px(PIN_ROW_HEIGHT))
            .px_4()
            .gap_1()
            .border_b_1()
            .border_color(p.border_subtle)
            .child(list)
            .into_any_element(),
    )
}
