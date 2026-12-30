use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, px, AnyElement, App, Bounds, Context, Div, ElementId, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, MouseExitEvent, MouseMoveEvent,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    ActiveTheme as _, Icon,
};
use std::{cell::RefCell, rc::Rc};

use crate::{
    brand,
    reader_layout::{DockContext, DockEdge, DockPanelId, Panels, DOCK_PANELS},
    reader_ui_state,
};

pub const DOCK_STRIP_HEIGHT: f32 = 34.;

/// Live painted bounds of each visible edge tab, used for hover reveal and
/// safe pointer transition into the revealed panel (#3636).
pub type DockTabBounds = Rc<RefCell<Vec<(DockPanelId, Bounds<Pixels>)>>>;

pub struct DockTabItem {
    pub id: DockPanelId,
    pub open: bool,
    pub auto_hide: bool,
    pub tooltip: SharedString,
}

pub type DockPanelAction = Rc<dyn Fn(DockPanelId, &mut Window, &mut App)>;

pub struct DockStripCallbacks {
    pub on_click_tab: DockPanelAction,
    pub on_toggle_auto_hide: DockPanelAction,
}

impl DockStripCallbacks {
    pub fn new<T: 'static>(
        cx: &Context<T>,
        click: fn(&mut T, DockPanelId, &mut Window, &mut Context<T>),
        pin: fn(&mut T, DockPanelId, &mut Window, &mut Context<T>),
    ) -> Self {
        let bind =
            |action: fn(&mut T, DockPanelId, &mut Window, &mut Context<T>)| -> DockPanelAction {
                let view = cx.entity().downgrade();
                Rc::new(move |panel, window, cx| {
                    let _ = view.update(cx, |this, cx| action(this, panel, window, cx));
                })
            };
        Self {
            on_click_tab: bind(click),
            on_toggle_auto_hide: bind(pin),
        }
    }
}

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

/// Side of [`reader_icon_button`] (docs/design/reader.md §Icons).
pub const READER_ICON_BUTTON_SIZE: Pixels = px(28.);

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
        .w(READER_ICON_BUTTON_SIZE)
        .h(READER_ICON_BUTTON_SIZE)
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

pub fn panel_menu(
    panel: DockPanelId,
    menu: PopupMenu,
    _: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let auto_hide = reader_ui_state::panel_auto_hide(panel, cx);
    let label = panel.label();
    menu.item(
        PopupMenuItem::new(format!("Pin {label}"))
            .checked(!auto_hide)
            .on_click(move |_, _, cx| reader_ui_state::set_panel_auto_hide(panel, false, cx)),
    )
    .item(
        PopupMenuItem::new(format!("Auto-hide {label}"))
            .checked(auto_hide)
            .on_click(move |_, _, cx| reader_ui_state::set_panel_auto_hide(panel, true, cx)),
    )
}

fn render_dock_tab(
    item: DockTabItem,
    tab_bounds: DockTabBounds,
    callbacks: &DockStripCallbacks,
    cx: &App,
) -> AnyElement {
    let spec = item.id.spec();
    let p = brand::palette(cx);
    let hover_bg = brand::reader_palette(cx).hover;
    let id = item.id;
    let open = item.open;
    let auto_hide = item.auto_hide;
    let on_click_tab = callbacks.on_click_tab.clone();
    let on_toggle_auto_hide = callbacks.on_toggle_auto_hide.clone();
    let pin_tooltip: SharedString = if auto_hide {
        format!("Auto-hide {} — click to pin", spec.label).into()
    } else {
        format!("Pinned {} — click for auto-hide", spec.label).into()
    };
    let tab_tooltip = item.tooltip;
    let record_bounds = tab_bounds;

    h_flex()
        .id(SharedString::from(format!("dock-tab-{}", spec.key)))
        .debug_selector(move || format!("dock-tab-{}", spec.key))
        .relative()
        .h(px(26.))
        .px_2()
        .gap_2()
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(open, |tab| {
            tab.bg(cx.theme().background)
                .text_color(p.text)
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!open, |tab| {
            tab.text_color(p.text.opacity(0.78))
                .hover(move |tab| tab.bg(hover_bg).text_color(p.text))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| on_click_tab(id, window, cx))
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tab_tooltip.clone()).build(window, cx)
        })
        .child(
            Icon::default()
                .path(spec.icon)
                .size(px(13.))
                .text_color(if open { p.text } else { p.text_muted }),
        )
        .child(
            div()
                .text_size(px(12.))
                .whitespace_nowrap()
                .child(spec.label),
        )
        .child(
            h_flex()
                .id(SharedString::from(format!("dock-pin-{}", spec.key)))
                .debug_selector(move || format!("dock-pin-{}", spec.key))
                .h(px(20.))
                .px_2()
                .gap_1p5()
                .items_center()
                .rounded(px(4.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(!auto_hide, |btn| {
                    btn.bg(p.accent.opacity(0.12)).text_color(p.accent)
                })
                .when(auto_hide, |btn| {
                    btn.bg(cx.theme().secondary)
                        .text_color(p.text.opacity(0.78))
                        .hover(move |btn| btn.bg(hover_bg).text_color(p.text))
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_toggle_auto_hide(id, window, cx);
                })
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(pin_tooltip.clone()).build(window, cx)
                })
                .child(
                    Icon::default()
                        .path("icons/pin.svg")
                        .size(px(11.))
                        .text_color(if !auto_hide { p.accent } else { p.text_muted }),
                )
                .child(if auto_hide { "Auto-hide" } else { "Pinned" }),
        )
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| {
                    let mut list = record_bounds.borrow_mut();
                    if let Some(entry) = list.iter_mut().find(|(panel, _)| *panel == id) {
                        entry.1 = bounds;
                    } else {
                        list.push((id, bounds));
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .context_menu(move |menu, window, cx| panel_menu(id, menu, window, cx))
        .into_any_element()
}

/// Edge dock strip along the bottom edge of the Reader workspace (#3636).
/// Left-edge panels sit on the left; right-edge panels sit on the right.
/// Collapsed tabs stay visible with their independent Pin / Auto-hide control.
pub fn render_dock_strip(
    dock: DockContext,
    panels: &Panels,
    width: f32,
    hint: impl Fn(DockPanelId) -> SharedString,
    tab_bounds: DockTabBounds,
    callbacks: DockStripCallbacks,
    cx: &App,
) -> AnyElement {
    tab_bounds.borrow_mut().clear();
    let p = brand::palette(cx);
    let mut left_tabs = Vec::new();
    let mut right_tabs = Vec::new();
    for id in DOCK_PANELS
        .iter()
        .map(|spec| spec.id)
        .filter(|&id| dock.available(id))
    {
        let item = DockTabItem {
            id,
            open: dock.is_open(panels, id, width),
            auto_hide: reader_ui_state::panel_auto_hide(id, cx),
            tooltip: hint(id),
        };
        match item.id.edge() {
            DockEdge::Left => {
                left_tabs.push(render_dock_tab(item, tab_bounds.clone(), &callbacks, cx))
            }
            DockEdge::Right => {
                right_tabs.push(render_dock_tab(item, tab_bounds.clone(), &callbacks, cx))
            }
        }
    }
    h_flex()
        .id("reader-dock-strip")
        .debug_selector(|| "reader-dock-strip".into())
        .flex_none()
        .w_full()
        .h(px(DOCK_STRIP_HEIGHT))
        .px_2()
        .gap_2()
        .items_center()
        .bg(p.surface)
        .border_t_1()
        .border_color(p.border_subtle)
        .child(h_flex().gap_1().items_center().children(left_tabs))
        .child(div().flex_1().min_w_0())
        .child(h_flex().gap_1().items_center().children(right_tabs))
        .into_any_element()
}

pub struct DockPointerConfig {
    pub body_bounds: Bounds<Pixels>,
    pub left_width: f32,
    pub right_width: f32,
    pub left_auto_hide: bool,
    pub right_auto_hide_panel: Option<DockPanelId>,
    pub revealed_left: Option<DockPanelId>,
    pub revealed_right: Option<DockPanelId>,
    pub tab_bounds: DockTabBounds,
}

pub fn track_dock_pointer(
    config: DockPointerConfig,
    window: &mut Window,
    on_reveal: impl Fn(DockPanelId, &mut Window, &mut App) + Clone + 'static,
    on_collapse: impl Fn(DockEdge, &mut Window, &mut App) + Clone + 'static,
) {
    let reveal_move = on_reveal;
    let collapse_move = on_collapse.clone();
    let body = config.body_bounds;
    let left_width = config.left_width;
    let right_width = config.right_width;
    let left_auto_hide = config.left_auto_hide;
    let right_auto_hide_panel = config.right_auto_hide_panel;
    let revealed_left = config.revealed_left;
    let revealed_right = config.revealed_right;
    let tab_bounds = config.tab_bounds;

    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if !phase.capture() || event.pressed_button.is_some() {
            return;
        }
        let pos = event.position;
        let tabs = tab_bounds.borrow();

        // 1. Hovering an unpinned edge tab immediately reveals that panel.
        let hovered_tab = tabs
            .iter()
            .find(|(_, bounds)| bounds.contains(&pos))
            .map(|(panel, _)| *panel);

        if let Some(tab_panel) = hovered_tab {
            if reader_ui_state::panel_auto_hide(tab_panel, cx) {
                reveal_move(tab_panel, window, cx);
                // If an unpinned panel on the opposite edge was revealed, collapse it.
                match tab_panel.edge() {
                    DockEdge::Left if revealed_right.is_some() => {
                        collapse_move(DockEdge::Right, window, cx);
                    }
                    DockEdge::Right if revealed_left.is_some() => {
                        collapse_move(DockEdge::Left, window, cx);
                    }
                    _ => {}
                }
                return;
            }
        }

        // 2. Left edge: maintain revealed panel or reveal on left-edge hover.
        if let Some(left_panel) = revealed_left {
            let tab_rect = tabs
                .iter()
                .find(|(id, _)| *id == left_panel)
                .map(|(_, b)| *b);
            let in_panel = body.contains(&pos) && pos.x < body.left() + px(left_width + 4.);
            let in_tab = tab_rect.is_some_and(|b| b.contains(&pos));
            let in_corridor = tab_rect.is_some_and(|b| {
                let max_x = (body.left() + px(left_width + 4.)).max(b.right());
                pos.x >= body.left()
                    && pos.x <= max_x
                    && pos.y >= body.bottom() - px(36.)
                    && pos.y <= b.bottom()
            });
            if !in_panel && !in_tab && !in_corridor {
                collapse_move(DockEdge::Left, window, cx);
            }
        } else if left_auto_hide && body.contains(&pos) && pos.x < body.left() + px(8.) {
            reveal_move(DockPanelId::Vault, window, cx);
        }

        // 3. Right edge: maintain revealed panel or reveal on right-edge hover.
        if let Some(right_panel) = revealed_right {
            let tab_rect = tabs
                .iter()
                .find(|(id, _)| *id == right_panel)
                .map(|(_, b)| *b);
            let panel_left = body.right() - px(right_width + 4.);
            let in_panel = body.contains(&pos) && pos.x >= panel_left;
            let in_tab = tab_rect.is_some_and(|b| b.contains(&pos));
            let in_corridor = tab_rect.is_some_and(|b| {
                let min_x = panel_left.min(b.left());
                pos.x >= min_x
                    && pos.x <= body.right()
                    && pos.y >= body.bottom() - px(36.)
                    && pos.y <= b.bottom()
            });
            if !in_panel && !in_tab && !in_corridor {
                collapse_move(DockEdge::Right, window, cx);
            }
        } else if let Some(right_panel) = right_auto_hide_panel {
            if body.contains(&pos) && pos.x > body.right() - px(8.) {
                reveal_move(right_panel, window, cx);
            }
        }
    });

    window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
        if phase.capture() {
            if revealed_left.is_some() {
                on_collapse(DockEdge::Left, window, cx);
            }
            if revealed_right.is_some() {
                on_collapse(DockEdge::Right, window, cx);
            }
        }
    });
}
