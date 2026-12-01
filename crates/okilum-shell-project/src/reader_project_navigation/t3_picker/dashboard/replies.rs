use super::*;

pub(super) fn waiting(thread: &Thread) -> bool {
    !thread.is_settled() && thread.effective_status() == "waiting" && thread.has_pending_user_input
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
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(t3_thread_row::<H>(thread, false, false, now, cx)),
                )
                .when(inline, |row| {
                    row.child(
                        Button::new(SharedString::from(format!("t3-reply-{id}")))
                            .ghost()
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
                            .ghost()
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

fn can_reply<H: Host>(host: &H, entry: &T3Entry) -> bool {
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

pub(super) fn question_row<H: Host>(
    index: usize,
    title: &str,
    path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let question = title.to_owned();
    h_flex()
        .child(div().flex_1().min_w_0().child(t3_dashboard_note_row::<H>(
            format!("t3-question-{index}"),
            title,
            path,
            cx,
        )))
        .child(
            Button::new(SharedString::from(format!("t3-question-reply-{index}")))
                .ghost()
                .small()
                .label("Reply")
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    draft_question(host, &question, window, cx)
                })),
        )
}

fn draft_question<H: Host>(host: &mut H, question: &str, window: &mut Window, cx: &mut Context<H>) {
    let directory = &host.navigation().t3;
    let Some(entry) = directory.active_entry() else {
        return;
    };
    if !directory
        .dashboard
        .vault_blocks
        .questions
        .as_ref()
        .is_some_and(|questions| questions.items.iter().any(|item| item == question))
    {
        return;
    }
    let project = entry.id.clone();
    let origin = directory.origin.clone();
    let view = host.project_view().cloned();
    let mut notice = "Open the project's Manager conversation to draft an answer.";
    if let Some(view) = view.filter(|_| entry.peer.is_none()) {
        host.show_dashboard_manager(window, cx);
        if view
            .read(cx)
            .environment
            .as_ref()
            .map(okilum_t3::Environment::origin)
            == origin
        {
            notice = view.update(cx, |view, cx| {
                view.draft_dashboard_answer(&project, question, window, cx)
            });
        }
    }
    host.navigation_mut().t3.dashboard.question_notice = Some(notice.into());
    cx.notify();
}
