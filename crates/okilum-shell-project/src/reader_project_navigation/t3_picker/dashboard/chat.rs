//! Retained read-only subscription and paged history in the shared chat Feed.
use super::*;
use crate::project::{
    feed::Feed,
    native::actions::{Actions, DashboardTarget},
};
use okilum_t3::{projection::Projection, stream::NativeClient};
use std::sync::Mutex;

pub(super) type OnBackFn = Rc<dyn Fn(&mut App)>;
pub(super) type OnLinkErrorFn = Rc<dyn Fn(String, &mut App)>;

pub(super) struct Chat {
    pub(super) thread_id: String,
    title: String,
    manager: bool,
    feed: Entity<Feed>,
    on_back: OnBackFn,
    on_link_error: OnLinkErrorFn,
    identity: Option<okilum_t3::ServerIdentity>,
    linked_environment: Option<String>,
    origin: Option<String>,
    client: Option<Arc<NativeClient>>,
    projection: Arc<Mutex<Projection>>,
    reply: Option<(Entity<Actions>, Subscription)>,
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
        let mut chat = Self {
            linked_environment: peer.as_ref().map(|peer| peer.environment_id.clone()),
            identity: peer.or_else(|| directory.identity.clone()),
            projection: Arc::new(Mutex::new(Projection::new(&thread.id, &thread.project_id))),
            thread_id: thread.id,
            title: thread.title,
            manager,
            feed: cx.new(|cx| Feed::read_only(if manager { "Manager" } else { "Assistant" }, cx)),
            on_back,
            on_link_error,
            origin: directory.origin.clone(),
            client: directory.client.clone(),
            reply: None,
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
                chat.cancel = None;
                chat.loading = false;
                chat.error = result.err().map(|error| error.to_string());
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn publish(&mut self, cx: &mut Context<Self>) {
        let changes = self.projection.lock().unwrap().take_changes();
        if let Some(metadata) = &changes.metadata {
            self.loading = false;
            self.title.clone_from(&metadata.title);
        }
        if changes.changed() {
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
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .px_4()
                    .pt_3()
                    .gap_2()
                    .flex_wrap()
                    .when(self.manager, |header| {
                        header.child(div().font_semibold().child("Manager"))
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
            .into_any_element()
    }
}
