//! Non-edit file preview column layouts below the okilum app crate (#3238, epic #3241).
#![allow(clippy::type_complexity)]
use crate::reader_code_file::KEY_CONTEXT;
use crate::{PdfZoomFit, PdfZoomIn, PdfZoomOut};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{v_flex, ActiveTheme as _, Icon, IconName};
use std::rc::Rc;

pub type PdfZoomHandler = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct PdfZoomHandlers {
    pub zoom_in: PdfZoomHandler,
    pub zoom_out: PdfZoomHandler,
    pub zoom_fit: PdfZoomHandler,
}

pub struct FilePreviewProps {
    pub header: AnyElement,
    pub virtual_log: Option<AnyElement>,
    pub audio: Option<AnyElement>,
    pub unavailable: Option<SharedString>,
    pub har: Option<AnyElement>,
    pub archive: Option<AnyElement>,
    pub url: Option<AnyElement>,
    pub canvas: Option<AnyElement>,
    pub text: Option<AnyElement>,
    pub code: Option<AnyElement>,
    pub video: Option<AnyElement>,
    pub drawing_scroll: Option<AnyElement>,
    pub pdf: Option<(AnyElement, PdfZoomHandlers)>,
    #[cfg(any(target_os = "macos", all(test, unix)))]
    pub thumbnail_scroll: Option<(AnyElement, SharedString)>,
    pub fallback: Option<FilePreviewFallback>,
}

pub struct FilePreviewFallback {
    pub image: bool,
    pub details: SharedString,
    pub extension_label: SharedString,
    pub image_content: Option<AnyElement>,
}

pub fn file_edit_column(code: bool, header: AnyElement, source: AnyElement) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .when(code, |view| view.key_context(KEY_CONTEXT))
        .child(header)
        .child(source)
        .into_any_element()
}

pub fn render_file_preview(props: FilePreviewProps, focus: &FocusHandle, cx: &App) -> AnyElement {
    let FilePreviewProps {
        header,
        virtual_log,
        audio,
        unavailable,
        har,
        archive,
        url,
        canvas,
        text,
        code,
        video,
        drawing_scroll,
        pdf,
        #[cfg(any(target_os = "macos", all(test, unix)))]
        thumbnail_scroll,
        fallback,
    } = props;
    if let Some(log) = virtual_log {
        return v_flex()
            .size_full()
            .min_h_0()
            .child(header)
            .child(div().flex_1().min_h_0().child(log))
            .into_any_element();
    }
    if let Some(audio) = audio {
        return v_flex()
            .id("reader-audio-preview")
            .size_full()
            .child(header)
            .child(div().p_6().child(audio))
            .into_any_element();
    }
    if let Some(message) = unavailable {
        return v_flex()
            .id("reader-file-unavailable")
            .debug_selector(|| "reader-file-unavailable".into())
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .child(header)
            .child(
                div()
                    .px_6()
                    .py_4()
                    .text_color(cx.theme().muted_foreground)
                    .child(message),
            )
            .into_any_element();
    }
    if let Some(har) = har {
        return v_flex()
            .id("reader-har-preview")
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .min_h_0()
            .child(header)
            .child(har)
            .into_any_element();
    }
    if let Some(archive) = archive {
        return v_flex()
            .id("reader-archive-preview")
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .min_h_0()
            .child(header)
            .child(archive)
            .into_any_element();
    }
    if let Some(url) = url {
        return v_flex()
            .id("reader-url-preview")
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .min_h_0()
            .child(header)
            .child(url)
            .into_any_element();
    }
    if let Some(canvas) = canvas {
        return v_flex()
            .size_full()
            .min_h_0()
            .child(header)
            .child(div().flex_1().min_h_0().child(canvas))
            .into_any_element();
    }
    if let Some(text) = text {
        return v_flex()
            .id("reader-file-preview")
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .child(header)
            .child(text)
            .into_any_element();
    }
    if let Some(code) = code {
        return v_flex()
            .id("reader-file-preview")
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .child(header)
            .child(code)
            .into_any_element();
    }
    if let Some(video) = video {
        return v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().px_6().pt_4().child(video))
            .into_any_element();
    }
    if let Some(drawing) = drawing_scroll {
        return v_flex()
            .id("reader-drawing-preview")
            .size_full()
            .min_h_0()
            .key_context("ReaderFile")
            .track_focus(focus)
            .child(header)
            .child(
                div()
                    .id("reader-drawing-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(drawing),
            )
            .into_any_element();
    }
    if let Some((pdf, handlers)) = pdf {
        let PdfZoomHandlers {
            zoom_in,
            zoom_out,
            zoom_fit,
        } = handlers;
        return v_flex()
            .id("reader-pdf-preview")
            .key_context("ReaderFile ReaderPdf")
            .track_focus(focus)
            .on_action(move |_: &PdfZoomIn, window, cx| zoom_in(window, cx))
            .on_action(move |_: &PdfZoomOut, window, cx| zoom_out(window, cx))
            .on_action(move |_: &PdfZoomFit, window, cx| zoom_fit(window, cx))
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().w_full().child(pdf))
            .into_any_element();
    }
    #[cfg(any(target_os = "macos", all(test, unix)))]
    if let Some((thumbnail, details)) = thumbnail_scroll {
        return v_flex()
            .id("reader-file-preview")
            .key_context("ReaderFile")
            .track_focus(focus)
            .size_full()
            .min_h_0()
            .child(header)
            .child(
                div()
                    .id("reader-thumbnail-scroll")
                    .flex_1()
                    .min_h_0()
                    .pt_3()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .flex_none()
                            .px_6()
                            .pb_6()
                            .gap_3()
                            .child(thumbnail)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(details),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Quick Look preview · Space to open"),
                            ),
                    ),
            )
            .into_any_element();
    }
    let Some(fallback) = fallback else {
        return div().into_any_element();
    };
    let mut view = v_flex()
        .debug_selector(|| "reader-file-content".into())
        .flex_none()
        .px_6()
        .pb_6()
        .gap_3()
        .when(!fallback.image, |view| {
            view.child(
                v_flex()
                    .gap_1()
                    .child(Icon::new(IconName::File).size(px(48.)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(fallback.extension_label.clone()),
                    ),
            )
        })
        .child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(fallback.details.clone()),
        );
    if fallback.image {
        view = view.children(fallback.image_content);
    }
    v_flex()
        .id("reader-file-preview")
        .key_context("ReaderFile")
        .track_focus(focus)
        .size_full()
        .min_h_0()
        .child(header)
        .child(
            div()
                .id("reader-file-scroll")
                .flex_1()
                .min_h_0()
                .pt_3()
                .overflow_y_scroll()
                .child(view),
        )
        .into_any_element()
}
