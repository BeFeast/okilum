use super::*;
use okilum_core::ai_news::Outcome;

pub(super) type State = feed::State<Outcome>;

pub(super) fn render<H: Host>(host: &H, state: &State, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let status = |message: String| feed::status(message, &palette);
    let news = match state.outcome.as_ref() {
        None => return status("AI-новости · загрузка…".into()),
        Some(Outcome::Missing) => {
            return status("AI-новости · файл ai-news.json отсутствует".into())
        }
        Some(Outcome::Invalid(error)) => {
            return status(format!(
                "AI-новости · не удалось прочитать ai-news.json ({error})"
            ))
        }
        Some(Outcome::Unsupported(version)) => {
            return status(format!(
                "AI-новости · версия {version} ai-news.json не поддерживается"
            ))
        }
        Some(Outcome::Ready(news)) => news,
    };
    let Some(issue) = &news.issue else {
        return status("AI-новости · выпуска ещё нет".into());
    };
    let mut metadata = format!("{} · материалов {}", issue.date, issue.counts.items);
    if !issue.finalized {
        metadata.push_str(" · выпуск пополняется");
    }
    let path = issue.path.clone();
    if news.highlights.is_empty() {
        let row = status(format!("AI-новости · {metadata} · главных новостей нет →"))
            .id("ai-news-empty")
            .cursor_pointer()
            .hover(|row| row.text_color(palette.link))
            .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                open_note(host, &path, window, cx);
            }));
        return div().child(host.dashboard_note_preview(row, &issue.path, "AI-новости".into()));
    }
    let primary = card("AI-новости", metadata, cx)
        .id("ai-news-issue")
        .cursor_pointer()
        .hover(|card| card.border_color(palette.link))
        .children(news.highlights.iter().map(|highlight| {
            div()
                .min_w_0()
                .text_sm()
                .text_ellipsis()
                .child(highlight.title.clone())
        }))
        .child(
            div()
                .mt_1()
                .text_sm()
                .text_color(palette.link)
                .child("Открыть выпуск →"),
        )
        .on_click(cx.listener(move |host: &mut H, _, window, cx| {
            open_note(host, &path, window, cx);
        }));
    v_flex()
        .min_w_0()
        .gap_1()
        .child(host.dashboard_note_preview(primary, &issue.path, "AI-новости".into()))
        .child(
            h_flex()
                .flex_wrap()
                .gap_3()
                .px_3()
                .children(news.weekly.iter().map(|weekly| {
                    secondary(
                        host,
                        "ai-news-weekly".into(),
                        format!("Неделя {}", weekly.period),
                        &weekly.path,
                        cx,
                    )
                }))
                .children(news.previous.iter().enumerate().map(|(index, previous)| {
                    secondary(
                        host,
                        format!("ai-news-previous-{index}"),
                        previous.date.clone(),
                        &previous.path,
                        cx,
                    )
                })),
        )
}

fn secondary<H: Host>(
    host: &H,
    id: String,
    label: String,
    path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let open_path = path.to_owned();
    let row = div()
        .id(SharedString::from(id))
        .text_xs()
        .text_color(palette.text_muted)
        .cursor_pointer()
        .hover(|row| row.text_color(palette.link))
        .child(label.clone())
        .on_click(cx.listener(move |host: &mut H, _, window, cx| {
            open_note(host, &open_path, window, cx);
        }));
    host.dashboard_note_preview(row, path, label)
}

fn open_note<H: Host>(host: &mut H, path: &str, window: &mut Window, cx: &mut Context<H>) {
    feed::open_note(
        host,
        path,
        "Заметка выпуска недоступна. Повторите после Sync.",
        window,
        cx,
    );
}
