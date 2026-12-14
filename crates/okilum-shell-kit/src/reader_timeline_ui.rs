//! Note history timeline sidebar and preview overlay UI extracted from `reader_timeline.rs` (epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::{
    h_flex, v_flex, ActiveTheme as _, Disableable as _, ElementExt as _, Icon, IconName,
    Selectable as _,
};
use std::rc::Rc;

use crate::{brand, reader_chrome::reader_icon_button};

pub type WindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type SelectVersionFn = Rc<dyn Fn(usize, &mut Window, &mut App)>;

pub struct TimelineRowItem {
    pub age: String,
    pub details: String,
    pub protected: bool,
    pub selected: bool,
}

pub fn render_timeline_sidebar(
    loading: bool,
    has_selection: bool,
    message: Option<String>,
    rows: Vec<TimelineRowItem>,
    on_close: WindowAction,
    on_select: SelectVersionFn,
    cx: &App,
) -> AnyElement {
    let faint = brand::reader_palette(cx).text_faint;
    let empty = rows.is_empty();
    v_flex()
        .id("note-history-timeline")
        .key_context("ReaderHistory")
        .h_full()
        .min_h_0()
        .gap_2()
        .p_3()
        .child(
            reader_icon_button("history-close", IconName::ArrowLeft, "On this page", cx)
                .on_click(move |_, window, cx| on_close(window, cx)),
        )
        .when(loading && !has_selection, |d| d.child("Loading history…"))
        .when(!loading && empty, |d| {
            d.child(div().text_sm().text_color(faint).child("—"))
        })
        .when_some(message, |d, m| d.child(div().text_sm().child(m)))
        .child(
            v_flex()
                .id("history-version-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_1()
                .children(rows.into_iter().enumerate().map(|(index, row)| {
                    let details = row.details;
                    let on_select = on_select.clone();
                    h_flex()
                        .id(("history-version", index))
                        .debug_selector(move || format!("history-version-{index}"))
                        .min_w_0()
                        .min_h(px(36.))
                        .gap_2()
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .rounded_md()
                        .bg(if row.selected {
                            cx.theme().accent
                        } else {
                            cx.theme().background
                        })
                        .hover(|d| d.bg(cx.theme().accent))
                        .tooltip(move |w, cx| {
                            gpui_component::tooltip::Tooltip::new(details.clone()).build(w, cx)
                        })
                        .on_click(move |_, window, cx| on_select(index, window, cx))
                        .child(div().flex_1().min_w_0().text_sm().child(row.age))
                        .when(row.protected, |d| {
                            d.child(Icon::new(IconName::Star).size(px(12.)).text_color(faint))
                        })
                })),
        )
        .into_any_element()
}

pub struct TimelineOverlayProps {
    pub title_age: String,
    pub loading: bool,
    pub changes: bool,
    pub source_mode: bool,
    pub link_move: bool,
    pub has_raw: bool,
    pub can_show_changes: bool,
}

pub struct TimelineOverlayCallbacks {
    pub on_restore: WindowAction,
    pub on_changes: WindowAction,
    pub on_toggle_source: WindowAction,
    pub on_back: WindowAction,
    pub on_save_copy: WindowAction,
    pub on_recover_move: WindowAction,
}

pub fn render_timeline_preview_shell(
    body: Option<AnyElement>,
    props: TimelineOverlayProps,
    callbacks: TimelineOverlayCallbacks,
    cx: &App,
) -> AnyElement {
    let on_restore = callbacks.on_restore;
    let on_changes = callbacks.on_changes;
    let on_toggle_source = callbacks.on_toggle_source;
    let on_back = callbacks.on_back;
    let on_save_copy = callbacks.on_save_copy;
    let on_recover_move = callbacks.on_recover_move;

    v_flex()
        .id("history-preview")
        .relative()
        .debug_selector(|| "history-preview".into())
        .key_context("ReaderHistory")
        .size_full()
        .min_w_0()
        .min_h_0()
        .when(props.loading, |d| d.child("Loading version…"))
        .when_some(body, |d, body| d.child(body))
        .child(
            v_flex()
                .id("history-actions-overlay")
                .occlude()
                .on_prepaint(gpui_base::GlobalState::record_native_overlay)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .absolute()
                .bottom_3()
                .left_3()
                .max_w(px(440.))
                .rounded_lg()
                .shadow_md()
                .bg(cx.theme().background)
                .gap_1()
                .px_4()
                .py_2()
                .child(div().min_w_0().text_sm().truncate().child(props.title_age))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            reader_icon_button(
                                "history-restore",
                                IconName::Undo2,
                                "Restore this version",
                                cx,
                            )
                            .debug_selector(|| "history-restore".into())
                            .disabled(props.loading || props.link_move)
                            .on_click(move |_, w, cx| on_restore(w, cx)),
                        )
                        .child(
                            reader_icon_button(
                                "history-changes",
                                IconName::Replace,
                                if props.changes {
                                    "Hide changes"
                                } else {
                                    "Show changes"
                                },
                                cx,
                            )
                            .selected(props.changes)
                            .disabled(props.loading || !props.can_show_changes)
                            .on_click(move |_, w, cx| on_changes(w, cx)),
                        )
                        .child(
                            reader_icon_button(
                                "history-source",
                                if props.source_mode {
                                    IconName::Eye
                                } else {
                                    IconName::FileText
                                },
                                if props.source_mode {
                                    "Preview"
                                } else {
                                    "Source"
                                },
                                cx,
                            )
                            .selected(props.source_mode)
                            .on_click(move |_, w, cx| on_toggle_source(w, cx)),
                        )
                        .child(
                            reader_icon_button(
                                "history-back",
                                IconName::ArrowLeft,
                                "Back to current (Esc)",
                                cx,
                            )
                            .on_click(move |_, w, cx| on_back(w, cx)),
                        )
                        .child(
                            reader_icon_button(
                                "history-save-copy",
                                IconName::Copy,
                                "Save as recovered note…",
                                cx,
                            )
                            .on_click(move |_, w, cx| on_save_copy(w, cx)),
                        )
                        .when(props.has_raw, |d| {
                            d.child(div().text_sm().child(
                                "Preview replaces unreadable characters; Restore and Save copy preserve exact bytes.",
                            ))
                        })
                        .when(props.link_move, |d| {
                            let on_recover_move = on_recover_move.clone();
                            d.child(
                                reader_icon_button(
                                    "history-recover-move",
                                    IconName::Network,
                                    "Recover whole link move…",
                                    cx,
                                )
                                .on_click(move |_, w, cx| on_recover_move(w, cx)),
                            )
                        }),
                ),
        )
        .into_any_element()
}
