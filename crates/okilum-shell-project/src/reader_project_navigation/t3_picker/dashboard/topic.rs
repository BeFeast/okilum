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

pub(super) fn when(at: &str) -> String {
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
    let is_grove = host
        .navigation()
        .t3
        .active_entry()
        .is_some_and(|entry| entry.vault_folder.as_deref() == Some(host.vault_root()));
    let column = match (fold, topic) {
        (Some(fold), Some(topic)) => {
            let entries = view::topic_entries(fold, topic_id);
            let outbox = host.navigation().t3.topic_replies.as_ref();
            let expanded = &host.navigation().t3.dashboard.expanded_details;
            let subtitle = if is_grove {
                if topic.blocking_open > 0 {
                    format!("{} срочно · {} открыто", topic.blocking_open, topic.open)
                } else {
                    format!("{} открыто", topic.open)
                }
            } else {
                format!(
                    "{} · {} open · {} blocking · {} items",
                    topic.id,
                    topic.open,
                    topic.blocking_open,
                    topic.items.len()
                )
            };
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
                        .child(subtitle),
                )
                .children(entries.iter().map(|entry| {
                    entry_block::<H>(topic, entry, outbox, expanded, is_grove, window, cx)
                        .into_any_element()
                }))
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
    expanded: &BTreeSet<String>,
    is_grove: bool,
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
        .child(item_block::<H>(
            entry.item, outbox, expanded, is_grove, window, cx,
        ))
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
                .child(item_block::<H>(
                    correction.item,
                    outbox,
                    expanded,
                    is_grove,
                    window,
                    cx,
                ))
        }))
}

fn render_link_row<H: Host>(
    item_id: &str,
    index: usize,
    link: &okilum_core::control_plane::Link,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let url = link.url.clone();
    h_flex()
        .gap_2()
        .min_w_0()
        .child(
            div()
                .id(SharedString::from(format!(
                    "t3-topic-link-{item_id}-{index}"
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
}

fn item_block<H: Host>(
    folded: &FoldedItem,
    outbox: Option<&Entity<TopicReplies>>,
    expanded: &BTreeSet<String>,
    is_grove: bool,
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
    let detail_key = format!("topic-item-{}", item.id);
    let details_open = expanded.contains(&detail_key);
    let has_body = !item.body_md.trim().is_empty();
    let (bounce_links, external_links): (Vec<_>, Vec<_>) = item
        .links
        .iter()
        .enumerate()
        .partition(|(_, link)| view::is_bounce_link(&link.url));
    // On Grove Пульт, body, raw URLs, bounce links, and item IDs stay behind «Подробности».
    // On individual project topics, bounce links stay behind «Подробности» while external links stay visible.
    let visible_links = if is_grove { Vec::new() } else { external_links };
    let hidden_links: Vec<_> = if is_grove {
        item.links.iter().enumerate().collect()
    } else {
        bounce_links
    };
    let has_hidden_details = is_grove || !hidden_links.is_empty();
    let title = if is_grove {
        view::clean_display_title(&item.title).to_owned()
    } else {
        item.title.clone()
    };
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
                .child(title),
        )
        .when(!is_grove && has_body, |block| {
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
        .when(!visible_links.is_empty(), |block| {
            block
                .child(
                    div()
                        .pt_1()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(palette.text_muted)
                        .child("Где посмотреть"),
                )
                .children(
                    visible_links
                        .into_iter()
                        .map(|(index, link)| render_link_row::<H>(&item.id, index, link, cx)),
                )
        })
        .when(has_hidden_details, |block| {
            let toggle_key = detail_key.clone();
            block
                .child(
                    h_flex().pt_1().child(
                        Button::new(SharedString::from(format!("t3-topic-details-{}", item.id)))
                            .ghost()
                            .small()
                            .label(if details_open {
                                "Скрыть подробности"
                            } else {
                                "Подробности"
                            })
                            .on_click(cx.listener(move |this: &mut H, _, _, cx| {
                                this.navigation_mut()
                                    .t3
                                    .dashboard
                                    .toggle_details(&toggle_key);
                                cx.notify();
                            })),
                    ),
                )
                .when(details_open, |block| {
                    block.child(
                        v_flex()
                            .gap_1()
                            .pt_1()
                            .pl_3()
                            .border_l_2()
                            .border_color(palette.border_subtle)
                            .when(is_grove && has_body, |details| {
                                details.child(
                                    div()
                                        .text_sm()
                                        .when(struck, |body| body.text_color(palette.text_muted))
                                        .child(item.body_md.trim().to_owned()),
                                )
                            })
                            .when(is_grove, |details| {
                                details.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette.text_muted)
                                        .child(format!(
                                            "Тема: {} · ID: {}",
                                            item.topic.id, item.id
                                        )),
                                )
                            })
                            .when(!hidden_links.is_empty(), |details| {
                                details
                                    .child(
                                        div()
                                            .pt_1()
                                            .text_size(px(12.))
                                            .font_semibold()
                                            .text_color(palette.text_muted)
                                            .child("Ссылки"),
                                    )
                                    .children(hidden_links.into_iter().map(|(index, link)| {
                                        render_link_row::<H>(&item.id, index, link, cx)
                                    }))
                            }),
                    )
                })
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
/// opens in Okilum, a T3 thread opens in the reading column (switching to its
/// project when needed), anything else in the browser.
pub(super) fn open_item_link<H: Host>(
    host: &mut H,
    url: &str,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    match view::parse_topic_link(url) {
        Some(Ok(topic)) => return open_t3_dashboard_topic(host, topic, window, cx),
        Some(Err(message)) => {
            host.set_link_notice(message.to_owned());
            cx.notify();
            return;
        }
        None => {}
    }
    if let Some((env, thread)) = parse_t3_thread_v2_link(url) {
        match resolve_t3_thread_link(&host.navigation().t3, env, thread) {
            Some(ThreadLinkTarget::Active) => open_dashboard_thread(host, thread, cx),
            Some(ThreadLinkTarget::Project(entry_id)) => {
                super::super::enter_t3_project_thread(host, &entry_id, thread, window, cx);
            }
            None => {
                host.set_link_notice(
                    "This T3 thread is not in any loaded project's thread list.".into(),
                );
                cx.notify();
            }
        }
        return;
    }
    if let Some(link) = view::okilum_link(url) {
        host.open_okilum_link(&link, window, cx);
    } else {
        cx.open_url(url);
    }
}

fn parse_t3_thread_v2_link(url: &str) -> Option<(Option<&str>, &str)> {
    let rest = url.strip_prefix("t3-thread://v2/")?;
    let mut parts = rest.split('/');
    let env = parts.next().filter(|env| !env.is_empty());
    let thread = parts.next()?;
    Some((env, thread))
}

enum ThreadLinkTarget {
    Active,
    Project(String),
}

fn resolve_t3_thread_link(
    directory: &Directory,
    env: Option<&str>,
    thread: &str,
) -> Option<ThreadLinkTarget> {
    if directory.active_entry().is_some_and(|entry| {
        directory
            .threads_for(entry)
            .any(|candidate| candidate.id == thread)
    }) {
        return Some(ThreadLinkTarget::Active);
    }
    directory
        .all_entries()
        .filter(|entry| {
            directory
                .threads_for(entry)
                .any(|candidate| candidate.id == thread)
        })
        .min_by_key(|entry| {
            let env_matches = env.is_some_and(|env| {
                entry
                    .peer
                    .as_ref()
                    .or(directory.identity.as_ref())
                    .is_some_and(|id| id.environment_id == env)
            });
            (!env_matches, entry.peer.is_some())
        })
        .map(|entry| ThreadLinkTarget::Project(entry.id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_kit::reader_sidebar;
    use okilum_t3::projects::{catalog, Kind};
    use okilum_t3::ServerIdentity;

    struct TestHost {
        vault_root: PathBuf,
        vault: Arc<okilum_core::Vault>,
        navigation: crate::reader_project_navigation::State<()>,
        sidebar: reader_sidebar::State,
        file_menu: Option<(Entity<gpui_component::menu::PopupMenu>, Point<Pixels>)>,
        window: gpui::AnyWindowHandle,
        link_notice: Option<String>,
    }

    impl TestHost {
        fn new(vault_root: PathBuf, window: gpui::AnyWindowHandle) -> Self {
            Self {
                vault_root,
                vault: Arc::new(okilum_core::Vault::from_note_paths(std::iter::empty())),
                navigation: Default::default(),
                sidebar: Default::default(),
                file_menu: None,
                window,
                link_notice: None,
            }
        }
    }

    impl Render for TestHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    impl Host for TestHost {
        type Saved = ();

        fn navigation(&self) -> &crate::reader_project_navigation::State<()> {
            &self.navigation
        }
        fn navigation_mut(&mut self) -> &mut crate::reader_project_navigation::State<()> {
            &mut self.navigation
        }
        fn is_single_file(&self) -> bool {
            false
        }
        fn vault_root(&self) -> &Path {
            &self.vault_root
        }
        fn vault(&self) -> &Arc<okilum_core::Vault> {
            &self.vault
        }
        fn open_vault_roots(&self, _cx: &Context<Self>) -> Vec<PathBuf> {
            vec![self.vault_root.clone()]
        }
        fn open_project_vault(
            &mut self,
            _root: PathBuf,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn session_directory(&self) -> Option<&Path> {
            None
        }
        fn project_request(&self) -> u64 {
            0
        }
        fn project_view(&self) -> Option<&Entity<crate::project::ProjectView>> {
            None
        }
        fn sidebar(&self) -> &reader_sidebar::State {
            &self.sidebar
        }
        fn sidebar_mut(&mut self) -> &mut reader_sidebar::State {
            &mut self.sidebar
        }
        fn save_sidebar(&self, _cx: &mut Context<Self>) {}
        fn file_menu_mut(
            &mut self,
        ) -> &mut Option<(Entity<gpui_component::menu::PopupMenu>, Point<Pixels>)> {
            &mut self.file_menu
        }
        fn default_new_project_folder(&self) -> String {
            String::new()
        }
        fn project_picker_open(&self) -> bool {
            false
        }
        fn pointer_on_switcher(&self, _position: Point<Pixels>) -> bool {
            false
        }
        fn cancel_workspace_restore(&mut self) {}
        fn close_project_switcher(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
        fn restore_document_focus(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
        fn refresh_palette_sections(&mut self, _cx: &mut Context<Self>) {}
        fn refresh_waiting(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
        fn finish_enter_t3_project(
            &mut self,
            project: Project,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
            self.navigation.active = Some(project);
        }
        fn leave_vault_project(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
        fn open_project_files(
            &mut self,
            _folder: Option<&str>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn dashboard_note_preview(
            &self,
            row: gpui::Stateful<gpui::Div>,
            _path: &str,
            _label: String,
        ) -> gpui::AnyElement {
            row.into_any_element()
        }
        fn open_dashboard_note(
            &mut self,
            _path: &str,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn open_dashboard_note_at_top(
            &mut self,
            _path: &str,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn open_outside_file(
            &mut self,
            _path: &Path,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }
        fn set_backlinks_panel_open(&mut self, _open: bool) {}
        fn show_dashboard_manager(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
        fn open_t3_settings(&mut self, _cx: &mut Context<Self>) {}
        fn set_link_notice(&mut self, notice: String) {
            self.link_notice = Some(notice);
        }
        fn open_okilum_link(&mut self, _link: &str, _window: &mut Window, _cx: &mut Context<Self>) {
        }
        fn window_handle(&self) -> gpui::AnyWindowHandle {
            self.window
        }
    }

    fn make_entry(
        vault_root: &Path,
        id: &str,
        raw_project_id: &str,
        name: &str,
        peer: Option<ServerIdentity>,
    ) -> T3Entry {
        let folder = vault_root.join(name);
        T3Entry {
            id: id.to_owned(),
            peer,
            group: catalog::Group::Brain,
            vault_folder: Some(folder.clone()),
            vault_root: Some(vault_root.to_path_buf()),
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: Some(folder.to_string_lossy().into_owned()),
            local_workspace: None,
            sort_name: None,
            cadence: None,
            archived: false,
            repository: None,
            activity: Default::default(),
            threads: Vec::new(),
            project: Project {
                folder,
                name: name.to_owned(),
                kind: Kind::Knowledge,
                manager_project: None,
                manager: okilum_t3::projects::Manager::NotStarted,
                environment: None,
                appearance: okilum_t3::projects::Appearance {
                    executor_project: Some(raw_project_id.to_owned()),
                    ..Default::default()
                },
            },
        }
    }

    fn make_thread(id: &str, project_id: &str) -> Thread {
        Thread {
            id: id.to_owned(),
            project_id: project_id.to_owned(),
            title: format!("Thread {id}"),
            status: "idle".into(),
            ..Default::default()
        }
    }

    #[gpui::test]
    async fn open_item_link_resolves_cross_project_t3_thread(cx: &mut gpui::TestAppContext) {
        cx.update(reader_features::enable_test_modules);
        let dir = tempfile::tempdir().unwrap();
        let vault_root = dir.path().to_path_buf();
        let (view, cx) = cx.add_window_view(|window, _cx| {
            TestHost::new(vault_root.clone(), window.window_handle())
        });

        let local_env = ServerIdentity {
            environment_id: "env-local".into(),
            label: "Local".into(),
        };
        let peer_env = ServerIdentity {
            environment_id: "env-peer".into(),
            label: "Peer".into(),
        };

        view.update_in(cx, |host, window, cx| {
            let dir = &mut host.navigation.t3;
            dir.identity = Some(local_env.clone());
            dir.entries = vec![
                make_entry(&vault_root, "proj-grove", "proj-grove", "Grove", None),
                make_entry(&vault_root, "proj-okilum", "proj-okilum", "Okilum", None),
            ];
            dir.threads.insert(
                "mcp:grove:1".into(),
                make_thread("mcp:grove:1", "proj-grove"),
            );
            dir.threads.insert(
                "mcp:okilum:2".into(),
                make_thread("mcp:okilum:2", "proj-okilum"),
            );
            dir.threads.insert(
                "mcp:shared:3".into(),
                make_thread("mcp:shared:3", "proj-okilum"),
            );
            let linked_id = linked::project_key(&peer_env.environment_id, "proj-okilum");
            let linked_entry = make_entry(
                &vault_root,
                &linked_id,
                "proj-okilum",
                "Okilum (peer)",
                Some(peer_env.clone()),
            );
            let mut peer_threads = BTreeMap::new();
            peer_threads.insert(
                "mcp:shared:3".into(),
                make_thread("mcp:shared:3", "proj-okilum"),
            );
            peer_threads.insert(
                "mcp:peer-only:4".into(),
                make_thread("mcp:peer-only:4", "proj-okilum"),
            );
            dir.insert_linked_for_test(peer_env.clone(), vec![linked_entry], peer_threads);
            dir.active_id = Some("proj-grove".into());
            dir.dashboard.topic = Some("okilum/issue-3984".into());

            // 1. Cross-project link from another local project switches project and opens thread.
            open_item_link(host, "t3-thread://v2/env-local/mcp:okilum:2", window, cx);
            assert_eq!(host.link_notice, None);
            assert_eq!(host.navigation.t3.active_id.as_deref(), Some("proj-okilum"));
            let opened = host
                .navigation
                .t3
                .dashboard
                .chat
                .as_ref()
                .map(|chat| chat.read(cx).thread_id.clone());
            assert_eq!(opened.as_deref(), Some("mcp:okilum:2"));

            // 2. When linked twice, matching <env> selects the linked peer entry.
            host.navigation.t3.active_id = Some("proj-grove".into());
            host.navigation.t3.dashboard.chat = None;
            open_item_link(host, "t3-thread://v2/env-peer/mcp:shared:3", window, cx);
            assert_eq!(host.link_notice, None);
            assert_eq!(
                host.navigation.t3.active_id.as_deref(),
                Some(linked_id.as_str())
            );
            let opened = host
                .navigation
                .t3
                .dashboard
                .chat
                .as_ref()
                .map(|chat| chat.read(cx).thread_id.clone());
            assert_eq!(opened.as_deref(), Some("mcp:shared:3"));

            // 3. When linked twice and <env> does not match either, prefer local entry.
            host.navigation.t3.active_id = Some("proj-grove".into());
            host.navigation.t3.dashboard.chat = None;
            open_item_link(host, "t3-thread://v2/other-env/mcp:shared:3", window, cx);
            assert_eq!(host.link_notice, None);
            assert_eq!(host.navigation.t3.active_id.as_deref(), Some("proj-okilum"));
            let opened = host
                .navigation
                .t3
                .dashboard
                .chat
                .as_ref()
                .map(|chat| chat.read(cx).thread_id.clone());
            assert_eq!(opened.as_deref(), Some("mcp:shared:3"));

            // 4. Thread in active entry opens directly without resetting the open topic.
            host.navigation.t3.active_id = Some("proj-grove".into());
            host.navigation.t3.dashboard.chat = None;
            host.navigation.t3.dashboard.topic = Some("grove/topic-1".into());
            open_item_link(host, "t3-thread://v2/env-local/mcp:grove:1", window, cx);
            assert_eq!(host.link_notice, None);
            assert_eq!(host.navigation.t3.active_id.as_deref(), Some("proj-grove"));
            assert_eq!(
                host.navigation.t3.dashboard.topic.as_deref(),
                Some("grove/topic-1")
            );
            let opened = host
                .navigation
                .t3
                .dashboard
                .chat
                .as_ref()
                .map(|chat| chat.read(cx).thread_id.clone());
            assert_eq!(opened.as_deref(), Some("mcp:grove:1"));

            // 5. No active entry (e.g. vault-root without active T3 project) still resolves.
            host.navigation.t3.active_id = None;
            host.navigation.t3.dashboard.chat = None;
            open_item_link(host, "t3-thread://v2/env-peer/mcp:peer-only:4", window, cx);
            assert_eq!(host.link_notice, None);
            assert_eq!(
                host.navigation.t3.active_id.as_deref(),
                Some(linked_id.as_str())
            );
            let opened = host
                .navigation
                .t3
                .dashboard
                .chat
                .as_ref()
                .map(|chat| chat.read(cx).thread_id.clone());
            assert_eq!(opened.as_deref(), Some("mcp:peer-only:4"));

            // 6. Negative control: unknown thread ID sets explicit notice and leaves state alone.
            host.navigation.t3.active_id = Some("proj-grove".into());
            host.navigation.t3.dashboard.chat = None;
            open_item_link(host, "t3-thread://v2/env-local/mcp:missing:999", window, cx);
            assert!(
                host.link_notice.is_some(),
                "unknown thread should show an explicit link notice"
            );
            assert_eq!(host.navigation.t3.active_id.as_deref(), Some("proj-grove"));
            assert!(host.navigation.t3.dashboard.chat.is_none());
        });
    }
}
