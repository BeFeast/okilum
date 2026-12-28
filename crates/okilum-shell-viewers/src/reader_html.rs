//! A vault HTML attachment's native text preview. Source uses the code viewer.
use crate::prelude::*;
use gpui::{list, ListAlignment, ListState};
use okilum_shell_kit::wrapped_label::wrapped_label;
use std::{io::Read as _, rc::Rc};

const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

// The parser supplies a heading level, list depth, and the literal text.
type ExtractText = fn(&str) -> (String, Vec<(Option<u8>, usize, String)>);

struct Line {
    heading_level: Option<u8>,
    list_depth: usize,
    text: SharedString,
}

pub fn eligible(rel: &str) -> bool {
    Path::new(rel)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
}

enum State {
    Loading,
    Content {
        title: SharedString,
        body: Rc<[Line]>,
        list: ListState,
    },
    Message(&'static str),
}

pub struct HtmlPreview(State);

impl HtmlPreview {
    pub fn new(path: PathBuf, extract_text: ExtractText, cx: &mut Context<Self>) -> Self {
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
                Ok((title, body)) => {
                    let rows = body.len().max(1) + usize::from(!title.is_empty());
                    State::Content {
                        title: title.into(),
                        body: body
                            .into_iter()
                            .map(|(heading_level, list_depth, text)| Line {
                                heading_level,
                                list_depth,
                                text: text.into(),
                            })
                            .collect(),
                        list: ListState::new(rows, ListAlignment::Top, px(300.)),
                    }
                }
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
        let font_size = reader_ui_state::font_size(cx);
        let content = match &self.0 {
            State::Loading => div().px_6().child("Opening file…").into_any_element(),
            State::Message(message) => div().px_6().child(*message).into_any_element(),
            State::Content {
                title,
                body,
                list: state,
            } => {
                let title = title.clone();
                let body = body.clone();
                let muted = cx.theme().muted_foreground;
                list(state.clone(), move |index, _, _| {
                    let row = div()
                        .w_full()
                        .px_6()
                        .whitespace_normal()
                        .when(index == 0, |row| row.pt_3());
                    let has_title = !title.is_empty();
                    let row = if index == 0 && has_title {
                        row.pb_3()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(wrapped_label("html-title", title.clone()))
                    } else if let Some(line) = body.get(index - usize::from(has_title)) {
                        row.child(
                            div()
                                .pl(px(16. * line.list_depth.min(8) as f32))
                                .pb(px(if line.list_depth == 0 { 8. } else { 4. }))
                                .when_some(line.heading_level, |line, level| {
                                    let scale = 1.0 + (7.0 - f32::from(level)) * 0.09;
                                    line.text_size(px(font_size * scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                })
                                .child(wrapped_label(("html-body", index), line.text.clone())),
                        )
                    } else {
                        row.text_color(muted).child("No body text")
                    };
                    row.into_any_element()
                })
                .size_full()
                .into_any_element()
            }
        };
        div()
            .mx_auto()
            .w_full()
            .max_w(px(reader_ui_state::note_column_width(cx)))
            .flex_1()
            .min_h_0()
            .text_size(px(font_size))
            .child(content)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{px, size, TestAppContext, TestDispatcher};

    #[test]
    fn hebrew_html_title_and_paragraph_take_all_the_rows_they_need() {
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("DejaVu Sans")),
        );
        cx.update(crate::test_init);
        for word in [
            "נמל קטן על החוף ומגדלור גבוה ",
            "A small harbor on the coast ",
        ] {
            let list = ListState::new(3, ListAlignment::Top, px(300.));
            let text = SharedString::from(word.repeat(7));
            let line = |text| Line {
                heading_level: None,
                list_depth: 0,
                text,
            };
            let preview = HtmlPreview(State::Content {
                title: text.clone(),
                body: vec![line(text), line("End".into())].into(),
                list: list.clone(),
            });
            let (_, visual) = cx.add_window_view(|_, _| preview);
            visual.simulate_resize(size(px(480.), px(800.)));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let height = |i| list.bounds_for_item(i).unwrap().size.height;
            // A single line has 8 px below it. Both long rows need at least three lines.
            let single = height(2) - px(8.);
            let (title, body) = (height(0), height(1));
            assert!(
                title >= single * 3. && body >= single * 3.,
                "{word}: {title:?}, {body:?}, single {single:?}"
            );
        }
        cx.quit();
    }
}
