use super::*;
use okilum_core::ai_news::{self, Outcome};

#[derive(Default)]
pub(super) struct State {
    root: Option<PathBuf>,
    outcome: Option<Outcome>,
    load: Option<Task<()>>,
}

impl State {
    pub(super) fn sync<H: Host>(
        &mut self,
        root: Option<&Path>,
        changes: Option<&okilum_core::Changes>,
        cx: &mut Context<H>,
    ) {
        if self.root.as_deref() == root
            && (root.is_none() || !changes.is_some_and(ai_news::changed))
        {
            return;
        }
        self.root = root.map(Path::to_path_buf);
        self.outcome = None;
        self.load = self.root.clone().map(|root| {
            cx.spawn(async move |this, cx| {
                let source = root.clone();
                let outcome = cx
                    .background_executor()
                    .spawn(async move { ai_news::load(&source) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let state = &mut this.navigation_mut().t3.dashboard.ai_news;
                    if state.root.as_deref() == Some(root.as_path()) {
                        state.outcome = Some(outcome);
                        cx.notify();
                    }
                });
            })
        });
        cx.notify();
    }
}

pub(super) fn render<H: Host>(state: &State, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let status = |message: String| {
        div()
            .min_w_0()
            .text_sm()
            .text_ellipsis()
            .text_color(palette.text_muted)
            .child(message)
    };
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
        return div().child(
            status(format!("AI-новости · {metadata} · главных новостей нет →"))
                .id("ai-news-empty")
                .cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    open_note(host, &path, window, cx);
                })),
        );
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
    v_flex().min_w_0().gap_1().child(primary).child(
        h_flex()
            .flex_wrap()
            .gap_3()
            .px_3()
            .children(news.weekly.iter().map(|weekly| {
                secondary(
                    "ai-news-weekly".into(),
                    format!("Неделя {}", weekly.period),
                    &weekly.path,
                    cx,
                )
            }))
            .children(news.previous.iter().enumerate().map(|(index, previous)| {
                secondary(
                    format!("ai-news-previous-{index}"),
                    previous.date.clone(),
                    &previous.path,
                    cx,
                )
            })),
    )
}

fn secondary<H: Host>(
    id: String,
    label: String,
    path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let path = path.to_owned();
    div()
        .id(SharedString::from(id))
        .text_xs()
        .text_color(palette.text_muted)
        .cursor_pointer()
        .hover(|row| row.text_color(palette.link))
        .child(label)
        .on_click(cx.listener(move |host: &mut H, _, window, cx| {
            open_note(host, &path, window, cx);
        }))
}

fn open_note<H: Host>(host: &mut H, path: &str, window: &mut Window, cx: &mut Context<H>) {
    let root = host.vault_root();
    let available = root
        .canonicalize()
        .ok()
        .zip(root.join(path).canonicalize().ok())
        .is_some_and(|(root, note)| note.starts_with(root) && note.is_file());
    if available {
        host.open_dashboard_note_at_top(path, window, cx);
    } else {
        host.set_link_notice("Заметка выпуска недоступна. Повторите после Sync.".into());
        cx.notify();
    }
}
