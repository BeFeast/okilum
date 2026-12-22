//! Shared layout for a setting label, help text and control.
use crate::prelude::*;
use std::cell::Cell;

/// The row a Settings search result points at (#3107). The row paints itself
/// highlighted and reports where it is, so Settings can scroll to it.
#[derive(Default)]
pub struct FoundSetting {
    pub label: Option<&'static str>,
    pub bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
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
        .map(|found| found.bounds.clone());
    h_flex()
        .relative()
        .w_full()
        .justify_between()
        .gap_4()
        .py_2()
        .when_some(found, |row, found| {
            row.rounded(px(6.)).bg(brand::palette(cx).selected).child(
                canvas(move |bounds, _, _| found.set(Some(bounds)), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            )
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
