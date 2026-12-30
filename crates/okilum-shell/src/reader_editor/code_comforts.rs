//! Editing comforts for short snippets in a Markdown note's fenced code
//! blocks (#1992). Inside the body of a fenced block, and only there:
//! brackets and quotes close themselves (Settings → Editor → brackets), wrap
//! a selection and type over their closer; Enter keeps the line's
//! indentation and opens a level after `{`, `(`, `[` (and `:` in Python);
//! Tab and Shift+Tab indent or outdent the selected lines; Cmd/Ctrl+/
//! toggles the line comment of the block's language.
//!
//! The fence lines and everything outside the block keep their Markdown
//! behaviour: a key that does not apply falls through to the list keys, the
//! formatting hook and the input's own handling. A selection that leaves
//! the block changes only the block's lines. A block whose language is
//! unknown or missing stays editable but gets no comment syntax: Okilum does
//! not guess one. Every change is one exact source edit set, one Undo step
//! through the editor's own history (patch 0087); nothing runs while an
//! input method composes or settles, or in a read-only editor.
use super::ime_guard::Trigger;
use super::lists;
use super::*;
use gpui_component::input::{Enter, Indent, IndentInline, Outdent, OutdentInline};
pub(super) use okilum_shell_text::code_comforts::{
    block_at, blocks, typed_hook, Block, Indentation,
};
use okilum_shell_text::code_comforts::{enter, indent, toggle_comment};
use std::ops::Range;

gpui::actions!(okilum, [ToggleCodeComment]);

/// The editor context the comment key is bound in.
const KEYS: &str = "ReaderSource > Input";

/// Marks that the comment key is in the keymap.
struct KeysBound;
impl Global for KeysBound {}

/// Bind Cmd/Ctrl+/ to the comment toggle in the note editor, once. Outside a
/// code block the action propagates, and the same key reaches the next
/// binding (the shortcut sheet) as before.
pub(super) fn ensure_keys(cx: &mut App) {
    if cx.has_global::<KeysBound>() {
        return;
    }
    cx.set_global(KeysBound);
    cx.bind_keys([gpui::key_binding(
        "secondary-/",
        ToggleCodeComment,
        Some(KEYS),
    )]);
}

impl Reader {
    /// The note editor's text, selection and the code block the selection
    /// starts in, when a code command may run now.
    fn code_block_input(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<(Entity<EditorState>, String, Range<usize>, Block)> {
        let input = self.list_input(window, cx)?;
        let (text, selection) = {
            let state = input.read(cx);
            let selection = state.selected_range();
            let rope =
                okilum_core::source_projection::revision::Text::from_rope(state.text().clone());
            okilum_shell_editor::reader_editor::rope_text::block_at(&rope, selection.start)?;
            (state.value().to_string(), selection)
        };
        let block = block_at(&text, selection.start)?;
        Some((input, text, selection, block))
    }

    fn code_indent_unit(
        &mut self,
        input: &Entity<EditorState>,
        text: &str,
        block: &Block,
        cx: &App,
    ) -> Option<String> {
        let document = input.read(cx).source_stamp().document;
        Some(
            self.pane
                .editing
                .as_mut()?
                .code_indentation
                .resolve(document, text, block, None),
        )
    }

    pub(crate) fn clear_code_indentation(&mut self) {
        if let Some(editing) = &mut self.pane.editing {
            editing.code_indentation.clear();
        }
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) const CODE_COMFORTS_IME_SETTLE: Duration = super::ime_guard::IME_SETTLE;

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn toggle_code_comment_action() -> Box<dyn Action> {
        Box::new(ToggleCodeComment)
    }

    fn code_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.secondary || action.shift || !self.ime_allows(Trigger::Enter, cx) {
            return;
        }
        let Some((input, text, selection, block)) = self.code_block_input(window, cx) else {
            self.clear_code_indentation();
            return;
        };
        if !block.contains(selection.end) {
            return;
        }
        let Some(unit) = self.code_indent_unit(&input, &text, &block, cx) else {
            return;
        };
        if let Some(edit) = enter(&text, &block, selection, &unit) {
            if self.apply_list_edit(&input, edit, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    fn code_indent(&mut self, outdent: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ime_allows(Trigger::Tab, cx) {
            return;
        }
        let Some((input, text, selection, block)) = self.code_block_input(window, cx) else {
            self.clear_code_indentation();
            return;
        };
        let Some(unit) = self.code_indent_unit(&input, &text, &block, cx) else {
            return;
        };
        let Some(edit) = indent(&text, &block, selection, outdent, &unit) else {
            return;
        };
        if edit.edits.is_empty() || self.apply_list_edit(&input, edit, window, cx) {
            cx.stop_propagation();
        }
    }

    fn code_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.list_input(window, cx) else {
            cx.propagate();
            return;
        };
        let (text, selection) = {
            let state = input.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        // The block the selection starts in, or the one it ends in when it
        // starts in prose: only that block's lines change.
        let block = block_at(&text, selection.start).or_else(|| {
            let end = if selection.end > selection.start
                && lists::line_start(&text, selection.end) == selection.end
            {
                selection.end - 1
            } else {
                selection.end
            };
            block_at(&text, end)
        });
        let Some(block) = block else {
            cx.propagate();
            return;
        };
        if !self.ime_allows(Trigger::Text, cx) {
            return;
        }
        let selection = selection.start.max(block.body.start)..selection.end;
        // No known comment syntax (or only blank lines): nothing is guessed,
        // and the key stays the block's.
        if let Some(edit) = toggle_comment(&text, &block, selection) {
            self.apply_list_edit(&input, edit, window, cx);
        }
    }

    /// The code-block keys on the note editor's column, captured before the
    /// list keys and the input; each falls through outside a block's body.
    pub(super) fn code_comfort_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .capture_action(
                cx.listener(|this, action: &Enter, window, cx| this.code_enter(action, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &IndentInline, window, cx| {
                    this.code_indent(false, window, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &Indent, window, cx| this.code_indent(false, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.code_indent(true, window, cx)
                }),
            )
            .capture_action(
                cx.listener(|this, _: &Outdent, window, cx| this.code_indent(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleCodeComment, window, cx| {
                    this.code_comment(window, cx)
                }),
            )
    }
}
