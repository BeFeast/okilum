use super::*;
use gpui_component::input::{Textarea, TextareaState};
use okilum_core::control_plane::{view, FoldedItem, Item, Kind, Reply, Status};
use okilum_t3::{
    actions::{DispatchMode, Intent, Journal, Record, TopicAnswer},
    stream::NativeClient,
    Environment, ServerIdentity,
};
use serde_json::json;
use std::collections::BTreeMap;

type Target = (Arc<NativeClient>, ServerIdentity);

/// A window's view of the durable outbox, independent of the open project or
/// topic. The directory's native shell connection drives reconnect retries.
pub(in crate::reader_project_navigation::t3_picker) struct TopicReplies {
    journal: Journal,
    alias: String,
    target: Option<Target>,
    records: Vec<Record>,
    errors: BTreeMap<String, String>,
    connection_error: Option<String>,
    inputs: BTreeMap<String, Entity<TextareaState>>,
    busy: bool,
    flush_on_finish: bool,
    loaded: bool,
}

impl TopicReplies {
    pub(in crate::reader_project_navigation::t3_picker) fn new(
        state: &Path,
        environment: &Environment,
        vault: &Path,
        cx: &mut Context<Self>,
    ) -> Self {
        let journal = Journal::topic_answers(state, environment, vault);
        let load = journal.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { load.records() })
                .await;
            let _ = this.update(cx, |outbox, cx| {
                match result {
                    Ok(records) => {
                        outbox.records = records;
                        outbox.loaded = true;
                    }
                    Err(error) => outbox.connection_error = Some(format!("{error:#}")),
                }
                outbox.flush(cx);
                cx.notify();
            });
        })
        .detach();
        Self {
            journal,
            alias: environment.alias.clone(),
            target: None,
            records: Vec::new(),
            errors: BTreeMap::new(),
            connection_error: None,
            inputs: BTreeMap::new(),
            busy: false,
            flush_on_finish: false,
            loaded: false,
        }
    }

    pub(in crate::reader_project_navigation::t3_picker) fn connect(
        &mut self,
        target: Option<Target>,
        cx: &mut Context<Self>,
    ) {
        self.target = target;
        if self.target.is_some() {
            self.flush(cx);
        }
        cx.notify();
    }

    fn record(&self, item_id: &str) -> Option<&Record> {
        self.records.iter().find(|record| {
            record
                .topic_answer
                .as_ref()
                .is_some_and(|answer| answer.item_id == item_id)
        })
    }

    fn prepare(&mut self, item: Item, text: String, cx: &mut Context<Self>) {
        if !self.loaded || self.busy || self.record(&item.id).is_some() || text.trim().is_empty() {
            return;
        }
        let Some((env, thread)) = target(&item) else {
            return;
        };
        let answer = TopicAnswer {
            item_id: item.id.clone(),
            item_revision: item.rev,
            environment_id: env.to_owned(),
            text,
        };
        let thread = thread.to_owned();
        let journal = self.journal.clone();
        let id = item.id.clone();
        self.busy = true;
        self.errors.remove(&id);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    journal.prepare_topic_answer(&thread, answer.clone(), |op| {
                        answer_intent(&item, &answer.text, op)
                    })
                })
                .await;
            let _ = this.update(cx, |outbox, cx| {
                outbox.busy = false;
                match result {
                    Ok(record) => outbox.records.push(record),
                    Err(error) => {
                        outbox.errors.insert(id, format!("{error:#}"));
                    }
                }
                outbox.flush(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some((client, identity)) = self
            .target
            .clone()
            .filter(|(client, _)| client.can_operate())
        else {
            return;
        };
        if self.busy {
            self.flush_on_finish = true;
            return;
        }
        let pending: Vec<_> = self
            .records
            .iter()
            .filter(|record| {
                record.sequence.is_none()
                    && record.topic_answer.as_ref().is_some_and(|answer| {
                        accepts_environment(&answer.environment_id, &identity, &self.alias)
                            && !self.errors.contains_key(&answer.item_id)
                    })
            })
            .cloned()
            .collect();
        if pending.is_empty() {
            return;
        }
        let journal = self.journal.clone();
        self.busy = true;
        self.flush_on_finish = false;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    pending
                        .into_iter()
                        .map(|record| {
                            let result = journal.send(&record, |command| client.dispatch(command));
                            (record, result)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |outbox, cx| {
                outbox.busy = false;
                for (attempt, result) in results {
                    match result {
                        Ok(record) => {
                            if let Some(previous) = outbox.records.iter_mut().find(|record| {
                                record.command.command_id == attempt.command.command_id
                            }) {
                                *previous = record;
                            }
                        }
                        Err(error) => {
                            use okilum_t3::stream::StreamError;
                            if !matches!(
                                error.downcast_ref::<StreamError>(),
                                Some(
                                    StreamError::Unreachable
                                        | StreamError::Closed
                                        | StreamError::Network(_)
                                ) | Some(StreamError::Http(500..=599))
                            ) {
                                let answer = attempt.topic_answer.expect("topic record");
                                outbox.errors.insert(answer.item_id, format!("{error:#}"));
                            }
                        }
                    }
                }
                if std::mem::take(&mut outbox.flush_on_finish) {
                    outbox.flush(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::reader_project_navigation::t3_picker::dashboard) fn controls(
        &mut self,
        item: &Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut controls = v_flex().gap_1().text_sm();
        if let Some(record) = self.record(&item.id) {
            let answer = record.topic_answer.as_ref().expect("topic record");
            controls = controls.child(answer.text.clone());
            if record.sequence.is_none() {
                let id = item.id.clone();
                controls = controls.child(
                    Button::new(SharedString::from(format!("topic-answer-retry-{id}")))
                        .small()
                        .outline()
                        .label("Retry answer")
                        .disabled(self.busy || self.target.is_none())
                        .on_click(cx.listener(move |outbox, _, _, cx| {
                            outbox.errors.remove(&id);
                            outbox.flush(cx);
                            cx.notify();
                        })),
                );
            }
        } else if self.loaded {
            let input = self
                .inputs
                .entry(item.id.clone())
                .or_insert_with(|| {
                    cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .auto_grow(1, 4)
                            .placeholder("Custom answer")
                    })
                })
                .clone();
            let mut options: Vec<_> = item.options.iter().collect();
            options.sort_by_key(|option| !option.recommended);
            let mut buttons = h_flex().flex_wrap().gap_2();
            for (index, option) in options.into_iter().enumerate() {
                let label = option.label.clone();
                let input = input.clone();
                buttons = buttons.child(
                    Button::new(SharedString::from(format!(
                        "topic-answer-{}-{index}",
                        item.id
                    )))
                    .small()
                    .outline()
                    .label(if option.recommended {
                        format!("{label} (recommended)")
                    } else {
                        label.clone()
                    })
                    .on_click(cx.listener(move |_, _, window, cx| {
                        input.update(cx, |state, cx| state.set_value(label.clone(), window, cx));
                    })),
                );
            }
            let item = item.clone();
            controls = controls.child(buttons).child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Textarea::new(&input)))
                    .child(
                        Button::new(SharedString::from(format!("topic-answer-send-{}", item.id)))
                            .small()
                            .label("Send")
                            .disabled(self.busy)
                            .on_click(cx.listener(move |outbox, _, _, cx| {
                                let text = input.read(cx).value().to_string();
                                outbox.prepare(item.clone(), text, cx);
                            })),
                    ),
            );
        } else if self.connection_error.is_none() {
            controls = controls.child("Loading answer…");
        }
        controls
            .when_some(
                self.errors.get(&item.id).or(self.connection_error.as_ref()),
                |controls, error| controls.child(error.clone()),
            )
            .into_any_element()
    }
}

fn accepts_environment(env: &str, identity: &ServerIdentity, alias: &str) -> bool {
    env == identity.environment_id
        || env.eq_ignore_ascii_case(&identity.label)
        || (alias != "app" && env == alias)
}

fn target(item: &Item) -> Option<(&str, &str)> {
    let (env, thread) = match item.reply.as_ref()? {
        Reply::T3Thread { env, thread_id } => (env, thread_id),
        Reply::T3PendingRequest {
            env,
            thread_id,
            request_id,
            question_ids,
        } if !request_id.is_empty() && !question_ids.is_empty() => (env, thread_id),
        _ => return None,
    };
    (!env.trim().is_empty() && !thread.trim().is_empty()).then_some((env, thread))
}

pub(in crate::reader_project_navigation::t3_picker::dashboard) fn can_answer(
    folded: &FoldedItem,
) -> bool {
    let item = &folded.item;
    item.status == Status::Open
        && !view::is_superseded(folded)
        && matches!(item.kind, Kind::Question | Kind::Decision)
        && target(item).is_some()
}

pub(in crate::reader_project_navigation::t3_picker::dashboard) fn delivery_status(
    outbox: &TopicReplies,
    item: &Item,
) -> Option<&'static str> {
    record_status(outbox.record(&item.id)?, item)
}

fn record_status(record: &Record, item: &Item) -> Option<&'static str> {
    let retained = record.topic_answer.as_ref()?;
    let matched = item.status == Status::Answered
        && item.rev > retained.item_revision
        && item
            .answer
            .as_ref()
            .is_some_and(|answer| answer.operation_id == record.operation_id());
    if matched {
        Some("answered")
    } else if record.sequence.is_some() && matches!(item.status, Status::Open | Status::Answered) {
        Some("sent")
    } else if item.status == Status::Open {
        Some("queued")
    } else {
        None
    }
}

fn answer_intent(item: &Item, text: &str, operation_id: &str) -> Intent {
    match item.reply.as_ref() {
        Some(Reply::T3PendingRequest {
            request_id,
            question_ids,
            ..
        }) => Intent::Respond {
            request_id: request_id.clone(),
            decision: None,
            answers: Some(
                question_ids
                    .iter()
                    .map(|id| (id.clone(), json!(text)))
                    .collect(),
            ),
            attachments_by_question_id: Default::default(),
        },
        _ => Intent::message(
            format!(
                "[topic:{} item:{} op:{operation_id}]\n\n{}\n\n{text}",
                item.topic.id, item.id, item.title
            ),
            DispatchMode::QueueAfterActive,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        answer_intent, record_status, Environment, Item, Journal, Path, Status, TopicAnswer,
    };
    use serde_json::json;

    fn item(reply: serde_json::Value) -> Item {
        serde_json::from_value(json!({
            "schema": "control-plane-items/v1",
            "id": "01JEX4Q8T7MZ1W5C0QF4H2N9RA",
            "rev": 1,
            "at": "2026-12-04T11:16:41Z",
            "project": "demo",
            "topic": {"id": "demo/issue-2"},
            "kind": "question",
            "status": "open",
            "blocking": true,
            "title": "Choose release timing",
            "reply": reply
        }))
        .unwrap()
    }

    #[test]
    fn retained_topic_answer_has_a_stable_prefix_and_waits_for_matching_revision() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = || Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let mut item = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let answer = TopicAnswer {
            item_id: item.id.clone(),
            item_revision: item.rev,
            environment_id: "fixture".into(),
            text: "Release on Monday".into(),
        };
        let prepared = journal()
            .prepare_topic_answer("manager", answer.clone(), |op| {
                answer_intent(&item, &answer.text, op)
            })
            .unwrap();
        assert_eq!(record_status(&prepared, &item), Some("queued"));
        let reopened = journal().records().unwrap().pop().unwrap();
        assert_eq!(prepared, reopened);
        assert_eq!(
            journal()
                .prepare_topic_answer("manager", answer, |_| {
                    panic!("an existing item must keep its original intent")
                })
                .unwrap(),
            reopened
        );
        let expected = format!(
            "[topic:demo/issue-2 item:{} op:{}]\n\nChoose release timing\n\nRelease on Monday",
            item.id,
            reopened.operation_id()
        );
        assert!(journal()
            .send(&reopened, |command| {
                assert_eq!(command.wire().unwrap()["text"], expected);
                Err(okilum_t3::stream::StreamError::Closed)
            })
            .is_err());
        let sent = journal()
            .send(&reopened, |command| {
                assert_eq!(command, &prepared.command);
                Ok(42)
            })
            .unwrap();
        assert_eq!(
            journal()
                .send(&reopened, |_| panic!("acknowledged reply resent"))
                .unwrap(),
            sent
        );
        assert_eq!(record_status(&sent, &item), Some("sent"));

        item.rev += 1;
        item.status = Status::Answered;
        item.answer = Some(okilum_core::control_plane::Answer {
            text: None,
            at: None,
            via: okilum_core::control_plane::Via::Okilum,
            operation_id: "different-operation".into(),
        });
        assert_eq!(record_status(&sent, &item), Some("sent"));
        item.answer.as_mut().unwrap().operation_id = sent.operation_id().into();
        assert_eq!(record_status(&sent, &item), Some("answered"));
    }

    #[test]
    fn pending_topic_answer_addresses_the_retained_request_and_question_ids() {
        let item = item(json!({
            "kind": "t3_pending_request",
            "env": "fixture",
            "thread_id": "manager",
            "request_id": "req-1",
            "question_ids": ["first", "second"]
        }));
        let intent = answer_intent(&item, "Confirmed", "op");
        let wire = okilum_t3::actions::Command::new("manager", intent)
            .wire()
            .unwrap();
        assert_eq!(wire["type"], "runtime-request.respond");
        assert_eq!(wire["threadId"], "manager");
        assert_eq!(wire["requestId"], "req-1");
        assert_eq!(
            wire["answers"],
            json!({"first": "Confirmed", "second": "Confirmed"})
        );
    }
}
