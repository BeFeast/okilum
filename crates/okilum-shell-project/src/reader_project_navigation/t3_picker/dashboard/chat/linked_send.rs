use super::*;
use okilum_t3::{
    chat::{MessageJournal, MessageRecord},
    ManagerGateway,
};

pub(super) struct LinkedSend {
    journal: MessageJournal,
    gateway: Arc<dyn ManagerGateway>,
    pending: Option<MessageRecord>,
    busy: bool,
    error: Option<String>,
    records_loaded: bool,
}

fn pending(journal: &MessageJournal) -> anyhow::Result<Option<MessageRecord>> {
    Ok(journal.records()?.into_iter().find(|r| r.receipt.is_none()))
}

impl LinkedSend {
    pub(super) fn new(
        state: &Path,
        origin: &str,
        environment: &str,
        project: &str,
        thread: &str,
        gateway: Arc<dyn ManagerGateway>,
        cx: &mut Context<Chat>,
    ) -> Self {
        let journal = MessageJournal::linked(state, origin, environment, project, thread);
        let load = journal.clone();
        cx.spawn(async move |chat, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { pending(&load) })
                .await;
            let _ = chat.update(cx, |chat, cx| {
                if let Some(send) = &mut chat.linked_send {
                    send.busy = false;
                    match result {
                        Ok(record) => {
                            send.pending = record;
                            send.records_loaded = true;
                        }
                        Err(error) => send.error = Some(error.to_string()),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        Self {
            journal,
            gateway,
            pending: None,
            busy: true,
            error: None,
            records_loaded: false,
        }
    }
}

impl Chat {
    pub(super) fn dispatch_linked(
        &mut self,
        retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(send), Some(environment), Some(input)) =
            (&mut self.linked_send, &self.linked_environment, &self.input)
        else {
            return;
        };
        if self.loading
            || self.error.is_some()
            || self.peer_error.is_some()
            || send.busy
            || !send.records_loaded
        {
            return;
        }
        let draft = input.read(cx).value().to_string();
        let previous = send.pending.clone();
        if retry != previous.is_some() || (!retry && draft.trim().is_empty()) {
            return;
        }
        let text = previous.as_ref().map_or_else(
            || draft.trim().to_owned(),
            |record| record.message.text.clone(),
        );
        let journal = send.journal.clone();
        let gateway = send.gateway.clone();
        let environment = environment.clone();
        let project = self.project_id.clone();
        let retained_draft = self.draft.clone();
        send.busy = true;
        send.error = None;
        cx.spawn_in(window, async move |chat, cx| {
            let sent_text = text.clone();
            let (result, records) = cx
                .background_executor()
                .spawn(async move {
                    let result = (|| {
                        let record = match previous {
                            Some(record) => record,
                            None => journal.prepare_linked(
                                &text,
                                gateway.manager_operation_scope(Some(&environment))?,
                            )?,
                        };
                        journal.send_linked(&*gateway, &environment, &project, &record)
                    })();
                    (result, pending(&journal))
                })
                .await;
            if result.is_ok() {
                if let Some((drafts, key)) = retained_draft {
                    let mut drafts = drafts.borrow_mut();
                    if drafts
                        .get(&key)
                        .is_some_and(|draft| draft.trim() == sent_text)
                    {
                        drafts.remove(&key);
                    }
                }
            }
            let _ = chat.update_in(cx, |chat, window, cx| {
                let Some(send) = &mut chat.linked_send else {
                    return;
                };
                send.busy = false;
                match records {
                    Ok(record) => send.pending = record,
                    Err(error) => {
                        send.records_loaded = false;
                        send.error = Some(error.to_string());
                    }
                }
                if let Err(error) = result {
                    send.error = Some(format!(
                        "{error}. Draft kept. Send manually when reconnected."
                    ));
                } else if let Some(input) = &chat.input {
                    if input.read(cx).value().trim() == sent_text {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                        chat.remember_draft("");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_linked_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.composer_input(window, cx);
        let send = self.linked_send.as_ref().expect("linked composer");
        let ready = !send.busy
            && send.records_loaded
            && !self.loading
            && self.error.is_none()
            && self.peer_error.is_none();
        let pending = send.pending.as_ref().map(|r| r.message.text.clone());
        v_flex()
            .px_3()
            .pb_3()
            .gap_2()
            .when(
                (self.error.is_some() || self.peer_error.is_some())
                    && !input.read(cx).value().is_empty(),
                |row| {
                    row.child(
                        div()
                            .text_sm()
                            .child("Draft kept. Send manually when reconnected."),
                    )
                },
            )
            .when_some(self.peer_error.clone(), |row, error| {
                row.child(div().text_sm().child(error))
            })
            .when_some(send.error.clone(), |row, error| {
                row.child(div().text_sm().child(error))
            })
            .when_some(pending.clone(), |row, text| {
                row.child(
                    div()
                        .text_sm()
                        .child(format!("Awaiting confirmation: {text}")),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .items_end()
                    .child(div().flex_1().min_w_0().child(Textarea::new(&input)))
                    .child(
                        Button::new("t3-linked-manager-send")
                            .small()
                            .label(if pending.is_some() {
                                "Retry same message"
                            } else {
                                "Send"
                            })
                            .disabled(!ready)
                            .on_click(cx.listener(move |chat, _, window, cx| {
                                chat.dispatch_linked(pending.is_some(), window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}
