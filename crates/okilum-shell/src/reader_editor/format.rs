//! Formatting keys and typed autoformat (#1636). In a Markdown note
//! Cmd/Ctrl+B, Cmd/Ctrl+I, Cmd/Ctrl+Shift+X and Cmd+` (Ctrl+` elsewhere)
//! toggle bold, italic, strikethrough and inline code; Cmd/Ctrl+1…6 set the
//! heading level and Cmd/Ctrl+Alt+0 makes a paragraph (Cmd/Ctrl+0 stays the
//! text zoom reset). Typing `*` `_` `~` `=` or `` ` `` with a selection wraps
//! it; brackets and quotes close themselves (Settings → Editor), `*` `_` and
//! `` ` `` only when that is switched on.
//!
//! A toggle finds the wrapper around the selection or the caret through the
//! same classifier that conceals it in Live Preview, so a hidden `**` is
//! removed like a visible one. Every command and every typed autoformat is
//! one Undo step; Backspace right after a typed autoformat takes back only
//! the autoformat (patch 0088). Keys are matched by key position, so Russian
//! and Hebrew layouts reach them too.

use super::ime_guard::Trigger;
use super::lists::ListEdit;
use super::*;
use okilum_shell_editor::reader_editor::format::{heading, quote, toggle, Inline};
pub(super) use okilum_shell_text::reader_editor_format::typed_hook;
pub(crate) use okilum_shell_text::reader_editor_format::{
    bind_keys, format_menu, Heading1, Heading2, Heading3, Heading4, Heading5, Heading6, Paragraph,
    ToggleBold, ToggleInlineCode, ToggleItalic, ToggleQuote, ToggleStrikethrough,
};
use std::ops::Range;

impl Reader {
    /// Run a formatting command on the note editor's text and selection.
    fn format_command(
        &mut self,
        command: impl FnOnce(&str, Range<usize>) -> Option<ListEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing changes the text under a composition.
        if !self.ime_allows(Trigger::Text, cx) {
            return;
        }
        let Some(input) = self.list_input(window, cx) else {
            return;
        };
        let (text, selection) = {
            let state = input.read(cx);
            (state.value(), state.selected_range())
        };
        if let Some(edit) = command(&text, selection) {
            self.apply_list_edit(&input, edit, window, cx);
        }
    }

    fn format_inline(&mut self, kind: Inline, window: &mut Window, cx: &mut Context<Self>) {
        self.format_command(|text, selection| toggle(text, selection, kind), window, cx);
    }

    fn format_heading(&mut self, level: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.format_command(
            |text, selection| heading(text, selection, level),
            window,
            cx,
        );
    }

    /// The formatting keys and menu items on the note editor's column.
    pub(super) fn format_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .on_action(cx.listener(|this, _: &ToggleBold, window, cx| {
                this.format_inline(Inline::Bold, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleItalic, window, cx| {
                this.format_inline(Inline::Italic, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleStrikethrough, window, cx| {
                this.format_inline(Inline::Strike, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleInlineCode, window, cx| {
                this.format_inline(Inline::Code, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleQuote, window, cx| {
                this.format_command(quote, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Heading1, window, cx| this.format_heading(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading2, window, cx| this.format_heading(2, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading3, window, cx| this.format_heading(3, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading4, window, cx| this.format_heading(4, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading5, window, cx| this.format_heading(5, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Heading6, window, cx| this.format_heading(6, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Paragraph, window, cx| this.format_heading(0, window, cx)),
            )
    }
}
