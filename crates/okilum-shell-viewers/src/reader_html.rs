//! A vault HTML attachment's native text preview. Source uses the code viewer.
use crate::prelude::*;
use std::io::Read as _;

const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

pub fn eligible(rel: &str) -> bool {
    Path::new(rel)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
}

enum State {
    Loading,
    Content {
        title: SharedString,
        body: SharedString,
    },
    Message(&'static str),
}

pub struct HtmlPreview(State);

impl HtmlPreview {
    pub fn new(
        path: PathBuf,
        extract_text: fn(&str) -> (String, String),
        cx: &mut Context<Self>,
    ) -> Self {
        let task = cx.background_executor().spawn(async move {
            let file = std::fs::File::open(path).map_err(|_| "This file couldn’t be read.")?;
            let mut bytes = Vec::new();
            file.take(MAX_PREVIEW_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| "This file couldn’t be read.")?;
            if bytes.len() as u64 > MAX_PREVIEW_BYTES {
                return Err("This file is too large for the text preview.");
            }
            let (source, _) = okilum_core::text_encoding::decode(&bytes)
                .map_err(|_| "This file’s encoding isn’t supported.")?;
            Ok(extract_text(&source))
        });
        cx.spawn(async move |this, cx| {
            let state = match task.await {
                Ok((title, body)) => State::Content {
                    title: title.into(),
                    body: body.into(),
                },
                Err(message) => State::Message(message),
            };
            let _ = this.update(cx, |this, cx| {
                this.0 = state;
                cx.notify();
            });
        })
        .detach();
        Self(State::Loading)
    }
}

pub fn with_source_toggle(
    html: &Entity<HtmlPreview>,
    visible_source: Option<&Entity<reader_code_file::CodePreview>>,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (label, content) = match visible_source {
        Some(code) => ("Show preview", code.clone().into_any_element()),
        None => ("Show source", html.clone().into_any_element()),
    };
    v_flex()
        .flex_1()
        .min_h_0()
        .child(
            h_flex().flex_none().px_3().py_1().child(
                Button::new("toggle-html-source")
                    .small()
                    .ghost()
                    .label(label)
                    .on_click(on_toggle),
            ),
        )
        .child(content)
}

impl Render for HtmlPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.0 {
            State::Loading => div().child("Opening file…").into_any_element(),
            State::Message(message) => div().child(*message).into_any_element(),
            State::Content { title, body } => v_flex()
                .gap_3()
                .when(!title.is_empty(), |pane| {
                    pane.child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.clone()),
                    )
                })
                .child(if body.is_empty() {
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("No body text")
                } else {
                    div().child(body.clone())
                })
                .into_any_element(),
        };
        div()
            .id("html-preview-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .mx_auto()
                    .w_full()
                    .max_w(px(reader_ui_state::note_column_width(cx)))
                    .px_6()
                    .py_3()
                    .text_size(px(reader_ui_state::font_size(cx)))
                    .whitespace_normal()
                    .child(content),
            )
    }
}
