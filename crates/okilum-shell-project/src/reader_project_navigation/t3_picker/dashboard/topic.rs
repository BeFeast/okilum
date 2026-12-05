//! Control-plane topics on the Пульт (#3578, `docs/control-plane-dashboard.md`):
//! topic rows of «Waiting for you», «Done today» and «Topics», and the topic
//! column, which reads the topic's items in order in the dashboard's centered
//! reading column. The vault worker loads the fold. Inline answers use the
//! dashboard outbox and never modify the fold or its source logs.
use super::replies::topic::{self as answers, TopicReplies};
use super::*;
use okilum_core::control_plane::view::{self, Entry};
use okilum_core::control_plane::{Fold, FoldedItem, Kind, Status, TopicFold};

/// The fold of the active Пульт when it has at least one topic.
pub(super) fn fold<H: Host>(host: &H) -> Option<&Fold> {
    host.navigation()
        .t3
        .dashboard
        .vault_blocks
        .control_plane
        .as_ref()
        .filter(|fold| !fold.projects.is_empty())
}

fn when(at: &str) -> String {
    view::parse_at(at)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%d.%m %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| at.to_owned())
}

fn kind_label(kind: &Kind) -> (&'static str, Tone) {
    match kind {
        Kind::Result => ("result", Tone::Success),
        Kind::Question => ("question", Tone::Warning),
        Kind::Decision => ("decision", Tone::Warning),
        Kind::Incident => ("incident", Tone::Danger),
    }
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Open => "open",
        Status::Answered => "answered",
        Status::Resolved => "resolved",
        Status::Superseded => "superseded",
        Status::Withdrawn => "withdrawn",
    }
}

pub(super) fn topic_row<H: Host>(
    id: String,
    tag: gpui::Div,
    title: String,
    meta: String,
    topic: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let topic = topic.to_owned();
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(SharedString::from(id))
        .w_full()
        .cursor_pointer()
        .hover(move |row| row.text_color(palette.link))
        .child(item_row::<H>(Some(tag), title, Some(meta), cx))
        .on_click(cx.listener(move |this: &mut H, _, _, cx| {
            this.navigation_mut().t3.dashboard.topic = Some(topic.clone());
            cx.notify();
        }))
}

/// «Waiting for you» rows: one per topic with open questions, decisions,
/// incidents or blocking items; blocking topics first.
pub(super) fn waiting_rows<H: Host>(fold: &Fold, cx: &mut Context<H>) -> Vec<AnyElement> {
    view::waiting_topics(fold)
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let tag = if row.blocking > 0 {
                pill::<H>("blocking", Tone::Danger, cx)
            } else {
                let (label, tone) = kind_label(&row.latest.item.kind);
                pill::<H>(label, tone, cx)
            };
            let meta = format!(
                "{} · {} waiting · {}",
                view::topic_title(row.topic),
                row.waiting,
                when(&row.latest.item.at)
            );
            topic_row::<H>(
                format!("t3-topic-waiting-{index}"),
                tag,
                row.latest.item.title.clone(),
                meta,
                &row.topic.id,
                cx,
            )
            .into_any_element()
        })
        .collect()
}

/// «Done today» rows: one per topic with results written today.
pub(super) fn done_rows<H: Host>(fold: &Fold, cx: &mut Context<H>) -> Vec<AnyElement> {
    let today = chrono::Local::now().date_naive();
    view::done_today(fold, today, &chrono::Local)
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            let meta = format!(
                "{} · {} {} · {}",
                view::topic_title(row.topic),
                row.results,
                if row.results == 1 {
                    "result"
                } else {
                    "results"
                },
                when(&row.latest.item.at)
            );
            topic_row::<H>(
                format!("t3-topic-done-{index}"),
                pill::<H>("result", Tone::Success, cx),
                row.latest.item.title.clone(),
                meta,
                &row.topic.id,
                cx,
            )
            .into_any_element()
        })
        .collect()
}

/// The «Topics» card that replaces Notes for a project with item logs.
pub(super) fn topics_card<H: Host>(fold: &Fold, cx: &mut Context<H>) -> gpui::Div {
    let topics = view::recent_topics(fold);
    card::<H>("Topics", format!("{} · ops/items", topics.len()), cx).children(
        topics.into_iter().enumerate().map(|(index, topic)| {
            let tag = if topic.blocking_open > 0 {
                pill::<H>("blocking", Tone::Danger, cx)
            } else if topic.open > 0 {
                pill::<H>(format!("{} open", topic.open), Tone::Warning, cx)
            } else {
                pill::<H>("closed", Tone::Neutral, cx)
            };
            let meta = format!(
                "{} · {} items · {}",
                topic.id,
                topic.items.len(),
                when(&topic.last_at)
            );
            topic_row::<H>(
                format!("t3-topic-row-{index}"),
                tag,
                view::topic_title(topic).to_owned(),
                meta,
                &topic.id,
                cx,
            )
        }),
    )
}

/// The topic column: every item of the topic in order, corrections under the
/// item they correct, the earlier answer above a repeated question.
pub(super) fn render_topic<H: Host>(
    host: &H,
    topic_id: &str,
    window: &mut Window,
    cx: &mut Context<H>,
) -> AnyElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let fold = host
        .navigation()
        .t3
        .dashboard
        .vault_blocks
        .control_plane
        .as_ref();
    let topic = fold.and_then(|fold| view::topic(fold, topic_id));
    let header = h_flex()
        .gap_2()
        .child(
            Button::new("t3-topic-back")
                .ghost()
                .small()
                .label("← Dashboard")
                .on_click(cx.listener(|this: &mut H, _, _, cx| {
                    this.navigation_mut().t3.dashboard.topic = None;
                    cx.notify();
                })),
        )
        .when(topic.is_some(), |header| {
            let topic_id = topic_id.to_owned();
            header.child(
                Button::new("t3-topic-ask")
                    .outline()
                    .small()
                    .label("Спросить в теме")
                    .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                        ask_in_topic(this, &topic_id, window, cx)
                    })),
            )
        });
    let notice = host
        .navigation()
        .t3
        .dashboard
        .topic_notice
        .as_ref()
        .filter(|(topic, _)| topic == topic_id)
        .map(|(_, notice)| notice.clone());
    let column = v_flex()
        .w_full()
        .max_w(px(820.))
        .mx_auto()
        .px_6()
        .py_3()
        .gap_3()
        .child(header)
        .when_some(notice, |column, notice| {
            column.child(div().text_sm().text_color(palette.text_muted).child(notice))
        });
    let column = match (fold, topic) {
        (Some(fold), Some(topic)) => {
            let entries = view::topic_entries(fold, topic_id);
            let outbox = host.navigation().t3.topic_replies.as_ref();
            column
                .child(
                    div()
                        .text_lg()
                        .font_semibold()
                        .child(view::topic_title(topic).to_owned()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(format!(
                            "{} · {} open · {} blocking · {} items",
                            topic.id,
                            topic.open,
                            topic.blocking_open,
                            topic.items.len()
                        )),
                )
                .children(
                    entries
                        .iter()
                        .map(|entry| entry_block::<H>(topic, entry, outbox, window, cx).into_any_element()),
                )
        }
        (None, _) => column.child(div().text_sm().child("Loading topic…")),
        (Some(_), None) => column.child(empty::<H>(
            "This topic is not in the project's item logs.",
            "Topics come from the overseer's ops/items logs; a new topic appears after Sync delivers its first line.",
            cx,
        )),
    };
    div()
        .id("t3-topic-column")
        .size_full()
        .overflow_y_scroll()
        .child(column)
        .into_any_element()
}

fn entry_block<H: Host>(
    topic: &TopicFold,
    entry: &Entry<'_>,
    outbox: Option<&Entity<TopicReplies>>,
    window: &mut Window,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .gap_1()
        .when_some(entry.earlier_answer, |block, earlier| {
            let answer = earlier.item.answer.as_ref();
            block.child(
                v_flex()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(palette.success.opacity(0.08))
                    .text_sm()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "Asked before · {} · answered {}",
                                when(&earlier.item.at),
                                answer
                                    .and_then(|answer| answer.at.as_deref())
                                    .map(when)
                                    .unwrap_or_default()
                            )),
                    )
                    .child(div().child(earlier.item.title.clone()))
                    .child(div().font_semibold().child(format!(
                        "Earlier answer: {}",
                        answer
                            .and_then(|answer| answer.text.clone())
                            .unwrap_or_default()
                    ))),
            )
        })
        .when_some(entry.corrects_elsewhere, |block, target| {
            block.child(
                div()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(format!("Corrects «{}»", target.item.title)),
            )
        })
        .child(item_block::<H>(entry.item, outbox, window, cx))
        .children(entry.corrections.iter().map(|correction| {
            v_flex()
                .ml(px(24.))
                .pl(px(12.))
                .border_l_2()
                .border_color(palette.border_subtle)
                .gap_1()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(match correction.other_topic {
                            Some(other) if other.id != topic.id => {
                                format!("Correction · in topic «{}»", view::topic_title(other))
                            }
                            _ => "Correction".to_string(),
                        }),
                )
                .child(item_block::<H>(correction.item, outbox, window, cx))
        }))
}

fn item_block<H: Host>(
    folded: &FoldedItem,
    outbox: Option<&Entity<TopicReplies>>,
    window: &mut Window,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let item = &folded.item;
    let struck = view::is_superseded(folded);
    let blocking_open = item.blocking && item.status == Status::Open;
    let (kind, tone) = kind_label(&item.kind);
    let status = outbox
        .and_then(|outbox| answers::delivery_status(outbox.read(cx), folded))
        .unwrap_or_else(|| status_label(item.status));
    // A retained answer stays visible after its item is answered elsewhere or
    // revised, so a superseded or conflicting answer can be read and discarded.
    let can_answer = answers::can_answer(folded)
        || outbox.is_some_and(|outbox| answers::has_record(outbox.read(cx), item));
    v_flex()
        .gap_1()
        .px(px(14.))
        .py(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(if blocking_open {
            palette.danger
        } else {
            palette.border_subtle
        })
        .bg(palette.surface)
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(pill::<H>(kind, tone, cx))
                .child(pill::<H>(status, Tone::Neutral, cx))
                .when(item.blocking, |row| {
                    row.child(pill::<H>(
                        if blocking_open {
                            "blocking"
                        } else {
                            "was blocking"
                        },
                        if blocking_open {
                            Tone::Danger
                        } else {
                            Tone::Neutral
                        },
                        cx,
                    ))
                })
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(when(&item.at)),
                ),
        )
        .child(
            div()
                .font_semibold()
                .when(struck, |title| {
                    title.line_through().text_color(palette.text_muted)
                })
                .child(item.title.clone()),
        )
        .when(!item.body_md.trim().is_empty(), |block| {
            block.child(
                div()
                    .text_sm()
                    .when(struck, |body| body.text_color(palette.text_muted))
                    .child(item.body_md.trim().to_owned()),
            )
        })
        .when_some(outbox.filter(|_| can_answer), |block, outbox| {
            block.child(outbox.update(cx, |outbox, cx| outbox.controls(item, window, cx)))
        })
        .when(
            !item.options.is_empty() && (outbox.is_none() || !can_answer),
            |block| {
                block.child(
                    div()
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child(format!(
                            "Options: {}",
                            item.options
                                .iter()
                                .map(|option| format!(
                                    "{}) {}{}",
                                    option.key,
                                    option.label,
                                    if option.recommended {
                                        " (recommended)"
                                    } else {
                                        ""
                                    }
                                ))
                                .collect::<Vec<_>>()
                                .join(" · ")
                        )),
                )
            },
        )
        .when_some(item.answer.as_ref(), |block, answer| {
            block.child(div().text_sm().text_color(palette.success).child(format!(
                    "Answer{}: {}",
                    answer
                        .at
                        .as_deref()
                        .map(|at| format!(" · {}", when(at)))
                        .unwrap_or_default(),
                    answer.text.clone().unwrap_or_default()
                )))
        })
        .when(!item.links.is_empty(), |block| {
            block
                .child(
                    div()
                        .pt_1()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(palette.text_muted)
                        .child("Где посмотреть"),
                )
                .children(item.links.iter().enumerate().map(|(index, link)| {
                    let url = link.url.clone();
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "t3-topic-link-{}-{index}",
                                    item.id
                                )))
                                .flex_none()
                                .text_sm()
                                .text_color(palette.link)
                                .cursor_pointer()
                                .child(link.label.clone())
                                .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                                    open_item_link(this, &url, window, cx);
                                })),
                        )
                        .child(pill::<H>(
                            if link.verified {
                                "opened by agent"
                            } else {
                                "not opened"
                            },
                            if link.verified {
                                Tone::Success
                            } else {
                                Tone::Neutral
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_ellipsis()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(link.url.clone()),
                        )
                }))
        })
}

/// «Спросить в теме» (#3580): fills the Manager composer on the right with
/// the topic tag and the topic's last open items. Nothing is sent; Oleg
/// writes the question and presses Send, and the overseer files the reply into
/// the topic by the tag. A draft already in the composer is kept.
fn ask_in_topic<H: Host>(host: &mut H, topic_id: &str, window: &mut Window, cx: &mut Context<H>) {
    let operation_id = uuid::Uuid::new_v4().to_string();
    let Some(draft) = fold(host).and_then(|fold| view::ask_draft(fold, topic_id, &operation_id))
    else {
        return;
    };
    let notice = super::replies::draft_in_manager(
        host,
        draft,
        &crate::project::TOPIC_DRAFT_NOTICES,
        window,
        cx,
    );
    host.navigation_mut().t3.dashboard.topic_notice =
        Some((topic_id.to_owned(), notice.to_owned()));
    cx.notify();
}

/// A «Где посмотреть» link: a topic link opens the topic here, a vault link
/// opens in Okilum, a T3 thread of this project opens in the reading column,
/// anything else in the browser.
fn open_item_link<H: Host>(host: &mut H, url: &str, window: &mut Window, cx: &mut Context<H>) {
    match view::parse_topic_link(url) {
        Some(Ok(topic)) => return open_t3_dashboard_topic(host, topic, window, cx),
        Some(Err(message)) => {
            host.set_link_notice(message.to_owned());
            cx.notify();
            return;
        }
        None => {}
    }
    if let Some(thread) = url
        .strip_prefix("t3-thread://v2/")
        .and_then(|rest| rest.split('/').nth(1))
    {
        let known = {
            let directory = &host.navigation().t3;
            directory.active_entry().is_some_and(|entry| {
                directory
                    .threads_for(entry)
                    .any(|candidate| candidate.id == thread)
            })
        };
        if known {
            open_dashboard_thread(host, thread, cx);
        } else {
            host.set_link_notice("This T3 thread is not in this project's thread list.".into());
            cx.notify();
        }
        return;
    }
    if let Some(link) = view::okilum_link(url) {
        host.open_okilum_link(&link, window, cx);
    } else {
        cx.open_url(url);
    }
}
