//! A Quick Open file or content-search result row (epic #3241). The app crate
//! keeps the palette state, the open action and the hover preview.
use crate::quick_open::{label_matches, visible_context, visible_snippet};
use crate::{brand, search_label};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use okilum_core::search_snippet::PlainSnippet;

pub struct FileResult<'a> {
    /// Its index in the search rows.
    pub row: usize,
    pub selected: bool,
    pub title: String,
    pub location: String,
    /// The snippet, only when it has something to show.
    pub snippet: Option<&'a PlainSnippet>,
    pub full_text: bool,
    pub query: &'a str,
    pub selected_bg: Hsla,
    pub muted: Hsla,
    pub mark: Hsla,
}

pub fn file_result(
    result: FileResult<'_>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let FileResult {
        row,
        selected,
        title,
        location,
        snippet,
        full_text,
        query,
        selected_bg,
        muted,
        mark,
    } = result;
    let label = |value: String| {
        let ranges = if full_text {
            label_matches(&value, query)
        } else {
            vec![]
        };
        search_label::SearchLabel::new(value, ranges, mark)
    };
    v_flex()
        .id(("quick-open-result", row))
        .debug_selector(move || format!("quick-open-result-{row}"))
        .cursor_pointer()
        .hover(|row| row.bg(selected_bg))
        .on_click(on_click)
        .w_full()
        .flex_none()
        .px_3()
        .py_1()
        .when(selected, |row| row.bg(selected_bg))
        .child(
            div()
                .text_sm()
                .line_height(px(20.))
                .flex_none()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label(title)),
        )
        .when(!location.is_empty(), |row| {
            row.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .flex_none()
                    .text_color(muted)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label(location)),
            )
        })
        .when_some(snippet, |row_el, snippet| {
            let snippet = visible_snippet(snippet);
            let mut row_el = row_el.when(!snippet.text.is_empty(), |row_el| {
                row_el.child(
                    div()
                        .id(("quick-open-snippet", row))
                        .debug_selector(move || format!("quick-open-snippet-{row}"))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .flex_none()
                        .text_color(muted)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(search_label::SearchLabel::new(
                            snippet.text.clone(),
                            snippet.highlights.clone(),
                            mark,
                        )),
                )
            });
            for reason in [
                snippet.property_match.as_ref(),
                snippet.hidden_match.as_ref(),
                snippet.name_match.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                let reason = visible_context(reason);
                row_el = row_el.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .flex_none()
                        .text_color(muted)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(search_label::SearchLabel::new(
                            reason.text.clone(),
                            reason.highlights.clone(),
                            mark,
                        )),
                );
            }
            row_el
        })
}

pub struct Panel<'a> {
    /// The header text with the shortcut for this palette mode.
    pub hint: SharedString,
    /// The agent files chip (names mode only).
    pub chip: Option<AnyElement>,
    pub input: &'a Entity<InputState>,
    /// Why T3 projects are missing, already worded for the line under the input.
    pub t3_error: Option<String>,
    pub children: Vec<AnyElement>,
    pub scroll: &'a ScrollHandle,
    pub footer: String,
    pub muted: Hsla,
}

/// The Quick Open overlay. `actions` adds the palette key actions to its root.
pub fn panel(
    panel: Panel<'_>,
    actions: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    cx: &App,
) -> AnyElement {
    let Panel {
        hint,
        chip,
        input,
        t3_error,
        children,
        scroll,
        footer,
        muted,
    } = panel;
    let palette = brand::palette(cx);
    let list = v_flex()
        .id("quick-open-results")
        .debug_selector(|| "quick-open-results".to_string())
        .w_full()
        .overflow_y_scroll()
        .children(children)
        .track_scroll(scroll)
        .h(px(if t3_error.is_some() { 330. } else { 352. }));
    div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .pt(px(56.))
        .child(
            actions(
                v_flex()
                    .id("quick-open")
                    .debug_selector(|| "quick-open".to_string())
                    .key_context("QuickOpen")
                    .occlude()
                    .w(px(640.))
                    .max_w_full()
                    .h(px(456.))
                    .rounded(px(12.))
                    .bg(palette.surface)
                    .text_color(palette.text)
                    .border_1()
                    .border_color(palette.border)
                    .shadow_lg(),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().min_w_0().child(hint))
                    .children(chip),
            )
            .child(div().px_3().child(Input::new(input).cleanable(true)))
            .when_some(t3_error, |panel, text| {
                panel.child(
                    div()
                        .px_3()
                        .pt_1()
                        .text_xs()
                        .truncate()
                        .text_color(muted)
                        .child(text),
                )
            })
            .child(list)
            .child(
                div()
                    .px_3()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(footer),
            ),
        )
        .into_any_element()
}
