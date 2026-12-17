//! Retained read-only subscription and paged history in the shared chat Feed.
use super::*;
use crate::project::{
    feed::Feed,
    native::actions::{Actions, DashboardTarget},
};
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use okilum_t3::{projection::Projection, stream::NativeClient};
use std::sync::Mutex;

mod linked_send;
use linked_send::LinkedSend;

type DraftKey = (String, String, String, String);
pub(in crate::reader_project_navigation::t3_picker) type ManagerDrafts =
    Rc<std::cell::RefCell<BTreeMap<DraftKey, String>>>;

pub(super) type OnBackFn = Rc<dyn Fn(&mut App)>;
pub(super) type OnLinkErrorFn = Rc<dyn Fn(String, &mut App)>;

pub(super) struct Chat {
    pub(super) thread_id: String,
    project_id: String,
    title: String,
    manager: bool,
    /// The pane header: «Manager», or the template entry a read-only pane
    /// shows (`Bugs & Ideas`, a direction; #3993).
    header: SharedString,
    feed: Entity<Feed>,
    on_back: OnBackFn,
    on_link_error: OnLinkErrorFn,
    identity: Option<okilum_t3::ServerIdentity>,
    entry_id: Option<String>,
    linked_environment: Option<String>,
    peer_error: Option<String>,
    origin: Option<String>,
    client: Option<Arc<NativeClient>>,
    projection: Arc<Mutex<Projection>>,
    reply: Option<(Entity<Actions>, Subscription)>,
    /// The Manager panel's composer and the actions it sends through.
    composer: Option<(Entity<Actions>, Subscription)>,
    linked_send: Option<LinkedSend>,
    draft: Option<(ManagerDrafts, DraftKey)>,
    input: Option<Entity<TextareaState>>,
    input_subscription: Option<Subscription>,
    /// The text of the composer send in flight; the field keeps it until T3
    /// confirms, then clears only if it still holds exactly that text.
    sending: Option<String>,
    loading: bool,
    history_busy: bool,
    error: Option<String>,
    history_error: Option<String>,
    cancel: Option<CancelSubscription>,
    _stream: Option<Task<()>>,
}

impl Drop for Chat {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

impl Chat {
    pub(super) fn new(
        thread: Thread,
        directory: &Directory,
        manager: bool,
        on_back: OnBackFn,
        on_link_error: OnLinkErrorFn,
        cx: &mut Context<Self>,
    ) -> Self {
        let peer = directory
            .active_entry()
            .and_then(|entry| entry.peer.clone());
        let local = peer.is_none();
        let identity = peer.clone().or_else(|| directory.identity.clone());
        let draft = manager.then(|| {
            let key = (
                directory.origin.clone().unwrap_or_default(),
                identity
                    .as_ref()
                    .map(|identity| identity.environment_id.clone())
                    .unwrap_or_default(),
                thread.project_id.clone(),
                thread.id.clone(),
            );
            (directory.manager_drafts.clone(), key)
        });
        let mut chat = Self {
            linked_environment: peer.as_ref().map(|peer| peer.environment_id.clone()),
            entry_id: directory.active_id.clone(),
            peer_error: None,
            identity,
            projection: Arc::new(Mutex::new(Projection::new(&thread.id, &thread.project_id))),
            thread_id: thread.id,
            project_id: thread.project_id,
            title: thread.title,
            manager,
            header: "Manager".into(),
            feed: cx.new(|cx| {
                let mut feed = Feed::read_only(if manager { "Manager" } else { "Assistant" }, cx);
                // Attachments of a linked machine's thread live in that
                // machine's store; only local conversations fetch directly.
                if local {
                    feed.set_standalone_client(directory.client.clone());
                }
                feed
            }),
            on_back,
            on_link_error,
            origin: directory.origin.clone(),
            client: directory.client.clone(),
            reply: None,
            composer: None,
            linked_send: None,
            draft,
            input: None,
            input_subscription: None,
            sending: None,
            loading: false,
            history_busy: false,
            error: None,
            history_error: None,
            cancel: None,
            _stream: None,
        };
        chat.connect(cx);
        chat
    }

    /// Names the pane after the template entry it shows (read only, #3993).
    pub(super) fn set_header(&mut self, header: impl Into<SharedString>) {
        self.header = header.into();
    }

    pub(super) fn matches_manager(&self, thread: &Thread, directory: &Directory) -> bool {
        self.thread_id == thread.id
            && self.project_id == thread.project_id
            && self.origin == directory.origin
            && self.identity.as_ref().map(|id| &id.environment_id)
                == directory
                    .active_entry()
                    .and_then(|entry| entry.peer.as_ref())
                    .or(directory.identity.as_ref())
                    .map(|id| &id.environment_id)
            && match (&self.client, &directory.client) {
                (Some(old), Some(new)) => Arc::ptr_eq(old, new),
                (None, None) => true,
                _ => false,
            }
    }

    pub(super) fn linked_availability(&self, directory: &Directory) -> Option<String> {
        if self.entry_id != directory.active_id || self.origin != directory.origin {
            return None;
        }
        directory
            .linked_error(self.linked_environment.as_deref()?)
            .map(str::to_owned)
    }

    pub(super) fn set_peer_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        if self.peer_error != error {
            let reconnected = self.peer_error.is_some() && error.is_none();
            self.peer_error = error;
            if reconnected && self.error.is_some() {
                self.connect(cx);
            }
            cx.notify();
        }
    }

    pub(super) fn enable_reply(&mut self, state: &Path, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|client| client.can_operate()) else {
            return;
        };
        let Ok(environment) = okilum_t3::Environment::new("dashboard", &client.origin()) else {
            return;
        };
        let target = DashboardTarget {
            client,
            journal: okilum_t3::actions::Journal::new(state, &environment, &self.thread_id),
            projection: self.projection.clone(),
        };
        let actions = cx.new(|cx| Actions::dashboard(target, self.thread_id.clone(), cx));
        let observation = cx.observe(&actions, |_, _, cx| cx.notify());
        self.reply = Some((actions, observation));
    }

    /// «Write to manager…» under the Manager's conversation (01.12 mockup).
    pub(super) fn enable_composer(
        &mut self,
        state: &Path,
        directory: &Directory,
        linked_bound: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(environment) = &self.linked_environment {
            if let (true, Some(origin), Some((_, gateway))) =
                (linked_bound, &self.origin, &directory.gateway)
            {
                self.linked_send = Some(LinkedSend::new(
                    state,
                    origin,
                    environment,
                    &self.project_id,
                    &self.thread_id,
                    gateway.clone(),
                    cx,
                ));
            }
            return;
        }
        let Some(client) = self.client.clone().filter(|client| client.can_operate()) else {
            return;
        };
        let Ok(environment) = okilum_t3::Environment::new("dashboard", &client.origin()) else {
            return;
        };
        let target = DashboardTarget {
            client,
            journal: okilum_t3::actions::Journal::new(state, &environment, &self.thread_id),
            projection: self.projection.clone(),
        };
        let actions = cx.new(|cx| Actions::dashboard(target, self.thread_id.clone(), cx));
        let observation = cx.observe(&actions, |_, _, cx| cx.notify());
        self.composer = Some((actions, observation));
    }

    /// Release the draft of a finished send: clear the field when T3
    /// confirmed it and the field still holds that text. Runs before every
    /// render and every send, so a confirmed text can never go out twice.
    fn reconcile_draft(
        &mut self,
        actions: &Entity<Actions>,
        input: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The draft stays tied to its send until T3 confirms it, through any
        // «Retry same message»; only then is the field cleared, and only if it
        // still holds that text. A send that never got retained releases it.
        if let Some(text) = self.sending.clone() {
            let state = actions.read(cx);
            let retained = state.pending_message(&text);
            match state.send_outcome() {
                None => {}
                Some(_) if retained => {}
                Some(delivered) => {
                    self.sending = None;
                    if delivered && input.read(cx).value().as_str() == text {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                }
            }
        }
    }

    pub(super) fn has_composer(&self) -> bool {
        self.composer.is_some() || self.linked_send.is_some()
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading
    }

    pub(super) fn stream_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Send a fixed message through the Manager panel's composer action path
    /// without disturbing any draft typed in the textarea.
    pub(super) fn send_message(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((actions, _)) = &self.composer else {
            return false;
        };
        let actions = actions.clone();
        let ready = !self.loading && self.error.is_none();
        actions.update(cx, |actions, cx| {
            if !actions.sync_dashboard(ready, window, cx) {
                return false;
            }
            actions.dashboard_message(text, window, cx)
        })
    }

    /// Outcome of a previously dispatched fixed message: `None` while in
    /// flight, `Some(true)` once T3 confirmed it, `Some(false)` if it failed
    /// or was retained unconfirmed.
    pub(super) fn composer_message_outcome(&self, text: &str, cx: &App) -> Option<bool> {
        let (actions, _) = self.composer.as_ref()?;
        let state = actions.read(cx);
        match state.send_outcome() {
            None => None,
            Some(true) if !state.pending_message(text) => Some(true),
            Some(_) => Some(false),
        }
    }

    fn send_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.linked_send.is_some() {
            self.dispatch_linked(false, window, cx);
            return;
        }
        let (Some((actions, _)), Some(input)) = (&self.composer, &self.input) else {
            return;
        };
        let (actions, input) = (actions.clone(), input.clone());
        self.reconcile_draft(&actions, &input, window, cx);
        if self.sending.is_some() {
            return;
        }
        let text = input.read(cx).value().to_string();
        let ready = !self.loading && self.error.is_none();
        let sent = actions.update(cx, |actions, cx| {
            actions.sync_dashboard(ready, window, cx)
                && actions.dashboard_message(text.clone(), window, cx)
        });
        if sent {
            self.sending = Some(text);
        }
    }

    fn composer_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let draft = self
            .draft
            .as_ref()
            .and_then(|(map, key)| map.borrow().get(key).cloned());
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(self.has_composer())
                .placeholder("Write to manager…");
            if let Some(draft) = draft {
                input.set_value(draft, window, cx);
            }
            input
        });
        self.input_subscription = Some(cx.subscribe_in(
            &input,
            window,
            |chat, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { shift: false, .. } => chat.send_composer(window, cx),
                InputEvent::Change => chat.remember_draft(input.read(cx).value().as_str()),
                _ => {}
            },
        ));
        self.input = Some(input.clone());
        input
    }

    fn remember_draft(&self, text: &str) {
        if let Some((drafts, key)) = &self.draft {
            let mut drafts = drafts.borrow_mut();
            if text.is_empty() {
                drafts.remove(key);
            } else {
                drafts.insert(key.clone(), text.into());
            }
        }
    }

    /// Puts `draft` into the empty composer for Oleg to review; never sends.
    pub(super) fn draft_message(
        &mut self,
        draft: String,
        notices: &crate::project::DashboardDraftNotices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> &'static str {
        let input = self.composer_input(window, cx);
        if !input.read(cx).value().is_empty() {
            return notices.busy;
        }
        input.update(cx, |input, cx| {
            input.insert(draft, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
        if !self.has_composer() {
            notices.copy
        } else {
            notices.review
        }
    }

    pub(super) fn update_local_identity(
        &mut self,
        identity: &okilum_t3::ServerIdentity,
        cx: &mut Context<Self>,
    ) {
        if self.linked_environment.is_none() {
            self.identity = Some(identity.clone());
            cx.notify();
        }
    }

    fn render_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.linked_send.is_some() {
            return Some(self.render_linked_composer(window, cx));
        }
        if self.composer.is_none() {
            let input = self.input.clone()?;
            return Some(
                h_flex()
                    .px_3()
                    .pb_3()
                    .pt_2()
                    .gap_2()
                    .items_end()
                    .child(div().flex_1().min_w_0().child(Textarea::new(&input)))
                    .child(
                        Button::new("t3-manager-copy-draft")
                            .small()
                            .label("Copy draft")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    input.read(cx).value().to_string(),
                                ));
                            }),
                    )
                    .into_any_element(),
            );
        }
        let (actions, _) = self.composer.as_ref()?;
        let actions = actions.clone();
        let input = self.composer_input(window, cx);
        let ready = !self.loading && self.error.is_none();
        self.reconcile_draft(&actions, &input, window, cx);
        let (can_send, requests) = actions.update(cx, |actions, cx| {
            let can_send = actions.sync_dashboard(ready, window, cx);
            (can_send, actions.has_display_requests())
        });
        Some(
            v_flex()
                .px_3()
                .pb_3()
                .pt_2()
                .gap_2()
                .when(requests, |view| {
                    view.child(actions.update(cx, |actions, cx| {
                        actions.render_dashboard(ready, window, cx)
                    }))
                })
                // Retries of retained messages show with or without request
                // forms; the forms already print the error.
                .children(actions.update(cx, |actions, cx| {
                    actions.render_composer_status(!requests, cx)
                }))
                .child(
                    h_flex()
                        .gap_2()
                        .items_end()
                        .child(div().flex_1().min_w_0().child(Textarea::new(&input)))
                        .child(
                            Button::new("t3-manager-send")
                                .small()
                                .icon(IconName::ArrowUp)
                                .tooltip("Send to manager")
                                .disabled(!can_send)
                                .on_click(cx.listener(|chat, _, window, cx| {
                                    chat.send_composer(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.error = Some("Connect to T3 to view this conversation.".into());
            return;
        };
        self.error = None;
        self.loading = true;
        let thread_id = self.thread_id.clone();
        let projection = self.projection.clone();
        let linked_environment = self.linked_environment.clone();
        self._stream = Some(cx.spawn(async move |this, cx| {
            let result: anyhow::Result<()> = async {
                let mut stream = cx
                    .background_executor()
                    .spawn(async move {
                        match linked_environment {
                            Some(environment) => {
                                client.subscribe_linked_thread(&environment, &thread_id)
                            }
                            None => client.subscribe(&thread_id, None),
                        }
                    })
                    .await?;
                let cancel = stream.cancellation()?;
                this.update(cx, |chat, _| chat.cancel = Some(cancel))?;
                loop {
                    let model = projection.clone();
                    stream = cx
                        .background_executor()
                        .spawn(async move {
                            stream.receive(|updates| model.lock().unwrap().apply(updates))?;
                            Ok::<_, StreamError>(stream)
                        })
                        .await?;
                    this.update(cx, |chat, cx| chat.publish(cx))?;
                }
            }
            .await;
            let _ = this.update(cx, |chat, cx| {
                if let (true, Err(error), Some(trace)) =
                    (chat.manager, &result, crate::reader_diagnostics::trace(cx))
                {
                    let reason = error.downcast_ref::<StreamError>().map_or_else(
                        || "Conversation subscription failed".into(),
                        ToString::to_string,
                    );
                    trace.event(
                        "t3_project_manager_stream_failed",
                        serde_json::json!({ "reason": reason }),
                    );
                }
                chat.cancel = None;
                chat.loading = false;
                chat.error = result.err().map(|error| error.to_string());
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn publish(&mut self, cx: &mut Context<Self>) {
        let (mut changes, runs) = {
            let mut projection = self.projection.lock().unwrap();
            let changes = projection.take_changes();
            let runs = projection.timeline_runs().cloned().collect::<Vec<_>>();
            (changes, runs)
        };
        // Tool calls, checkpoints and subagents fold into one «Worked for …»
        // line per run, exactly as in the Manager panel.
        let timeline = changes.actions.is_some();
        if let Some(state) = changes.actions.take() {
            let unsettled = runs
                .iter()
                .filter(|run| {
                    !matches!(
                        run["status"].as_str(),
                        Some("completed" | "interrupted" | "failed" | "cancelled" | "rolled_back")
                    )
                })
                .filter_map(|run| run["id"].as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            let thread = self.thread_id.clone();
            self.feed.update(cx, |feed, cx| {
                feed.set_timeline_runs(&thread, &runs, state.active_run.clone(), cx);
                feed.set_copy_active_runs(unsettled, cx);
            });
        }
        if let Some(metadata) = &changes.metadata {
            self.loading = false;
            self.title.clone_from(&metadata.title);
        }
        if changes.changed() || timeline {
            if self.reply.is_none() {
                self.feed
                    .update(cx, |feed, cx| feed.apply_native(changes, &[], cx));
            }
            cx.notify();
        }
    }

    fn load_earlier(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.history_busy) else {
            return;
        };
        let Some(request) = self.projection.lock().unwrap().history_request() else {
            return;
        };
        self.history_busy = true;
        self.history_error = None;
        let thread = self.thread_id.clone();
        let projection = self.projection.clone();
        let linked_environment = self.linked_environment.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let page = match linked_environment {
                        Some(environment) => {
                            client.linked_history(&environment, &thread, request.cursor())?
                        }
                        None => client.history(&thread, request.cursor())?,
                    };
                    projection.lock().unwrap().apply_history(&request, page)
                })
                .await;
            let _ = this.update(cx, |chat, cx| {
                chat.history_busy = false;
                chat.history_error = result.err().map(|error| error.to_string());
                chat.publish(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on_back = self.on_back.clone();
        let on_link_error = self.on_link_error.clone();
        let origin = self.origin.clone();
        let thread_id = self.thread_id.clone();
        let has_history = self.projection.lock().unwrap().metadata.has_more_history;
        if let Some((actions, _)) = &self.reply {
            let ready = !self.loading && self.error.is_none();
            return v_flex()
                .min_w_0()
                .px_2()
                .pb_2()
                .when(self.loading, |form| form.child("Loading request…"))
                .when_some(self.error.clone(), |form, error| form.child(error))
                .child(actions.update(cx, |actions, cx| {
                    actions.render_dashboard(ready, window, cx)
                }))
                .into_any_element();
        }
        let composer = self.render_composer(window, cx);
        // A thread opened from the dashboard reads as one centered column;
        // the Manager panel keeps its full width.
        let column = (!self.manager).then_some(px(820.));
        v_flex()
            .size_full()
            .min_h_0()
            .when_some(column, |view, width| view.w_full().max_w(width).mx_auto())
            .child(
                h_flex()
                    .px_4()
                    .pt_3()
                    .gap_2()
                    .flex_wrap()
                    .when(self.manager, |header| {
                        header.child(div().font_semibold().child(self.header.clone()))
                    })
                    .when(!self.manager, |header| {
                        header.child(
                            Button::new("t3-thread-back")
                                .ghost()
                                .small()
                                .label("← Dashboard")
                                .on_click(move |_, _, cx| on_back(cx)),
                        )
                    })
                    .when_some(self.identity.clone(), |header, identity| {
                        header.child(
                            Button::new("t3-thread-open")
                                .ghost()
                                .small()
                                .label("Open in T3")
                                .on_click(move |_, _, cx| {
                                    if let Err(error) = crate::project::desktop::open_thread_at(
                                        &identity,
                                        &thread_id,
                                        origin.as_deref(),
                                        cx,
                                    ) {
                                        on_link_error(format!("{error:#}"), cx);
                                    }
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .px_6()
                    .py_2()
                    .text_lg()
                    .font_semibold()
                    .child(self.title.clone()),
            )
            .when(self.loading, |view| {
                view.child(div().px_6().text_sm().child("Loading conversation…"))
            })
            .when_some(self.error.clone(), |view, error| {
                view.child(
                    h_flex()
                        .px_6()
                        .gap_2()
                        .child(div().text_sm().child(error))
                        .when(self.client.is_some(), |row| {
                            row.child(
                                Button::new("t3-thread-retry")
                                    .ghost()
                                    .small()
                                    .label("Retry")
                                    .on_click(cx.listener(|chat, _, _, cx| chat.connect(cx))),
                            )
                        }),
                )
            })
            .when(has_history, |view| {
                view.child(
                    h_flex()
                        .px_6()
                        .gap_2()
                        .child(
                            Button::new("t3-thread-earlier")
                                .ghost()
                                .small()
                                .label("Load earlier messages")
                                .disabled(self.history_busy)
                                .on_click(cx.listener(|chat, _, _, cx| chat.load_earlier(cx))),
                        )
                        .when_some(self.history_error.clone(), |row, error| {
                            row.child(div().text_sm().child(error))
                        }),
                )
            })
            .child(div().flex_1().min_h_0().child(self.feed.clone()))
            .children(composer)
            .into_any_element()
    }
}
