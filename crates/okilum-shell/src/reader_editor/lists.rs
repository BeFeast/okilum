//! Lists that continue themselves (#1635). In a Markdown note Enter on a
//! list item starts the next one (`-`, `*`, `+`, `1.`, `1)`, `>`; a task
//! starts unchecked), Enter on an empty item outdents it and then leaves the
//! list, Shift+Enter breaks the line without a marker, and Tab / Shift+Tab
//! move the item with its children from anywhere in the line or a whole
//! multi-line selection. Ordered lists renumber below the edit.
//!
//! Every command is one minimal edit set applied as one Undo step (patch
//! 0087). Backspace right after a continuation takes back only the marker:
//! the line stays, as a soft break would have left it. Nothing runs while an
//! input method composes or settles ([`Reader::ime_allows`]), inside a code
//! fence or front matter, or while a completion owns Enter and Tab.
//!
//! The pure text transformations live in `okilum-shell-editor` (#3515); this
//! module applies them to the note editor.
use super::ime_guard::Trigger;
use super::*;
use gpui_component::input::{Backspace, Enter, Indent, IndentInline, Outdent, OutdentInline};
use okilum_shell_editor::reader_editor::lists::{enter_text, indent_text, revert_text, Revert};
pub(crate) use okilum_shell_editor::reader_editor::lists::{line_start, map_offset, ListEdit};

/// The revert of the last continuation, valid while the source and caret are
/// exactly as that continuation left them.
pub(super) struct PendingRevert {
    stamp: okilum_shell_editor::projection::SourceStamp,
    revert: Revert,
}

impl Reader {
    /// The note editor, when a list command may run in it now: a Markdown
    /// note, focused and editable, no completion owning the key.
    pub(super) fn list_input(&self, window: &Window, cx: &App) -> Option<Entity<EditorState>> {
        let editing = self.pane.editing.as_ref()?;
        let input = editing.input.read(cx);
        (editing.markdown
            && editing.is_editor_focused(window, cx)
            && input.is_editable()
            && !input.completion_active(cx))
        .then(|| editing.input.clone())
    }

    pub(super) fn apply_list_edit(
        &mut self,
        input: &Entity<EditorState>,
        edit: ListEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let applied = self.apply_edit_out_of_view(input, edit, window, cx);
        if let Some(editing) = self.pane.editing.as_ref().filter(|_| applied) {
            editing.reveal_caret(cx);
        }
        applied
    }

    /// The same for an edit the user did not make at the caret: the view stays.
    pub(super) fn apply_edit_out_of_view(
        &mut self,
        input: &Entity<EditorState>,
        edit: ListEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let applied = input.update(cx, |state, cx| {
            state.replace_source_edits(&edit.edits, edit.selection.clone(), window, cx)
        });
        if let Some(editing) = self.pane.editing.as_mut() {
            editing.list_revert =
                applied
                    .then_some(edit.revert)
                    .flatten()
                    .map(|revert| PendingRevert {
                        stamp: input.read(cx).source_stamp(),
                        revert,
                    });
        }
        applied
    }

    /// Enter and Shift+Enter in the note editor (captured before the input).
    pub(super) fn list_enter(
        &mut self,
        action: &Enter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action.secondary || !self.ime_allows(Trigger::Enter, cx) {
            return;
        }
        let Some(input) = self.list_input(window, cx) else {
            return;
        };
        let (text, selection) = {
            let state = input.read(cx);
            (
                okilum_core::source_projection::revision::Text::from_rope(state.text().clone()),
                state.selected_range(),
            )
        };
        let fence = reader_ui_state::close_code_fences(cx)
            .then(|| {
                okilum_shell_editor::reader_editor::format::fences::enter_text(
                    &text,
                    selection.clone(),
                )
            })
            .flatten();
        if let Some(edit) = fence.or_else(|| enter_text(&text, selection, action.shift)) {
            if self.apply_list_edit(&input, edit, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    /// Tab and Shift+Tab, Cmd/Ctrl+] and Cmd/Ctrl+[ in the note editor.
    fn list_indent(&mut self, outdent: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ime_allows(Trigger::Tab, cx) {
            return;
        }
        let Some(input) = self.list_input(window, cx) else {
            return;
        };
        let (text, selection) = {
            let state = input.read(cx);
            (
                okilum_core::source_projection::revision::Text::from_rope(state.text().clone()),
                state.selected_range(),
            )
        };
        if let Some(edit) = indent_text(&text, selection, outdent) {
            if self.apply_list_edit(&input, edit, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    /// Backspace right after a continuation takes back only its marker.
    pub(super) fn list_backspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self
            .pane
            .editing
            .as_mut()
            .and_then(|editing| editing.list_revert.take())
        else {
            return;
        };
        // Nothing runs on preedit; a commit has changed the source anyway.
        if !self.ime_allows(Trigger::Text, cx) {
            return;
        }
        let Some(input) = self.list_input(window, cx) else {
            return;
        };
        let caret = pending.revert.prefix.end;
        let text = {
            let state = input.read(cx);
            if state.source_stamp() != pending.stamp || state.selected_range() != (caret..caret) {
                return;
            }
            okilum_core::source_projection::revision::Text::from_rope(state.text().clone())
        };
        if let Some(edit) = revert_text(&text, &pending.revert) {
            if self.apply_list_edit(&input, edit, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    /// The list keys on the note editor's column, captured before the input
    /// handles them; each falls through when no list command applies.
    pub(super) fn list_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .capture_action(
                cx.listener(|this, action: &Enter, window, cx| this.list_enter(action, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &Backspace, window, cx| this.list_backspace(window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &IndentInline, window, cx| {
                    this.list_indent(false, window, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &Indent, window, cx| this.list_indent(false, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.list_indent(true, window, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &Outdent, window, cx| this.list_indent(true, window, cx)),
            )
    }
}
