use super::*;
use gpui_component::input::{Textarea, TextareaState};
use okilum_core::control_plane::{view, Fold, FoldedItem, Item, Kind, Reply, Status};
use okilum_t3::{
    actions::{topic_operation_id, DispatchMode, Intent, Journal, Record, TopicAnswer},
    stream::NativeClient,
    Environment, ServerIdentity,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

type Target = (Arc<NativeClient>, ServerIdentity);

/// A window's view of the durable outbox, independent of the open project or
/// topic. The directory's native shell connection drives reconnect retries.
pub(in crate::reader_project_navigation::t3_picker) struct TopicReplies {
    journal: Journal,
    /// Every flush reloads this vault's item logs and dispatches only answers
    /// whose item revision is still open and unanswered.
    vault: PathBuf,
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
            vault: vault.to_path_buf(),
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

    /// The retained answer this item shows: the one for its current revision,
    /// else an unsent one for an earlier revision (superseded, still visible
    /// until discarded), else, once the item is no longer open, the newest.
    fn record(&self, item: &Item) -> Option<&Record> {
        let mut records: Vec<_> = self
            .records
            .iter()
            .filter(|record| {
                record
                    .topic_answer
                    .as_ref()
                    .is_some_and(|answer| answer.item_id == item.id)
            })
            .collect();
        records.sort_by_key(|record| {
            let answer = record.topic_answer.as_ref().expect("topic record");
            (
                answer.item_revision == item.rev,
                record.sequence.is_none(),
                answer.item_revision,
            )
        });
        let record = *records.last()?;
        let answer = record.topic_answer.as_ref().expect("topic record");
        (answer.item_revision == item.rev
            || record.sequence.is_none()
            || item.status != Status::Open)
            .then_some(record)
    }

    fn discard(&mut self, record: Record, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let journal = self.journal.clone();
        let id = record
            .topic_answer
            .as_ref()
            .map(|answer| answer.item_id.clone())
            .unwrap_or_default();
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let attempt = record.clone();
            let result = cx
                .background_executor()
                .spawn(async move { journal.discard_topic_answer(&attempt) })
                .await;
            let _ = this.update(cx, |outbox, cx| {
                outbox.busy = false;
                match result {
                    Ok(()) => {
                        outbox
                            .records
                            .retain(|kept| kept.command.command_id != record.command.command_id);
                        outbox.errors.remove(&id);
                    }
                    Err(error) => {
                        outbox.errors.insert(id, format!("{error:#}"));
                    }
                }
                if std::mem::take(&mut outbox.flush_on_finish) {
                    outbox.flush(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn prepare(&mut self, item: Item, text: String, cx: &mut Context<Self>) {
        if !self.loaded || self.busy || self.record(&item).is_some() || text.trim().is_empty() {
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
        let operation_id = topic_operation_id(&item.project, &item.topic.id, &item.id, item.rev);
        let journal = self.journal.clone();
        let id = item.id.clone();
        self.busy = true;
        self.errors.remove(&id);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    journal.prepare_topic_answer(&thread, &operation_id, answer.clone(), |op| {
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
        let vault = self.vault.clone();
        self.busy = true;
        self.flush_on_finish = false;
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    // Reconcile with the logs as they are now: another device or
                    // the Assistant may have answered while this one was offline.
                    let fold = okilum_core::control_plane::load_fold(&vault);
                    dispatchable(pending, &fold)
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
        if let Some(record) = self.record(item).cloned() {
            let answer = record.topic_answer.as_ref().expect("topic record");
            let delivery = reconcile(&record, item, false);
            controls = controls.child(answer.text.clone());
            match delivery {
                Delivery::Superseded => {
                    controls = controls.child(
                        "Not sent: this item changed or was answered elsewhere after the answer was queued.",
                    );
                }
                Delivery::Conflict => {
                    controls = controls.child(format!(
                        "Conflict: another device sent a different answer for this revision{}.",
                        item.answer
                            .as_ref()
                            .and_then(|answer| answer.text.as_deref())
                            .map(|text| format!(": «{text}»"))
                            .unwrap_or_default()
                    ));
                }
                _ => {}
            }
            let id = item.id.clone();
            let mut buttons = h_flex().gap_2();
            if delivery == Delivery::Queued {
                let id = id.clone();
                buttons = buttons.child(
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
            if record.sequence.is_none() && delivery != Delivery::Answered {
                buttons = buttons.child(
                    Button::new(SharedString::from(format!("topic-answer-discard-{id}")))
                        .small()
                        .outline()
                        .label("Discard answer")
                        .disabled(self.busy)
                        .on_click(cx.listener(move |outbox, _, _, cx| {
                            outbox.discard(record.clone(), cx);
                        })),
                );
            }
            controls = controls.child(buttons);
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

/// Whether the topic column shows answer controls or a retained answer.
pub(in crate::reader_project_navigation::t3_picker::dashboard) fn has_record(
    outbox: &TopicReplies,
    item: &Item,
) -> bool {
    outbox.record(item).is_some()
}

pub(in crate::reader_project_navigation::t3_picker::dashboard) fn delivery_status(
    outbox: &TopicReplies,
    folded: &FoldedItem,
) -> Option<&'static str> {
    let record = outbox.record(&folded.item)?;
    Some(reconcile(record, &folded.item, view::is_superseded(folded)).label())
}

/// A retained answer against the item's latest folded revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// Unsent, and the same revision is still open: the only dispatchable state.
    Queued,
    /// T3 acknowledged the command; the overseer has not confirmed it yet.
    Sent,
    /// The overseer recorded this operation with this text.
    Answered,
    /// The overseer recorded this operation with another text: a second device
    /// answered the same revision differently and T3 accepted only one.
    Conflict,
    /// Unsent, and the item is no longer this open revision.
    Superseded,
}

impl Delivery {
    fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::Answered => "answered",
            Self::Conflict => "conflict",
            Self::Superseded => "superseded",
        }
    }
}

fn reconcile(record: &Record, item: &Item, superseded: bool) -> Delivery {
    let Some(retained) = record.topic_answer.as_ref() else {
        return Delivery::Superseded;
    };
    if let Some(answer) = item.answer.as_ref().filter(|answer| {
        item.status == Status::Answered
            && item.rev > retained.item_revision
            && answer.operation_id == record.operation_id()
    }) {
        return match answer.text.as_deref() {
            Some(text) if text.trim() != retained.text.trim() => Delivery::Conflict,
            _ => Delivery::Answered,
        };
    }
    if record.sequence.is_some() {
        return Delivery::Sent;
    }
    let same_target = target(item).is_some_and(|(env, thread)| {
        env == retained.environment_id && thread == record.command.thread_id
    });
    if item.status == Status::Open
        && !superseded
        && item.rev == retained.item_revision
        && same_target
    {
        Delivery::Queued
    } else {
        Delivery::Superseded
    }
}

/// The unsent records that may still be dispatched against `fold`. An item
/// missing from the fold (log unreadable, moved) holds its answer back.
fn dispatchable(pending: Vec<Record>, fold: &Fold) -> Vec<Record> {
    pending
        .into_iter()
        .filter(|record| {
            let Some(retained) = record.topic_answer.as_ref() else {
                return false;
            };
            fold.items()
                .filter(|folded| folded.item.id == retained.item_id)
                .max_by_key(|folded| folded.item.rev)
                .is_some_and(|folded| {
                    reconcile(record, &folded.item, view::is_superseded(folded)) == Delivery::Queued
                })
        })
        .collect()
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
        // The message ID derives from the operation too, so every device
        // builds the same command for the same item revision.
        _ => Intent::Message {
            text: format!(
                "[topic:{} item:{} op:{operation_id}]\n\n{}\n\n{text}",
                item.topic.id, item.id, item.title
            ),
            attachments: Vec::new(),
            message_id: format!("okilum-{operation_id}"),
            mode: DispatchMode::QueueAfterActive,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        answer_intent, dispatchable, reconcile, topic_operation_id, Delivery, Environment, Item,
        Journal, Path, Record, Status, TopicAnswer,
    };
    use okilum_core::control_plane::{Answer, Via};

    fn record_status(record: &Record, item: &Item) -> Option<&'static str> {
        Some(reconcile(record, item, false).label())
    }

    fn operation(item: &Item) -> String {
        topic_operation_id(&item.project, &item.topic.id, &item.id, item.rev)
    }

    fn answered(item: &mut Item, operation_id: &str, text: &str, via: Via) {
        item.rev += 1;
        item.status = Status::Answered;
        item.answer = Some(Answer {
            text: Some(text.into()),
            at: None,
            via,
            operation_id: operation_id.into(),
        });
    }

    fn fold_of(item: &Item) -> okilum_core::control_plane::Fold {
        let line = serde_json::to_string(item).unwrap();
        okilum_core::control_plane::fold_logs([(
            "state/dev/demo/ops/items/2026-12.jsonl",
            line.as_bytes(),
        )])
    }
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
        let op = operation(&item);
        let prepared = journal()
            .prepare_topic_answer("manager", &op, answer.clone(), |op| {
                answer_intent(&item, &answer.text, op)
            })
            .unwrap();
        assert_eq!(record_status(&prepared, &item), Some("queued"));
        let reopened = journal().records().unwrap().pop().unwrap();
        assert_eq!(prepared, reopened);
        assert_eq!(
            journal()
                .prepare_topic_answer("manager", &op, answer, |_| {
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

        answered(
            &mut item,
            "different-operation",
            "Release on Monday",
            Via::Okilum,
        );
        assert_eq!(record_status(&sent, &item), Some("sent"));
        item.answer.as_mut().unwrap().operation_id = sent.operation_id().into();
        assert_eq!(record_status(&sent, &item), Some("answered"));
    }

    /// Two devices share the vault (Sync) but not their local state or vault
    /// path. Both answer the same open revision before either sees the other.
    #[test]
    fn two_devices_answering_one_revision_send_one_command_identity() {
        use std::collections::BTreeMap;
        use std::sync::Mutex;
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let item = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let idunn = tempfile::tempdir().unwrap();
        let m4 = tempfile::tempdir().unwrap();
        let devices = [
            Journal::topic_answers(idunn.path(), &environment, Path::new("/home/oleg/vault")),
            Journal::topic_answers(m4.path(), &environment, Path::new("/Users/oleg/vault")),
        ];
        // T3's command receipts: a known command ID returns its first
        // acknowledgement and is not applied again.
        let receipts = Mutex::new(BTreeMap::<String, (serde_json::Value, u64)>::new());
        let applied = Mutex::new(Vec::<serde_json::Value>::new());
        let dispatch = |command: &okilum_t3::actions::Command| {
            let wire = command.wire().unwrap();
            let mut receipts = receipts.lock().unwrap();
            if let Some((_, sequence)) = receipts.get(&command.command_id) {
                return Ok(*sequence);
            }
            let mut applied = applied.lock().unwrap();
            applied.push(wire.clone());
            let sequence = applied.len() as u64;
            receipts.insert(command.command_id.clone(), (wire, sequence));
            Ok(sequence)
        };
        let prepare = |journal: &Journal, text: &str| {
            let answer = TopicAnswer {
                item_id: item.id.clone(),
                item_revision: item.rev,
                environment_id: "fixture".into(),
                text: text.into(),
            };
            journal
                .prepare_topic_answer("manager", &operation(&item), answer.clone(), |op| {
                    answer_intent(&item, &answer.text, op)
                })
                .unwrap()
        };

        // Same text on both devices: one identical command, applied once.
        let first = prepare(&devices[0], "Release on Monday");
        let second = prepare(&devices[1], "Release on Monday");
        assert_eq!(first.command, second.command);
        assert_eq!(
            first.command.wire().unwrap()["messageId"],
            format!("okilum-{}", first.operation_id())
        );
        let sent = [
            devices[0].send(&first, dispatch).unwrap(),
            devices[1].send(&second, dispatch).unwrap(),
        ];
        assert_eq!(applied.lock().unwrap().len(), 1);
        assert_eq!(sent[0].sequence, sent[1].sequence);

        // A different text on another device keeps the same identity, so T3
        // applies nothing new; the overseer's answer then shows it as a
        // conflict on the losing device instead of a confirmation.
        let other = tempfile::tempdir().unwrap();
        let third = Journal::topic_answers(other.path(), &environment, Path::new("/x/vault"));
        let conflicting = prepare(&third, "Defer release");
        assert_eq!(conflicting.command.command_id, first.command.command_id);
        let conflicting = third.send(&conflicting, dispatch).unwrap();
        assert_eq!(applied.lock().unwrap().len(), 1);
        let mut item = item.clone();
        answered(
            &mut item,
            first.operation_id(),
            "Release on Monday",
            Via::Okilum,
        );
        assert_eq!(reconcile(&sent[0], &item, false), Delivery::Answered);
        assert_eq!(reconcile(&conflicting, &item, false), Delivery::Conflict);

        // The same device never retains a second text for the same revision.
        let answer = TopicAnswer {
            item_id: item.id.clone(),
            item_revision: 1,
            environment_id: "fixture".into(),
            text: "Something else".into(),
        };
        assert!(devices[0]
            .prepare_topic_answer("manager", first.operation_id(), answer, |_| {
                panic!("conflicting text must fail closed")
            })
            .is_err());

        // Another revision is another operation.
        let mut revised = item.clone();
        revised.rev = 3;
        assert_ne!(operation(&revised), first.operation_id());
    }

    #[test]
    fn answer_queued_offline_is_not_dispatched_after_the_item_is_answered_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let open = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let answer = TopicAnswer {
            item_id: open.id.clone(),
            item_revision: open.rev,
            environment_id: "fixture".into(),
            text: "Release on Monday".into(),
        };
        let queued = journal
            .prepare_topic_answer("manager", &operation(&open), answer.clone(), |op| {
                answer_intent(&open, &answer.text, op)
            })
            .unwrap();
        assert_eq!(dispatchable(vec![queued.clone()], &fold_of(&open)).len(), 1);
        // An item missing from the latest fold holds the answer back.
        assert!(dispatchable(vec![queued.clone()], &Default::default()).is_empty());

        // The Assistant answered while this device was offline.
        let mut by_assistant = open.clone();
        answered(
            &mut by_assistant,
            "assistant-op",
            "Defer release",
            Via::Assistant,
        );
        assert!(dispatchable(vec![queued.clone()], &fold_of(&by_assistant)).is_empty());
        assert_eq!(
            reconcile(&queued, &by_assistant, false),
            Delivery::Superseded
        );

        // Another device sent the same operation already: confirmed, not resent.
        let mut same_op = open.clone();
        answered(
            &mut same_op,
            queued.operation_id(),
            "Release on Monday",
            Via::Okilum,
        );
        assert!(dispatchable(vec![queued.clone()], &fold_of(&same_op)).is_empty());
        assert_eq!(reconcile(&queued, &same_op, false), Delivery::Answered);

        // A newer, still open revision is incompatible with the retained one.
        let mut revised = open.clone();
        revised.rev += 1;
        assert!(dispatchable(vec![queued.clone()], &fold_of(&revised)).is_empty());
        assert_eq!(reconcile(&queued, &revised, false), Delivery::Superseded);

        // Discard removes it for good; a new revision can then be answered.
        let reopened = journal.records().unwrap();
        assert_eq!(reopened, vec![queued.clone()]);
        journal.discard_topic_answer(&queued).unwrap();
        assert!(journal.records().unwrap().is_empty());
    }

    #[test]
    fn an_unsent_answer_for_an_earlier_revision_blocks_a_new_one_until_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let mut item = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let prepare = |item: &Item| {
            let answer = TopicAnswer {
                item_id: item.id.clone(),
                item_revision: item.rev,
                environment_id: "fixture".into(),
                text: "Release on Monday".into(),
            };
            journal.prepare_topic_answer("manager", &operation(item), answer.clone(), |op| {
                answer_intent(item, &answer.text, op)
            })
        };
        let old = prepare(&item).unwrap();
        item.rev += 1;
        assert!(prepare(&item).is_err());
        journal.discard_topic_answer(&old).unwrap();
        let new = prepare(&item).unwrap();
        assert_ne!(new.command.command_id, old.command.command_id);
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
