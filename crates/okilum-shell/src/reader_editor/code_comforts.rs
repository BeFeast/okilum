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
    block_at, blocks, fence, typed_hook, Block, Indentation,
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
    cx.bind_keys([KeyBinding::new(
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

    fn clear_code_indentation(&mut self) {
        if let Some(editing) = &mut self.pane.editing {
            editing.code_indentation.clear();
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_component::input::{Redo, Undo};

    struct Note {
        reader: Entity<Reader>,
        input: Entity<EditorState>,
        _directory: tempfile::TempDir,
    }

    fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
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

    /// `|` is the caret; `[` and `]` a selection.
    fn marked(text: &str) -> (String, Range<usize>) {
        if let Some(at) = text.find('|') {
            return (text.replacen('|', "", 1), at..at);
        }
        let start = text.find('[').unwrap();
        let end = text.find(']').unwrap() - 1;
        (text.replacen('[', "", 1).replacen(']', "", 1), start..end)
    }

    /// Replace the note (no history) and place the marked caret or selection.
    fn set(note: &Note, visual: &mut VisualTestContext, text: &str) {
        // Each fixture scenario replaces its document/history. Reset its
        // ephemeral fence policy too; ordinary typing/Undo below does not.
        note.reader
            .update(visual, |reader, _| reader.clear_code_indentation());
        let (text, selection) = marked(text);
        note.input
            .update_in(visual, |i, window, cx| i.set_value(text, window, cx));
        note.input
            .update(visual, |i, cx| i.set_selected_range(selection, cx));
        visual.run_until_parked();
    }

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

    /// Type one character, as a key press delivers it.
    fn typed(visual: &mut VisualTestContext, ch: &str) {
        visual.simulate_input(ch);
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

    fn sheet_open(note: &Note, visual: &mut VisualTestContext) -> bool {
        note.reader.read_with(visual, |r, _| r.shortcut_sheet.open)
    }

    /// Typing pairs, wrapping, type-over and escapes inside a block; one
    /// Undo takes each back. Prose and the fence lines keep the Markdown
    /// hook (positive controls).
    fn pairs_in(note: &Note, visual: &mut VisualTestContext) {
        set(note, visual, "é ✓\n```rust\nfn main|\n```");
        typed(visual, "(");
        assert_eq!(shown(note, visual), "é ✓\n```rust\nfn main(|)\n```");
        typed(visual, ")");
        assert_eq!(
            shown(note, visual),
            "é ✓\n```rust\nfn main()|\n```",
            "type-over"
        );
        typed(visual, " ");
        typed(visual, "{");
        assert_eq!(shown(note, visual), "é ✓\n```rust\nfn main() {|}\n```");
        undo(visual);
        assert_eq!(
            shown(note, visual),
            "é ✓\n```rust\nfn main() |\n```",
            "one step"
        );
        redo(visual);
        assert_eq!(shown(note, visual), "é ✓\n```rust\nfn main() {|}\n```");

        // Strings with Unicode, the closing quote typed over, an escape.
        set(note, visual, "```py\ns = |\n```");
        typed(visual, "\"");
        assert_eq!(shown(note, visual), "```py\ns = \"|\"\n```");
        typed(visual, "日");
        typed(visual, "\\");
        typed(visual, "\"");
        assert_eq!(
            shown(note, visual),
            "```py\ns = \"日\\\"|\"\n```",
            "an escaped quote is literal"
        );
        typed(visual, "\"");
        assert_eq!(
            shown(note, visual),
            "```py\ns = \"日\\\"\"|\n```",
            "type-over"
        );
        // An apostrophe after a word stays one character.
        set(note, visual, "```py\n# it|\n```");
        typed(visual, "'");
        assert_eq!(shown(note, visual), "```py\n# it'|\n```");

        // A selection is wrapped, and stays selected.
        set(note, visual, "```js\nx = [a + b];\n```");
        typed(visual, "(");
        assert_eq!(shown(note, visual), "```js\nx = ([a + b]);\n```");
        undo(visual);
        assert_eq!(shown(note, visual), "```js\nx = [a + b];\n```");
        // Markdown wrappers are not code pairs: `*` replaces the selection.
        set(note, visual, "```js\nx = [a];\n```");
        typed(visual, "*");
        assert_eq!(shown(note, visual), "```js\nx = *|;\n```");
        // Positive control: in prose the Markdown hook still wraps.
        set(note, visual, "some [text]\n```js\nx\n```");
        typed(visual, "*");
        assert_eq!(shown(note, visual), "some *[text]*\n```js\nx\n```");
        // The closing fence line is not body: plain typing, no pair.
        set(note, visual, "```js\nx\n```|");
        typed(visual, "{");
        assert_eq!(shown(note, visual), "```js\nx\n```{|");

        // CRLF and an unclosed fence: still the block's body.
        set(note, visual, "a\r\n```c\r\nint f|\r\n```\r\n");
        typed(visual, "(");
        assert_eq!(shown(note, visual), "a\r\n```c\r\nint f(|)\r\n```\r\n");
        set(note, visual, "```js\nfoo|");
        typed(visual, "[");
        assert_eq!(shown(note, visual), "```js\nfoo[|]");
    }

    fn template_quotes_in(note: &Note, visual: &mut VisualTestContext) {
        for language in ["js", "javascript", "ts", "typescript", "tsx"] {
            let before = format!("```{language}\nconst text = |;\n```");
            set(note, visual, &before);
            typed(visual, "`");
            let paired = format!("```{language}\nconst text = `|`;\n```");
            assert_eq!(shown(note, visual), paired, "{language}");
            undo(visual);
            assert_eq!(shown(note, visual), before, "one Undo removes both quotes");
            redo(visual);
            assert_eq!(shown(note, visual), paired);
            typed(visual, "日");
            typed(visual, "`");
            assert_eq!(
                shown(note, visual),
                format!("```{language}\nconst text = `日`|;\n```"),
                "type over the closing template quote"
            );

            set(
                note,
                visual,
                &format!("```{language}\nconst text = [日];\n```"),
            );
            typed(visual, "`");
            assert_eq!(
                shown(note, visual),
                format!("```{language}\nconst text = `[日]`;\n```")
            );
            undo(visual);
            assert_eq!(
                shown(note, visual),
                format!("```{language}\nconst text = [日];\n```"),
                "wrapping is one Undo"
            );
        }
        set(note, visual, "```js\nconst text = `a\\|`;\n```");
        typed(visual, "`");
        assert_eq!(
            shown(note, visual),
            "```js\nconst text = `a\\`|`;\n```",
            "an escaped template quote is inserted literally"
        );
        for language in ["", "rust", "python", "unknown"] {
            set(note, visual, &format!("```{language}\nvalue = |\n```"));
            typed(visual, "`");
            assert_eq!(
                shown(note, visual),
                format!("```{language}\nvalue = `|\n```")
            );
            set(note, visual, &format!("```{language}\n[value]\n```"));
            typed(visual, "`");
            assert_eq!(shown(note, visual), format!("```{language}\n`|\n```"));
        }
    }

    #[gpui::test]
    fn template_quotes_pair_wrap_and_undo_in_source(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        template_quotes_in(&note, visual);
    }

    #[gpui::test]
    fn template_quotes_pair_wrap_and_undo_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        template_quotes_in(&note, visual);
        assert!(note.reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().live_preview.enabled
        }));
    }

    fn go_raw_strings_in(note: &Note, visual: &mut VisualTestContext) {
        set(note, visual, "```go\nvalue := |;\n```");
        typed(visual, "`");
        assert_eq!(shown(note, visual), "```go\nvalue := `|`;\n```");
        undo(visual);
        assert_eq!(
            shown(note, visual),
            "```go\nvalue := |;\n```",
            "one Undo removes both delimiters"
        );
        redo(visual);
        assert_eq!(shown(note, visual), "```go\nvalue := `|`;\n```");
        typed(visual, "日");
        typed(visual, "`");
        assert_eq!(
            shown(note, visual),
            "```go\nvalue := `日`|;\n```",
            "raw quote type-over"
        );

        set(note, visual, "```go\r\nvalue := [first\r\nsecond]\r\n```");
        typed(visual, "`");
        assert_eq!(
            shown(note, visual),
            "```go\r\nvalue := `[first\r\nsecond]`\r\n```",
            "multiline raw string keeps CRLF and selection"
        );
        undo(visual);
        assert_eq!(
            shown(note, visual),
            "```go\r\nvalue := [first\r\nsecond]\r\n```"
        );

        // A raw path ending in a backslash still closes with one backtick.
        set(note, visual, "```go\npath := `C:\\tmp\\|`;\n```");
        typed(visual, "`");
        assert_eq!(
            shown(note, visual),
            "```go\npath := `C:\\tmp\\`|;\n```",
            "backslash does not escape a Go raw delimiter"
        );
        // The JS template-string escape policy remains different.
        set(note, visual, "```js\npath = `C:\\tmp\\|`;\n```");
        typed(visual, "`");
        assert_eq!(
            shown(note, visual),
            "```js\npath = `C:\\tmp\\`|`;\n```",
            "JS backslash still escapes the typed quote"
        );
        set(note, visual, "```bash\nvalue=|\n```");
        typed(visual, "`");
        assert_eq!(
            shown(note, visual),
            "```bash\nvalue=`|\n```",
            "shell substitution is not a guessed raw string"
        );
    }

    #[gpui::test]
    fn go_raw_strings_pair_wrap_type_over_and_undo_in_source(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        go_raw_strings_in(&note, visual);
    }

    #[gpui::test]
    fn go_raw_strings_pair_wrap_type_over_and_undo_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        go_raw_strings_in(&note, visual);
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
    }

    #[gpui::test]
    fn brackets_and_quotes_pair_inside_a_code_block(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        pairs_in(&note, visual);
    }

    fn enter_in(note: &Note, visual: &mut VisualTestContext) {
        set(note, visual, "```rust\nfn main() {|}\n```");
        keys(visual, "enter");
        assert_eq!(shown(note, visual), "```rust\nfn main() {\n    |\n}\n```");
        undo(visual);
        assert_eq!(
            shown(note, visual),
            "```rust\nfn main() {|}\n```",
            "one step"
        );
        redo(visual);
        assert_eq!(shown(note, visual), "```rust\nfn main() {\n    |\n}\n```");

        // The line's indentation stays; Python opens a level after `:`.
        set(note, visual, "```python\ndef f():\n  x = 1|\n```");
        keys(visual, "enter");
        assert_eq!(
            shown(note, visual),
            "```python\ndef f():\n  x = 1\n  |\n```"
        );
        set(note, visual, "```python\ndef f():|\n```");
        keys(visual, "enter");
        assert_eq!(shown(note, visual), "```python\ndef f():\n    |\n```");
        // CRLF keeps CRLF.
        set(note, visual, "```c\r\n\tif (x) {|\r\n```");
        keys(visual, "enter");
        assert_eq!(shown(note, visual), "```c\r\n\tif (x) {\r\n\t\t|\r\n```");

        // A list marker in code is code; outside it the list continues.
        set(note, visual, "```\n  - a|\n```");
        keys(visual, "enter");
        assert_eq!(shown(note, visual), "```\n  - a\n  |\n```");
        set(note, visual, "- a|\n```\nx\n```");
        keys(visual, "enter");
        assert_eq!(
            shown(note, visual),
            "- a\n- |\n```\nx\n```",
            "positive control"
        );
    }

    #[gpui::test]
    fn enter_keeps_and_opens_indentation_in_a_code_block(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        enter_in(&note, visual);
    }

    fn python_literal_enter_in(note: &Note, visual: &mut VisualTestContext) {
        for nl in ["\n", "\r\n"] {
            for (before, after) in [
                ("  # note:|", "  # note:\n  |"),
                ("  value = \"label:|tail\"", "  value = \"label:\n  |tail\""),
                (
                    "  value = \"\"\"first\n  label:|tail\n  \"\"\"",
                    "  value = \"\"\"first\n  label:\n  |tail\n  \"\"\"",
                ),
                ("if ready:|", "if ready:\n    |"),
                ("def run():|", "def run():\n    |"),
            ] {
                let original = format!("intro\n```python\n{before}\n```\nafter").replace('\n', nl);
                let expected = format!("intro\n```python\n{after}\n```\nafter").replace('\n', nl);
                set(note, visual, &original);
                keys(visual, "enter");
                assert_eq!(shown(note, visual), expected, "{before}, {nl:?}");
                undo(visual);
                assert_eq!(
                    shown(note, visual),
                    original,
                    "one Undo keeps all authored source"
                );
                redo(visual);
                assert_eq!(shown(note, visual), expected);
            }
        }
    }

    #[gpui::test]
    fn python_literal_enter_preserves_indent_and_undo_in_source(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        python_literal_enter_in(&note, visual);
    }

    #[gpui::test]
    fn python_literal_enter_preserves_indent_and_undo_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        python_literal_enter_in(&note, visual);
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
    }

    fn indent_in(note: &Note, visual: &mut VisualTestContext) {
        set(note, visual, "```python\nif x:\n[a = 1\nb = 2]\n```");
        keys(visual, "tab");
        assert_eq!(
            shown(note, visual),
            "```python\nif x:\n[    a = 1\n    b = 2]\n```"
        );
        keys(visual, "shift-tab");
        assert_eq!(shown(note, visual), "```python\nif x:\n[a = 1\nb = 2]\n```");
        undo(visual);
        assert_eq!(
            shown(note, visual),
            "```python\nif x:\n[    a = 1\n    b = 2]\n```",
            "one step"
        );
        undo(visual);
        assert_eq!(shown(note, visual), "```python\nif x:\n[a = 1\nb = 2]\n```");
        redo(visual);
        assert_eq!(
            shown(note, visual),
            "```python\nif x:\n[    a = 1\n    b = 2]\n```"
        );

        // A caret: Tab inserts the block's own level (two spaces here).
        set(note, visual, "```js\nif (x) {\n  y();\n|\n```");
        keys(visual, "tab");
        assert_eq!(shown(note, visual), "```js\nif (x) {\n  y();\n  |\n```");

        // A selection that leaves the block changes only the block's lines.
        set(note, visual, "```sh\n[echo a\n```\n- item]");
        keys(visual, "tab");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert_eq!(text, "```sh\n    echo a\n```\n- item");
        set(note, visual, "```sh\n  [echo a\n```\nprose]");
        keys(visual, "shift-tab");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert_eq!(text, "```sh\necho a\n```\nprose");
    }

    #[gpui::test]
    fn tab_and_shift_tab_indent_the_selected_code_lines(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        indent_in(&note, visual);
    }

    fn select_code_text(note: &Note, visual: &mut VisualTestContext, needle: &str) {
        let text = value(note, visual);
        let start = text.find(needle).unwrap();
        note.input.update(visual, |input, cx| {
            input.set_selected_range(start..start + needle.len(), cx)
        });
        visual.run_until_parked();
    }

    fn stable_code_indent_in(note: &Note, visual: &mut VisualTestContext) {
        for nl in ["\n", "\r\n"] {
            let original = "# Two spaces\n```python\nif ok:\n  [act()]\n```".replace('\n', nl);
            let four = "# Two spaces\n```python\nif ok:\n    [act()]\n```".replace('\n', nl);
            let six = "# Two spaces\n```python\nif ok:\n      [act()]\n```".replace('\n', nl);
            set(note, visual, &original);
            keys(visual, "tab");
            assert_eq!(shown(note, visual), four);
            keys(visual, "tab");
            assert_eq!(
                shown(note, visual),
                six,
                "repeated Tab keeps a two-space unit"
            );
            keys(visual, "shift-tab");
            assert_eq!(shown(note, visual), four);
            keys(visual, "shift-tab");
            assert_eq!(shown(note, visual), original, "authored two spaces survive");
            undo(visual);
            assert_eq!(shown(note, visual), four);
            undo(visual);
            assert_eq!(shown(note, visual), six);
            redo(visual);
            assert_eq!(shown(note, visual), four);
            keys(visual, "shift-tab");
            assert_eq!(
                shown(note, visual),
                original,
                "unit survives history generations too"
            );
        }
        set(note, visual, "# Body edit\n```py\nif ok:\n  [act()]\n```");
        keys(visual, "tab");
        typed(visual, "changed()");
        keys(visual, "shift-tab");
        assert_eq!(
            shown(note, visual),
            "# Body edit\n```py\nif ok:\n  changed()|\n```",
            "body typing retains this fence's unit"
        );

        set(
            note,
            visual,
            "# Enter policy\n```py\nif ok:\n[  if nested:]\n```",
        );
        keys(visual, "tab");
        note.input.update(visual, |input, cx| {
            let end = input.selected_range().end;
            input.set_selected_range(end..end, cx);
        });
        visual.run_until_parked();
        keys(visual, "enter");
        assert_eq!(
            shown(note, visual),
            "# Enter policy\n```py\nif ok:\n    if nested:\n      |\n```",
            "Enter shares the stable two-space unit"
        );
        undo(visual);
        undo(visual);
        assert_eq!(
            shown(note, visual),
            "# Enter policy\n```py\nif ok:\n[  if nested:]\n```"
        );

        let adjacent = "# Adjacent\n```py\nif ok:\n  [first()]\n```\n\n```py\nif other:\n        second()\n```";
        set(note, visual, adjacent);
        keys(visual, "tab");
        keys(visual, "shift-tab");
        assert_eq!(shown(note, visual), adjacent);
        select_code_text(note, visual, "second()");
        keys(visual, "tab");
        assert!(
            value(note, visual).contains("\n                second()\n"),
            "second fence uses its own eight-space unit"
        );
        keys(visual, "shift-tab");
        assert!(value(note, visual).contains("\n        second()\n"));
        select_code_text(note, visual, "first()");
        keys(visual, "tab");
        assert!(
            value(note, visual).contains("\n    first()\n"),
            "returning fence does not inherit eight spaces"
        );
        keys(visual, "shift-tab");
        assert_eq!(shown(note, visual), adjacent);
    }

    #[gpui::test]
    fn stable_code_indent_roundtrip_and_fence_isolation_in_source(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        stable_code_indent_in(&note, visual);
    }

    #[gpui::test]
    fn stable_code_indent_roundtrip_and_fence_isolation_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        stable_code_indent_in(&note, visual);
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
    }

    fn blank_line_indent_in(note: &Note, visual: &mut VisualTestContext) {
        // The selection includes the body newlines, ending at the untouched
        // closing fence. Every selected blank code line must receive a level.
        for nl in ["\n", "\r\n"] {
            let source = "intro\n```python\n[\n\n]```\nafter".replace('\n', nl);
            set(note, visual, &source);
            keys(visual, "tab");
            let indented = "intro\n```python\n[    \n    \n]```\nafter".replace('\n', nl);
            assert_eq!(
                shown(note, visual),
                indented,
                "selected empty code lines, {nl:?}"
            );
            keys(visual, "shift-tab");
            assert_eq!(shown(note, visual), source, "round trip, {nl:?}");
            undo(visual);
            assert_eq!(shown(note, visual), indented, "outdent is one Undo");
            undo(visual);
            assert_eq!(shown(note, visual), source, "indent is one Undo");
            redo(visual);
            assert_eq!(shown(note, visual), indented);
        }
        set(note, visual, "```python\n[ \n\t\n]```");
        keys(visual, "tab");
        assert_eq!(
            shown(note, visual),
            "```python\n[\t \n\t\t\n]```",
            "selected whitespace keeps its authored spaces/tabs"
        );
        keys(visual, "shift-tab");
        assert_eq!(shown(note, visual), "```python\n[ \n\t\n]```");
        // A selection ending at the next body line's start must not indent
        // that unselected line. Blank lines in a mixed selection still count.
        set(note, visual, "```python\n[call()\n\n]next()\n```");
        keys(visual, "tab");
        assert_eq!(
            shown(note, visual),
            "```python\n[    call()\n    \n]next()\n```"
        );
        undo(visual);
        assert_eq!(shown(note, visual), "```python\n[call()\n\n]next()\n```");
        // Extending through the closer/prose still modifies only code lines,
        // including the last empty line, not the fence or following paragraph.
        set(note, visual, "```python\n[call()\n\n```\nafter]");
        keys(visual, "tab");
        assert_eq!(
            shown(note, visual),
            "```python\n[    call()\n    \n```\nafter]"
        );
        keys(visual, "shift-tab");
        assert_eq!(shown(note, visual), "```python\n[call()\n\n```\nafter]");
    }

    #[gpui::test]
    fn blank_selected_code_lines_indent_outdent_and_undo_in_source(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        blank_line_indent_in(&note, visual);
    }

    #[gpui::test]
    fn blank_selected_code_lines_indent_outdent_and_undo_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        blank_line_indent_in(&note, visual);
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_preview
            .enabled));
    }

    fn comment_in(note: &Note, visual: &mut VisualTestContext) {
        for (fence, open, done) in [
            (
                "rust",
                "[let a = 1;\n    let b = 2;]",
                "[// let a = 1;\n//     let b = 2;]",
            ),
            (
                "rs",
                "  [let a = 1;\n\n  let b = 2;]",
                "  [// let a = 1;\n\n  // let b = 2;]",
            ),
            ("python", "[x = 1\ny = 2]", "[# x = 1\n# y = 2]"),
            ("py", "if x:\n    pass|", "if x:\n    # pass|"),
            ("csharp", "[var a = 1;]", "[// var a = 1;]"),
            ("C#", "[var a = 1;]", "[// var a = 1;]"),
            ("cs", "[var a = 1;]", "[// var a = 1;]"),
            ("sql", "[select 1;]", "[-- select 1;]"),
        ] {
            set(note, visual, &format!("é\n```{fence}\n{open}\n```"));
            keys(visual, "ctrl-/");
            assert_eq!(
                shown(note, visual),
                format!("é\n```{fence}\n{done}\n```"),
                "{fence}"
            );
            keys(visual, "ctrl-/");
            assert_eq!(
                shown(note, visual),
                format!("é\n```{fence}\n{open}\n```"),
                "{fence} round trip"
            );
            undo(visual);
            assert_eq!(
                shown(note, visual),
                format!("é\n```{fence}\n{done}\n```"),
                "{fence} one step"
            );
            undo(visual);
            assert_eq!(shown(note, visual), format!("é\n```{fence}\n{open}\n```"));
            redo(visual);
            assert_eq!(shown(note, visual), format!("é\n```{fence}\n{done}\n```"));
            assert!(!sheet_open(note, visual), "{fence}: the key is the block's");
        }

        // Unknown or no language: no guessed syntax, still editable.
        for fence in ["", "foo", "json"] {
            set(note, visual, &format!("```{fence}\nvalue|\n```"));
            keys(visual, "ctrl-/");
            assert_eq!(
                shown(note, visual),
                format!("```{fence}\nvalue|\n```"),
                "{fence:?}"
            );
            typed(visual, "(");
            assert_eq!(
                shown(note, visual),
                format!("```{fence}\nvalue(|)\n```"),
                "{fence:?}"
            );
            assert!(!sheet_open(note, visual));
        }

        // A selection from prose into the block comments only code lines.
        set(note, visual, "[intro\n```rust\nlet a = 1;]\n```\n- item");
        keys(visual, "ctrl-/");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert_eq!(text, "intro\n```rust\n// let a = 1;\n```\n- item");
        set(note, visual, "```rust\n[let a = 1;\n```\n- item]");
        keys(visual, "ctrl-/");
        let text = note.input.read_with(visual, |i, _| i.value().to_string());
        assert_eq!(text, "```rust\n// let a = 1;\n```\n- item");

        // Positive control: in prose the key still opens the shortcut sheet.
        set(note, visual, "prose|\n```rust\nx\n```");
        keys(visual, "ctrl-/");
        assert!(
            sheet_open(note, visual),
            "the key reaches the sheet in prose"
        );
        assert_eq!(
            note.input.read_with(visual, |i, _| i.value().to_string()),
            "prose\n```rust\nx\n```"
        );
    }

    #[gpui::test]
    fn the_comment_key_toggles_the_language_line_comment(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        comment_in(&note, visual);
    }

    /// Live Preview edits the same source through the same keys.
    #[gpui::test]
    fn code_comforts_work_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader
            .update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        let live = |visual: &mut VisualTestContext| {
            note.reader.read_with(visual, |r, _| {
                r.pane.editing.as_ref().unwrap().live_preview.enabled
            })
        };
        assert!(live(visual));
        pairs_in(&note, visual);
        enter_in(&note, visual);
        indent_in(&note, visual);
        comment_in(&note, visual);
        assert!(live(visual));
    }

    fn compose(note: &Note, visual: &mut VisualTestContext, text: &str) {
        note.input.update_in(visual, |i, window, cx| {
            i.replace_and_mark_text_in_range(None, text, None, window, cx)
        });
        visual.run_until_parked();
    }

    fn value(note: &Note, visual: &mut VisualTestContext) -> String {
        note.input.read_with(visual, |i, _| i.value().to_string())
    }

    /// No pairing, indentation or comment while an input method composes.
    /// After the settle the same keys work again (positive control).
    #[gpui::test]
    fn nothing_runs_during_a_composition(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "```rust\nfn f|\n```");
        compose(&note, visual, "(");
        assert_eq!(
            value(&note, visual),
            "```rust\nfn f(\n```",
            "preedit pairs nothing"
        );

        set(&note, visual, "```rust\nfn f() {|\n```");
        compose(&note, visual, "か");
        keys(visual, "ctrl-/");
        assert!(
            !value(&note, visual).contains("//"),
            "no comment on preedit"
        );
        keys(visual, "tab");
        assert!(
            !value(&note, visual).contains("    "),
            "no indent on preedit"
        );

        set(&note, visual, "```rust\nfn f() {|\n```");
        compose(&note, visual, "か");
        note.input.update_in(visual, |i, window, cx| {
            let marked = i.marked_text_range(window, cx);
            i.replace_text_in_range(marked, "漢", window, cx)
        });
        visual.run_until_parked();
        keys(visual, "enter");
        assert!(
            !value(&note, visual).contains("\n    "),
            "the committing Enter opens no level: {:?}",
            value(&note, visual)
        );
        visual
            .executor()
            .advance_clock(super::super::ime_guard::IME_SETTLE + Duration::from_millis(100));
        visual.run_until_parked();
        set(&note, visual, "```rust\nfn f() {|\n```");
        keys(visual, "enter");
        assert_eq!(
            shown(&note, visual),
            "```rust\nfn f() {\n    |\n```",
            "after the settle"
        );
    }

    /// An editor that is not editable changes nothing: the comforts ask the
    /// same state the input does. The note's `Editor` element re-applies its
    /// editability on every frame, so each key arrives in the same update;
    /// the same keys without the lock are the positive control.
    #[gpui::test]
    fn a_read_only_editor_runs_no_comfort(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        let start = "```rust\n  fn f() {[let a = 1;]\n```";
        let press = |visual: &mut VisualTestContext, locked: bool, key: &str| {
            set(&note, visual, start);
            let input = note.input.clone();
            visual.update(|window, cx| {
                if locked {
                    input.update(cx, |i, cx| i.set_readonly(true, cx));
                    assert!(!input.read(cx).is_editable());
                }
                // The actions the keys map to, dispatched on the input's
                // node in this frame, before a redraw.
                let action: Box<dyn Action> = match key {
                    "tab" => Box::new(IndentInline),
                    "shift-tab" => Box::new(OutdentInline),
                    "enter" => Box::new(Enter {
                        secondary: false,
                        shift: false,
                    }),
                    "comment" => Box::new(ToggleCodeComment),
                    _ => {
                        // What the platform's input handler does for a typed key.
                        input.update(cx, |i, cx| i.replace_text_in_range(None, key, window, cx));
                        return;
                    }
                };
                let focus = input.read(cx).focus_handle(cx);
                focus.dispatch_action(action.as_ref(), window, cx);
            });
            visual.run_until_parked();
            value(&note, visual)
        };
        for key in ["(", "tab", "shift-tab", "enter", "comment"] {
            let unlocked = press(visual, false, key);
            assert_ne!(
                unlocked, "```rust\n  fn f() {let a = 1;\n```",
                "{key}: control"
            );
            assert_eq!(
                press(visual, true, key),
                "```rust\n  fn f() {let a = 1;\n```",
                "{key}: read-only"
            );
        }
    }
}
