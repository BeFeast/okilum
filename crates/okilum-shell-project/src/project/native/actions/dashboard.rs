//! The dashboard mounts only the Manager's pending-request forms.
use super::*;
use okilum_t3::{projection::Projection, stream::NativeClient};
use std::sync::Mutex;

pub(crate) struct DashboardTarget {
    pub client: Arc<NativeClient>,
    pub journal: Journal,
    pub projection: Arc<Mutex<Projection>>,
}

impl Actions {
    pub(crate) fn dashboard(
        target: DashboardTarget,
        thread: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let origin = target.client.origin();
        let journal = target.journal.clone();
        let mut actions = Self::for_owner(Owner::Dashboard(target));
        actions.set_scope(Some((origin, thread)), &Arc::new(()), cx);
        actions.busy = true;
        cx.spawn(async move |this, cx| {
            let records = cx
                .background_executor()
                .spawn(async move { journal.records() })
                .await;
            let _ = this.update(cx, |actions, cx| {
                actions.dashboard_load_records(records);
                cx.notify();
            });
        })
        .detach();
        actions
    }

    fn dashboard_load_records(&mut self, records: anyhow::Result<Vec<Record>>) {
        self.busy = false;
        match records {
            Ok(records) => self.records = records,
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    pub(crate) fn render_dashboard(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Owner::Dashboard(target) = &self.owner else {
            return div().into_any_element();
        };
        let state = target.projection.lock().unwrap().action_state();
        self.set_enabled(connected && target.client.can_operate(), cx);
        self.set_state(state, window, cx);
        let requests = self.display_requests.clone();
        let mut forms = v_flex().gap_2().min_w_0();
        if self.state.ready && requests.is_empty() {
            forms = forms.child("No pending requests. Check the conversation in T3.");
        }
        for request in requests {
            forms = forms.child(self.render_request(&request.id, &request.item, cx));
            for record in self.records.iter().filter(|record| {
                record.sequence.is_none()
                    && matches!(&record.command.intent,
                    Intent::Respond { request_id, .. } if request_id == &request.id)
            }) {
                let retry = record.clone();
                forms = forms.child(
                    Button::new(SharedString::from(format!(
                        "retry-{}",
                        record.command.command_id
                    )))
                    .ghost()
                    .label("Retry same action")
                    .disabled(self.busy || !self.enabled || !self.retry_allowed(record))
                    .on_click(cx.listener(move |actions, _, window, cx| {
                        actions.dashboard_send(None, Some(retry.clone()), None, window, cx);
                    })),
                );
            }
        }
        forms
            .when_some(self.error.clone(), |forms, error| forms.child(error))
            .into_any_element()
    }

    /// The Manager panel composer: queue a message after the active run, or
    /// start one, through the same retained journal as dashboard answers.
    pub(crate) fn dashboard_message(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Owner::Dashboard(target) = &self.owner else {
            return false;
        };
        let text = text.trim().to_owned();
        if text.is_empty() || self.busy || !self.enabled || self.has_pending_message() {
            return false;
        }
        let state = target.projection.lock().unwrap().action_state();
        let mode = if state.active_run.is_some() {
            okilum_t3::actions::DispatchMode::QueueAfterActive
        } else {
            okilum_t3::actions::DispatchMode::StartImmediately
        };
        let intent = Intent::message(text, mode);
        if !state.allows(&intent) {
            return false;
        }
        self.dashboard_send(Some(intent), None, None, window, cx);
        // `dashboard_send` re-reads the run state and may decline; only a
        // dispatch that actually started (busy) counts as sent.
        self.busy
    }

    /// Any retained message T3 has not confirmed yet. The journal refuses a
    /// new message until it is confirmed, so the composer waits for its retry.
    pub(crate) fn has_pending_message(&self) -> bool {
        self.records.iter().any(|record| {
            record.sequence.is_none() && matches!(record.command.intent, Intent::Message { .. })
        })
    }

    /// A retained message with this text that T3 has not confirmed yet.
    pub(crate) fn pending_message(&self, text: &str) -> bool {
        let text = text.trim();
        self.records.iter().any(|record| {
            record.sequence.is_none()
                && matches!(&record.command.intent, Intent::Message { text: sent, .. } if sent == text)
        })
    }

    /// Bring this dashboard Actions up to date with the thread's request
    /// state; `render_dashboard` does the same before drawing its forms.
    pub(crate) fn sync_dashboard(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Owner::Dashboard(target) = &self.owner else {
            return false;
        };
        let state = target.projection.lock().unwrap().action_state();
        let operable = target.client.can_operate();
        self.set_enabled(connected && operable, cx);
        self.set_state(state, window, cx);
        self.enabled && self.state.ready && !self.busy && !self.has_pending_message()
    }

    /// Under the Manager composer: the last send error and «Retry same
    /// message» for each retained message T3 has not confirmed. Shown with or
    /// without pending requests, so a failed send never blocks silently.
    pub(crate) fn render_composer_status(
        &mut self,
        show_error: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending: Vec<_> = self
            .records
            .iter()
            .filter(|record| {
                record.sequence.is_none() && matches!(record.command.intent, Intent::Message { .. })
            })
            .cloned()
            .collect();
        let error = self.error.clone().filter(|_| show_error);
        if pending.is_empty() && error.is_none() {
            return None;
        }
        let mut status = v_flex().gap_1().min_w_0().text_sm();
        for record in pending {
            let text = match &record.command.intent {
                Intent::Message { text, .. } => text.clone(),
                _ => String::new(),
            };
            let allowed = self.retry_allowed(&record);
            status = status.child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("Not confirmed: {text}")),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "retry-message-{}",
                            record.command.command_id
                        )))
                        .ghost()
                        .small()
                        .label("Retry same message")
                        .disabled(self.busy || !self.enabled || !allowed)
                        .on_click(cx.listener(
                            move |actions, _, window, cx| {
                                actions.dashboard_send(
                                    None,
                                    Some(record.clone()),
                                    None,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    ),
            );
        }
        Some(
            status
                .when_some(error, |status, error| status.child(error))
                .into_any_element(),
        )
    }

    /// The composer's send finished: `Some(true)` delivered, `Some(false)`
    /// failed (the draft stays), `None` still sending.
    pub(crate) fn send_outcome(&self) -> Option<bool> {
        (!self.busy).then(|| self.error.is_none())
    }

    pub(crate) fn has_display_requests(&self) -> bool {
        !self.display_requests.is_empty()
    }

    pub(super) fn dashboard_send(
        &mut self,
        intent: Option<Intent>,
        retry: Option<Record>,
        submission: Option<Transition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Owner::Dashboard(target) = &self.owner else {
            return;
        };
        let submitted = submission.as_ref().is_none_or(|submission| {
            self.question_progress
                .get(&submission.request)
                .is_some_and(|progress| progress.same_submission(submission))
        });
        let allows = |intent: &Intent| {
            target
                .projection
                .lock()
                .unwrap()
                .action_state()
                .allows(intent)
        };
        // Respond answers a waiting item; Message is the Manager panel's
        // composer. Nothing else is sent from the dashboard. A retained
        // message is retried as the same immutable command (`retry_allowed`),
        // not re-checked as a new send against the run state.
        let eligible = match (&intent, &retry) {
            (Some(intent), _) => {
                matches!(intent, Intent::Respond { .. } | Intent::Message { .. }) && allows(intent)
            }
            (None, Some(record)) => match &record.command.intent {
                Intent::Message { .. } => self.retry_allowed(record),
                intent @ Intent::Respond { .. } => allows(intent),
                _ => false,
            },
            (None, None) => false,
        };
        if self.busy || !self.enabled || !submitted || !eligible || !target.client.can_operate() {
            if let Some(submission) = &submission {
                self.finish_question_submission(submission);
                cx.notify();
            }
            return;
        }
        let journal = target.journal.clone();
        let client = target.client.clone();
        self.busy = true;
        self.error = None;
        self.cancel_question_transitions();
        cx.spawn_in(window, async move |this, cx| {
            let (result, records) = cx
                .background_executor()
                .spawn(async move {
                    let result = send_retained(&journal, intent, retry, &mut false, |cmd| {
                        client.dispatch(cmd)
                    });
                    (result, journal.records())
                })
                .await;
            let _ = this.update_in(cx, |actions, _, cx| {
                actions.dashboard_load_records(records);
                if let Err(error) = result {
                    actions.error = Some(
                        if matches!(
                            error.downcast_ref::<StreamError>(),
                            Some(StreamError::CommandUnconfirmed)
                        ) {
                            "T3 did not confirm. Retry the same action or open the thread in T3."
                                .into()
                        } else {
                            format!("{error:#}. Check delivery in T3 or retry the retained action.")
                        },
                    );
                }
                if let Some(submission) = &submission {
                    actions.finish_question_submission(submission);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
