//! A note reference can enter a Discussion only after choosing its goal.
use super::*;

impl BrainView {
    pub fn offer_inbox_question(&mut self, path: String) {
        self.inbox_question = Some(path);
    }

    fn inbox_source_available(&self, path: &str) -> bool {
        self.expected_workspace.is_some()
            && self.expected_workspace.as_ref() == Some(&self.capabilities["workspace"])
            && self.source_list.iter().any(|source| source["path"] == path)
    }

    fn can_draft_inbox_question(&self, path: &str, cx: &App) -> bool {
        self.inbox_source_available(path)
            && self.new_conversation_enabled()
            && !self.dirty(cx)
            && !self.source_loading
            && !self.discussion_note.active()
            && self.compose.read(cx).value().trim().is_empty()
    }

    pub(super) fn inbox_question_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.inbox_question.as_ref()?;
        let goal = text(&self.snapshot["goal"]["title"]);
        let label = if goal.is_empty() {
            "Select a goal to draft the question".into()
        } else {
            format!("Draft in {goal}")
        };
        let available = self.inbox_source_available(path);
        Some(
            h_flex()
                .px_4()
                .py_2()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .child(format!("Note context: {path}")),
                )
                .when(!available && !self.busy, |row| {
                    row.child(
                        div()
                            .text_sm()
                            .child("This note is unavailable in this Brain."),
                    )
                })
                .child(
                    crate::brand::control("draft-inbox-ai-question", cx)
                        .label(label)
                        .disabled(!self.can_draft_inbox_question(path, cx))
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.draft_inbox_question(window, cx)
                            }),
                        ),
                )
                .child(
                    crate::brand::control("dismiss-inbox-ai-question", cx)
                        .ghost()
                        .label("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.inbox_question = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn draft_inbox_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.inbox_question.as_ref() else {
            return;
        };
        if !self.can_draft_inbox_question(path, cx) {
            return;
        }
        let path = self.inbox_question.take().expect("Inbox note was checked");
        self.collection = Collection::Goals;
        self.show_capture = false;
        self.note_navigate_surface(Surface::Conversation, window, cx);
        self.begin_new_conversation(window, cx);
        self.selected_sources.insert(path.clone());
        self.compose.update(cx, |input, cx| {
            input.set_value(
                format!("Note context: {path}\n\nMy question:\n"),
                window,
                cx,
            );
        });
        cx.notify();
    }
}
