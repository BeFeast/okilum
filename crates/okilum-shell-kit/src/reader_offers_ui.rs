//! Contextual sidebar and banner offers below the app crate (epic #3241).
use crate::prelude::*;
use crate::wrapped_label::wrapped_label;

pub type OfferWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type OfferAppAction = Rc<dyn Fn(&mut App)>;

pub struct ContextualOfferProps {
    pub id: &'static str,
    pub label_id: &'static str,
    pub enable_id: &'static str,
    pub dismiss_id: &'static str,
    pub question: &'static str,
    pub action: &'static str,
    pub hint: &'static str,
    pub on_enable: OfferWindowAction,
    pub on_dismiss: OfferAppAction,
}

pub fn render_contextual_offer(props: ContextualOfferProps, cx: &App) -> AnyElement {
    let ContextualOfferProps {
        id,
        label_id,
        enable_id,
        dismiss_id,
        question,
        action,
        hint,
        on_enable,
        on_dismiss,
    } = props;
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .w_full()
        .h(px(32.))
        .px_2()
        .gap_1()
        .items_center()
        .bg(cx.theme().sidebar)
        .child(
            div()
                .id(label_id)
                .flex_1()
                .min_w_0()
                .text_size(px(11.))
                .truncate()
                .child(question)
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(hint).build(window, cx)
                }),
        )
        .child(
            Button::new(enable_id)
                .debug_selector(move || enable_id.into())
                .ghost()
                .small()
                .label(action)
                .on_click(move |_, window, cx| on_enable(window, cx)),
        )
        .child(
            Button::new(dismiss_id)
                .debug_selector(move || dismiss_id.into())
                .ghost()
                .small()
                .label("Not now")
                .on_click(move |_, _, cx| on_dismiss(cx)),
        )
        .into_any_element()
}

pub fn render_rules_offer(
    label: String,
    action: Option<(&'static str, &'static str)>,
    disabled: bool,
    on_send: OfferWindowAction,
) -> AnyElement {
    h_flex()
        .id("rules-refresh-offer")
        .debug_selector(|| "rules-refresh-offer".into())
        .w_full()
        .px_2()
        .gap_1()
        .items_center()
        .child(
            div()
                .id("rules-refresh-label")
                .debug_selector(|| "rules-refresh-label".into())
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .whitespace_normal()
                .child(wrapped_label("rules-text", label)),
        )
        .when_some(action, |view, (label, id)| {
            view.child(
                Button::new(id)
                    .debug_selector(move || id.into())
                    .ghost()
                    .small()
                    .label(label)
                    .disabled(disabled)
                    .on_click(move |_, window, cx| on_send(window, cx)),
            )
        })
        .into_any_element()
}

pub fn render_logs_link_offer(
    on_enable: OfferWindowAction,
    on_dismiss: OfferAppAction,
    cx: &App,
) -> AnyElement {
    h_flex()
        .id("logs-link-offer")
        .debug_selector(|| "logs-link-offer".into())
        .w_full()
        .flex_none()
        .px_4()
        .py_2()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(brand::palette(cx).border_subtle)
        .bg(cx.theme().secondary)
        .text_sm()
        .text_color(cx.theme().foreground)
        .child(
            div()
                .id("logs-link-offer-label")
                .debug_selector(|| "logs-link-offer-label".into())
                .flex_1()
                .min_w_0()
                .child("Logs is off. Turn on Logs to open this link."),
        )
        .child(
            Button::new("logs-link-offer-enable")
                .debug_selector(|| "logs-link-offer-enable".into())
                .primary()
                .small()
                .label("Turn on Logs")
                .on_click(move |_, window, cx| on_enable(window, cx)),
        )
        .child(
            Button::new("logs-link-offer-dismiss")
                .debug_selector(|| "logs-link-offer-dismiss".into())
                .ghost()
                .small()
                .label("Not now")
                .on_click(move |_, _, cx| on_dismiss(cx)),
        )
        .into_any_element()
}
