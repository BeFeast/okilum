//! The «Recent in this window» switcher panel, extracted from
//! `reader_recent.rs` (epic #3241). The Reader owns the MRU and the rows' hover.
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::v_flex;

use crate::{brand, wrapped_label::wrapped_label};

/// One switcher row: the title and, when known, its location under it.
pub fn row(
    index: usize,
    selected: bool,
    title: String,
    location: Option<String>,
    cx: &App,
) -> Stateful<Div> {
    let palette = brand::palette(cx);
    v_flex()
        .id(("recent-switcher-row", index))
        .px_2()
        .py_1()
        .rounded(px(6.))
        .when(selected, |row| row.bg(palette.selected))
        .child(
            div()
                .text_sm()
                .whitespace_normal()
                .child(wrapped_label("recent-switcher-title", title)),
        )
        .when_some(location, |row, location| {
            row.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .whitespace_normal()
                    .child(wrapped_label("recent-switcher-location", location)),
            )
        })
}

/// The overlay holding the switcher `rows`, scrolled by `scroll`.
pub fn panel(
    scroll: &ScrollHandle,
    rows: impl IntoIterator<Item = impl IntoElement>,
    cx: &App,
) -> AnyElement {
    let palette = brand::palette(cx);
    div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(72.))
        .child(
            v_flex()
                .id("recent-switcher")
                .debug_selector(|| "recent-switcher".into())
                // No press may reach the note beneath (#4236); the wheel does.
                .block_mouse_except_scroll()
                .w(px(560.))
                .max_w_full()
                .max_h(px(360.))
                .p_2()
                .rounded(px(12.))
                .bg(palette.surface)
                .text_color(palette.text)
                .shadow_lg()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child("Recent in this window"),
                )
                .child(
                    v_flex()
                        .id("recent-switcher-list")
                        .max_h(px(280.))
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                        .children(rows),
                ),
        )
        .into_any_element()
}
