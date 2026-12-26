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

    pub(super) fn run_batch(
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
