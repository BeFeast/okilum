//! The inline completion list under the caret (#1921, #1638) below the okilum
//! app crate (epic #3241). The app crate keeps the open state and acceptance.
#![allow(clippy::type_complexity)]
use crate::inline_completion::{Open, RowIntent, MAX_ROWS};
use crate::prelude::*;
use gpui_base::ElementExt as _;
use gpui_component::input::projection::SourceStamp;
use okilum_shell_editor::reader_editor::inline_complete as providers;
use std::rc::Rc;

pub fn render_link_complete(
    open: &Open,
    source: SourceStamp,
    caret: Bounds<Pixels>,
    on_accept: Rc<dyn Fn(&RowIntent, &mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    let visible = providers::visible_rows(open.items.len(), open.selected, MAX_ROWS);
    let rows = open
        .items
        .iter()
        .enumerate()
        .skip(visible.start)
        .take(visible.len())
        .map(|(i, item)| {
            let selected = i == open.selected;
            let intent = RowIntent {
                query: open.query.clone(),
                source,
                path: item.path.clone(),
                target: item.target.clone(),
            };
            h_flex()
                .id(("link-complete-row", i))
                .debug_selector(move || format!("link-complete-{i}"))
                .h(px(28.))
                .px_2()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .when(selected, |row| row.bg(p.selected))
                .hover(move |row| row.bg(p.selected))
                .child(
                    Icon::new(IconName::FileText)
                        .small()
                        .text_color(p.text_muted),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(220.))
                        .text_ellipsis()
                        .child(item.title.clone()),
                )
                .when(!item.folder.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ellipsis()
                            .text_color(p.text_muted)
                            .child(item.folder.replace('/', " › ")),
                    )
                })
                .children(item.badge.as_ref().map(|kind| {
                    let tones = [p.info, p.success, p.warning, p.accent];
                    let tone = tones[kind.bytes().fold(0usize, |n, b| n.wrapping_add(b as usize))
                        % tones.len()];
                    div()
                        .px_1()
                        .rounded_sm()
                        .text_xs()
                        .bg(tone.opacity(0.10))
                        .text_color(tone)
                        .child(kind.clone())
                }))
                .on_mouse_down(MouseButton::Left, {
                    let on_accept = on_accept.clone();
                    move |_, window, cx| on_accept(&intent, window, cx)
                })
        });
    deferred(
        anchored()
            .position(point(caret.left(), caret.bottom() + px(4.)))
            .snap_to_window_with_margin(px(12.))
            .child(
                v_flex()
                    .id("link-complete")
                    .debug_selector(|| "link-complete".into())
                    .occlude()
                    .on_prepaint(gpui_base::GlobalState::record_native_overlay)
                    .w(px(360.))
                    .p_1()
                    .rounded_lg()
                    .shadow_lg()
                    .bg(p.surface)
                    .text_color(p.text)
                    .text_size(px(13.))
                    .children(rows),
            ),
    )
    .with_priority(1)
    .into_any_element()
}
