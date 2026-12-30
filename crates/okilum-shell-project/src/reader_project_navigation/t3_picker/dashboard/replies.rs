use super::*;

pub(super) fn waiting(thread: &Thread) -> bool {
    thread.needs_user()
}

pub(super) fn prune<H: Host>(host: &mut H, cx: &App) {
    let directory = &mut host.navigation_mut().t3;
    if let Some(reply) = &directory.dashboard.reply {
        let id = &reply.read(cx).thread_id;
        if !directory.active_entry().is_some_and(|entry| {
            directory
                .threads_for(entry)
                .any(|t| &t.id == id && waiting(t))
        }) {
            directory.dashboard.reply = None;
        }
    }
}

pub(super) fn waiting_row<H: Host>(
    host: &H,
    entry: &T3Entry,
    thread: &Thread,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let directory = &host.navigation().t3;
    let composer = directory
        .dashboard
        .reply
        .as_ref()
        .filter(|reply| reply.read(cx).thread_id == thread.id)
        .cloned();
    let id = thread.id.clone();
    let inline = can_reply(host, entry);
    let identity = entry.peer.as_ref().or(directory.identity.as_ref()).cloned();
    let origin = directory.origin.clone();
    let link_id = id.clone();
    v_flex()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .child(div().pt(px(6.)).child(pill("decide", Tone::Warning, cx)))
                .child(div().flex_1().min_w_0().child(t3_thread_row::<H>(
                    thread,
                    RowKind::Waiting,
                    now,
                    cx,
                )))
                .when(inline, |row| {
                    row.child(
                        Button::new(SharedString::from(format!("t3-reply-{id}")))
                            .outline()
                            .small()
                            .label(if composer.is_some() {
                                "Close reply"
                            } else {
                                "Reply"
                            })
                            .on_click(
                                cx.listener(move |host: &mut H, _, _, cx| toggle(host, &id, cx)),
                            ),
                    )
                })
                .when_some(identity.filter(|_| !inline), |row, identity| {
                    row.child(
                        Button::new(SharedString::from(format!("t3-reply-open-{link_id}")))
                            .outline()
                            .small()
                            .label("Open in T3")
                            .on_click(cx.listener(move |host: &mut H, _, _, cx| {
                                if let Err(error) = crate::project::desktop::open_thread_at(
                                    &identity,
                                    &link_id,
                                    origin.as_deref(),
                                    cx,
                                ) {
                                    host.set_link_notice(format!("{error:#}"));
                                    cx.notify();
                                }
                            })),
                    )
                }),
        )
        .when_some(composer, |row, composer| row.child(composer))
}

pub(super) fn can_reply<H: Host>(host: &H, entry: &T3Entry) -> bool {
    entry.peer.is_none()
        && host.session_directory().is_some()
        && host
            .navigation()
            .t3
            .client
            .as_ref()
            .is_some_and(|client| client.can_operate())
}

fn toggle<H: Host>(host: &mut H, id: &str, cx: &mut Context<H>) {
    let directory = &host.navigation().t3;
    if directory
        .dashboard
        .reply
        .as_ref()
        .is_some_and(|reply| reply.read(cx).thread_id == id)
    {
        host.navigation_mut().t3.dashboard.reply = None;
        cx.notify();
        return;
    }
    let Some(thread) = directory
        .active_entry()
        .filter(|entry| can_reply(host, entry))
        .and_then(|entry| {
            directory
                .threads_for(entry)
                .find(|thread| thread.id == id && waiting(thread))
        })
        .cloned()
    else {
        return;
    };
    let Some(state) = host.session_directory().map(Path::to_path_buf) else {
        return;
    };
    let weak = cx.entity().downgrade();
    let reply = cx.new(|cx| {
        let mut chat = new_chat(thread, directory, false, weak, cx);
        chat.enable_reply(&state, cx);
        chat
    });
    host.navigation_mut().t3.dashboard.reply = Some(reply);
    cx.notify();
}

/// An open item of `ops/oleg-questions.md`: «[source] text (#123)» shows as
/// the text with «source · #123» under it.
fn question_parts(title: &str) -> (String, Vec<String>) {
    let mut text = title.trim();
    let mut meta = Vec::new();
    if let Some(rest) = text.strip_prefix('[') {
        if let Some((source, rest)) = rest.split_once(']') {
            if !source.trim().is_empty() {
                meta.push(source.trim().to_owned());
            }
            text = rest.trim_start();
        }
    }
    if let Some(open) = text.rfind(" (#") {
        let issue = &text[open + 2..];
        if issue.ends_with(')')
            && issue[1..issue.len() - 1]
                .chars()
                .all(|c| c.is_ascii_digit())
        {
            meta.push(issue[..issue.len() - 1].to_owned());
            text = &text[..open];
        }
    }
    // Inline code marks are markdown, not part of the question.
    (text.replace('`', ""), meta)
}

pub(super) fn question_row<H: Host>(
    index: usize,
    title: &str,
    _path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let question = title.to_owned();
    let (text, meta) = question_parts(title);
    item_row(
        Some(pill("decide", Tone::Warning, cx)),
        text,
        Some(meta.join(" · ")),
        cx,
    )
    .child(
        Button::new(SharedString::from(format!("t3-question-reply-{index}")))
            .outline()
            .small()
            .label("Reply")
            .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                draft_question(host, &question, window, cx)
            })),
    )
}

/// A line of `## Open` already settled in place, listed under «Earlier»:
/// muted, no Reply.
pub(super) fn answered_question_row<H: Host>(title: &str, cx: &mut Context<H>) -> impl IntoElement {
    let (text, meta) = question_parts(title);
    item_row(
        Some(pill("answered", Tone::Neutral, cx)),
        text,
        Some(meta.join(" · ")),
        cx,
    )
}

fn draft_question<H: Host>(host: &mut H, question: &str, window: &mut Window, cx: &mut Context<H>) {
    let directory = &host.navigation().t3;
    if directory.active_entry().is_none()
        || !directory
            .dashboard
            .vault_blocks
            .questions
            .as_ref()
            .is_some_and(|questions| questions.items.iter().any(|item| item == question))
    {
        return;
    }
    let notice = draft_in_manager(
        host,
        crate::project::dashboard_answer_draft(question),
        &crate::project::ANSWER_DRAFT_NOTICES,
        window,
        cx,
    );
    host.navigation_mut().t3.dashboard.question_notice = Some(notice.into());
    cx.notify();
}

/// Puts `draft` into the active project's Manager composer (the dashboard
/// Manager pane, or the local native Manager) and shows that pane. Nothing is
/// sent; an existing draft is never replaced. Returns the notice to show.
pub(super) fn draft_in_manager<H: Host>(
    host: &mut H,
    draft: String,
    notices: &'static crate::project::DashboardDraftNotices,
    window: &mut Window,
    cx: &mut Context<H>,
) -> &'static str {
    let directory = &host.navigation().t3;
    let Some(entry) = directory.active_entry() else {
        return notices.unavailable;
    };
    let project = entry.id.clone();
    let origin = directory.origin.clone();
    let local = entry.peer.is_none() && directory.uses_local_manager();
    let manager = directory.dashboard.manager.clone();
    let view = host.project_view().cloned();
    let mut notice = notices.unavailable;
    if let Some(chat) = manager {
        host.show_dashboard_manager(window, cx);
        notice = chat.update(cx, |chat, cx| {
            chat.draft_message(draft, notices, window, cx)
        });
    } else if let Some(view) = view.filter(|_| local) {
        host.show_dashboard_manager(window, cx);
        if view
            .read(cx)
            .environment
            .as_ref()
            .map(okilum_t3::Environment::origin)
            == origin
        {
            notice = view.update(cx, |view, cx| {
                view.draft_dashboard_message(&project, draft, notices, window, cx)
            });
        }
    }
    notice
}

#[cfg(test)]
mod question_tests {
    use super::question_parts;

    #[test]
    fn source_and_issue_move_to_the_meta_line() {
        assert_eq!(
            question_parts("[pump] Windows Sync restage (#3317)"),
            (
                "Windows Sync restage".into(),
                vec!["pump".into(), "#3317".into()]
            )
        );
        assert_eq!(
            question_parts("Plain question"),
            ("Plain question".into(), vec![])
        );
        assert_eq!(
            question_parts("Ship `okilum-pdf` (#3416)"),
            ("Ship okilum-pdf".into(), vec!["#3416".into()])
        );
        assert_eq!(
            question_parts("Keep (#notes) as text"),
            ("Keep (#notes) as text".into(), vec![])
        );
    }
}

pub(super) mod topic;
