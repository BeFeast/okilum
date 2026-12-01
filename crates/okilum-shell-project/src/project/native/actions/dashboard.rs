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
        let eligible = intent
            .as_ref()
            .or_else(|| retry.as_ref().map(|record| &record.command.intent))
            .is_some_and(|intent| {
                matches!(intent, Intent::Respond { .. })
                    && target
                        .projection
                        .lock()
                        .unwrap()
                        .action_state()
                        .allows(intent)
            });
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
                    actions.error = Some(if matches!(error.downcast_ref::<StreamError>(), Some(StreamError::Rejected)) {
                        "T3 did not confirm the answer. Retry the same action or open the thread in T3.".into()
                    } else {
                        format!("{error:#}. Check delivery in T3 or retry the retained action.")
                    });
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
