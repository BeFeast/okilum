use super::*;
use gpui_component::{
    input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
};
use okilum_core::{
    ideas_ranked::Proposal,
    now_actions::{Action, IdeaChoice, Receipt, Submission, Target},
};
use okilum_t3::projects::waiting::{Row, Source};
use std::collections::BTreeSet;

pub(super) struct InlineForm {
    pub(super) element: AnyElement,
    pub(super) field: Option<FocusHandle>,
}

#[derive(Default)]
pub(super) struct Actions {
    area: Option<String>,
    pub(super) pending_notes: BTreeSet<String>,
    pending_requests: BTreeSet<(Source, String)>,
    pub(super) answered: BTreeSet<String>,
    /// Feed item ids whose reply a manager accepted (#3492). Kept across
    /// snapshots for the session: the manager, not the generator, retires them.
    pub(super) sent: BTreeSet<String>,
    pending_manager: BTreeSet<String>,
    intentions: Vec<(String, String, String)>,
}

impl Actions {
    pub(super) fn accept_snapshot(&mut self) {
        self.answered.clear();
        self.intentions.clear();
    }
}

fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().ghost().label(label)
}

fn input(
    root: &Path,
    key: &str,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<InputState> {
    let key = SharedString::from(format!("now-inline:{}:{key}", root.display()));
    let placeholder = placeholder.into();
    window.use_keyed_state(key, cx, |window, cx| {
        InputState::new(window, cx).placeholder(placeholder)
    })
}

impl Reader {
    pub(super) fn now_case_form(
        &self,
        path: &str,
        item_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<InlineForm> {
        let target = self.now_feed.targets.cases.get(path)?;
        Some(self.now_note_form(target, Action::DecideCase, item_id, window, cx))
    }

    pub(super) fn now_intention_form(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &self.now_feed.actions;
        let areas: Vec<_> = self
            .now_feed
            .targets
            .areas
            .keys()
            .map(|area| {
                (
                    area.clone(),
                    now_feed::area_label(area, &self.now_feed.areas),
                )
            })
            .collect();
        let mut form = v_flex().id("now-intention-form").px_3().items_start();
        if !areas.is_empty() {
            let reader = cx.weak_entity();
            let root = self.vault_root.clone();
            let label = state.area.as_ref().map_or_else(
                || "+ Intention".to_owned(),
                |area| {
                    format!(
                        "+ Intention · {}",
                        now_feed::area_label(area, &self.now_feed.areas)
                    )
                },
            );
            form = form.child(button("now-add-intention", label).dropdown_menu(
                move |mut menu, _, _| {
                    for (area, label) in &areas {
                        let (area, reader, root) = (area.clone(), reader.clone(), root.clone());
                        menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                            move |_, _, cx| {
                                let _ = reader.update(cx, |this, cx| {
                                    if this.vault_root == root {
                                        this.now_feed.actions.area = Some(area.clone());
                                        cx.notify();
                                    }
                                });
                            },
                        ));
                    }
                    menu
                },
            ));
        }
        if let Some(target) = state
            .area
            .as_ref()
            .and_then(|area| self.now_feed.targets.areas.get(area))
        {
            form = form.child(
                self.now_note_form(target, Action::AddIntention, target.path(), window, cx)
                    .element,
            );
        }
        form.children(
            state
                .intentions
                .iter()
                .map(|(_, _, text)| div().child(text.clone())),
        )
        .into_any_element()
    }

    fn now_note_form(
        &self,
        target: &Target,
        action: Action,
        input_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> InlineForm {
        let (label, hint) = match action {
            Action::DecideCase => ("Submit", "Decision"),
            Action::AddIntention => ("Add", "New intention"),
        };
        let root = self.vault_root.clone();
        let path = target.path().to_owned();
        let busy = self.now_feed.actions.pending_notes.contains(&path);
        let input = input(&root, &format!("{path}:{input_id}"), hint, window, cx);
        let field = input.clone();
        let reader = cx.weak_entity();
        let target = target.clone();
        let focus = (!busy).then(|| input.read(cx).focus_handle(cx));
        let element = h_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&input).small().disabled(busy)),
            )
            .child(
                button(
                    SharedString::from(format!("now-submit-{path}:{input_id}")),
                    label,
                )
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        if this.vault_root == root && this.now_feed_ready() {
                            let text = field.read(cx).value().to_string();
                            let submission = Submission::Standard {
                                target: target.clone(),
                                action,
                                text,
                            };
                            this.submit_now_note(submission, Some(field.clone()), window, cx);
                        }
                    });
                }),
            )
            .into_any_element();
        InlineForm {
            element,
            field: focus,
        }
    }

    pub(super) fn submit_idea_choice(
        &mut self,
        id: &str,
        proposal: &Proposal,
        choice: IdeaChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.sidebar.now_enabled() || self.sidebar.left_mode != reader_sidebar::LeftMode::Now {
            return;
        }
        let Some(target) = self.now_feed.ideas.current_target(id, proposal).cloned() else {
            return;
        };
        let submission = Submission::Idea {
            target,
            id: id.to_owned(),
            proposal: proposal.clone(),
            choice,
        };
        self.submit_now_note(submission, None, window, cx);
    }

    fn submit_now_note(
        &mut self,
        submission: Submission,
        input: Option<Entity<InputState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.session_directory.clone() else {
            reader_toast::error("Editor recovery storage is unavailable", window, cx);
            return;
        };
        let path = submission.path().to_owned();
        if !self.now_feed.actions.pending_notes.insert(path.clone()) {
            return;
        }
        cx.notify();
        let root = self.vault_root.clone();
        cx.spawn_in(window, async move |reader, cx| {
            let (job_root, drafts, job) = (
                root.clone(),
                state.join("editor-drafts"),
                submission.clone(),
            );
            let result = cx
                .background_executor()
                .spawn(async move { job.apply(&job_root, &drafts, chrono::Utc::now()) })
                .await;
            let _ = reader.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root || this.session_directory.as_ref() != Some(&state) {
                    return;
                }
                this.now_feed.actions.pending_notes.remove(&path);
                match result {
                    Ok(receipt) => {
                        if let Some(input) = input {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        let actions = &mut this.now_feed.actions;
                        let message = match submission {
                            Submission::Standard {
                                action: Action::DecideCase,
                                ..
                            } => {
                                actions.answered.insert(path.clone());
                                "Decision saved"
                            }
                            Submission::Standard {
                                action: Action::AddIntention,
                                text,
                                ..
                            } => {
                                actions.intentions.push((
                                    path.clone(),
                                    receipt.saved_revision().to_owned(),
                                    text.trim().to_owned(),
                                ));
                                "Intention added"
                            }
                            Submission::Idea {
                                id,
                                proposal,
                                choice,
                                ..
                            } => {
                                this.now_feed.ideas.record(&id, &receipt, proposal, choice);
                                "Idea answer saved"
                            }
                        };
                        this.now_note_changed(path, cx);
                        let weak = cx.weak_entity();
                        reader_toast::push(
                            Notification::new()
                                .message(message)
                                .content(move |_, _, _| {
                                    let (weak, receipt, root) =
                                        (weak.clone(), receipt.clone(), root.clone());
                                    button("now-action-undo", "Undo")
                                        .on_click(move |_, window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                if this.vault_root == root {
                                                    this.undo_now_note(receipt.clone(), window, cx);
                                                }
                                            });
                                        })
                                        .into_any_element()
                                }),
                            Some(Duration::from_secs(8)),
                            window,
                            cx,
                        );
                    }
                    Err(error) => reader_toast::error(error.to_string(), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn now_note_changed(&mut self, path: String, cx: &mut Context<Self>) {
        self.queue_vault_mutation(
            okilum_core::Changes {
                changed: [path].into_iter().collect(),
                ..Default::default()
            },
            cx,
        );
        self.refresh_now_feed(cx);
    }

    fn undo_now_note(&mut self, receipt: Receipt, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        let path = receipt.path().to_owned();
        if !self.now_feed.actions.pending_notes.insert(path.clone()) {
            return;
        }
        cx.notify();
        let root = self.vault_root.clone();
        let revision = receipt.saved_revision().to_owned();
        cx.spawn_in(window, async move |reader, cx| {
            let job_root = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move { receipt.undo(&job_root, &state.join("editor-drafts")) })
                .await;
            let _ = reader.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                let actions = &mut this.now_feed.actions;
                actions.pending_notes.remove(&path);
                match result {
                    Ok(()) => {
                        actions.answered.remove(&path);
                        actions
                            .intentions
                            .retain(|(_, saved, _)| saved != &revision);
                        this.now_note_changed(path, cx);
                        reader_toast::transient("Change undone", window, cx);
                    }
                    Err(error) => reader_toast::error(format!("Cannot undo: {error}"), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn now_live_form(
        &self,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<InlineForm> {
        let questions = row.inline_questions()?;
        let busy = self
            .now_feed
            .actions
            .pending_requests
            .contains(&(row.source.clone(), row.request_id.clone()));
        let reader = cx.weak_entity();
        let form_id = SharedString::from(format!(
            "now-live-form-{}",
            reader_now_waiting::feed_id(&row)
        ));
        let mut form = v_flex().id(form_id).w_full().gap_1();
        let mut reply = h_flex()
            .w_full()
            .gap_1()
            .when(questions.len() > 1, |row| row.flex_col());
        let mut fields = Vec::new();
        for (id, question) in &questions {
            if question.allow_custom_answer != Some(false) {
                let key = format!("{:?}:{}:{id}", row.source, row.request_id);
                let hint = if questions.len() == 1 {
                    "Reply".into()
                } else {
                    question.question.clone()
                };
                let field = input(&self.vault_root, &key, hint, window, cx);
                let field_view = Input::new(&field).small().disabled(busy);
                reply = reply.child(field_view.w_full().flex_1().min_w_0());
                fields.push(((*id).to_owned(), field));
            }
        }
        if let [(id, question)] = questions.as_slice() {
            for (index, option) in question.options.iter().enumerate() {
                let option_button = button(("now-quick-answer", index), option.label.clone())
                    .when_some(option.description.clone(), Button::tooltip);
                let (reader, row) = (reader.clone(), row.clone());
                let value = option.value.as_ref().unwrap_or(&option.label);
                let answer = if question.multi_select {
                    serde_json::json!([value])
                } else {
                    serde_json::json!(value)
                };
                let answers = serde_json::json!({ (*id): answer });
                form = form.child(option_button.disabled(busy).on_click(move |_, window, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        this.submit_now_live(&row, answers.clone(), window, cx)
                    });
                }));
            }
        }
        let focus = fields
            .first()
            .filter(|_| !busy)
            .map(|(_, field)| field.read(cx).focus_handle(cx));
        if !fields.is_empty() {
            let submit = button("now-live-submit", "Submit").disabled(busy).on_click(
                move |_, window, cx| {
                    let answers: serde_json::Map<_, _> = fields
                        .iter()
                        .map(|(id, field)| {
                            (id.clone(), field.read(cx).value().trim().to_owned().into())
                        })
                        .collect();
                    if answers.values().any(|value| value.as_str() == Some("")) {
                        reader_toast::error("Enter an answer for every question", window, cx);
                        return;
                    }
                    let _ = reader.update(cx, |this, cx| {
                        this.submit_now_live(&row, answers.into(), window, cx)
                    });
                },
            );
            form = form.child(reply.child(submit));
        }
        Some(InlineForm {
            element: form.into_any_element(),
            field: focus,
        })
    }

    fn submit_now_live(
        &mut self,
        row: &Row,
        answers: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.now_live_current(row, cx) {
            reader_toast::error("The manager question is no longer current", window, cx);
            return;
        }
        let Some(gateway) = self.waiting.gateways.get(&row.source.environment).cloned() else {
            reader_toast::error("Connect to T3 to answer the question", window, cx);
            return;
        };
        let key = (row.source.clone(), row.request_id.clone());
        if !self.now_feed.actions.pending_requests.insert(key.clone()) {
            return;
        }
        cx.notify();
        let root = self.vault_root.clone();
        let permit = okilum_t3::NetworkAccess::new(true);
        let revoke = permit.clone();
        let expected = row.clone();
        let expected_root = root.clone();
        let subscription = cx.observe_self(move |this, cx| {
            if this.vault_root != expected_root || !this.now_live_current(&expected, cx) {
                revoke.revoke();
            }
        });
        let revoke = permit.clone();
        let release = cx.on_release(move |_, _| revoke.revoke());
        cx.spawn_in(window, async move |reader, cx| {
            let (source, request) = key.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        permit.allowed(),
                        "The manager question is no longer current"
                    );
                    let _scope = permit.enter();
                    gateway.respond_pending_request(&source.thread_id, &request, &answers)?;
                    Ok::<_, anyhow::Error>(())
                })
                .await;
            drop(subscription);
            drop(release);
            let _ = reader.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                this.now_feed.actions.pending_requests.remove(&key);
                match result {
                    Ok(()) => {
                        this.confirm_waiting_answer(key);
                        this.refresh_waiting(window, cx);
                    }
                    Err(error) => reader_toast::error(format!("Reply failed: {error}"), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The bound manager of the project folder holding `source_path`, when
    /// Agents are on and Now's Waiting read has a gateway for it.
    fn now_manager_source(&self, source_path: &str, cx: &App) -> Option<Source> {
        if !reader_features::enabled(reader_features::Feature::Agents, cx)
            || self.waiting.root() != self.vault_root
        {
            return None;
        }
        let path = self.vault_root.join(source_path);
        okilum_t3::projects::waiting::sources(&self.project_navigation.discovery.projects)
            .into_iter()
            .filter_map(|(_, source)| source.ok())
            .filter(|source| path.starts_with(&source.folder))
            .max_by_key(|source| source.folder.components().count())
            .filter(|source| self.waiting.gateways.contains_key(&source.environment))
    }

    /// Reply field for a snapshot question answered in its project's manager thread.
    pub(super) fn now_manager_form(
        &self,
        item: &PresentedItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<InlineForm> {
        let project = item.manager_project.clone()?;
        let FeedOpen::Note(path) = &item.open else {
            return None;
        };
        let source = self.now_manager_source(path, cx)?;
        let busy = self.now_feed.actions.pending_manager.contains(&item.id);
        let key = format!("manager:{}", item.id);
        let field = input(&self.vault_root, &key, "Answer the manager", window, cx);
        let reader = cx.weak_entity();
        let (id, title, path) = (item.id.clone(), item.title.clone(), path.clone());
        let value = field.clone();
        let send = button(
            SharedString::from(format!("now-manager-send-{}", item.id)),
            "Send",
        )
        .disabled(busy)
        .on_click(move |_, window, cx| {
            let answer = value.read(cx).value().trim().to_owned();
            if answer.is_empty() {
                reader_toast::error("Enter an answer", window, cx);
                return;
            }
            let text = format!("Answer to «{title}» ({path}):\n{answer}");
            let _ = reader.update(cx, |this, cx| {
                this.submit_now_manager(&id, &project, source.clone(), text, window, cx)
            });
        });
        Some(InlineForm {
            field: (!busy).then(|| field.read(cx).focus_handle(cx)),
            element: h_flex()
                .w_full()
                .gap_1()
                .child(
                    Input::new(&field)
                        .small()
                        .disabled(busy)
                        .w_full()
                        .flex_1()
                        .min_w_0(),
                )
                .child(send)
                .into_any_element(),
        })
    }

    fn submit_now_manager(
        &mut self,
        id: &str,
        project: &str,
        source: Source,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.now_manager_source_current(&source, cx) {
            reader_toast::error("Connect to T3 to answer the question", window, cx);
            return;
        }
        let Some(gateway) = self.waiting.gateways.get(&source.environment).cloned() else {
            reader_toast::error("Connect to T3 to answer the question", window, cx);
            return;
        };
        if !self.now_feed.actions.pending_manager.insert(id.to_owned()) {
            return;
        }
        cx.notify();
        let root = self.vault_root.clone();
        let permit = okilum_t3::NetworkAccess::new(true);
        let revoke = permit.clone();
        let release = cx.on_release(move |_, _| revoke.revoke());
        let (id, project) = (id.to_owned(), project.to_owned());
        cx.spawn_in(window, async move |reader, cx| {
            let message = okilum_t3::OutgoingMessage::queue(source.thread_id.clone(), text);
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _scope = permit.enter();
                    gateway.send_message(&message)
                })
                .await;
            drop(release);
            let _ = reader.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                this.now_feed.actions.pending_manager.remove(&id);
                match result {
                    Ok(_) => {
                        this.now_feed.actions.sent.insert(id);
                        reader_toast::transient(format!("Sent to {project} manager"), window, cx);
                    }
                    Err(error) => reader_toast::error(format!("Send failed: {error}"), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `source` is still a bound manager of this vault.
    fn now_manager_source_current(&self, source: &Source, cx: &App) -> bool {
        reader_features::enabled(reader_features::Feature::Agents, cx)
            && self.waiting.root() == self.vault_root
            && okilum_t3::projects::waiting::sources(&self.project_navigation.discovery.projects)
                .into_iter()
                .any(|(_, current)| current.as_ref() == Ok(source))
    }

    fn now_live_current(&self, row: &Row, cx: &App) -> bool {
        self.now_feed_ready()
            && self.sidebar.left_mode == reader_sidebar::LeftMode::Now
            && self.sidebar.now_enabled()
            && reader_features::enabled(reader_features::Feature::Agents, cx)
            && okilum_t3::projects::waiting::sources(&self.project_navigation.discovery.projects)
                .into_iter()
                .any(|(_, source)| source.as_ref() == Ok(&row.source))
            && self.waiting.view().rows.iter().any(|current| {
                !current.stale
                    && current.source == row.source
                    && current.request_id == row.request_id
                    && current.questions == row.questions
            })
    }
}
