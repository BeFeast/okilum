//! Right-panel layout for attachment/file previews (HAR overview, Contents
//! outline, and Linked-from backlinks) below the okilum app crate (epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{h_flex, v_flex, Icon, IconName, Sizable as _};
use okilum_shell_kit::{brand, reader_right_panel::contents_empty};

pub struct FileRightPanelProps {
    pub service: bool,
    pub has_har: bool,
    pub har_overview: Option<AnyElement>,
    pub contents: Option<AnyElement>,
    pub stale_tooltip: Option<String>,
    pub linked_from_title: String,
    pub backlinks: Option<AnyElement>,
}

pub fn render_file_panel(props: FileRightPanelProps, cx: &App) -> AnyElement {
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let section = |icon: &'static str, label: String| {
        h_flex()
            .flex_none()
            .gap_1p5()
            .px_4()
            .pt_3()
            .pb_1p5()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(faint)
            .child(Icon::default().path(icon).xsmall().text_color(faint))
            .child(label)
    };
    let separator = || {
        div()
            .flex_none()
            .h(px(1.))
            .mx_4()
            .my_1()
            .bg(p.border_subtle)
    };
    let has_contents = props.contents.is_some();
    let has_har = props.has_har;
    let service = props.service;
    v_flex()
        .w_full()
        .h_full()
        .flex_none()
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .when(has_har, |panel| {
            let empty = props.har_overview.is_none();
            panel
                .child(
                    section("icons/activity.svg", "Overview".into())
                        .debug_selector(|| "har-overview-heading".into()),
                )
                .children(props.har_overview)
                .when(empty, |panel| {
                    panel.child(
                        div()
                            .flex_none()
                            .px_4()
                            .py_1()
                            .text_color(p.text_muted)
                            .child(contents_empty(true)),
                    )
                })
        })
        .when(!has_har && (has_contents || service), |panel| {
            panel.child(
                section("icons/list.svg", "Contents".into())
                    .debug_selector(|| "file-contents-heading".into())
                    .when_some(props.stale_tooltip, |heading, tooltip| {
                        heading.child(
                            h_flex()
                                .id("file-contents-last-valid")
                                .debug_selector(|| "file-contents-last-valid".into())
                                .ml_auto()
                                .gap_1()
                                .font_weight(FontWeight::NORMAL)
                                .text_color(p.warning)
                                .child(Icon::new(IconName::TriangleAlert).xsmall())
                                .child("Last valid text")
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(tooltip.clone())
                                        .build(window, cx)
                                }),
                        )
                    }),
            )
        })
        .children(props.contents)
        .when(!has_har && service && !has_contents, |panel| {
            panel.child(
                div()
                    .flex_none()
                    .px_4()
                    .py_1()
                    .text_color(p.text_muted)
                    .child(contents_empty(true)),
            )
        })
        .when(!service, |panel| {
            panel
                .when(has_contents || has_har, |panel| panel.child(separator()))
                .child(
                    section("icons/link.svg", props.linked_from_title)
                        .debug_selector(|| "file-linked-from-heading".into()),
                )
                .children(props.backlinks)
        })
        .into_any_element()
}
