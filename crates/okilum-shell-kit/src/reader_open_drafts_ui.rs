//! Open / Drafts sidebar section UI below the app crate (epic #3241).
use crate::prelude::*;
use crate::reader_chrome::reader_icon_button;
use gpui_component::IconName;

pub type DraftHoverWrapper = Box<dyn FnOnce(Stateful<Div>) -> AnyElement>;
pub type DraftWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type DraftAppAction = Rc<dyn Fn(&mut App)>;

pub struct OpenDraftRowView {
    pub key: SharedString,
    pub label: String,
    pub suffix: Option<String>,
    pub dirty: bool,
    pub age: String,
    pub wrap_hover: DraftHoverWrapper,
    pub on_open: DraftWindowAction,
    pub on_close: DraftWindowAction,
}

pub fn render_open_drafts(
    collapsed: bool,
    rows: Vec<OpenDraftRowView>,
    on_toggle_collapse: DraftAppAction,
    cx: &App,
) -> Option<AnyElement> {
    if rows.is_empty() {
        return None;
    }
    let muted = cx.theme().muted_foreground;
    let accent = cx.theme().accent;
    let primary = cx.theme().primary;
    let border = cx.theme().border;
    Some(
        v_flex()
            .flex_shrink_0()
            .border_b_1()
            .border_color(border)
            .child(
                Button::new("open-drafts-collapse")
                    .small()
                    .ghost()
                    .w_full()
                    .icon(if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .label("Open / Drafts")
                    .on_click(move |_, _, cx| on_toggle_collapse(cx)),
            )
            .when(!collapsed, |section| {
                section.child(
                    v_flex()
                        .id("open-drafts-rows")
                        .max_h(px(192.))
                        .overflow_y_scroll()
                        .children(rows.into_iter().map(|row| {
                            let on_open = row.on_open;
                            let on_close = row.on_close;
                            let item_el = div()
                                .id("open")
                                .flex_1()
                                .min_w_0()
                                .h(px(24.))
                                .flex()
                                .items_center()
                                .gap_1()
                                .pl_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(move |style| style.bg(accent))
                                .on_click(move |_, window, cx| on_open(window, cx))
                                .child(div().w(px(8.)).flex_shrink_0().when(row.dirty, |marker| {
                                    marker.child(div().size(px(5.)).rounded_full().bg(primary))
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .truncate()
                                        .child(row.label),
                                )
                                .children(
                                    row.suffix.map(|suffix| {
                                        div().flex_shrink_0().text_sm().child(suffix)
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(row.age),
                                );
                            h_flex()
                                .id(row.key)
                                .w_full()
                                .px_1()
                                .child((row.wrap_hover)(item_el))
                                .child(
                                    reader_icon_button("close", IconName::Close, "Close", cx)
                                        .on_click(move |_, window, cx| on_close(window, cx)),
                                )
                        })),
                )
            })
            .into_any_element(),
    )
}
