//! Drawing helpers for Now feed items and warnings.
use crate::brand;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, ClickEvent, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    tooltip::Tooltip,
    v_flex, Sizable as _,
};
use okilum_core::now_feed::PresentedItem;

pub fn item(
    item: &PresentedItem,
    selector: &'static str,
    selected: bool,
    control: Option<AnyElement>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let tokens = brand::palette(cx);
    let palette = brand::reader_palette(cx);
    let tooltip = item.tooltip.clone();
    let row = v_flex()
        .id(SharedString::from(format!("now-feed-item-{}", item.id)))
        .debug_selector(move || selector.into())
        .w_full()
        .min_w_0()
        .px_3()
        .py_1()
        .rounded(px(3.))
        .cursor_pointer()
        .when(selected, |row| row.bg(tokens.selected))
        .when(!selected, |row| {
            row.hover(move |style| style.bg(palette.hover))
        })
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(on_click)
        .child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .child(item.title.clone()),
        )
        .when(!item.secondary.is_empty(), |row| {
            let secondary = item.secondary.clone();
            row.child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(10.))
                    .text_color(tokens.text_muted)
                    .child(secondary),
            )
        });
    let control_id = SharedString::from(format!("now-feed-control-{}", item.id));
    v_flex()
        .child(row)
        .children(control.map(|form| div().id(control_id).px_3().pb_1().child(form)))
        .into_any_element()
}

pub fn sidebar_link(
    id: &'static str,
    label: &'static str,
    count: usize,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = if count == 0 {
        SharedString::from(label)
    } else {
        format!("{label}  {count}").into()
    };
    Button::new(id)
        .ghost()
        .small()
        .h(px(crate::reader_sidebar::tree_chrome::TREE_ROW_HEIGHT))
        .px_3()
        .accessibility_label(label.clone())
        // Button centers its inner content independently of the outer alignment.
        .child(div().w_full().line_height(gpui::relative(1.)).child(label))
        .on_click(on_click)
        .into_any_element()
}

pub fn tree_footer(
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let tokens = brand::palette(cx);
    let shortcut = if cfg!(target_os = "macos") {
        "⌘⇧\\"
    } else {
        "Ctrl+Shift+\\"
    };
    h_flex()
        .id("now-tree-footer")
        .w_full()
        .flex_none()
        .h(px(30.))
        .px_3()
        .gap_1()
        .border_t_1()
        .border_color(tokens.border_subtle)
        .cursor_pointer()
        .text_size(px(10.))
        .text_color(tokens.text_muted)
        .debug_selector(|| "now-tree-footer".into())
        .child(label.into())
        .child(div().flex_1())
        .child(shortcut)
        .on_click(on_click)
        .into_any_element()
}

pub fn warning(selector: &'static str, line: String, tooltip: String, cx: &App) -> AnyElement {
    h_flex()
        .id(SharedString::from(selector))
        .debug_selector(move || selector.into())
        .w_full()
        .px_3()
        .py_1()
        .text_size(px(11.))
        .text_color(brand::palette(cx).warning)
        .overflow_hidden()
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .child(line),
        )
        .into_any_element()
}
