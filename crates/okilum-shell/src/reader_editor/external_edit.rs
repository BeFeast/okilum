//! «Open block in external editor» (#1993). Pure planning, block sync rules,
//! and session state live in `okilum_shell_text::external_edit` (#3241).
use super::code_comforts::{self, Block};
use super::*;
use gpui_component::notification::Notification;
pub(super) use okilum_shell_text::external_edit::{
    current_plan, decide, editor_label, import, menu_fact, newline, spawn, Outcome, Session,
    Sessions, MAX_FILE_BYTES, POLL,
};
use std::ops::Range;

gpui::actions!(okilum, [OpenBlockExternally, StopBlockExternally]);

/// The context menu's snapshot observes the input; a session that starts or
/// ends without a text edit tells it so.
fn refresh_menu_facts(input: &Entity<EditorState>, cx: &mut App) {
    input.update(cx, |_, cx| cx.notify());
}

impl Reader {
    /// See [`menu_fact`]; for the editor's context menu snapshot.
    pub(crate) fn external_block_fact(&self, text: &str, cursor: usize) -> Option<bool> {
        menu_fact(
            text,
            cursor,
            self.pane.editing.as_ref().map(|e| &e.external),
        )
    }

    /// The note editor's input, its text and the block around the caret, when
    /// the block may be opened externally.
    fn external_block(&self, cx: &App) -> Option<(Entity<EditorState>, String, Block)> {
        let editing = self
            .pane
            .editing
            .as_ref()
            .filter(|editing| editing.markdown)?;
        let input = editing.input.clone();
        let (text, cursor) = {
            let state = input.read(cx);
            (state.value().to_string(), state.cursor())
        };
        let block = code_comforts::block_at(&text, cursor)?;
        Some((input, text, block))
    }

    /// «Open block in external editor» (the context menu and the command).
    pub(super) fn open_block_externally(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preferred = crate::open_in::preferred(cx);
        self.start_external_block(
            move |path| {
                let launch = current_plan(preferred, path);
                spawn(&launch)
                    .map(|()| launch.label.clone())
                    .map_err(|error| anyhow::anyhow!("Cannot open in {}: {error:#}", launch.label))
            },
            window,
            cx,
        );
    }

    /// Start editing the caret's block with `launch`, which opens the file
    /// and names the editor. Opening a block that is already open starts it
    /// afresh from the note's current text.
    pub(super) fn start_external_block(
        &mut self,
        launch: impl FnOnce(&Path) -> anyhow::Result<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let Some((input, text, block)) = self.external_block(cx) else {
            reader_toast::transient(
                "Place the caret inside a code block to open it in an external editor.",
                window,
                cx,
            );
            return None;
        };
        if !input.read(cx).is_editable() {
            reader_toast::error("This note can’t be changed right now.", window, cx);
            return None;
        }
        let mut session = match Session::start(&text, &block, &self.pane.current_rel) {
            Ok(session) => session,
            Err(error) => {
                reader_toast::error(
                    format!("The code block couldn’t be prepared for editing: {error:#}"),
                    window,
                    cx,
                );
                return None;
            }
        };
        let label = match launch(&session.file) {
            Ok(label) => label,
            Err(error) => {
                reader_toast::error(format!("{error:#}"), window, cx);
                return None;
            }
        };
        session.label = label.clone();
        let id = session.id;
        let editing = self.pane.editing.as_mut()?;
        // One session per block: the old file goes with the old session.
        editing
            .external
            .0
            .retain(|other| !other.edits(&text, &block.body));
        editing.external.0.push(session);
        refresh_menu_facts(&editing.input, cx);
        self.watch_external_block(id, cx);
        let reader = cx.weak_entity();
        reader_toast::push(
            Notification::new()
                .message(format!(
                    "Editing the code block in {label}. Saving there updates this note."
                ))
                .action(move |_, _, cx| {
                    let reader = reader.clone();
                    reader_icon_button(
                        "external-block-stop",
                        IconName::Close,
                        "Stop external editing",
                        cx,
                    )
                    .debug_selector(|| "external-block-stop".into())
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        let _ =
                            reader.update(cx, |reader, cx| reader.stop_external_session(id, cx));
                        notice.dismiss(window, cx);
                    }))
                }),
            Some(Duration::from_secs(6)),
            window,
            cx,
        );
        cx.notify();
        Some(id)
    }

    /// «Stop external editing» for the caret's block.
    pub(super) fn stop_block_externally(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        let (text, cursor) = {
            let state = editing.input.read(cx);
            (state.value().to_string(), state.cursor())
        };
        let Some(block) = code_comforts::block_at(&text, cursor) else {
            return;
        };
        let before = editing.external.0.len();
        editing
            .external
            .0
            .retain(|session| !session.edits(&text, &block.body));
        if editing.external.0.len() != before {
            refresh_menu_facts(&editing.input, cx);
            reader_toast::transient("Stopped editing the code block externally.", window, cx);
        }
        cx.notify();
    }

    fn stop_external_session(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(editing) = self.pane.editing.as_mut() {
            editing.external.0.retain(|session| session.id != id);
            refresh_menu_facts(&editing.input, cx);
        }
        cx.notify();
    }

    /// Check the block's file for a save until the session ends.
    fn watch_external_block(&mut self, id: u64, cx: &mut Context<Self>) {
        let handle = self.reader_window;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL).await;
            let alive = handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.poll_external_block(id, window, cx))
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if !alive {
                break;
            }
        })
        .detach();
    }

    /// One check of a session's file; `false` once the session is over.
    fn poll_external_block(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = self.pane.editing.as_mut().and_then(|e| e.external.get(id)) else {
            return false;
        };
        // Missing for a moment while an editor replaces the file: wait.
        let Ok(meta) = std::fs::metadata(&session.file) else {
            return true;
        };
        if meta.len() > MAX_FILE_BYTES {
            return true;
        }
        let Ok(bytes) = std::fs::read(&session.file) else {
            return true;
        };
        if bytes == session.seen {
            return true;
        }
        session.seen = bytes.clone();
        let label = session.label.clone();
        match String::from_utf8(bytes) {
            Ok(file) => self.external_block_saved(id, &file, window, cx),
            Err(_) => reader_toast::error(
                format!("The file saved in {label} isn’t UTF-8 text, so the note was not changed."),
                window,
                cx,
            ),
        }
        true
    }

    /// A save in the external editor: write it back into its block only.
    fn external_block_saved(
        &mut self,
        id: u64,
        file: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        let input = editing.input.clone();
        let Some(session) = editing.external.get(id) else {
            return;
        };
        let label = session.label.clone();
        let (text, selection) = {
            let state = input.read(cx);
            (state.value().to_string(), state.selected_range())
        };
        match decide(&text, &session.range, &session.body, session.fence, file) {
            Outcome::Unchanged => {}
            Outcome::ClosesFence => reader_toast::error(
                format!(
                    "A line of the code saved in {label} would end the code block, so the note was not changed."
                ),
                window,
                cx,
            ),
            Outcome::Conflict => {
                let edited = import(file, newline(&text));
                reader_toast::push(
                    Notification::warning(format!(
                        "This code block changed in Okilum while it was open in {label}, so the edited code was not applied."
                    ))
                    .action(move |_, _, cx| {
                        let edited = edited.clone();
                        reader_icon_button(
                            "external-block-copy",
                            IconName::Copy,
                            "Copy edited code",
                            cx,
                        )
                        .debug_selector(|| "external-block-copy".into())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(edited.clone()))
                        })
                    }),
                    None,
                    window,
                    cx,
                );
            }
            Outcome::Apply { range, body } => {
                let edits = vec![(range.clone(), body.clone())];
                let selection = lists::map_offset(&edits, selection.start, false)
                    ..lists::map_offset(&edits, selection.end, true);
                let applied = input.update(cx, |state, cx| {
                    state.replace_source_edits(&edits, selection, window, cx)
                });
                if !applied {
                    reader_toast::error(
                        "This note can’t be changed right now, so the edited code was not applied.",
                        window,
                        cx,
                    );
                    return;
                }
                let previous = std::mem::replace(&mut session.body, body);
                session.range = range.start..range.start + session.body.len();
                let applied_range = session.range.clone();
                let stamp = input.read(cx).source_stamp();
                let reader = cx.weak_entity();
                reader_toast::push(
                    Notification::new()
                        .message(format!("Code block updated from {label}"))
                        .action(move |_, _, cx| {
                            let reader = reader.clone();
                            let previous = previous.clone();
                            let range = applied_range.clone();
                            Button::new("external-block-undo")
                                .small()
                                .label("Undo")
                                .debug_selector(|| "external-block-undo".into())
                                .on_click(cx.listener(move |notice, _, window, cx| {
                                    let _ = reader.update(cx, |reader, cx| {
                                        reader.undo_external_write(
                                            id,
                                            stamp,
                                            range.clone(),
                                            &previous,
                                            window,
                                            cx,
                                        )
                                    });
                                    notice.dismiss(window, cx);
                                }))
                        }),
                    Some(Duration::from_secs(8)),
                    window,
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// The toast's Undo: put the block's previous code back, while nothing
    /// else changed the note since the write-back. The editor's own Undo
    /// takes the write-back back at any time, as one step.
    fn undo_external_write(
        &mut self,
        id: u64,
        stamp: okilum_shell_editor::projection::SourceStamp,
        range: Range<usize>,
        previous: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        let input = editing.input.clone();
        if input.read(cx).source_stamp() != stamp {
            reader_toast::transient(
                "The note changed since; use Undo in the editor instead.",
                window,
                cx,
            );
            return;
        }
        let end = range.start + previous.len();
        let applied = input.update(cx, |state, cx| {
            state.replace_source_edits(
                &[(range.clone(), previous.to_owned())],
                end..end,
                window,
                cx,
            )
        });
        if applied {
            if let Some(session) = editing.external.get(id) {
                session.range = range.start..end;
                session.body = previous.to_owned();
            }
        }
        cx.notify();
    }

    /// The external-editing actions on the note editor's column.
    pub(super) fn external_block_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .on_action(cx.listener(|this, _: &OpenBlockExternally, window, cx| {
                this.open_block_externally(window, cx)
            }))
            .on_action(cx.listener(|this, _: &StopBlockExternally, window, cx| {
                this.stop_block_externally(window, cx)
            }))
    }
}
