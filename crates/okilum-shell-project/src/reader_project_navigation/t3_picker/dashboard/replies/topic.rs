use super::*;
use gpui_component::input::{Textarea, TextareaState};
use okilum_core::control_plane::{view, Fold, FoldedItem, Item, Kind, Reply, Status};
use okilum_t3::{
    actions::{topic_operation_id, DispatchMode, Intent, Journal, Record, State, TopicAnswer},
    stream::{NativeClient, StreamError},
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
    /// Failures that need the user: the next flush skips these items.
    errors: BTreeMap<String, String>,
    /// Why the last flush held an answer back; re-checked on every flush.
    held: BTreeMap<String, String>,
    connection_error: Option<String>,
    /// Drafts per item revision: a new revision starts with an empty field,
    /// so Send never pairs an old draft with the revision rendered now.
    inputs: BTreeMap<(String, u64), Entity<TextareaState>>,
    /// The option a button put in the field, by its index in the item's
    /// options, with the label it wrote. Send uses the index only while the
    /// field still holds exactly that label; labels never identify options.
    chosen: BTreeMap<(String, u64), (usize, String)>,
    /// «Resend answer» clicks: command ID -> the item revision shown then.
    /// An unconfirmed answer whose item changed is dispatched only against
    /// that revision, and only once per click.
    resend: BTreeMap<String, u64>,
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
            held: BTreeMap::new(),
            connection_error: None,
            inputs: BTreeMap::new(),
            chosen: BTreeMap::new(),
            resend: BTreeMap::new(),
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
                record.topic_answer.as_ref().is_some_and(|answer| {
                    answer.item_id == item.id
                        && (!record.discarded || answer.item_revision == item.rev)
                })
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
                    Ok(tombstone) => {
                        outbox
                            .records
                            .retain(|kept| kept.command.command_id != record.command.command_id);
                        outbox.records.extend(tombstone);
                        outbox.errors.remove(&id);
                        outbox.held.remove(&id);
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

    fn prepare(&mut self, item: Item, text: String, choice: Option<usize>, cx: &mut Context<Self>) {
        if !self.loaded || self.busy || self.record(&item).is_some() || text.trim().is_empty() {
            return;
        }
        let Some((env, thread)) = target(&item) else {
            return;
        };
        let id = item.id.clone();
        // A pending request is answered against its live question contract,
        // so it needs the connection now; a thread message can wait offline.
        let live = match item.reply {
            Some(Reply::T3PendingRequest { .. }) => {
                match self.target.clone().filter(|(client, identity)| {
                    client.can_operate() && accepts_environment(env, identity, &self.alias)
                }) {
                    Some((client, _)) => Some(client),
                    None => {
                        self.errors
                            .insert(id, "Connect to T3 to answer this request.".into());
                        cx.notify();
                        return;
                    }
                }
            }
            _ => None,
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
        self.busy = true;
        self.errors.remove(&id);
        self.held.remove(&id);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let intent = match &live {
                        Some(client) => {
                            let state = client.thread_action_state(&thread)?;
                            Some(
                                pending_answer(&state, &item, &answer.text, choice)
                                    .map_err(anyhow::Error::msg)?,
                            )
                        }
                        None => None,
                    };
                    journal.prepare_topic_answer(&thread, &operation_id, answer.clone(), |op| {
                        intent.unwrap_or_else(|| answer_intent(&item, &answer.text, op))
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
                    && !record.discarded
                    && !record.rejected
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
        let resend = std::mem::take(&mut self.resend);
        self.busy = true;
        self.flush_on_finish = false;
        cx.spawn(async move |this, cx| {
            let (results, retained) = cx
                .background_executor()
                .spawn(async move {
                    let results = deliver(
                        pending,
                        &resend,
                        || okilum_core::control_plane::load_fold(&vault),
                        |record| {
                            let state = client.thread_action_state(&record.command.thread_id)?;
                            Ok(state.allows(&record.command.intent))
                        },
                        |record, guard| {
                            journal.send_guarded(record, guard, |command| client.dispatch(command))
                        },
                    );
                    // A dispatch that may have started is persisted as such;
                    // show that state, not the pre-send record.
                    (results, journal.records().ok())
                })
                .await;
            let _ = this.update(cx, |outbox, cx| {
                outbox.busy = false;
                for (attempt, outcome) in results {
                    let id = attempt.topic_answer.expect("topic record").item_id;
                    outbox.held.remove(&id);
                    match outcome {
                        Outcome::Skipped => {}
                        Outcome::Held(reason) => {
                            outbox.held.insert(id, reason);
                        }
                        Outcome::Refused(reason) => {
                            outbox.errors.insert(id, reason);
                        }
                        Outcome::Sent(sent) => match *sent {
                            Ok(record) => {
                                if let Some(previous) = outbox.records.iter_mut().find(|record| {
                                    record.command.command_id == attempt.command.command_id
                                }) {
                                    *previous = record;
                                }
                            }
                            Err(error) => {
                                if let Some(disk) = retained.as_ref().and_then(|records| {
                                    records.iter().find(|record| {
                                        record.command.command_id == attempt.command.command_id
                                    })
                                }) {
                                    if let Some(previous) =
                                        outbox.records.iter_mut().find(|record| {
                                            record.command.command_id == attempt.command.command_id
                                        })
                                    {
                                        *previous = disk.clone();
                                    }
                                }
                                if !matches!(
                                    error.downcast_ref::<StreamError>(),
                                    Some(
                                        StreamError::Unreachable
                                            | StreamError::Closed
                                            | StreamError::Network(_)
                                    ) | Some(StreamError::Http(500..=599))
                                ) {
                                    outbox.errors.insert(id, format!("{error:#}"));
                                }
                            }
                        },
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
                Delivery::Unconfirmed => {
                    controls = controls.child(
                        "Delivery unconfirmed: T3 may already have this answer. Okilum retries the same answer until T3 confirms it.",
                    );
                }
                Delivery::Changed => {
                    controls = controls.child(
                        "Delivery unconfirmed: T3 may already have this answer, and the item changed after it was sent. Okilum keeps it and does not send it again on its own.",
                    );
                    controls = controls.child(if resendable(&record, item, false) {
                        "Sending it again uses the same command: T3 keeps one copy, and if it never received it, the answer is delivered for the revision shown. Otherwise answer in T3."
                    } else {
                        "Answer in T3."
                    });
                }
                Delivery::Refused => {
                    controls = controls.child(
                        "T3 refused this answer; it was not delivered. Discard it and answer in T3.",
                    );
                }
                Delivery::Discarded => {
                    controls = controls.child(
                        "Discarded. T3 may already have this answer, so this revision cannot be answered here again; answer it in T3.",
                    );
                }
                _ => {}
            }
            let id = item.id.clone();
            let mut buttons = h_flex().gap_2();
            if matches!(delivery, Delivery::Queued | Delivery::Unconfirmed) {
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
            if delivery == Delivery::Changed && resendable(&record, item, false) {
                let id = id.clone();
                let command = record.command.command_id.clone();
                let revision = item.rev;
                buttons = buttons.child(
                    Button::new(SharedString::from(format!("topic-answer-resend-{id}")))
                        .small()
                        .outline()
                        .label("Resend answer")
                        .disabled(self.busy || self.target.is_none())
                        .on_click(cx.listener(move |outbox, _, _, cx| {
                            outbox.errors.remove(&id);
                            outbox.resend.insert(command.clone(), revision);
                            outbox.flush(cx);
                            cx.notify();
                        })),
                );
            }
            // An answer that may have reached T3 is settled by retrying it,
            // never replaced, whatever revision the item has now. Only T3's
            // explicit refusal, persisted in the journal, lets it be discarded
            // (as a tombstone); the journal checks that again under its lock.
            if record.sequence.is_none() && discardable(delivery) {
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
        } else if self.loaded && !inline_send(item) {
            controls = controls.child(
                "Answer in T3: this request asks several questions, and one field cannot answer them.",
            );
        } else if self.loaded {
            self.inputs
                .retain(|(id, rev), _| *id != item.id || *rev == item.rev);
            let input = self
                .inputs
                .entry((item.id.clone(), item.rev))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .auto_grow(1, 4)
                            .placeholder("Custom answer")
                    })
                })
                .clone();
            self.chosen
                .retain(|(id, rev), _| *id != item.id || *rev == item.rev);
            let key = (item.id.clone(), item.rev);
            // `index` is the option's position in the item, kept through the
            // display sort so the choice never depends on label text.
            let mut options: Vec<_> = item.options.iter().enumerate().collect();
            options.sort_by_key(|(_, option)| !option.recommended);
            let mut buttons = h_flex().flex_wrap().gap_2();
            for (index, option) in options {
                let label = option.label.clone();
                let input = input.clone();
                let key = key.clone();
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
                    .on_click(cx.listener(move |outbox, _, window, cx| {
                        input.update(cx, |state, cx| state.set_value(label.clone(), window, cx));
                        outbox.chosen.insert(key.clone(), (index, label.clone()));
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
                                let choice = outbox
                                    .chosen
                                    .get(&key)
                                    .filter(|(_, label)| *label == text)
                                    .map(|(index, _)| *index);
                                outbox.prepare(item.clone(), text, choice, cx);
                            })),
                    ),
            );
        } else if self.connection_error.is_none() {
            controls = controls.child("Loading answer…");
        }
        controls
            .when_some(
                self.errors
                    .get(&item.id)
                    .or(self.held.get(&item.id))
                    .or(self.connection_error.as_ref()),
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

/// Whether one text field represents the whole reply. A thread message
/// always does. A pending request does only with exactly one question; its
/// live contract is checked again before anything is retained.
fn inline_send(item: &Item) -> bool {
    match item.reply.as_ref() {
        Some(Reply::T3PendingRequest { question_ids, .. }) => question_ids.len() == 1,
        _ => true,
    }
}

pub(in crate::reader_project_navigation::t3_picker::dashboard) fn can_answer(
    folded: &FoldedItem,
) -> bool {
    let item = &folded.item;
    item.status == Status::Open
        && !view::is_superseded(folded)
        && matches!(item.kind, Kind::Question | Kind::Decision)
        && item.options_problem.is_none()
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
    /// Unsent, and the same revision is still open: dispatchable.
    Queued,
    /// Like `Queued`, but a dispatch has started without an acknowledgement:
    /// T3 may hold it, so only a retry of the same command can settle it.
    Unconfirmed,
    /// T3 acknowledged the command; the overseer has not confirmed it yet.
    Sent,
    /// The overseer recorded this operation with this text.
    Answered,
    /// The overseer recorded this operation with another text: a second device
    /// answered the same revision differently and T3 accepted only one.
    Conflict,
    /// Unsent, and the item is no longer this open revision.
    Superseded,
    /// Discarded after a dispatch had started: never sent again, and this
    /// revision cannot be answered here.
    Discarded,
    /// Dispatch started without an acknowledgement, and the item is no
    /// longer that open revision. Never dispatched automatically, never
    /// discardable; only an explicit resend against the shown revision, or
    /// the overseer recording the operation, settles it.
    Changed,
    /// T3 explicitly refused the command: discardable.
    Refused,
}

/// Whether «Discard answer» is offered. Never for an answer T3 may hold.
fn discardable(delivery: Delivery) -> bool {
    matches!(
        delivery,
        Delivery::Queued | Delivery::Superseded | Delivery::Refused
    )
}

fn same_target(record: &Record, item: &Item) -> bool {
    record.topic_answer.as_ref().is_some_and(|retained| {
        target(item).is_some_and(|(env, thread)| {
            env == retained.environment_id && thread == record.command.thread_id
        })
    })
}

/// Whether an unconfirmed answer may be resent to the item as it is now.
fn resendable(record: &Record, item: &Item, superseded: bool) -> bool {
    item.status == Status::Open && !superseded && same_target(record, item)
}

impl Delivery {
    fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Unconfirmed => "unconfirmed",
            Self::Sent => "sent",
            Self::Answered => "answered",
            Self::Conflict => "conflict",
            Self::Superseded => "superseded",
            Self::Discarded => "discarded",
            Self::Changed => "unconfirmed",
            Self::Refused => "refused",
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
    if record.discarded {
        return Delivery::Discarded;
    }
    if record.rejected {
        return Delivery::Refused;
    }
    let current = item.rev == retained.item_revision && resendable(record, item, superseded);
    match (record.dispatch_started, current) {
        (true, true) => Delivery::Unconfirmed,
        (true, false) => Delivery::Changed,
        (false, true) => Delivery::Queued,
        (false, false) => Delivery::Superseded,
    }
}

/// What one flush did with one retained answer.
enum Outcome {
    /// Not dispatchable against the latest logs (answered, revised, superseded).
    Skipped,
    /// Kept for a later flush; the logs or T3 cannot establish it yet.
    Held(String),
    /// T3's live request does not accept this answer.
    Refused(String),
    Sent(Box<anyhow::Result<Record>>),
}

/// The logs cannot establish an item's current revision while a line that
/// may belong to it is unreadable: that line may be the newer revision
/// (another device's answer, a revision, or a withdrawal). Only such lines
/// hold the answer (#4146): a bad line of another item, or one without a
/// readable id in another log folder, does not
/// ([`okilum_core::control_plane::Problem::affects`]). When the item is not
/// in the fold at all, any line without a readable id, or one of this item,
/// may be it.
fn incomplete(record: &Record, fold: &Fold) -> Option<String> {
    let problem = match (record.topic_answer.as_ref(), latest(record, fold)) {
        (_, Some(folded)) => fold.problems_for(folded).next(),
        (Some(retained), None) => fold.problems.iter().find(|problem| {
            problem
                .item_id
                .as_deref()
                .is_none_or(|id| id == retained.item_id)
        }),
        (None, None) => fold.problems.first(),
    }?;
    Some(format!(
        "Held: the item logs cannot be read completely ({}{}: {}); the answer is sent once they can.",
        problem.path,
        problem
            .line
            .map(|line| format!(":{line}"))
            .unwrap_or_default(),
        problem.message
    ))
}

/// The stop a send guard reports: why the answer was not dispatched now.
type Guard<'a> = &'a dyn Fn(&Record) -> Result<(), Outcome>;

/// Delivers retained answers one at a time. The logs are reloaded before
/// each record, and again by the journal's guard under its lock right before
/// the dispatch-started marker, after any live request check and any wait for
/// the lock. A revision, withdrawal or partial line that arrives meanwhile
/// stops the send before anything is written. A pending-request response is
/// checked against T3's live request first, unless T3 may already hold it.
/// `resend` holds explicit «Resend answer» clicks (command ID -> revision).
fn deliver(
    pending: Vec<Record>,
    resend: &BTreeMap<String, u64>,
    load: impl Fn() -> Fold,
    live_allows: impl Fn(&Record) -> anyhow::Result<bool>,
    send: impl Fn(&Record, Guard<'_>) -> anyhow::Result<Result<Record, Outcome>>,
) -> Vec<(Record, Outcome)> {
    pending
        .into_iter()
        .map(|record| {
            let confirmed = resend.get(&record.command.command_id).copied();
            let outcome = match check(&record, &load(), confirmed) {
                Err(outcome) => outcome,
                Ok(()) => {
                    let live = (matches!(record.command.intent, Intent::Respond { .. })
                        && !record.dispatch_started)
                        .then(|| live_allows(&record));
                    match live {
                        Some(Ok(false)) => Outcome::Refused(
                            "T3's request no longer accepts this answer; it was not sent. Discard it and answer in T3."
                                .into(),
                        ),
                        Some(Err(error)) => Outcome::Held(format!("Held: {error:#}")),
                        Some(Ok(true)) | None => {
                            let guard = |disk: &Record| {
                                let fold = load();
                                check(disk, &fold, confirmed).map_err(|outcome| match outcome {
                                    Outcome::Skipped => Outcome::Held(changed(disk, &fold)),
                                    other => other,
                                })
                            };
                            match send(&record, &guard) {
                                Ok(Ok(sent)) => Outcome::Sent(Box::new(Ok(sent))),
                                Ok(Err(stop)) => stop,
                                Err(error) => Outcome::Sent(Box::new(Err(error))),
                            }
                        }
                    }
                }
            };
            (record, outcome)
        })
        .collect()
}

/// Whether `record` may be dispatched against `fold`: a complete fold whose
/// latest revision of the item is still the one it was retained for, or, for
/// an explicit resend of an unconfirmed answer, still the revision shown.
fn check(record: &Record, fold: &Fold, confirmed: Option<u64>) -> Result<(), Outcome> {
    if let Some(reason) = incomplete(record, fold) {
        return Err(Outcome::Held(reason));
    }
    if let Some(reason) =
        latest(record, fold).and_then(|folded| folded.item.options_problem.as_ref())
    {
        return Err(Outcome::Held(format!(
            "Held: the item's options cannot be read safely ({reason}); answer it in T3."
        )));
    }
    if dispatchable(record, fold).is_some() {
        return Ok(());
    }
    let (Some(confirmed), Some(folded)) = (confirmed, latest(record, fold)) else {
        return Err(Outcome::Skipped);
    };
    let superseded = view::is_superseded(folded);
    match reconcile(record, &folded.item, superseded) {
        Delivery::Changed
            if folded.item.rev == confirmed && resendable(record, &folded.item, superseded) =>
        {
            Ok(())
        }
        Delivery::Changed => Err(Outcome::Held(format!(
            "Held: the item changed again (now revision {}); review it before resending.",
            folded.item.rev
        ))),
        _ => Err(Outcome::Skipped),
    }
}

/// Why a send that passed its first check was stopped by the guard.
fn changed(record: &Record, fold: &Fold) -> String {
    match latest(record, fold) {
        Some(folded) => {
            let status = format!("{:?}", folded.item.status).to_lowercase();
            format!(
                "Held: the item changed while the answer was being sent (now revision {}, {status}); it was not sent.",
                folded.item.rev
            )
        }
        None => {
            "Held: the item left the logs while the answer was being sent; it was not sent.".into()
        }
    }
}

fn latest<'a>(record: &Record, fold: &'a Fold) -> Option<&'a FoldedItem> {
    let retained = record.topic_answer.as_ref()?;
    fold.items()
        .filter(|folded| folded.item.id == retained.item_id)
        .max_by_key(|folded| folded.item.rev)
}

/// The record's delivery state against `fold`, if it may be dispatched. An
/// item missing from the fold (log unreadable, moved) holds its answer back.
fn dispatchable(record: &Record, fold: &Fold) -> Option<Delivery> {
    if incomplete(record, fold).is_some() {
        return None;
    }
    let folded = latest(record, fold)?;
    Some(reconcile(record, &folded.item, view::is_superseded(folded)))
        .filter(|delivery| matches!(delivery, Delivery::Queued | Delivery::Unconfirmed))
}

/// The response to a pending request with one question, built from T3's live
/// contract: the request must be pending and answerable, a chosen option
/// sends its exact value, a multi-select sends a one-element array, and a
/// custom text needs a question that allows one. Anything else is answered in
/// T3, never approximated.
fn pending_answer(
    state: &State,
    item: &Item,
    text: &str,
    choice: Option<usize>,
) -> Result<Intent, String> {
    let Some(Reply::T3PendingRequest {
        request_id,
        question_ids,
        ..
    }) = item.reply.as_ref()
    else {
        return Err("This item is not a pending request.".into());
    };
    let [question_id] = question_ids.as_slice() else {
        return Err("Answer in T3: this request asks several questions.".into());
    };
    let request = state
        .requests
        .iter()
        .find(|request| request.id == *request_id)
        .ok_or("T3 has no pending request with this ID; it may have been answered.")?;
    let questions = request.item["questions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let [question] = questions.as_slice() else {
        return Err("Answer in T3: the live request asks more than one question.".into());
    };
    if question["id"] != question_id.as_str() {
        return Err("The live request asks another question; answer it in T3.".into());
    }
    let text = text.trim();
    let live_options = question["options"].as_array().cloned().unwrap_or_default();
    let value_of = |option: &serde_json::Value| {
        option["value"]
            .as_str()
            .or(option["label"].as_str())
            .map(str::to_owned)
    };
    // An option is identified by its position, never by label text: a label
    // can equal another option's value. The live request must list the same
    // options (count, and the label at that position, as a guard only).
    let option = match choice {
        Some(index) => {
            let shown = item
                .options
                .get(index)
                .ok_or("The chosen option is not in this item; answer in T3.")?;
            let live = live_options
                .get(index)
                .filter(|_| live_options.len() == item.options.len())
                .filter(|live| live["label"].as_str().map(str::trim) == Some(shown.label.trim()))
                .ok_or("T3's options for this request differ from the item's; answer in T3.")?;
            let value = value_of(live).ok_or("T3's option has no value; answer in T3.")?;
            if live_options
                .iter()
                .filter(|option| value_of(option).as_deref() == Some(value.as_str()))
                .count()
                != 1
            {
                return Err("Two of T3's options share this value; answer in T3.".into());
            }
            Some(value)
        }
        None => {
            if live_options.iter().any(|option| {
                option["label"].as_str().map(str::trim) == Some(text)
                    || value_of(option).as_deref().map(str::trim) == Some(text)
            }) {
                return Err(
                    "This text matches one of the listed options; use that option's button instead."
                        .into(),
                );
            }
            None
        }
    };
    let value = match option {
        Some(value)
            if question["multiSelect"] == true
                && request.response_mode.as_deref() != Some("message") =>
        {
            json!([value])
        }
        Some(value) if question["multiSelect"] == true => json!(json!([value]).to_string()),
        Some(value) => json!(value),
        None => json!(text),
    };
    let intent = Intent::Respond {
        request_id: request_id.clone(),
        decision: None,
        answers: Some(BTreeMap::from([(question_id.clone(), value)])),
        attachments_by_question_id: Default::default(),
    };
    if state.allows(&intent) {
        Ok(intent)
    } else if question["allowCustomAnswer"] == false {
        Err("This question accepts only its listed options; choose one or answer in T3.".into())
    } else {
        Err("T3 does not accept this answer for the request now; answer it in T3.".into())
    }
}

fn answer_intent(item: &Item, text: &str, operation_id: &str) -> Intent {
    // The message ID derives from the operation too, so every device builds
    // the same command for the same item revision.
    Intent::Message {
        text: format!(
            "[topic:{} item:{} op:{operation_id}]\n\n{}\n\n{text}",
            item.topic.id, item.id, item.title
        ),
        attachments: Vec::new(),
        message_id: format!("okilum-{operation_id}"),
        mode: DispatchMode::QueueAfterActive,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        answer_intent, can_answer, dispatchable, reconcile, topic_operation_id, Delivery,
        Environment, Item, Journal, Path, Record, Status, TopicAnswer,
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
        assert_eq!(
            dispatchable(&queued, &fold_of(&open)),
            Some(Delivery::Queued)
        );
        // An item missing from the latest fold holds the answer back.
        assert!(dispatchable(&queued, &Default::default()).is_none());

        // The Assistant answered while this device was offline.
        let mut by_assistant = open.clone();
        answered(
            &mut by_assistant,
            "assistant-op",
            "Defer release",
            Via::Assistant,
        );
        assert!(dispatchable(&queued, &fold_of(&by_assistant)).is_none());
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
        assert!(dispatchable(&queued, &fold_of(&same_op)).is_none());
        assert_eq!(reconcile(&queued, &same_op, false), Delivery::Answered);

        // A newer, still open revision is incompatible with the retained one.
        let mut revised = open.clone();
        revised.rev += 1;
        assert!(dispatchable(&queued, &fold_of(&revised)).is_none());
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

    // ---- #3591 review regressions ----

    use super::{deliver, discardable, inline_send, pending_answer, Guard, Outcome, State};
    use okilum_t3::actions::{Intent, Request};
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// `send` for `deliver` without a journal: the guard runs, then `send`.
    fn guarded(
        send: impl Fn(&Record) -> anyhow::Result<Record>,
    ) -> impl Fn(&Record, Guard<'_>) -> anyhow::Result<Result<Record, Outcome>> {
        move |record, guard| {
            Ok(match guard(record) {
                Ok(()) => Ok(send(record)?),
                Err(stop) => Err(stop),
            })
        }
    }

    fn none() -> BTreeMap<String, u64> {
        BTreeMap::new()
    }

    fn pending_item(question_ids: &[&str]) -> Item {
        let mut item = item(json!({
            "kind": "t3_pending_request",
            "env": "fixture",
            "thread_id": "worker",
            "request_id": "req-1",
            "question_ids": question_ids
        }));
        item.options = serde_json::from_value(json!([
            {"key": "a", "label": "Use main", "recommended": true},
            {"key": "b", "label": "Use staging"}
        ]))
        .unwrap();
        item
    }

    fn live(question: serde_json::Value, mode: &str) -> State {
        State {
            ready: true,
            active_run: None,
            can_steer: false,
            requests: vec![Request {
                id: "req-1".into(),
                item: json!({"type": "user_input_request", "requestId": "req-1",
                    "questions": [question]}),
                approval_detail: None,
                answerable: true,
                dismissible: false,
                response_mode: Some(mode.into()),
                reason: None,
            }],
        }
    }

    fn answers(intent: &Intent) -> serde_json::Value {
        okilum_t3::actions::Command::new("worker", intent.clone())
            .wire()
            .unwrap()["answers"]
            .clone()
    }

    /// Finding 3: one field never answers several questions, and the answer
    /// follows T3's live contract (exact option values, multi-select arrays,
    /// no custom text where the question forbids it).
    #[test]
    fn a_pending_request_is_answered_per_its_live_question_contract() {
        let several = pending_item(&["first", "second"]);
        assert!(!inline_send(&several));
        assert!(pending_answer(&State::default(), &several, "Confirmed", None).is_err());
        assert!(inline_send(&pending_item(&["branch"])));

        let one = pending_item(&["branch"]);
        let options = json!([{"label": "Use main", "value": "main"},
                             {"label": "Use staging", "value": "staging"}]);
        let question = json!({"id": "branch", "question": "Which branch?", "options": options});
        // A chosen option sends the option's value, not the label.
        let intent =
            pending_answer(&live(question.clone(), "live"), &one, "Use main", Some(0)).unwrap();
        assert_eq!(answers(&intent), json!({"branch": "main"}));
        // Custom text is allowed unless the question forbids it.
        let intent = pending_answer(
            &live(question.clone(), "live"),
            &one,
            "Use a fix branch",
            None,
        )
        .unwrap();
        assert_eq!(answers(&intent), json!({"branch": "Use a fix branch"}));
        let mut closed = question.clone();
        closed["allowCustomAnswer"] = json!(false);
        assert!(pending_answer(
            &live(closed.clone(), "live"),
            &one,
            "Use a fix branch",
            None
        )
        .is_err());
        assert_eq!(
            answers(&pending_answer(&live(closed, "live"), &one, "Use staging", Some(1)).unwrap()),
            json!({"branch": "staging"})
        );
        // A multi-select sends an array of exact values.
        let mut multi = question.clone();
        multi["multiSelect"] = json!(true);
        multi["allowCustomAnswer"] = json!(false);
        assert_eq!(
            answers(&pending_answer(&live(multi, "live"), &one, "Use main", Some(0)).unwrap()),
            json!({"branch": ["main"]})
        );
        // The live request asking another or several questions: answer in T3.
        let mut renamed = question.clone();
        renamed["id"] = json!("other");
        assert!(pending_answer(&live(renamed, "live"), &one, "Use main", Some(0)).is_err());
        let mut state = live(question.clone(), "live");
        state.requests[0].item["questions"] =
            json!([question.clone(), {"id": "extra", "question": "And?"}]);
        assert!(pending_answer(&state, &one, "Use main", Some(0)).is_err());
        // No live request, or not answerable: nothing is built.
        assert!(pending_answer(&State::default(), &one, "Use main", Some(0)).is_err());
        let mut gone = live(question, "live");
        gone.requests[0].answerable = false;
        assert!(pending_answer(&gone, &one, "Use main", Some(0)).is_err());
    }

    fn line(item: &Item) -> String {
        serde_json::to_string(item).unwrap()
    }

    fn fold(lines: &[(&str, String)]) -> okilum_core::control_plane::Fold {
        okilum_core::control_plane::fold_logs(
            lines.iter().map(|(path, text)| (*path, text.as_bytes())),
        )
    }

    fn queue(journal: &Journal, item: &Item, text: &str) -> Record {
        let answer = TopicAnswer {
            item_id: item.id.clone(),
            item_revision: item.rev,
            environment_id: "fixture".into(),
            text: text.into(),
        };
        journal
            .prepare_topic_answer("manager", &operation(item), answer, |op| {
                answer_intent(item, text, op)
            })
            .unwrap()
    }

    /// Finding 2: a fold with an unreadable line holds every answer, even
    /// though the readable lines still show the old open revision.
    #[test]
    fn an_incomplete_fold_holds_the_answer_instead_of_trusting_the_old_revision() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let open = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let queued = queue(&journal, &open, "Release on Monday");
        let sent = RefCell::new(0);
        let send = |record: &Record| {
            *sent.borrow_mut() += 1;
            Ok(record.clone())
        };
        for logs in [
            // A newer log with a partial line (a Sync write in progress).
            vec![
                ("state/dev/demo/ops/items/2026-12.jsonl", line(&open)),
                (
                    "state/dev/demo/ops/items/2027-01.jsonl",
                    r#"{"schema":"control-plane-items/v1","id":"01JEX4Q8T7MZ1W5C0QF4H2N9RA","rev":2,"#
                        .to_string(),
                ),
            ],
            // A line that is valid JSON but not a valid item.
            vec![(
                "state/dev/demo/ops/items/2026-12.jsonl",
                format!(
                    "{}\n{{\"id\":\"01JEX4Q8T7MZ1W5C0QF4H2N9RA\",\"rev\":2}}",
                    line(&open)
                ),
            )],
        ] {
            let logs = fold(&logs);
            assert!(!logs.problems.is_empty());
            let results = deliver(
                vec![queued.clone()],
                &none(),
                || logs.clone(),
                |_| Ok(true),
                guarded(send),
            );
            assert!(matches!(results[0].1, Outcome::Held(_)));
            assert!(dispatchable(&queued, &logs).is_none());
        }
        // An unreadable log file (a problem without a line) holds it too.
        let mut unreadable = fold(&[("state/dev/demo/ops/items/2026-12.jsonl", line(&open))]);
        unreadable
            .problems
            .push(okilum_core::control_plane::Problem {
                path: "state/dev/demo/ops/items/2027-01.jsonl".into(),
                line: None,
                message: "Permission denied".into(),
                item_id: None,
            });
        let results = deliver(
            vec![queued.clone()],
            &none(),
            || unreadable.clone(),
            |_| Ok(true),
            guarded(send),
        );
        assert!(matches!(results[0].1, Outcome::Held(_)));
        assert_eq!(*sent.borrow(), 0);
        // Positive control: the complete fold sends it.
        let complete = fold(&[("state/dev/demo/ops/items/2026-12.jsonl", line(&open))]);
        let results = deliver(
            vec![queued],
            &none(),
            || complete.clone(),
            |_| Ok(true),
            guarded(send),
        );
        assert!(matches!(results[0].1, Outcome::Sent(ref sent) if sent.is_ok()));
        assert_eq!(*sent.borrow(), 1);
    }

    /// #4146: a bad line of another item, or a line without a readable id in
    /// another project's log folder, no longer holds every answer in the
    /// vault; a keyless line of another item reads and holds nothing.
    #[test]
    fn answers4146_are_held_only_by_lines_that_may_be_their_item() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let open = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let queued = queue(&journal, &open, "Release on Monday");
        let sent = RefCell::new(0);
        let send = |record: &Record| {
            *sent.borrow_mut() += 1;
            Ok(record.clone())
        };
        let own = ("state/dev/demo/ops/items/2026-12.jsonl", line(&open));
        let keyless = r#"{"schema":"control-plane-items/v1","id":"01MA90ZG4SW4PWWDPY9AKSKY0K","rev":1,"at":"2026-12-20T06:07:15Z","project":"launchbay","topic":{"id":"launchbay/t-manager"},"kind":"question","status":"open","blocking":true,"title":"Pick a date","options":[{"label":"Today","recommended":true},{"label":"Tomorrow"}]}"#;
        let other_item =
            r#"{"schema":"control-plane-items/v1","id":"01MA90ZG4SW4PWWDPY9AKSKY0K","rev":2}"#;
        for (others, problems) in [
            (keyless.to_string(), 0),
            (format!("{keyless}\n{other_item}"), 1),
            (format!("{keyless}\nnot json"), 1),
        ] {
            let logs = fold(&[
                own.clone(),
                ("state/dev/launchbay/ops/items/2026-12.jsonl", others),
            ]);
            assert_eq!(logs.problems.len(), problems, "{:?}", logs.problems);
            assert!(dispatchable(&queued, &logs).is_some());
        }
        let logs = fold(&[
            own.clone(),
            (
                "state/dev/launchbay/ops/items/2026-12.jsonl",
                format!("{keyless}\nnot json"),
            ),
        ]);
        let results = deliver(
            vec![queued.clone()],
            &none(),
            || logs.clone(),
            |_| Ok(true),
            guarded(send),
        );
        assert!(matches!(results[0].1, Outcome::Sent(ref sent) if sent.is_ok()));
        assert_eq!(*sent.borrow(), 1);
        // Control: the same bad line in this item's own folder still holds it.
        let logs = fold(&[(own.0, format!("{}\nnot json", own.1))]);
        assert!(dispatchable(&queued, &logs).is_none());
    }

    /// #4146: an item whose options cannot be keyed is read-only.
    #[test]
    fn answers4146_an_item_with_unkeyable_options_is_not_answerable() {
        let open = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        assert!(can_answer(fold_of(&open).items().next().unwrap()));
        let mut value = serde_json::to_value(&open).unwrap();
        value["options"] = json!([{"key": "b", "label": "One"}, {"label": "Two"}]);
        let line = value.to_string();
        let logs = okilum_core::control_plane::fold_logs([(
            "state/dev/demo/ops/items/2026-12.jsonl",
            line.as_bytes(),
        )]);
        let item = logs.items().next().unwrap();
        assert!(item.item.options_problem.is_some());
        assert!(!can_answer(item));
    }

    /// Finding 2: the logs are reloaded before every dispatch in a batch. An
    /// item answered elsewhere while the first record was being sent is not
    /// sent from the stale batch snapshot.
    #[test]
    fn each_dispatch_in_a_batch_rechecks_the_latest_logs() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let first = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let mut second = first.clone();
        second.id = "01JEX4Q8T7MZ1W5C0QF4H2N9RB".into();
        let records = vec![
            queue(&journal, &first, "Release on Monday"),
            queue(&journal, &second, "Use main"),
        ];
        let logs = RefCell::new(vec![line(&first), line(&second)]);
        let sent = RefCell::new(Vec::new());
        let results = deliver(
            records,
            &none(),
            || {
                let text = logs.borrow().join(
                    "
",
                );
                okilum_core::control_plane::fold_logs([(
                    "state/dev/demo/ops/items/2026-12.jsonl",
                    text.as_bytes(),
                )])
            },
            |_| Ok(true),
            guarded(|record| {
                sent.borrow_mut().push(record.command.command_id.clone());
                // The Assistant answers the second item meanwhile.
                let mut by_assistant = second.clone();
                answered(
                    &mut by_assistant,
                    "assistant-op",
                    "Use staging",
                    Via::Assistant,
                );
                logs.borrow_mut().push(line(&by_assistant));
                Ok(record.clone())
            }),
        );
        assert_eq!(sent.borrow().len(), 1);
        assert!(matches!(results[0].1, Outcome::Sent(ref sent) if sent.is_ok()));
        assert!(matches!(results[1].1, Outcome::Skipped));
    }

    /// Finding 2/3: a queued pending-request response is checked against
    /// T3's live request right before dispatch; an answer that may already
    /// be in T3 is retried as is.
    #[test]
    fn a_queued_request_response_is_rechecked_live_before_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let open = pending_item(&["branch"]);
        let question = json!({"id": "branch", "question": "Which branch?",
            "options": [{"label": "Use main", "value": "main"},
                        {"label": "Use staging", "value": "staging"}]});
        let intent = pending_answer(&live(question, "live"), &open, "Use main", Some(0)).unwrap();
        let answer = TopicAnswer {
            item_id: open.id.clone(),
            item_revision: open.rev,
            environment_id: "fixture".into(),
            text: "Use main".into(),
        };
        let queued = journal
            .prepare_topic_answer("worker", &operation(&open), answer, |_| intent)
            .unwrap();
        let logs = fold(&[("state/dev/demo/ops/items/2026-12.jsonl", line(&open))]);
        let never = |_: &Record| -> anyhow::Result<Record> { panic!("refused answer was sent") };
        let refused = deliver(
            vec![queued.clone()],
            &none(),
            || logs.clone(),
            |_| Ok(false),
            guarded(never),
        );
        assert!(matches!(refused[0].1, Outcome::Refused(_)));
        let offline = deliver(
            vec![queued.clone()],
            &none(),
            || logs.clone(),
            |_| Err(anyhow::anyhow!("T3 is unreachable")),
            guarded(never),
        );
        assert!(matches!(offline[0].1, Outcome::Held(_)));
        let mut started = queued;
        started.dispatch_started = true;
        let retried = deliver(
            vec![started],
            &none(),
            || logs.clone(),
            |_| panic!("an answer T3 may hold is retried as is"),
            guarded(|record| Ok(record.clone())),
        );
        assert!(matches!(retried[0].1, Outcome::Sent(ref sent) if sent.is_ok()));
    }

    /// Finding 1: after a lost acknowledgement the answer is `unconfirmed`,
    /// not `queued`: Discard is not offered, and a discard that follows a
    /// refusal leaves the revision unanswerable here.
    #[test]
    fn a_possibly_delivered_answer_is_unconfirmed_and_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = || Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let open = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let queued = queue(&journal(), &open, "Release on Monday");
        assert_eq!(reconcile(&queued, &open, false), Delivery::Queued);
        assert!(journal()
            .send(&queued, |_| Err(okilum_t3::stream::StreamError::Closed))
            .is_err());
        let retained = journal().records().unwrap().pop().unwrap();
        assert_eq!(reconcile(&retained, &open, false), Delivery::Unconfirmed);
        let logs = fold(&[("state/dev/demo/ops/items/2026-12.jsonl", line(&open))]);
        assert_eq!(dispatchable(&retained, &logs), Some(Delivery::Unconfirmed));
        assert!(!discardable(Delivery::Unconfirmed));
        assert!(journal().discard_topic_answer(&retained).is_err());
        // Only T3's explicit refusal makes it discardable.
        assert!(journal()
            .send(&retained, |_| {
                Err(okilum_t3::stream::StreamError::CommandReceiptRejected)
            })
            .is_err());
        let refused = journal().records().unwrap().pop().unwrap();
        assert_eq!(reconcile(&refused, &open, false), Delivery::Refused);
        assert!(discardable(Delivery::Refused));
        assert!(dispatchable(&refused, &logs).is_none());
        let tombstone = journal().discard_topic_answer(&refused).unwrap().unwrap();
        assert_eq!(reconcile(&tombstone, &open, false), Delivery::Discarded);
        assert!(dispatchable(&tombstone, &logs).is_none());
        let answer = TopicAnswer {
            item_id: open.id.clone(),
            item_revision: open.rev,
            environment_id: "fixture".into(),
            text: "Defer release".into(),
        };
        assert!(journal()
            .prepare_topic_answer("manager", &operation(&open), answer, |op| {
                answer_intent(&open, "Defer release", op)
            })
            .is_err());
    }
    fn revised(item: &Item, title: &str) -> Item {
        let mut next = item.clone();
        next.rev += 1;
        next.title = title.into();
        next
    }

    /// #3591 review 105762, finding 1: T3 committed A, the acknowledgement
    /// was lost, then Sync delivered an open rev 2 (a wording correction).
    /// A stays `unconfirmed` (not "Not sent"), is never dispatched on its
    /// own, cannot be discarded, and blocks a new answer for rev 2. An
    /// explicit resend against rev 2 replays A's command ID (T3 returns A's
    /// receipt); a resend confirmed against an older revision is held.
    #[test]
    fn an_unconfirmed_answer_survives_a_new_revision_and_settles_by_its_command_id() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = || Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let open = item(json!({"kind": "t3_thread", "env": "fixture", "thread_id": "manager"}));
        let a = queue(&journal(), &open, "Release on Monday");
        // T3's receipts: a known command ID returns its first sequence.
        let receipts = RefCell::new(BTreeMap::<String, u64>::new());
        let commit = |command: &okilum_t3::actions::Command| {
            let mut receipts = receipts.borrow_mut();
            let next = receipts.len() as u64 + 40;
            *receipts.entry(command.command_id.clone()).or_insert(next)
        };
        assert!(journal()
            .send(&a, |command| {
                commit(command);
                Err(okilum_t3::stream::StreamError::Closed)
            })
            .is_err());
        let retained = journal().records().unwrap().pop().unwrap();

        let rev2 = revised(&open, "Choose release timing (corrected)");
        let logs = RefCell::new(fold(&[(
            "state/dev/demo/ops/items/2026-12.jsonl",
            format!("{}\n{}", line(&open), line(&rev2)),
        )]));
        let delivery = reconcile(&retained, &rev2, false);
        assert_eq!(delivery, Delivery::Changed);
        assert_eq!(delivery.label(), "unconfirmed");
        assert!(!discardable(delivery));
        assert!(journal().discard_topic_answer(&retained).is_err());
        let b = TopicAnswer {
            item_id: rev2.id.clone(),
            item_revision: rev2.rev,
            environment_id: "fixture".into(),
            text: "Defer release".into(),
        };
        assert!(journal()
            .prepare_topic_answer("manager", &operation(&rev2), b, |op| {
                answer_intent(&rev2, "Defer release", op)
            })
            .is_err());

        let dispatches = RefCell::new(0);
        let send = &|record: &Record, guard: Guard<'_>| {
            journal().send_guarded(record, guard, |command| {
                *dispatches.borrow_mut() += 1;
                assert_eq!(command, &a.command, "the original command, unchanged");
                Ok(commit(command))
            })
        };
        // Reconnect: no automatic dispatch against the changed item.
        let results = deliver(
            vec![retained.clone()],
            &none(),
            || logs.borrow().clone(),
            |_| panic!("no live check for a started answer"),
            send,
        );
        assert!(matches!(results[0].1, Outcome::Skipped));
        assert_eq!(*dispatches.borrow(), 0);
        // A resend confirmed against rev 1 while the logs show rev 2: held.
        let stale = BTreeMap::from([(a.command.command_id.clone(), open.rev)]);
        let results = deliver(
            vec![retained.clone()],
            &stale,
            || logs.borrow().clone(),
            |_| panic!("no live check for a started answer"),
            send,
        );
        assert!(matches!(results[0].1, Outcome::Held(_)));
        assert_eq!(*dispatches.borrow(), 0);
        // Resend against rev 2: same command ID, T3 reports A's receipt.
        let shown = BTreeMap::from([(a.command.command_id.clone(), rev2.rev)]);
        let results = deliver(
            vec![retained],
            &shown,
            || logs.borrow().clone(),
            |_| panic!("no live check for a started answer"),
            send,
        );
        assert!(
            matches!(&results[0].1, Outcome::Sent(sent) if sent.as_ref().as_ref().is_ok_and(|r| r.sequence == Some(40)))
        );
        assert_eq!(*dispatches.borrow(), 1);
        assert_eq!(receipts.borrow().len(), 1);
    }

    /// #3591 review 105762, finding 2: Sync appends a newer revision (or a
    /// partial line of one) while the live T3 check is in flight. The guard
    /// reloads the logs under the journal lock right before the marker, so
    /// nothing is dispatched or marked, and the answer stays discardable.
    #[test]
    fn a_revision_written_during_the_live_check_is_not_dispatched() {
        let question = json!({"id": "branch", "question": "Which branch?",
            "options": [{"label": "Use main", "value": "main"},
                        {"label": "Use staging", "value": "staging"}]});
        let open = pending_item(&["branch"]);
        let mut withdrawn = revised(&open, "Confirm the working branch");
        withdrawn.status = Status::Withdrawn;
        for appended in [
            line(&withdrawn),
            line(&revised(&open, "Confirm the branch again")),
            r#"{"schema":"control-plane-items/v1","id":"01JEX4Q8T7MZ1W5C0QF4H2N9RA","rev":2,"#
                .to_string(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
            let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
            let intent =
                pending_answer(&live(question.clone(), "live"), &open, "Use main", Some(0))
                    .unwrap();
            let answer = TopicAnswer {
                item_id: open.id.clone(),
                item_revision: open.rev,
                environment_id: "fixture".into(),
                text: "Use main".into(),
            };
            let queued = journal
                .prepare_topic_answer("worker", &operation(&open), answer, |_| intent)
                .unwrap();
            let logs = RefCell::new(vec![line(&open)]);
            let dispatches = RefCell::new(0);
            let results = deliver(
                vec![queued.clone()],
                &none(),
                || {
                    let text = logs.borrow().join("\n");
                    okilum_core::control_plane::fold_logs([(
                        "state/dev/demo/ops/items/2026-12.jsonl",
                        text.as_bytes(),
                    )])
                },
                |_| {
                    // T3 still holds the request; Sync writes meanwhile.
                    logs.borrow_mut().push(appended.clone());
                    Ok(true)
                },
                |record, guard| {
                    journal.send_guarded(record, guard, |_| {
                        *dispatches.borrow_mut() += 1;
                        Ok(1)
                    })
                },
            );
            assert_eq!(*dispatches.borrow(), 0, "dispatched after {appended}");
            assert!(matches!(results[0].1, Outcome::Held(_)));
            let disk = journal.records().unwrap().pop().unwrap();
            assert!(!disk.dispatch_started, "an aborted send left a marker");
            assert_eq!(reconcile(&disk, &open, false), Delivery::Queued);
        }
    }

    /// #3591 review 105762, finding 3: one option's label equals another's
    /// value. The button is identified by its position, so it sends its own
    /// value; typed text equal to any label or value is refused; a live
    /// request whose options differ from the item's is answered in T3.
    #[test]
    fn an_option_is_sent_by_its_position_never_by_its_label() {
        let mut one = pending_item(&["branch"]);
        one.options = serde_json::from_value(json!([
            {"key": "a", "label": "Public staging"},
            {"key": "b", "label": "staging"}
        ]))
        .unwrap();
        let options = json!([{"label": "Public staging", "value": "staging"},
                             {"label": "staging", "value": "private-staging"}]);
        let question = json!({"id": "branch", "question": "Where?", "options": options});
        let state = live(question.clone(), "live");
        assert_eq!(
            answers(&pending_answer(&state, &one, "staging", Some(1)).unwrap()),
            json!({"branch": "private-staging"})
        );
        assert_eq!(
            answers(&pending_answer(&state, &one, "Public staging", Some(0)).unwrap()),
            json!({"branch": "staging"})
        );
        for typed in ["staging", "Public staging", "private-staging"] {
            assert!(
                pending_answer(&state, &one, typed, None).is_err(),
                "{typed}"
            );
        }
        let mut reordered = question.clone();
        reordered["options"] = json!([{"label": "staging", "value": "private-staging"},
                                      {"label": "Public staging", "value": "staging"}]);
        assert!(pending_answer(&live(reordered, "live"), &one, "staging", Some(1)).is_err());
        let mut extra = question.clone();
        extra["options"]
            .as_array_mut()
            .unwrap()
            .push(json!({"label": "prod", "value": "prod"}));
        assert!(pending_answer(&live(extra, "live"), &one, "staging", Some(1)).is_err());
        let mut shared = question;
        shared["options"][1]["value"] = json!("staging");
        assert!(pending_answer(&live(shared, "live"), &one, "staging", Some(1)).is_err());
    }
}
