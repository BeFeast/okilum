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
    fn start_external_block(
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
        stamp: gpui_component::input::projection::SourceStamp,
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    // -----------------------------------------------------------------------
    // In a note editor.

    struct Note {
        reader: Entity<Reader>,
        input: Entity<EditorState>,
        root: PathBuf,
        _directory: tempfile::TempDir,
    }

    fn open<'a>(cx: &'a mut TestAppContext, text: &str) -> (Note, &'a mut VisualTestContext) {
        cx.update(|cx| {
            // Notification animation uses the display clock, not the poll timer.
            cx.set_reduce_motion(true);
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), text).unwrap();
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
        input.update_in(visual, |input, window, cx| {
            input.focus_handle(cx).focus(window, cx)
        });
        (
            Note {
                reader,
                input,
                root,
                _directory: directory,
            },
            visual,
        )
    }

    fn caret(note: &Note, visual: &mut VisualTestContext, offset: usize) {
        note.input
            .update(visual, |i, cx| i.set_selected_range(offset..offset, cx));
        visual.run_until_parked();
    }

    fn value(note: &Note, visual: &mut VisualTestContext) -> String {
        note.input.read_with(visual, |i, _| i.value().to_string())
    }

    /// Open the caret's block with a stand-in editor; the file it got.
    fn start(note: &Note, visual: &mut VisualTestContext) -> (u64, PathBuf) {
        let opened = Rc::new(std::cell::RefCell::new(None));
        let record = opened.clone();
        let id = note
            .reader
            .update_in(visual, |r, window, cx| {
                r.start_external_block(
                    move |path| {
                        *record.borrow_mut() = Some(path.to_path_buf());
                        Ok("Test Editor".into())
                    },
                    window,
                    cx,
                )
            })
            .expect("the caret is in a code block");
        visual.run_until_parked();
        let path = opened.borrow().clone().expect("the editor got a file");
        (id, path)
    }

    /// The editor saves: the poll that follows picks it up.
    fn save(visual: &mut VisualTestContext, path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
        poll(visual);
    }

    fn poll(visual: &mut VisualTestContext) {
        visual.executor().advance_clock(POLL * 2);
        visual.run_until_parked();
    }

    fn shown_fact(note: &Note, visual: &mut VisualTestContext) -> Option<bool> {
        note.reader.read_with(visual, |r, cx| {
            // Request the same demand-driven facts as opening the menu.
            r.pane.editing.as_ref().unwrap().menu_facts().code_block(cx)
        })
    }

    /// A toast's control once the toast has slid into place.
    fn toast_control(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        poll(visual);
        // The test clock alone does not deliver the toast animation frames.
        for _ in 0..2 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
        let bounds = visual.debug_bounds(selector).expect(selector);
        let viewport = visual.update(|window, _| window.viewport_size());
        assert!(
            bounds.bottom() <= viewport.height,
            "{selector} is on screen"
        );
        bounds
    }

    fn sessions(note: &Note, visual: &mut VisualTestContext) -> usize {
        note.reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().map_or(0, |e| e.external.0.len())
        })
    }

    const NOTE: &str = "# Plan\n\n```rs\nfn main() {}\n```\n\nAfter.\n";

    /// #1993: a save in the editor comes back into the block only, as one
    /// Undo step, and the note's usual autosave writes it to disk.
    #[gpui::test]
    fn a_save_in_the_editor_comes_back_into_the_block(cx: &mut TestAppContext) {
        let (note, visual) = open(cx, NOTE);
        caret(&note, visual, NOTE.find("main").unwrap());
        let (_, path) = start(&note, visual);
        assert_eq!(path.extension().unwrap(), "rs", "the alias map's extension");
        assert!(!path.starts_with(&note.root), "outside the vault");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "fn main() {}\n");
        // Positive control: nothing changes until the editor saves.
        poll(visual);
        assert_eq!(value(&note, visual), NOTE);

        save(
            visual,
            &path,
            "fn main() {\n    diagnostic_println!(\"hi\");\n}\n",
        );
        let edited =
            "# Plan\n\n```rs\nfn main() {\n    diagnostic_println!(\"hi\");\n}\n```\n\nAfter.\n";
        assert_eq!(value(&note, visual), edited);
        assert!(
            visual.debug_bounds("external-block-undo").is_some(),
            "the toast offers Undo"
        );
        // The usual autosave, not a separate writer.
        visual.executor().advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(note.root.join("note.md")).unwrap(),
            edited
        );

        // A second save keeps following the same block.
        save(visual, &path, "fn main() {}\n");
        assert_eq!(value(&note, visual), NOTE);
        save(visual, &path, "fn main() { run() }\n");
        let again = NOTE.replace("fn main() {}", "fn main() { run() }");
        assert_eq!(value(&note, visual), again);
        // The editor's Undo takes the write-back back in one step.
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        assert_eq!(value(&note, visual), NOTE);
    }

    /// The toast's Undo restores the block's previous code.
    #[gpui::test]
    fn the_toast_undo_restores_the_previous_code(cx: &mut TestAppContext) {
        let (note, visual) = open(cx, NOTE);
        caret(&note, visual, NOTE.find("main").unwrap());
        let (_, path) = start(&note, visual);
        save(visual, &path, "fn main() { 1 }\n");
        assert_eq!(value(&note, visual), NOTE.replace("{}", "{ 1 }"));
        let undo = toast_control(visual, "external-block-undo");
        visual.simulate_click(undo.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(value(&note, visual), NOTE);
        // The block is still followed after the toast's Undo.
        save(visual, &path, "fn main() { 2 }\n");
        assert_eq!(value(&note, visual), NOTE.replace("{}", "{ 2 }"));
    }

    /// When the block changed in Okilum meanwhile, the save is not applied,
    /// the Okilum edit stays, and the edited code can be copied.
    #[gpui::test]
    fn a_block_changed_in_okilum_meanwhile_is_a_conflict(cx: &mut TestAppContext) {
        let (note, visual) = open(cx, NOTE);
        caret(&note, visual, NOTE.find("main").unwrap());
        let (_, path) = start(&note, visual);
        let at = NOTE.find("{}").unwrap() + 1;
        note.input.update_in(visual, |input, window, cx| {
            input.replace_text_in_range(Some(at..at), " local ", window, cx)
        });
        visual.run_until_parked();
        let local = NOTE.replace("{}", "{ local }");
        assert_eq!(
            value(&note, visual),
            local,
            "positive control: the Okilum edit"
        );
        save(visual, &path, "fn main() { external }\n");
        assert_eq!(value(&note, visual), local, "the save is not applied");
        assert!(visual.debug_bounds("external-block-undo").is_none());
        // The conflict is said, with the edited code to copy.
        let copy = toast_control(visual, "external-block-copy");
        visual.simulate_click(copy.center(), Modifiers::default());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("fn main() { external }")
            )
        });
        assert_eq!(sessions(&note, visual), 1);
    }

    /// Changing only the fence locally must not let an external save turn
    /// code into prose through validation against the old, longer fence.
    #[gpui::test]
    fn a_local_fence_edit_conflicts_without_losing_source_or_undo(cx: &mut TestAppContext) {
        let original = "# Plan\n\n````rs\nfn main() {}\n````\n\nAfter.\n";
        let (note, visual) = open(cx, original);
        caret(&note, visual, original.find("main").unwrap());
        let (_, path) = start(&note, visual);
        let end = original.rfind("````").unwrap();
        let start = original.find("````").unwrap();
        note.input.update_in(visual, |input, window, cx| {
            assert!(input.replace_source_edits(
                &[
                    (start..start + 1, String::new()),
                    (end..end + 1, String::new())
                ],
                start..start,
                window,
                cx,
            ));
        });
        visual.run_until_parked();
        let local = original.replace("````", "```");
        assert_eq!(value(&note, visual), local, "local fence edit took effect");
        save(visual, &path, "fn main() {}\n```\nexternal prose\n");
        assert_eq!(value(&note, visual), local, "external save is refused");
        assert!(visual.debug_bounds("external-block-copy").is_some());
        visual.executor().advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(note.root.join("note.md")).unwrap(),
            local
        );
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        assert_eq!(
            value(&note, visual),
            original,
            "the local edit remains undoable"
        );
        save(visual, &path, "fn main() { safe }\n");
        assert_eq!(value(&note, visual), original.replace("{}", "{ safe }"));
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        assert_eq!(
            value(&note, visual),
            original,
            "write-back remains one Undo"
        );
    }

    /// Cancelling: an editor closed without saving changes nothing; Stop and
    /// leaving the note editor end the session, remove its file, and a later
    /// save there changes nothing.
    #[gpui::test]
    fn cancelling_leaves_the_note_alone(cx: &mut TestAppContext) {
        let (note, visual) = open(cx, NOTE);
        caret(&note, visual, NOTE.find("main").unwrap());
        let (_, path) = start(&note, visual);
        // Closed without saving, or saved unchanged: nothing happens.
        poll(visual);
        save(visual, &path, "fn main() {}\n");
        assert_eq!(value(&note, visual), NOTE);
        assert!(visual.debug_bounds("external-block-undo").is_none());

        note.reader
            .update_in(visual, |r, window, cx| r.stop_block_externally(window, cx));
        visual.run_until_parked();
        assert_eq!(sessions(&note, visual), 0);
        assert!(!path.exists(), "the temporary file is removed");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        save(visual, &path, "fn main() { late }\n");
        assert_eq!(
            value(&note, visual),
            NOTE,
            "a save after Stop changes nothing"
        );

        // Leaving the editor ends the session the same way.
        let (_, path) = start(&note, visual);
        assert_eq!(sessions(&note, visual), 1);
        note.reader
            .update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        assert!(note
            .reader
            .read_with(visual, |r, _| r.pane.editing.is_none()));
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        save(visual, &path, "fn main() { late }\n");
        assert_eq!(
            std::fs::read_to_string(note.root.join("note.md")).unwrap(),
            NOTE
        );
    }

    /// Outside a code block the command does nothing but say so; a block is
    /// opened only once at a time.
    #[gpui::test]
    fn only_a_code_block_opens_and_reopening_restarts_it(cx: &mut TestAppContext) {
        let (note, visual) = open(cx, NOTE);
        caret(&note, visual, NOTE.find("After").unwrap());
        let none = note.reader.update_in(visual, |r, window, cx| {
            r.start_external_block(|_| panic!("no editor outside a block"), window, cx)
        });
        assert_eq!(none, None);
        assert_eq!(shown_fact(&note, visual), None, "no menu entry in prose");
        caret(&note, visual, NOTE.find("main").unwrap());
        assert_eq!(shown_fact(&note, visual), Some(false), "«Open block in …»");
        let (first, old) = start(&note, visual);
        assert_eq!(
            shown_fact(&note, visual),
            Some(true),
            "and «Stop external editing»"
        );
        let (second, new) = start(&note, visual);
        assert_ne!(first, second);
        assert_eq!(sessions(&note, visual), 1);
        assert!(!old.exists() && new.exists());
        // Text typed above moves the block; it is still the open one.
        note.input.update_in(visual, |input, window, cx| {
            input.replace_text_in_range(Some(0..0), "Intro\n", window, cx)
        });
        caret(&note, visual, NOTE.find("main").unwrap() + "Intro\n".len());
        assert_eq!(shown_fact(&note, visual), Some(true));
        note.reader
            .update_in(visual, |r, window, cx| r.stop_block_externally(window, cx));
        visual.run_until_parked();
        assert_eq!(shown_fact(&note, visual), Some(false));
    }
}
