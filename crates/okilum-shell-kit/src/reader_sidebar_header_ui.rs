//! Sidebar mode header: vault name, tree actions, Tree/Now tabs (epic #3241).
use crate::prelude::*;
use crate::reader_chrome::{header_controls, reader_icon_button};
use crate::reader_window_chrome::READER_HEADER_HEIGHT;
use gpui::FontWeight;
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_component::{button::ButtonVariants as _, IconName, Selectable as _};

pub type HeaderWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type HeaderMenuFn =
    Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
pub type HeaderDropWrap = Rc<dyn Fn(Stateful<Div>) -> Stateful<Div>>;
pub type HeaderContextMenuFn = Rc<dyn Fn(PopupMenu) -> PopupMenu>;

/// Sidebar chrome metrics (same values as okilum-shell-text `reader_sidebar_actions`).
const SIDEBAR_AVATAR: f32 = 18.;
const SIDEBAR_NAME_GAP: f32 = 4.;
const SIDEBAR_ACTION_SLOT: f32 = 30.;

pub struct SidebarHeaderActionView {
    pub id: &'static str,
    pub icon: gpui_component::Icon,
    pub tooltip: SharedString,
    pub selected: bool,
    pub on_click: HeaderWindowAction,
}

pub struct SidebarHeaderProps {
    pub width: f32,
    pub title: SharedString,
    pub has_name_menu: bool,
    pub avatar: Option<AnyElement>,
    pub modes_visible: bool,
    pub modes_inline: bool,
    pub row_empty: bool,
    pub name_tooltip: String,
    pub name_menu: HeaderMenuFn,
    pub visible_actions: Vec<SidebarHeaderActionView>,
    pub overflow_menu: HeaderMenuFn,
    pub has_overflow: bool,
    pub left_modes_inline: Option<AnyElement>,
    pub left_modes_stacked: Option<AnyElement>,
    pub now_offer: Option<AnyElement>,
    pub wrap_header_drop: HeaderDropWrap,
    pub header_context_menu: HeaderContextMenuFn,
}

pub fn render_sidebar_header(props: SidebarHeaderProps, _window: &Window, cx: &App) -> AnyElement {
    let SidebarHeaderProps {
        width,
        title,
        has_name_menu,
        avatar,
        modes_visible,
        modes_inline,
        row_empty,
        name_tooltip,
        name_menu,
        visible_actions,
        overflow_menu,
        has_overflow,
        left_modes_inline,
        left_modes_stacked,
        now_offer,
        wrap_header_drop,
        header_context_menu,
    } = props;
    let lead = if avatar.is_some() {
        SIDEBAR_AVATAR + 4. + SIDEBAR_NAME_GAP
    } else {
        0.
    };
    let room = width - 24. - 2. * SIDEBAR_NAME_GAP - if modes_inline { 132. } else { 0. };
    let visible = visible_actions.len();
    let name_max =
        (room - lead - (visible + usize::from(has_overflow)) as f32 * SIDEBAR_ACTION_SLOT).max(0.);
    let name_button = has_name_menu.then(|| {
        let build_menu = name_menu.clone();
        Button::new("sidebar-vault-title")
            .ghost()
            .label(title.clone())
            .dropdown_caret(true)
            .h(px(28.))
            .px_1p5()
            .min_w_0()
            .max_w(px(name_max))
            .overflow_hidden()
            .rounded(px(6.))
            .font_weight(FontWeight::SEMIBOLD)
            .tooltip(name_tooltip)
            .debug_selector(|| "sidebar-vault-title".into())
            .dropdown_menu(move |menu, window, cx| build_menu(menu, window, cx))
    });
    let mut slots = header_controls().debug_selector(|| "sidebar-header-actions".into());
    for action in visible_actions {
        let on_click = action.on_click;
        let id = action.id;
        slots = slots.child(
            reader_icon_button(action.id, action.icon, action.tooltip, cx)
                .selected(action.selected)
                .debug_selector(move || id.into())
                .on_click(move |_, window, cx| on_click(window, cx)),
        );
    }
    if has_overflow {
        let build_overflow = overflow_menu.clone();
        slots = slots.child(
            reader_icon_button("sidebar-actions", IconName::Ellipsis, "More actions", cx)
                .debug_selector(|| "sidebar-actions".into())
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                    build_overflow(menu, window, cx)
                }),
        );
    }
    let build_context = header_context_menu.clone();
    let wrap_drop = wrap_header_drop.clone();
    let row = h_flex()
        .id("sidebar-header")
        .debug_selector(|| "sidebar-header".into())
        .h(px(READER_HEADER_HEIGHT))
        .flex_none()
        .gap(px(SIDEBAR_NAME_GAP))
        .px_3()
        .border_b_1()
        .border_color(brand::palette(cx).border_subtle)
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .when_some(avatar, |header, avatar| {
            header.child(
                div()
                    .debug_selector(|| "sidebar-project-avatar".into())
                    .flex_none()
                    .ml_1()
                    .child(avatar),
            )
        })
        .children(name_button)
        .child(div().flex_1().min_w_0())
        .when(modes_inline, |header| header.children(left_modes_inline))
        .child(slots)
        .map(|row| wrap_drop(row))
        .context_menu(move |menu, _, _| build_context(menu))
        .into_any_element();
    v_flex()
        .debug_selector(|| "sidebar-mode-header".into())
        .flex_none()
        .when(!row_empty, |header| header.child(row))
        .when(modes_visible && !modes_inline, |header| {
            header.child(
                div()
                    .px_3()
                    .py_1()
                    .children(left_modes_stacked),
            )
        })
        .children(now_offer)
        .into_any_element()
}