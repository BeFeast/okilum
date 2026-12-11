use super::*;
use chrono::{DateTime, Utc};
use okilum_core::life_today::{self, Item, Outcome, Source};

pub(super) type State = feed::State<Outcome>;

pub(super) fn watch_date<H: Host>(cx: &mut Context<H>) -> Task<()> {
    cx.spawn(async move |this, cx| loop {
        cx.background_executor()
            .timer(life_today::until_next_day(Utc::now()))
            .await;
        if this.update(cx, |_, cx| cx.notify()).is_err() {
            break;
        }
    })
}

fn now() -> DateTime<Utc> {
    #[cfg(debug_assertions)]
    if let Some(at) = std::env::var("OKILUM_VERIFY_LIFE_TODAY_UTC")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        return at;
    }
    Utc::now()
}

pub(super) fn render<H: Host>(host: &H, state: &State, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let status = |message: &str| feed::status(format!("Сегодня · {message}"), &palette);
    let plan = match state.outcome.as_ref() {
        None => return status("загрузка…"),
        Some(Outcome::Missing) => return status("файл life-today.json отсутствует"),
        Some(Outcome::Invalid(_)) => return status("не удалось прочитать life-today.json"),
        Some(Outcome::Unsupported(version)) => {
            return status(&format!(
                "версия {version} life-today.json не поддерживается"
            ));
        }
        Some(Outcome::Ready(plan)) => plan,
    };

    let message = if !plan.is_today(now()) {
        Some(format!("план на {} (не сегодня)", plan.date))
    } else if plan.items.is_empty() {
        Some(format!("{} · в плане пока нет дел", plan.date))
    } else {
        None
    };
    if let Some(message) = message {
        let line = status(&message).id("life-today-status");
        let Some(path) = plan.note_path.as_ref() else {
            return div().child(line);
        };
        let open = path.clone();
        let row = line
            .cursor_pointer()
            .hover(|line| line.text_color(palette.link))
            .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                open_note(host, &open, window, cx);
            }));
        return div().child(host.dashboard_note_preview(row, path, "Сегодня".into()));
    }

    let mut metadata = plan.date.to_string();
    if !plan.finalized {
        metadata.push_str(" · план уточняется");
    }
    let rest = plan.items.len().saturating_sub(life_today::MAX_ITEMS);
    let path = plan.note_path.clone();
    div().child(
        card("Сегодня", metadata, cx)
            .id("life-today-plan")
            .when_some(path, |card, path| {
                card.cursor_pointer()
                    .hover(|card| card.border_color(palette.link))
                    .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                        open_note(host, &path, window, cx);
                    }))
            })
            .children(
                plan.items
                    .iter()
                    .take(life_today::MAX_ITEMS)
                    .map(|item| row(host, item, cx)),
            )
            .when(rest > 0, |card| {
                card.child(feed::status(format!("ещё {rest}"), &palette))
            })
            .map(|card| {
                let link = div()
                    .id("life-today-open")
                    .mt_1()
                    .text_sm()
                    .text_color(palette.link)
                    .child("Открыть план →");
                match &plan.note_path {
                    Some(path) => {
                        card.child(host.dashboard_note_preview(link, path, "Сегодня".into()))
                    }
                    None => card.child(link),
                }
            }),
    )
}

fn row<H: Host>(host: &H, item: &Item, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    h_flex()
        .min_w_0()
        .gap_2()
        .text_sm()
        .child(
            div()
                .w(px(16.))
                .flex_none()
                .text_color(if item.done {
                    palette.success
                } else {
                    palette.text_muted
                })
                .child(if item.done { "✓" } else { "○" }),
        )
        .child(
            div()
                .w(px(40.))
                .flex_none()
                .text_color(palette.text_muted)
                .child(item.time.clone().unwrap_or_default()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_ellipsis()
                .child(item.title.clone()),
        )
        .when_some(item.source.clone(), |row, source| {
            let path = match &source {
                Source::Note { path } => Some(path.clone()),
                Source::Web { .. } => None,
            };
            let label = item.title.clone();
            let link = div()
                .id(SharedString::from(format!("life-today-source-{}", item.id)))
                .flex_none()
                .text_xs()
                .text_color(palette.link)
                .cursor_pointer()
                .hover(|link| link.text_color(palette.text))
                .child("Источник →")
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    cx.stop_propagation();
                    match &source {
                        Source::Note { path } => open_note(host, path, window, cx),
                        Source::Web { url } => cx.open_url(url),
                    }
                }));
            match path {
                Some(path) => row.child(host.dashboard_note_preview(link, &path, label)),
                None => row.child(link),
            }
        })
}

fn open_note<H: Host>(host: &mut H, path: &str, window: &mut Window, cx: &mut Context<H>) {
    feed::open_note(host, path, "Заметка недоступна.", window, cx);
}
