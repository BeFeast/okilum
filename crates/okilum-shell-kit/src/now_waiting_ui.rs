//! «Waiting for me» section UI in Now (#2346, epic #3241).
use crate::prelude::*;
use okilum_t3::projects::waiting::Source;

pub struct WaitingRow {
    pub selector: &'static str,
    pub id: String,
    pub title: String,
    pub secondary: String,
    pub tooltip: String,
    pub warning: bool,
    pub open: Option<(Source, Option<String>)>,
}

pub type OpenWaitingFn = Rc<dyn Fn(Source, Option<String>, &mut Window, &mut App)>;

pub fn render_waiting_row(row: WaitingRow, on_open: OpenWaitingFn, cx: &App) -> AnyElement {
    let WaitingRow {
        selector,
        id,
        title,
        secondary,
        tooltip,
        warning,
        open,
    } = row;
    let tokens = brand::palette(cx);
    let hover = brand::reader_palette(cx).hover;
    v_flex()
        .id(SharedString::from(id))
        .debug_selector(move || selector.into())
        .w_full()
        .min_w_0()
        .px_3()
        .py_1()
        .rounded(px(3.))
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .child(
                    div()
                        .size(px(6.))
                        .flex_none()
                        .rounded_full()
                        .bg(if warning {
                            tokens.warning
                        } else {
                            tokens.accent
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(title),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .text_size(px(10.))
                .text_color(if warning {
                    tokens.warning
                } else {
                    tokens.text_muted
                })
                .child(secondary),
        )
        .when_some(open, |row, (source, request)| {
            row.cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| on_open(source.clone(), request.clone(), window, cx))
        })
        .into_any_element()
}

pub fn render_waiting_section(
    heading: AnyElement,
    collapsed: bool,
    status: String,
    rows: Vec<WaitingRow>,
    on_open: OpenWaitingFn,
    cx: &App,
) -> AnyElement {
    let tokens = brand::palette(cx);
    let mut body = v_flex().w_full().min_w_0().pb_1().child(
        div()
            .debug_selector(|| "now-waiting-status".into())
            .px_3()
            .pb_1()
            .text_size(px(10.))
            .text_color(tokens.text_muted)
            .child(status),
    );
    for row in rows {
        body = body.child(render_waiting_row(row, on_open.clone(), cx));
    }
    v_flex()
        .w_full()
        .min_w_0()
        .flex_none()
        .child(heading)
        .when(!collapsed, |section| {
            section.child(
                div()
                    .id("now-waiting-scroll")
                    .min_h_0()
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .child(body),
            )
        })
        .into_any_element()
}
