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
#[cfg(test)]
pub(crate) use okilum_shell_editor::reader_editor::lists::apply;
pub(crate) use okilum_shell_editor::reader_editor::lists::{
    bom, in_code, line_at, line_end, line_start, map_offset, Edit, Line, ListEdit, SCAN_LINES,
};
use okilum_shell_editor::reader_editor::lists::{enter_text, indent_text, revert_text, Revert};

/// The revert of the last continuation, valid while the source and caret are
/// exactly as that continuation left them.
pub(super) struct PendingRevert {
    stamp: gpui_component::input::projection::SourceStamp,
    revert: Revert,
}

impl Reader {
    /// The note editor, when a list command may run in it now: a Markdown
    /// note, focused and editable, no completion owning the key.
    pub(super) fn list_input(&self, window: &Window, cx: &App) -> Option<Entity<EditorState>> {
        let editing = self.pane.editing.as_ref()?;
        let input = editing.input.read(cx);
        (editing.markdown
            && input.focus_handle(cx).is_focused(window)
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

/// The keys in a real note editor: the capture on the editor column, the
/// input's own handling around it, and Undo.
#[cfg(test)]
mod key_tests {
    use super::*;
    // `super::*` brings gpui's `test`; `#[gpui::test]` expands to `#[test]`.
    use ::core::prelude::v1::test;
    use gpui_component::input::{Redo, Undo};
    use std::ops::Range;
    use std::time::Duration;

    struct Note {
        reader: Entity<Reader>,
        input: Entity<EditorState>,
        _directory: tempfile::TempDir,
    }

    fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(directory.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        (
            Note {
                reader,
                input,
                _directory: directory,
            },
            visual,
        )
    }

    /// Replace the note with `text` (no history) and put the caret at `|` or
    /// the selection at `[` … `]`.
    fn set(note: &Note, visual: &mut VisualTestContext, text: &str) {
        let (text, selection) = if text.contains(['|', '[']) {
            tests_marked(text)
        } else {
            (text.to_string(), text.len()..text.len())
        };
        note.input
            .update_in(visual, |i, window, cx| i.set_value(text, window, cx));
        note.input
            .update(visual, |i, cx| i.set_selected_range(selection, cx));
        visual.run_until_parked();
    }

    fn tests_marked(text: &str) -> (String, Range<usize>) {
        if let Some(at) = text.find('|') {
            return (text.replacen('|', "", 1), at..at);
        }
        let start = text.find('[').unwrap();
        let end = text.find(']').unwrap() - 1;
        (text.replacen('[', "", 1).replacen(']', "", 1), start..end)
    }

    /// The note with its caret marked, as `set` takes it.
    fn shown(note: &Note, visual: &mut VisualTestContext) -> String {
        note.input.read_with(visual, |i, _| {
            let mut text = i.value().to_string();
            let range = i.selected_range();
            if range.is_empty() {
                text.insert(range.start, '|');
            } else {
                text.insert(range.end, ']');
                text.insert(range.start, '[');
            }
            text
        })
    }

    fn keys(visual: &mut VisualTestContext, keys: &str) {
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
    }

    fn undo(visual: &mut VisualTestContext) {
        visual.dispatch_action(Undo);
        visual.run_until_parked();
    }

    fn redo(visual: &mut VisualTestContext) {
        visual.dispatch_action(Redo);
        visual.run_until_parked();
    }

    /// Each prefix continues; one Undo takes the continuation back and
    /// leaves what was typed, Redo brings it again.
    #[gpui::test]
    fn every_prefix_continues_and_one_undo_takes_it_back(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for (prefix, next) in [
            ("- ", "- "),
            ("* ", "* "),
            ("+ ", "+ "),
            ("1. ", "2. "),
            ("1) ", "2) "),
            ("> ", "> "),
            ("- [x] ", "- [ ] "),
            ("  - ", "  - "),
        ] {
            set(&note, visual, "");
            visual.simulate_input(&format!("{prefix}item"));
            visual.run_until_parked();
            keys(visual, "enter");
            assert_eq!(
                shown(&note, visual),
                format!("{prefix}item\n{next}|"),
                "{prefix:?} continues"
            );
            undo(visual);
            assert_eq!(
                shown(&note, visual),
                format!("{prefix}item|"),
                "{prefix:?}: one Undo keeps the typing"
            );
            redo(visual);
            assert_eq!(shown(&note, visual), format!("{prefix}item\n{next}|"));
        }
        // Not a list, or a list inside a fence: the input's own Enter.
        set(&note, visual, "text|");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "text\n|");
        set(&note, visual, "```\n- a|");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "```\n- a\n|", "no list in code");
    }

    #[gpui::test]
    fn typing_after_a_continuation_is_its_own_undo_step(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "");
        visual.simulate_input("- a");
        keys(visual, "enter");
        visual.simulate_input("b");
        visual.run_until_parked();
        assert_eq!(shown(&note, visual), "- a\n- b|");
        undo(visual);
        assert_eq!(shown(&note, visual), "- a\n- |");
        undo(visual);
        assert_eq!(shown(&note, visual), "- a|");
    }

    /// The continuation and the renumbering below it are one Undo step.
    #[gpui::test]
    fn renumbering_is_part_of_the_same_undo_step(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "1. a|\n2. b\n3. c");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "1. a\n2. |\n3. b\n4. c");
        undo(visual);
        assert_eq!(shown(&note, visual), "1. a|\n2. b\n3. c");
        redo(visual);
        assert_eq!(shown(&note, visual), "1. a\n2. |\n3. b\n4. c");
    }

    #[gpui::test]
    fn enter_on_an_empty_item_outdents_then_leaves_the_list(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "- a\n  - b\n  - |");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "- a\n  - b\n- |", "outdent");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "- a\n  - b\n|", "out of the list");
        undo(visual);
        assert_eq!(shown(&note, visual), "- a\n  - b\n- |");
        set(&note, visual, "> quote\n> |");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "> quote\n|");
    }

    #[gpui::test]
    fn shift_enter_breaks_the_line_without_a_marker(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "- [ ] a|");
        keys(visual, "shift-enter");
        assert_eq!(shown(&note, visual), "- [ ] a\n      |");
        undo(visual);
        assert_eq!(shown(&note, visual), "- [ ] a|");
    }

    #[gpui::test]
    fn tab_and_shift_tab_work_from_anywhere_and_on_a_selection(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "1. a\n2. b|c\n3. d");
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "1. a\n   1. b|c\n2. d");
        keys(visual, "shift-tab");
        assert_eq!(shown(&note, visual), "1. a\n2. b|c\n3. d");
        undo(visual);
        assert_eq!(shown(&note, visual), "1. a\n   1. b|c\n2. d", "one step");
        undo(visual);
        assert_eq!(shown(&note, visual), "1. a\n2. b|c\n3. d", "one step");

        set(&note, visual, "- a\n[- b\n- c]\n- d");
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "- a\n[  - b\n  - c]\n- d");
        keys(visual, "shift-tab");
        assert_eq!(shown(&note, visual), "- a\n[- b\n- c]\n- d");
        undo(visual);
        undo(visual);
        assert_eq!(shown(&note, visual), "- a\n[- b\n- c]\n- d");

        // Plain text keeps the input's Tab.
        set(&note, visual, "ab|");
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "ab  |");
    }

    #[gpui::test]
    fn backspace_right_after_a_continuation_takes_back_only_the_marker(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "1. a|\n2. b");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "1. a\n2. |\n3. b");
        keys(visual, "backspace");
        assert_eq!(shown(&note, visual), "1. a\n   |\n2. b", "the line stays");
        keys(visual, "backspace");
        assert_eq!(
            shown(&note, visual),
            "1. a\n  |\n2. b",
            "then a plain delete"
        );

        // Not right after: the caret moved away and the text changed.
        set(&note, visual, "- a|");
        keys(visual, "enter");
        visual.simulate_input("x");
        keys(visual, "backspace");
        keys(visual, "backspace");
        assert_eq!(shown(&note, visual), "- a\n-|");
    }

    /// Live Preview edits the same source through the same keys: the list
    /// commands run there too, each one Undo step.
    #[gpui::test]
    fn lists_continue_and_indent_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
        set(&note, visual, "- [x] a|");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "- [x] a\n- [ ] |");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "- [x] a\n|", "out of the list");
        undo(visual);
        assert_eq!(shown(&note, visual), "- [x] a\n- [ ] |");
        undo(visual);
        assert_eq!(shown(&note, visual), "- [x] a|");

        set(&note, visual, "1. a\n2. b|c");
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "1. a\n   1. b|c");
        undo(visual);
        assert_eq!(shown(&note, visual), "1. a\n2. b|c");
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
    }

    fn compose(note: &Note, visual: &mut VisualTestContext, text: &str) {
        note.input.update_in(visual, |i, window, cx| {
            i.replace_and_mark_text_in_range(None, text, None, window, cx)
        });
        visual.run_until_parked();
    }

    /// While an input method composes nothing runs: no continuation, no list
    /// indent. The Enter that commits the composition continues no list;
    /// after the settle Enter continues again (positive control).
    #[gpui::test]
    fn no_list_command_runs_during_a_composition(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "- a|");
        compose(&note, visual, "か");
        keys(visual, "enter");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert!(
            !text.contains("\n- "),
            "no continuation on preedit: {text:?}"
        );

        set(&note, visual, "- a\n- b|");
        compose(&note, visual, "か");
        keys(visual, "tab");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert!(
            text.starts_with("- a\n- b"),
            "no list indent on preedit: {text:?}"
        );

        set(&note, visual, "- a|");
        compose(&note, visual, "か");
        note.input.update_in(visual, |i, window, cx| {
            let marked = i.marked_text_range(window, cx);
            i.replace_text_in_range(marked, "漢", window, cx)
        });
        visual.run_until_parked();
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "- a漢\n|", "the committing Enter");
        visual
            .executor()
            .advance_clock(super::super::ime_guard::IME_SETTLE + Duration::from_millis(100));
        visual.run_until_parked();
        note.input
            .update(visual, |i, cx| i.set_selected_range(6..6, cx));
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "- a漢\n- |\n", "after the settle");
    }
}
