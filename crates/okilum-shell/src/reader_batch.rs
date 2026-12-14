//! Explicit, serial batches reuse the single-item recovery and revision guards.
use super::*;
use gpui_component::{notification::Notification, WindowExt};
pub(super) use okilum_shell_text::reader_batch_ui::{
    render_batch_selection_bar, validate_plan, BatchForm, Kind, State, Step,
};
use std::cell::Cell;

struct BatchToast;

impl Reader {
    pub(super) fn complete_batch_item(&self, result: Result<(), String>) {
        if let Some(sender) = self.batch.completion.borrow_mut().take() {
            let _ = sender.try_send(result);
        }
    }

    pub(super) fn render_batch_selection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let paths = self.tree.selected_paths();
        let count = paths.len();
        let busy = self.batch.running || self.batch.pdf_merge_running;
        if count < 2 && !self.batch.running {
            return None;
        }
        let open_reader = cx.entity().downgrade();
        let merge_reader = open_reader.clone();
        Some(render_batch_selection_bar(
            count,
            busy,
            self.batch.running,
            self.can_merge_pdfs(&paths),
            self.batch.cancel.clone(),
            Rc::new(move |kind, window, cx| {
                let _ = open_reader.update(cx, |this, cx| this.open_batch_dialog(kind, window, cx));
            }),
            Rc::new(move |window, cx| {
                let _ = merge_reader.update(cx, |this, cx| this.confirm_merge_pdfs(window, cx));
            }),
        ))
    }

    pub(super) fn open_batch_dialog(
        &mut self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.batch.running
            || self.batch.pdf_merge_running
            || self.note_move_pending
            || self.trash_pending
            || self.renaming.is_some()
            || self.creation.is_some()
            || window.has_active_dialog(cx)
        {
            self.file_operation_blocked(
                "batch",
                "",
                "Finish the current file operation first.",
                cx,
            );
            return;
        }
        let paths = self.tree.operation_paths();
        if paths.is_empty() {
            return;
        }
        let root = self.vault_root.clone();
        let reader = cx.weak_entity();
        let on_apply = Rc::new(move |root, steps, window: &mut Window, cx: &mut App| {
            reader.update(cx, |reader, cx| reader.run_batch(root, steps, window, cx))?
        });
        let form = cx.new(|cx| BatchForm::new(on_apply, root, paths, kind, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(match kind {
                    Kind::Move => "Move selected items",
                    Kind::Rename => "Rename selected items",
                    Kind::Trash => "Move selected items to Trash",
                })
                .width(px(640.))
                .child(form.clone())
        });
    }

    fn run_batch(
        &mut self,
        root: PathBuf,
        steps: Vec<Step>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.vault_root == root,
            "The open vault changed. Select the items again."
        );
        anyhow::ensure!(
            !self.batch.running
                && !self.note_move_pending
                && !self.trash_pending
                && self.renaming.is_none()
                && self.creation.is_none(),
            "Finish the current operation first."
        );
        validate_plan(&root, &steps)?;
        anyhow::ensure!(self.save_source(cx), "Save or recover unsaved edits first.");
        self.batch.running = true;
        self.batch.cancel = Rc::new(Cell::new(false));
        let cancel = self.batch.cancel.clone();
        let total = steps.len();
        cx.spawn_in(window, async move |this, cx| {
            let mut completed = 0;
            let mut stopped = None;
            for step in steps {
                if cancel.get() { stopped = Some("Stopped at your request.".to_owned()); break; }
                let begun = this.update_in_own_window(cx, |reader, window, cx| -> anyhow::Result<_> {
                    anyhow::ensure!(reader.vault_root == root, "The open vault changed.");
                    anyhow::ensure!(!reader.note_move_pending && !reader.trash_pending, "Another file operation is running.");
                    let (send, receive) = async_channel::bounded(1);
                    *reader.batch.completion.borrow_mut() = Some(send);
                    reader.batch.dispatching = true;
                    let result = match &step {
                        Step::Move { from, to } => reader.start_move_preview(&root.join(to), from, None, window, cx),
                        Step::Trash(from) => { reader.delete_path(from.clone(), window, cx); Ok(()) }
                    };
                    reader.batch.dispatching = false;
                    if let Err(error) = result { reader.complete_batch_item(Err(format!("{error:#}"))); }
                    Ok(receive)
                });
                let outcome = match begun {
                    Ok(Ok(receive)) => receive.recv().await.unwrap_or_else(|_| Err("The operation ended without a completion receipt.".into())),
                    Ok(Err(error)) => Err(format!("{error:#}")),
                    Err(error) => Err(format!("{error:#}")),
                };
                match outcome {
                    Ok(()) => completed += 1,
                    Err(error) => { stopped = Some(format!("{}: {error}", step.source())); break; }
                }
            }
            let _ = this.update_in_own_window(cx, |reader, window, cx| {
                reader.batch.running = false;
                reader.batch.completion.borrow_mut().take();
                let message = match stopped {
                    Some(reason) => format!("{completed} of {total} items completed. {reason} Unstarted items were not changed by this batch. Review recovery for the refused item. Completed moves can be recovered; Trash items can be undone."),
                    None => format!("{completed} items completed. Moves are in Recover link moves; Trash items can be undone."),
                };
                window.push_notification(Notification::new().id::<BatchToast>().message(message).autohide(false), cx);
                cx.notify();
            });
        }).detach();
        cx.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn issue2681_preflight_refuses_collisions_traversal_and_occupied_targets() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("A.md"), b"A\r\n").unwrap();
        std::fs::write(root.join("B.md"), b"B\r\n").unwrap();
        std::fs::create_dir(root.join("Dest")).unwrap();
        let move_to = |from: &str, to: &str| Step::Move {
            from: from.into(),
            to: to.into(),
        };
        assert!(validate_plan(
            root,
            &[move_to("A.md", "Dest/A.md"), move_to("B.md", "Dest/B.md")]
        )
        .is_ok());
        for steps in [
            vec![move_to("A.md", "B.md")],
            vec![move_to("A.md", "Dest/X.md"), move_to("B.md", "Dest/X.md")],
            vec![move_to("A.md", "../outside.md")],
            vec![Step::Trash("".into())],
        ] {
            assert!(validate_plan(root, &steps).is_err());
        }
        assert_eq!(std::fs::read(root.join("A.md")).unwrap(), b"A\r\n");
        assert_eq!(std::fs::read(root.join("B.md")).unwrap(), b"B\r\n");
    }

    #[gpui::test]
    fn issue2681_mounted_modified_clicks_select_without_opening_and_show_batch_actions(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_reduce_motion(true);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for path in ["A.md", "B.md", "C.md", "Home.md"] {
            std::fs::write(root.join(path), format!("# {path}\r\n")).unwrap();
        }
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Home.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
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
        visual.simulate_resize(size(px(1200.), px(900.)));
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.reveal_in_tree("A.md", window, cx);
        });
        visual.run_until_parked();
        let toggle = Modifiers {
            control: !cfg!(target_os = "macos"),
            platform: cfg!(target_os = "macos"),
            ..Default::default()
        };
        let a = visual.debug_bounds("tree-row-A.md").expect("A visible");
        visual.simulate_click(a.center(), Modifiers::default());
        visual.run_until_parked();
        let b = visual.debug_bounds("tree-row-B.md").expect("B visible");
        visual.simulate_click(b.center(), toggle);
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.tree.selected_paths(), ["A.md", "B.md"]);
            assert_eq!(r.pane.current_rel, "A.md", "modified click must not open B");
        });
        for id in ["batch-move", "batch-rename", "batch-trash"] {
            assert!(visual.debug_bounds(id).is_some(), "missing {id}");
        }
        let c = visual.debug_bounds("tree-row-C.md").unwrap();
        visual.simulate_click(
            c.center(),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.tree.selected_paths(), ["B.md", "C.md"])
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.tree.selected_paths().is_empty()));
    }

    #[gpui::test]
    fn issue2681_batch_moves_rename_recovery_and_locked_item_stop(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_reduce_motion(true);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Dest")).unwrap();
        let root = root.canonicalize().unwrap();
        let bytes = b"# Canonical\r\n\r\nSynthetic unchanged bytes.\r\n";
        for path in ["A.md", "B.md", "C.md", "Home.md"] {
            std::fs::write(root.join(path), bytes).unwrap();
        }
        let state = temp.path().join("state");
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("A.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(state.clone()),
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
        let move_to = |from: &str, to: &str| Step::Move {
            from: from.into(),
            to: to.into(),
        };
        reader.update_in(visual, |r, window, cx| {
            r.run_batch(
                root.clone(),
                vec![move_to("A.md", "Dest/A.md"), move_to("B.md", "Dest/B.md")],
                window,
                cx,
            )
            .unwrap()
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(!r.batch.running && !r.note_move_pending);
            assert_eq!(
                r.pane.current_rel, "Dest/A.md",
                "the open first item follows its move while the second item still completes"
            );
        });
        for path in ["Dest/A.md", "Dest/B.md"] {
            assert_eq!(std::fs::read(root.join(path)).unwrap(), bytes);
        }
        assert!(!root.join("A.md").exists() && !root.join("B.md").exists());
        let operations = okilum_core::link_rewrite::Operation::list(&state, &root).unwrap();
        assert_eq!(
            operations.operations.len(),
            2,
            "both moves retain their recovery journals"
        );
        reader.update_in(visual, |r, window, cx| {
            r.run_batch(
                root.clone(),
                vec![
                    move_to("Dest/A.md", "Dest/One.md"),
                    move_to("Dest/B.md", "Dest/Two.md"),
                ],
                window,
                cx,
            )
            .unwrap()
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(!r.batch.running && !r.note_move_pending);
            assert_eq!(
                r.pane.current_rel, "Dest/One.md",
                "the open item follows batch rename"
            );
        });
        for path in ["Dest/One.md", "Dest/Two.md"] {
            assert_eq!(std::fs::read(root.join(path)).unwrap(), bytes);
        }
        let guard = okilum_core::file_editor::FileEditor::reserve_destination(
            &root.join("Dest/Two.md"),
            &state.join("editor-drafts"),
        )
        .unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.run_batch(
                root.clone(),
                vec![
                    move_to("Dest/One.md", "One.md"),
                    move_to("Dest/Two.md", "Two.md"),
                    move_to("C.md", "Dest/C.md"),
                ],
                window,
                cx,
            )
            .unwrap()
        });
        visual.run_until_parked();
        assert!(
            root.join("One.md").exists(),
            "first confirmed item completed"
        );
        assert!(
            root.join("Dest/Two.md").exists() && !root.join("Two.md").exists(),
            "locked item kept"
        );
        assert!(
            root.join("C.md").exists() && !root.join("Dest/C.md").exists(),
            "batch stopped before third item"
        );
        reader.read_with(visual, |r, _| {
            assert!(!r.batch.running && !r.note_move_pending);
            assert_eq!(r.pane.current_rel, "One.md");
        });
        drop(guard);
        reader.update_in(visual, |r, window, cx| {
            r.run_batch(
                root.clone(),
                vec![Step::Trash("One.md".into()), Step::Trash("C.md".into())],
                window,
                cx,
            )
            .unwrap()
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(!r.batch.running && !r.trash_pending);
            assert!(r.pane.current_rel.is_empty(), "successful explicit Trash closes the current document without blocking the second item");
        });
        assert!(
            !root.join("One.md").exists() && !root.join("C.md").exists(),
            "both files reached Trash"
        );
        for _ in 0..2 {
            reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
            visual.run_until_parked();
        }
        for path in ["One.md", "C.md"] {
            assert_eq!(
                std::fs::read(root.join(path)).unwrap(),
                bytes,
                "Undo restored {path}"
            );
        }
        assert_eq!(std::fs::read(root.join("Home.md")).unwrap(), bytes);
    }
}
