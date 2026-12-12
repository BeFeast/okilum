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
    checked_message: Option<String>,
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
            checked_message: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LinkedAction {
    Send,
    Retry,
    Check,
    Confirm,
    Discard,
}

/// The composer text after a resolved action, or `None` to leave it as is.
/// A delivered message clears an unchanged draft. Discard only clears the
/// pending record: the draft stays for editing or an explicit resend, and an
/// empty composer gets the discarded text back.
fn composer_after(action: LinkedAction, composer: &str, sent: &str) -> Option<String> {
    if action == LinkedAction::Discard {
        composer.trim().is_empty().then(|| sent.to_owned())
    } else {
        (composer.trim() == sent).then(String::new)
    }
}

enum LinkedOutcome {
    Resolved,
    Checked(bool),
}

impl Chat {
    pub(super) fn dispatch_linked(
        &mut self,
        retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.linked_action(
            if retry {
                LinkedAction::Retry
            } else {
                LinkedAction::Send
            },
            window,
            cx,
        );
    }

    fn linked_action(&mut self, action: LinkedAction, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(send), Some(environment), Some(input)) =
            (&mut self.linked_send, &self.linked_environment, &self.input)
        else {
            return;
        };
        if send.busy || !send.records_loaded {
            return;
        }
        if action == LinkedAction::Send && send.pending.is_some() {
            send.error = Some("Resolve the pending send before sending another message.".into());
            cx.notify();
            return;
        }
        let dispatch = matches!(action, LinkedAction::Send | LinkedAction::Retry);
        if dispatch && (self.loading || self.error.is_some() || self.peer_error.is_some()) {
            return;
        }
        let draft = input.read(cx).value().to_string();
        let previous = send.pending.clone();
        if action == LinkedAction::Send {
            if draft.trim().is_empty() {
                return;
            }
        } else if previous.is_none() {
            return;
        }
        if action == LinkedAction::Confirm
            && previous.as_ref().map(|r| &r.message.client_request_id)
                != send.checked_message.as_ref()
        {
            return;
        }
        let text = previous.as_ref().map_or_else(
            || draft.trim().to_owned(),
            |record| record.message.text.clone(),
        );
        let checked_id = previous
            .as_ref()
            .map(|r| r.message.client_request_id.clone());
        let journal = send.journal.clone();
        let gateway = send.gateway.clone();
        let environment = environment.clone();
        let project = self.project_id.clone();
        let retained_draft = self.draft.clone();
        send.busy = true;
        send.error = None;
        send.checked_message = None;
        cx.spawn_in(window, async move |chat, cx| {
            let sent_text = text.clone();
            let (result, records) = cx.background_executor().spawn(async move {
                let result = match action {
                    LinkedAction::Send | LinkedAction::Retry => journal
                        .send_linked(&*gateway, &environment, &project, &text, previous.as_ref())
                        .map(|_| LinkedOutcome::Resolved),
                    LinkedAction::Check => gateway
                        .linked_message_visible(&environment, &project, previous.as_ref().unwrap())
                        .map(LinkedOutcome::Checked).map_err(Into::into),
                    LinkedAction::Confirm | LinkedAction::Discard => journal
                        .clear_linked(previous.as_ref().unwrap())
                        .map(|_| LinkedOutcome::Resolved),
                };
                (result, pending(&journal))
            }).await;
            if action != LinkedAction::Discard && matches!(&result, Ok(LinkedOutcome::Resolved)) {
                if let Some((drafts, key)) = retained_draft {
                    let mut drafts = drafts.borrow_mut();
                    if drafts.get(&key).is_some_and(|draft| draft.trim() == sent_text) {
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
                match result {
                    Err(error) if dispatch && send.records_loaded && send.pending.is_none() => {
                        send.error = Some(format!("{error}. Draft kept. Send manually when reconnected."));
                    }
                    Err(error) => send.error = Some(error.to_string()),
                    Ok(LinkedOutcome::Checked(true)) => {
                        send.checked_message = checked_id;
                        send.error = Some("A matching message is visible in this Manager thread. Confirm if it is yours.".into());
                    }
                    Ok(LinkedOutcome::Checked(false)) => {
                        send.error = Some("No matching recent message in this Manager thread. Check T3 before discarding.".into());
                    }
                    Ok(LinkedOutcome::Resolved) => {
                        if let Some(input) = &chat.input {
                            let composer = input.read(cx).value().to_string();
                            if let Some(value) = composer_after(action, &composer, &sent_text) {
                                input.update(cx, |input, cx| input.set_value(&value, window, cx));
                                chat.remember_draft(&value);
                            }
                        }
                    }
                }
                cx.notify();
            });
        }).detach();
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
        let checked = send
            .pending
            .as_ref()
            .is_some_and(|r| send.checked_message.as_ref() == Some(&r.message.client_request_id));
        let recovery_ready = !send.busy && send.records_loaded;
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
            .when(pending.is_some(), |row| {
                row.child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("linked-delivered-clear")
                                .small()
                                .outline()
                                .disabled(!recovery_ready)
                                .label(if checked {
                                    "Confirm delivered"
                                } else {
                                    "Delivered — clear"
                                })
                                .on_click(cx.listener(move |chat, _, window, cx| {
                                    chat.linked_action(
                                        if checked {
                                            LinkedAction::Confirm
                                        } else {
                                            LinkedAction::Check
                                        },
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("linked-discard-pending")
                                .small()
                                .outline()
                                .disabled(!recovery_ready)
                                .label("Discard")
                                .on_click(cx.listener(|chat, _, window, cx| {
                                    chat.linked_action(LinkedAction::Discard, window, cx);
                                })),
                        ),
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

#[cfg(test)]
mod tests {
    use super::{composer_after, LinkedAction};

    #[test]
    fn discard_keeps_an_unchanged_draft_for_an_explicit_resend() {
        let pending = "Please confirm the build";
        assert_eq!(
            composer_after(LinkedAction::Discard, pending, pending),
            None
        );
        assert_eq!(
            composer_after(LinkedAction::Discard, &format!("{pending}\n"), pending),
            None
        );
    }

    #[test]
    fn discard_keeps_an_edited_draft() {
        assert_eq!(
            composer_after(
                LinkedAction::Discard,
                "Please confirm the release build",
                "Please confirm the build"
            ),
            None
        );
    }

    #[test]
    fn discard_restores_the_pending_text_into_an_empty_composer() {
        let pending = "Please confirm the build";
        assert_eq!(
            composer_after(LinkedAction::Discard, "  ", pending).as_deref(),
            Some(pending)
        );
    }

    #[test]
    fn delivery_clears_only_an_unchanged_draft() {
        let sent = "Please confirm the build";
        for action in [
            LinkedAction::Send,
            LinkedAction::Retry,
            LinkedAction::Confirm,
        ] {
            assert_eq!(composer_after(action, sent, sent).as_deref(), Some(""));
            assert_eq!(composer_after(action, "Edited", sent), None);
        }
    }
}
