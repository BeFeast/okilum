//! Pure UI chrome widgets extracted from `reader_window_view.rs` (epic #3241):
//! titlebar options, note gutter, toolbar search button, inline header rename,
//! breadcrumbs row, right panel header, and table overlay shell.
use gpui::prelude::FluentBuilder as _;
#[cfg(not(target_os = "linux"))]
use gpui::Render;
use gpui::{
    div, point, px, AnyElement, App, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, TitlebarOptions, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex, ActiveTheme as _, ElementExt as _, Icon, IconName, Selectable as _, Sizable as _,
    TitleBar,
};
use std::rc::Rc;

use crate::{
    brand,
    reader_chrome::{
        header_controls, notes_menu, panel_menu, preserve_reader_selection, reader_icon_button,
    },
    reader_layout::DockPanelId,
};

pub const READER_HEADER_HEIGHT: f32 = 46.;
pub const READER_SIDE_PADDING: f32 = 40.;

/// Left gutter of the note text, the same in Reader, Source and Live Preview
/// so text does not move between them. It holds a revealed heading marker
/// (`##`) in Live Preview (#1034): 48 px, narrowing linearly to 24 px at the
/// 600 px minimum window so narrow windows keep their text width.
pub fn note_gutter(window: &Window) -> Pixels {
    let width = f32::from(window.viewport_size().width);
    px((24. + (width - 600.) * 24. / 400.).clamp(24., 48.))
}

/// Reader window title bar: the native traffic lights are vertically centred
/// on the 46px Reader header (#365). The toolkit default centres them on its
/// 34px bar (y = 9 for a 16px button group).
pub fn reader_titlebar_options() -> TitlebarOptions {
    const TRAFFIC_LIGHT_GROUP_HEIGHT: f32 = 16.;
    TitlebarOptions {
        traffic_light_position: Some(point(
            px(9.),
            px((READER_HEADER_HEIGHT - TRAFFIC_LIGHT_GROUP_HEIGHT) / 2.),
        )),
        ..TitleBar::title_bar_options()
    }
}

#[cfg(not(target_os = "linux"))]
#[derive(Clone)]
pub struct ReaderPanelDrag;

#[cfg(not(target_os = "linux"))]
impl Render for ReaderPanelDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub type WindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type AppAction = Rc<dyn Fn(&mut App)>;
pub type QuickOpenAction = Rc<dyn Fn(bool, &mut Window, &mut App)>;
pub type RevealInTreeAction = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type CrumbContextMenuFn =
    Rc<dyn Fn(PopupMenu, String, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
pub type TitleContextMenuFn =
    Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

#[inline(never)]
pub fn render_toolbar_search(
    compact: bool,
    hint: SharedString,
    vault_label: String,
    single_file: bool,
    focus_handle: &FocusHandle,
    on_open_quick_open: QuickOpenAction,
    cx: &App,
) -> AnyElement {
    let button = if compact {
        reader_icon_button("reader-search", IconName::Search, hint, cx)
    } else {
        Button::new("reader-search")
            .secondary()
            .h(px(28.))
            .w(px(204.))
            .tooltip(hint)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(IconName::Search).small())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("Search {vault_label}…")),
                    ),
            )
    };
    let on_key = on_open_quick_open.clone();
    div()
        .id("sidebar-search")
        .debug_selector(|| "sidebar-search".into())
        .track_focus(focus_handle)
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                on_key(!single_file, window, cx);
                cx.stop_propagation();
            }
        })
        .child(
            button
                .debug_selector(|| "reader-search".into())
                .on_click(move |_, window, cx| on_open_quick_open(true, window, cx)),
        )
        .into_any_element()
}

pub fn render_inline_rename(
    input: &Entity<InputState>,
    error: Option<String>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id("note-title-rename")
        .key_context("InlineRename")
        .flex_1()
        .min_w_0()
        .on_action(|_: &gpui_component::input::Enter, _, cx| cx.stop_propagation())
        .child(Input::new(input).small().appearance(false))
        .when_some(error, |view, error| {
            view.child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().danger)
                    .child(error),
            )
        })
        .into_any_element()
}

pub struct BreadcrumbsCallbacks {
    pub on_reveal_in_tree: RevealInTreeAction,
    pub on_crumb_context_menu: CrumbContextMenuFn,
    pub on_title_click: WindowAction,
    pub on_title_context_menu: TitleContextMenuFn,
    pub on_reshow_deleted: AppAction,
}

pub fn render_breadcrumbs_row(
    selected_file: &str,
    selected_title: String,
    collapse_parents: bool,
    deleted: bool,
    state: Option<AnyElement>,
    callbacks: BreadcrumbsCallbacks,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    // Each folder crumb carries its root-relative path (#366).
    let folders: Vec<(String, String)> = selected_file
        .rsplit_once('/')
        .map(|(dir, _)| {
            let mut path = String::new();
            dir.split('/')
                .map(|name| {
                    if !path.is_empty() {
                        path.push('/');
                    }
                    path.push_str(name);
                    (name.to_owned(), path.clone())
                })
                .collect()
        })
        .unwrap_or_default();
    let root = selected_title.clone();
    let parent_menu = folders.clone();
    let reveal_for_dropdown = callbacks.on_reveal_in_tree.clone();
    let on_title_click = callbacks.on_title_click;
    let on_title_context_menu = callbacks.on_title_context_menu;
    let on_reshow_deleted = callbacks.on_reshow_deleted;

    h_flex()
        .id("reader-breadcrumbs")
        .flex_1()
        .min_w_0()
        .gap_1()
        .px_2()
        .overflow_hidden()
        .whitespace_nowrap()
        .when(collapse_parents, |row| {
            let reveal = reveal_for_dropdown.clone();
            row.child(
                reader_icon_button(
                    "note-parent-folders",
                    IconName::FolderOpen,
                    "Parent folders",
                    cx,
                )
                .dropdown_menu(move |mut menu, _, _| {
                    for (name, path) in &parent_menu {
                        let reveal = reveal.clone();
                        let path = path.clone();
                        menu = menu.item(
                            PopupMenuItem::new(name.clone())
                                .on_click(move |_, window, cx| reveal(&path, window, cx)),
                        );
                    }
                    menu
                }),
            )
        })
        .children(
            folders
                .into_iter()
                .filter(|_| !collapse_parents)
                .flat_map(|(folder, path)| {
                    let menu_path = path.clone();
                    let selector = path.clone();
                    let reveal = callbacks.on_reveal_in_tree.clone();
                    let crumb_menu = callbacks.on_crumb_context_menu.clone();
                    [
                        div()
                            .id(SharedString::from(format!("reader-crumb-{path}")))
                            .debug_selector(move || format!("reader-crumb-{selector}"))
                            .flex_shrink(1.)
                            .min_w(px(24.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_color(p.text_muted)
                            .cursor_pointer()
                            .hover(move |d| d.text_color(p.text))
                            // Keep the crumb press local to this control.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| reveal(&path, window, cx))
                            .context_menu(move |menu, window, cx| {
                                crumb_menu(menu, menu_path.clone(), window, cx)
                            })
                            .child(folder)
                            .into_any_element(),
                        Icon::new(IconName::ChevronRight)
                            .xsmall()
                            .text_color(faint)
                            .into_any_element(),
                    ]
                }),
        )
        .child(
            div()
                .id("reader-document-root")
                .debug_selector(|| "reader-document-root".into())
                .min_w_0()
                .flex_shrink(1.)
                .max_w_full()
                .overflow_hidden()
                .text_ellipsis()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| on_title_click(window, cx))
                .child(selected_title)
                // A note deleted outside Okilum is struck through (#1986).
                .when(deleted, |title| {
                    title.line_through().text_color(p.text_muted)
                })
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(root.clone()).build(window, cx)
                })
                .context_menu(move |menu, window, cx| on_title_context_menu(menu, window, cx)),
        )
        .children(state)
        .when(deleted, |row| {
            row.child(
                div()
                    .id("reader-document-deleted")
                    .debug_selector(|| "reader-document-deleted".into())
                    .flex_none()
                    .text_color(p.text_muted)
                    .cursor_pointer()
                    .hover(move |d| d.text_color(p.text))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| on_reshow_deleted(cx))
                    .child("Deleted")
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new(
                            "Deleted from disk: restore it or save it elsewhere",
                        )
                        .build(window, cx)
                    }),
            )
        })
        .into_any_element()
}

/// The right panel's header: its title and optional project avatar.
pub fn render_panel_header(
    title: &'static str,
    avatar: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    h_flex()
        .debug_selector(|| "reader-backlinks-header".into())
        .h(px(READER_HEADER_HEIGHT))
        .flex_none()
        .gap_1()
        .px_3()
        .border_b_1()
        .border_color(brand::palette(cx).border_subtle)
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .when_some(avatar, |header, avatar| {
            header.child(
                div()
                    .debug_selector(|| "manager-project-avatar".into())
                    .flex_none()
                    .mr_1()
                    .child(avatar),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .into_any_element()
}

pub fn render_table_overlay_shell(
    close_tooltip: SharedString,
    body: AnyElement,
    on_close: WindowAction,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    let scrim = brand::reader_palette(cx).scrim;
    let close_scrim = on_close.clone();
    div()
        .id("table-overlay")
        .on_prepaint(gpui_base::GlobalState::record_native_overlay)
        .absolute()
        .inset_0()
        // Nothing under the scrim reacts to the pointer.
        .occlude()
        .flex()
        .justify_center()
        .bg(scrim)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            close_scrim(window, cx)
        })
        .child(
            v_flex()
                .id("table-overlay-panel")
                .m(px(24.))
                .w_full()
                .bg(p.surface)
                .border_1()
                .border_color(p.border)
                .rounded(px(12.))
                .shadow_lg()
                .overflow_hidden()
                // Clicks inside the panel never close it.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    h_flex()
                        .flex_none()
                        .h(px(READER_HEADER_HEIGHT))
                        .pl_4()
                        .pr_2()
                        .border_b_1()
                        .border_color(p.border_subtle)
                        .text_size(px(brand::READER_CHROME_FONT_SIZE))
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Table"),
                        )
                        .child(
                            reader_icon_button(
                                "table-overlay-close",
                                IconName::Close,
                                close_tooltip,
                                cx,
                            )
                            .on_click(move |_, window, cx| on_close(window, cx)),
                        ),
                )
                .child(div().flex_1().min_h_0().child(body)),
        )
        .into_any_element()
}

pub struct HeaderRowProps {
    pub embedded_in_workspace: bool,
    pub show_notes_toggle: bool,
    pub notes_open: bool,
    pub notes_tooltip: SharedString,
    pub backlinks_open: bool,
    pub backlinks_tooltip: SharedString,
    pub right_panel: DockPanelId,
    pub show_archive_badge: bool,
    pub archive_badge_label: &'static str,
    pub quick_viewer_vault: Option<(String, String)>,
    pub show_open_folder_as_vault: bool,
}

pub struct HeaderRowElements {
    pub title_nav: AnyElement,
    pub toolbar_search: AnyElement,
    pub loading: AnyElement,
    pub everywhere: AnyElement,
    pub feedback: AnyElement,
    pub more_menu: AnyElement,
}

pub struct HeaderRowCallbacks {
    pub on_toggle_notes: WindowAction,
    pub on_open_in_vault: WindowAction,
    pub on_switch_window_mode: WindowAction,
    pub on_toggle_backlinks: WindowAction,
}

#[inline(never)]
pub fn render_header_row(
    props: HeaderRowProps,
    elements: HeaderRowElements,
    callbacks: HeaderRowCallbacks,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let on_toggle_notes = callbacks.on_toggle_notes;
    let on_open_in_vault = callbacks.on_open_in_vault;
    let on_switch_window_mode = callbacks.on_switch_window_mode;
    let on_toggle_backlinks = callbacks.on_toggle_backlinks;
    h_flex()
        .id("reader-header")
        .debug_selector(|| "reader-header".into())
        .w_full()
        .when(cfg!(windows) && !props.embedded_in_workspace, |row| {
            // The toolkit's bar content does not shrink. Reserve its native
            // control areas so a long breadcrumb/status cannot push them offscreen.
            let controls = window.window_controls();
            let count = 1 + usize::from(controls.minimize) + usize::from(controls.maximize);
            let reserved = px(12.) + gpui_component::TITLE_BAR_HEIGHT * count as f32;
            row.w((window.viewport_size().width - reserved).max(px(0.)))
        })
        .min_w_0()
        .h(px(READER_HEADER_HEIGHT))
        .gap(px(2.))
        .pr(px(10.))
        .when(props.embedded_in_workspace, |row| row.pl(px(10.)))
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .child(
            header_controls()
                .when(props.show_notes_toggle, |controls| {
                    let on_toggle_notes = on_toggle_notes.clone();
                    controls.child(
                        preserve_reader_selection(
                            "reader-notes-preserve",
                            reader_icon_button(
                                "reader-notes",
                                IconName::PanelLeft,
                                props.notes_tooltip.clone(),
                                cx,
                            )
                            .debug_selector(|| "reader-notes".into())
                            .selected(props.notes_open)
                            .on_click(move |_, window, cx| on_toggle_notes(window, cx)),
                        )
                        .context_menu(notes_menu),
                    )
                })
                .child(elements.title_nav)
                .child(elements.toolbar_search),
        )
        .child(div().flex_1().min_w_0())
        .child(
            header_controls()
                .flex_shrink(1.)
                .min_w_0()
                .when(props.show_archive_badge, |controls| {
                    controls.child(
                        div()
                            .id("archive-badge")
                            .debug_selector(|| "archive-badge".into())
                            .flex_none()
                            .px_2()
                            .py_0p5()
                            .mr_1()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(brand::palette(cx).border_subtle)
                            .bg(cx.theme().secondary)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(props.archive_badge_label),
                    )
                })
                .when_some(props.quick_viewer_vault, |controls, (label, tooltip)| {
                    controls.child(
                        Button::new("open-in-vault")
                            .debug_selector(|| "open-in-vault".into())
                            .label(label)
                            .tooltip(tooltip)
                            .small()
                            .on_click(move |_, window, cx| on_open_in_vault(window, cx)),
                    )
                })
                .when(props.show_open_folder_as_vault, |controls| {
                    controls.child(
                        Button::new("open-folder-as-vault")
                            .debug_selector(|| "open-folder-as-vault".into())
                            .label("Open folder as vault")
                            .small()
                            .on_click(move |_, window, cx| on_switch_window_mode(window, cx)),
                    )
                })
                .child(elements.loading)
                .child(elements.everywhere)
                .child(elements.feedback)
                .child(elements.more_menu)
                .child(
                    preserve_reader_selection(
                        "reader-backlinks-preserve",
                        reader_icon_button(
                            "reader-backlinks",
                            IconName::PanelRight,
                            props.backlinks_tooltip,
                            cx,
                        )
                        .selected(props.backlinks_open)
                        .on_click(move |_, window, cx| on_toggle_backlinks(window, cx)),
                    )
                    .context_menu(move |menu, window, cx| {
                        panel_menu(props.right_panel, menu, window, cx)
                    }),
                ),
        )
        .into_any_element()
}
