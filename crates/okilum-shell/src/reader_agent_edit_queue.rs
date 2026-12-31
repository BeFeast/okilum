//! Agent edit queue UI: queue selections, panel, batch send, mock proposals (#3970).

use super::*;
use gpui_component::input::{EditorState, InputEvent, InputState};
use gpui_component::text::SelectionFormat;
use gpui_component::{
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex, v_flex, Sizable, WindowExt as _,
};
use okilum_core::agent_edit_queue::{
    self, apply_mock_batch, load_mock_response, locate_quote_range, locate_read_selection,
    mock_response_path, DocumentQueue, QueueAddError, NO_SELECTION, UNPLACED_SELECTION,
};
use okilum_core::agent_write::AgentWriteStore;
use okilum_shell_kit::wrapped_label::wrapped_label;
use okilum_t3::edit_batch::SendError;

gpui::actions!(
    reader_agent_edit_queue,
    [QueueAgentEdit, ToggleAgentQueuePanel, SendAgentEditBatch]
);

/// Shift+Cmd+A on macOS. Not Ctrl+Shift+A elsewhere: that is Open in default
/// editor (#4333), and no other Ctrl+Shift letter is free on Windows. Q for
/// queue; Alt+Q is bound neither in Okilum nor in the toolkit, and plain
/// Alt+letter is neither AltGr nor the Windows language switch.
pub const QUEUE_AGENT_EDIT_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-a"
} else {
    "alt-q"
};

#[derive(Default)]
pub(super) struct Prompt {
    pub open: bool,
    /// Holds the field and the buttons, which Tab reaches as well.
    focus: Option<FocusHandle>,
    input: Option<Entity<InputState>>,
    /// The selection with its note and source; the pane may move on meanwhile.
    pending: DocumentQueue,
    error: Option<String>,
    _submit: Option<Subscription>,
}

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::key_binding(
            QUEUE_AGENT_EDIT_KEY,
            QueueAgentEdit,
            Some("Reader && !ReaderTree"),
        ),
        gpui::key_binding(
            QUEUE_AGENT_EDIT_KEY,
            QueueAgentEdit,
            Some("ReaderSource > Input"),
        ),
    ]);
}

pub(super) fn watch_editor(
    input: &Entity<EditorState>,
    cx: &mut Context<Reader>,
) -> Vec<Subscription> {
    vec![cx.subscribe(input, |this, input, event: &InputEvent, cx| {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        let pending = &this.agent_queue_prompt.pending;
        if this.pane.agent_edit_queue.items.is_empty() && pending.items.is_empty() {
            return;
        }
        let Some(editing) = this.pane.editing.as_ref() else {
            return;
        };
        if editing.input().entity_id() != input.entity_id() {
            return;
        }
        let new_text = editing.input().read(cx).value().to_string();
        let path = this.selected_file().to_owned();
        let pending = &mut this.agent_queue_prompt.pending;
        pending.note_text_changed(&path, &new_text);
        if this
            .pane
            .agent_edit_queue
            .note_text_changed(&path, &new_text)
        {
            cx.notify();
        }
    })]
}

impl Reader {
    pub(super) fn agent_queue_available(&self) -> bool {
        !self.single_file
            && !self.read_only
            && !self.pane.outside_link
            && !self.selected_file().is_empty()
    }

    fn queue_source(&self, cx: &App) -> String {
        match self.pane.editing.as_ref().filter(|e| e.is_markdown()) {
            Some(editing) => editing.input().read(cx).value().to_string(),
            None => self.read_source().to_owned(),
        }
    }

    /// The note as saved; Read mode renders a rewritten copy without properties.
    fn read_source(&self) -> &str {
        let pane = &self.pane;
        pane.note_canonical_source
            .as_deref()
            .unwrap_or(&pane.note_source)
    }

    pub(super) fn selection_for_queue(
        &self,
        cx: &App,
    ) -> Result<(std::ops::Range<usize>, String), &'static str> {
        if let Some(editing) = self.pane.editing.as_ref().filter(|e| e.is_markdown()) {
            let input = editing.input().read(cx);
            let selected = input.selected_text().to_string();
            if selected.is_empty() {
                return Err(NO_SELECTION);
            }
            let range = input.selected_range();
            return Ok((range, selected));
        }
        if self.pane.editing.is_some() {
            return Err(NO_SELECTION);
        }
        if let Some(page) = self.pane.query_navigation.active.borrow().as_ref() {
            return page.selected_in_note(self.read_source(), cx);
        }
        let content = self.pane.content.read(cx);
        let selected = content.selected_text_as(SelectionFormat::Source);
        if selected.is_empty() {
            return Err(NO_SELECTION);
        }
        let (shown, range) = (&self.pane.note_source, content.selected_source_range());
        locate_read_selection(shown, self.read_source(), range, &selected)
            .map(|range| (range, selected))
            .ok_or(UNPLACED_SELECTION)
    }

    fn verify_demo_queue_next(&self) -> Option<(std::ops::Range<usize>, String, String)> {
        std::env::var_os("OKILUM_AGENT_EDIT_QUEUE_DEMO")?;
        if !self.selected_file().ends_with("Notes/queue-demo.md") {
            return None;
        }
        const WORDS: &[(&str, &str)] = &[
            ("ALPHA", "Make apricot jam"),
            ("BETA", "Ripen for bread"),
            ("GAMMA", "Pit for pie"),
        ];
        let index = self.pane.agent_edit_queue.items.len();
        let (word, instruction) = WORDS.get(index)?;
        let range = locate_quote_range(&self.pane.note_source, word)?;
        Some((range, word.to_string(), (*instruction).to_string()))
    }

    pub(super) fn begin_queue_agent_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.agent_queue_available() {
            return;
        }
        if let Some((range, quote, instruction)) = self.verify_demo_queue_next() {
            let path = self.selected_file().to_owned();
            match self
                .pane
                .agent_edit_queue
                .push_anchor(&path, range, quote, instruction)
            {
                Ok(_) => {
                    self.pane.agent_edit_queue_open = true;
                    self.pane
                        .agent_edit_queue
                        .snapshot_text(&path, &self.pane.note_source);
                    reader_toast::transient("Queued for agent", window, cx);
                    cx.notify();
                }
                Err(QueueAddError::CapReached) => {
                    reader_toast::error("Agent queue is full", window, cx);
                }
                Err(QueueAddError::EmptySelection) | Err(QueueAddError::InvalidRange) => {}
            }
            return;
        }
        let (path, source) = (self.selected_file().to_owned(), self.queue_source(cx));
        let pending = match self.selection_for_queue(cx).and_then(|(range, quote)| {
            DocumentQueue::pending(&path, &source, range, quote).map_err(|_| NO_SELECTION)
        }) {
            Ok(pending) => pending,
            Err(reason) => return reader_toast::transient(reason, window, cx),
        };
        if self.agent_queue_prompt.input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Short instruction for the agent…")
            });
            let submit = cx.subscribe_in(
                &input,
                window,
                |reader, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        reader.submit_queue_prompt(window, cx);
                    }
                },
            );
            self.agent_queue_prompt.input = Some(input);
            self.agent_queue_prompt._submit = Some(submit);
        }
        self.agent_queue_prompt
            .focus
            .get_or_insert_with(|| cx.focus_handle());
        self.agent_queue_prompt.pending = pending;
        self.agent_queue_prompt.error = None;
        self.agent_queue_prompt.open = true;
        let input_focus = self.agent_queue_prompt.input.clone();
        if let Some(input) = &input_focus {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
        }
        cx.on_next_frame(window, move |_, window, cx| {
            if let Some(input) = input_focus {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        });
        cx.notify();
    }

    /// Closes the prompt and queues nothing. The focus goes from the field or a
    /// button, no longer drawn, to the note, unless it is elsewhere (#4339).
    pub(super) fn cancel_queue_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent_queue_prompt.open {
            let prompt = self.agent_queue_prompt.focus.as_ref();
            if window.focused(cx).is_none()
                || prompt.is_some_and(|prompt| prompt.contains_focused(window, cx))
            {
                self.focus_document(window, cx);
            }
            self.agent_queue_prompt.open = false;
            self.agent_queue_prompt.pending.clear();
            self.agent_queue_prompt.error = None;
            cx.notify();
        }
    }

    pub(super) fn queue_prompt_open(&self) -> bool {
        self.agent_queue_prompt.open
    }

    pub(super) fn submit_queue_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let instruction = self
            .agent_queue_prompt
            .input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let instruction = instruction.trim().to_owned();
        if instruction.is_empty() {
            self.agent_queue_prompt.error = Some("Enter a short instruction".into());
            cx.notify();
            return;
        }
        // Only the pending note's own text moves the selection.
        let (path, source) = (self.selected_file().to_owned(), self.queue_source(cx));
        let pending = &mut self.agent_queue_prompt.pending;
        pending.note_text_changed(&path, &source);
        match self.pane.agent_edit_queue.adopt(pending, &instruction) {
            Ok(()) => {
                self.pane.agent_edit_queue_open = true;
                self.cancel_queue_prompt(window, cx);
                reader_toast::transient("Queued for agent", window, cx);
            }
            Err(QueueAddError::CapReached) => {
                self.agent_queue_prompt.error = Some(format!(
                    "Agent queue is full (max {} items)",
                    agent_edit_queue::MAX_ITEMS
                ));
                cx.notify();
            }
            Err(QueueAddError::EmptySelection) => {
                self.cancel_queue_prompt(window, cx);
            }
            Err(QueueAddError::InvalidRange) => {
                self.agent_queue_prompt.error = Some("Invalid selection range".into());
                cx.notify();
            }
        }
    }

    pub(super) fn remove_agent_queue_item(&mut self, id: String, cx: &mut Context<Self>) {
        self.pane.agent_edit_queue.remove(&id);
        if self.pane.agent_edit_queue.items.is_empty() {
            self.pane.agent_edit_queue.clear();
            self.pane.agent_edit_queue_open = false;
        }
        cx.notify();
    }

    pub(super) fn clear_agent_queue(&mut self, cx: &mut Context<Self>) {
        self.pane.agent_edit_queue.clear();
        self.pane.agent_edit_queue_open = false;
        cx.notify();
    }

    pub(super) fn send_agent_edit_batch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_agent_edit_batch_beside(Vec::new(), window, cx);
    }

    /// `beside`: sessions that may have the edits and that the user leaves
    /// behind for a new one. The batch is built again from the saved note.
    fn send_agent_edit_batch_beside(
        &mut self,
        beside: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.agent_edit_queue.items.is_empty() || self.pane.agent_edit_queue.sending {
            return;
        }
        let path = self.selected_file().to_owned();
        let state_dir = self
            .session_directory
            .clone()
            .or_else(|| reader_ui_state::state_directory(cx).ok());
        let Some(store) = AgentWriteStore::open(&self.vault_root, state_dir.as_deref())
            .ok()
            .filter(|_| !self.single_file && !self.read_only && !self.pane.outside_link)
        else {
            reader_toast::error("Agent proposals are unavailable here", window, cx);
            return;
        };
        if self
            .pane
            .editing
            .as_ref()
            .filter(|e| e.is_markdown())
            .is_some_and(|e| e.is_dirty(cx))
            && !self.save_source(cx)
        {
            reader_toast::error("Save the note before sending the agent batch", window, cx);
            return;
        }
        let queue = &self.pane.agent_edit_queue;
        let packet = match store
            .read_exact_bytes_optional(&path)
            .map_err(|err| err.message)
            .and_then(|disk| queue.checked_batch(&path, disk.as_deref()))
        {
            Ok(packet) => packet,
            Err(err) => {
                reader_toast::error(format!("Agent batch was not sent: {err}"), window, cx);
                return;
            }
        };

        let mock = std::env::var_os("OKILUM_AGENT_EDIT_QUEUE_MOCK").is_some();

        if mock {
            let state_dir = state_dir.as_deref().unwrap_or_else(|| Path::new("."));
            let response_path = std::env::var_os("OKILUM_AGENT_EDIT_QUEUE_MOCK_RESPONSE")
                .map(PathBuf::from)
                .unwrap_or_else(|| mock_response_path(state_dir));
            match load_mock_response(&response_path).and_then(|response| {
                apply_mock_batch(&store, &packet, &response).map_err(|e| e.to_string())
            }) {
                Ok(_) => {
                    self.pane.agent_edit_queue.clear();
                    self.pane.agent_edit_queue_open = false;
                    self.refresh_agent_proposals(cx);
                    reader_toast::transient("Agent batch delivered (mock)", window, cx);
                }
                Err(err) => reader_toast::error(format!("Mock batch failed: {err}"), window, cx),
            }
            return;
        }

        let pane = self.pane.id();
        self.pane.agent_edit_queue.sending = true;
        let vault = self.vault_root.clone();
        let sent = okilum_shell_project::reader_agent_batch::send(
            vault,
            state_dir,
            packet.clone(),
            beside,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let result = sent.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(surface) = this.surface_mut(pane) {
                    surface.agent_edit_queue.sending = false;
                    if result.is_ok() {
                        surface.agent_edit_queue.delivered(&packet);
                        surface.agent_edit_queue_open &= !surface.agent_edit_queue.items.is_empty();
                    }
                }
                match result {
                    Ok(_) => {
                        reader_toast::transient("Agent batch sent to a T3 session", window, cx)
                    }
                    Err(choice @ SendError::NeedsChoice { .. }) => {
                        this.offer_new_batch_session(pane, packet.path, choice, window, cx)
                    }
                    Err(err) => reader_toast::error(err.to_string(), window, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn offer_new_batch_session(
        &mut self,
        pane: reader_panes::PaneId,
        path: String,
        choice: SendError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = format!("{choice}. A new session can propose the same edits a second time.");
        let SendError::NeedsChoice { sessions } = choice else {
            return;
        };
        let beside: Vec<_> = sessions
            .into_iter()
            .map(|session| session.thread_id)
            .collect();
        let reader = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let (reader, path, beside) = (reader.clone(), path.clone(), beside.clone());
            dialog
                .title("Send the edits to a new T3 session?")
                .width(px(520.))
                .child(
                    div()
                        .id("agent-batch-session-details")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .text_sm()
                        .child(wrapped_label("agent-batch-warning", detail.clone())),
                )
                .on_ok(|_, _, _| false)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("agent-batch-cancel")
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("agent-batch-new-session")
                                .primary()
                                .label("New session")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = reader.update(cx, |this, cx| {
                                        if this.pane.id() != pane || this.selected_file() != path {
                                            let notice =
                                                format!("Open {path} to send its agent batch");
                                            return reader_toast::error(notice, window, cx);
                                        }
                                        this.send_agent_edit_batch_beside(
                                            beside.clone(),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    pub(super) fn render_agent_queue_prompt(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.agent_queue_prompt.open {
            return None;
        }
        let p = brand::palette(cx);
        let input = self.agent_queue_prompt.input.clone()?;
        let focus = self.agent_queue_prompt.focus.clone()?;
        let error = self.agent_queue_prompt.error.clone();
        let pending = &self.agent_queue_prompt.pending;
        Some(
            v_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .bg(p.surface)
                .border_b_1()
                .border_color(p.border)
                .debug_selector(|| "agent-edit-queue-prompt".into())
                .track_focus(&focus)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Agent: Queue edit"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(p.text_muted)
                        .children(pending.items.first().map(|item| item.quote.clone())),
                )
                .child(h_flex().w_full().child(div().flex_1().child(input.clone())))
                .when_some(error, |col, err| {
                    col.child(div().text_sm().text_color(cx.theme().danger).child(err))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("agent-queue-submit")
                                .small()
                                .primary()
                                .label("Queue")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_queue_prompt(window, cx);
                                })),
                        )
                        .child(
                            Button::new("agent-queue-cancel")
                                .small()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_queue_prompt(window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_agent_edit_queue_panel(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.pane.agent_edit_queue_open || self.pane.agent_edit_queue.items.is_empty() {
            return None;
        }
        let p = brand::palette(cx);
        let items = self.pane.agent_edit_queue.items.clone();
        Some(
            v_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_3()
                .gap_2()
                .bg(p.surface)
                .border_b_1()
                .border_color(p.border)
                .debug_selector(|| "agent-edit-queue-panel".into())
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Agent queue"),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("agent-queue-send")
                                        .small()
                                        .outline()
                                        .label("Send batch")
                                        .disabled(self.pane.agent_edit_queue.sending)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_agent_edit_batch(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("agent-queue-clear")
                                        .small()
                                        .ghost()
                                        .label("Clear")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_agent_queue(cx);
                                        })),
                                ),
                        ),
                )
                .children(items.iter().map(|item| {
                    let id = item.id.clone();
                    let badge = item.target_deleted.then_some("Target deleted");
                    v_flex()
                        .gap_0p5()
                        .p_2()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.border)
                        .child(
                            h_flex()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(item.instruction.clone()),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "agent-queue-remove-{id}"
                                    )))
                                    .small()
                                    .ghost()
                                    .label("Remove")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_agent_queue_item(id.clone(), cx);
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.text_muted)
                                .child(item.quote.clone()),
                        )
                        .when_some(badge, |col, text| {
                            col.child(div().text_xs().text_color(cx.theme().warning).child(text))
                        })
                }))
                .into_any_element(),
        )
    }
}
