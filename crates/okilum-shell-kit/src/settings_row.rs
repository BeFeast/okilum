//! Shared layout for a setting label, help text and control.
use crate::prelude::*;
use std::cell::Cell;

/// Scrolls one Settings window to the element that carries its marker, once
/// per request and as soon as that element is laid out.
#[derive(Clone, Default)]
pub struct Reveal {
    pending: Rc<Cell<bool>>,
    scroll: ScrollHandle,
}

impl Reveal {
    pub fn new(scroll: ScrollHandle) -> Self {
        Self {
            pending: Rc::default(),
            scroll,
        }
    }

    pub fn request(&self) {
        self.pending.set(true);
    }

    /// Fills its `relative` parent, the element to show.
    pub fn marker(&self) -> impl IntoElement {
        let Self { pending, scroll } = self.clone();
        canvas(
            move |row, window, _| {
                if !pending.take() {
                    return;
                }
                let view = scroll.bounds();
                let margin = px(24.);
                let mut offset = scroll.offset();
                if row.top() < view.top() {
                    offset.y += view.top() - row.top() + margin;
                } else if row.bottom() > view.bottom() {
                    offset.y -= row.bottom() - view.bottom() + margin;
                } else {
                    return;
                }
                offset.y = offset.y.min(px(0.));
                scroll.set_offset(offset);
                window.request_animation_frame();
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

/// The row a Settings search result points at (#3107). Every Settings window
/// sets its own value before it draws its page, so windows do not mix.
#[derive(Clone, Default)]
pub struct FoundSetting {
    pub label: Option<&'static str>,
    pub reveal: Reveal,
}
impl Global for FoundSetting {}

pub fn setting_row(
    label: &'static str,
    help: impl Into<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let found = cx
        .try_global::<FoundSetting>()
        .filter(|found| found.label == Some(label))
        .map(|found| found.reveal.clone());
    h_flex()
        .relative()
        .w_full()
        .justify_between()
        .gap_4()
        .py_2()
        .when_some(found, |row, reveal| {
            row.debug_selector(move || format!("setting-found-{label}"))
                .rounded(px(6.))
                .bg(brand::palette(cx).selected)
                .child(reveal.marker())
        })
        .child(
            v_flex().flex_1().min_w_0().gap_1().child(label).child(
                // Help wraps: a cut-off sentence can hide the part that
                // matters, such as the quiet hours (#957).
                div()
                    .debug_selector(move || format!("setting-help-{label}"))
                    .text_sm()
                    .text_color(brand::palette(cx).text_muted)
                    .child(help.into()),
            ),
        )
        .child(div().flex_none().child(control))
}
