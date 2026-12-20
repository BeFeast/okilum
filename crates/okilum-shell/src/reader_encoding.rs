//! Encoding Repair is explicit; merely displaying a damaged note never writes it.
use super::*;
use okilum_core::file_editor::{FileEditor, Save};

impl Reader {
    pub(super) fn repair_note_encoding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.note_encoding != okilum_core::text_encoding::TextEncoding::DamagedUtf8
            || self.pane.current_rel.is_empty()
            || self.encoding_repair_pending.is_some()
            || self.move_applying
            || self.pane.editing.is_some()
        {
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            self.link_notice = Some(
                "Repair needs Note history storage. The original file has not changed.".into(),
            );
            cx.notify();
            return;
        };
        let root = self.vault_root.clone();
        let rel = self.pane.current_rel.clone();
        let path = root.join(&rel);
        self.encoding_repair_pending = Some(path.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let source = path.clone();
            let result = cx.background_executor().spawn(async move {
                FileEditor::repair_encoding(&source, &state.join("editor-drafts"))
            }).await;
            let _ = this.update_in_own_window(cx, |reader, window, cx| {
                if reader.encoding_repair_pending.as_ref() == Some(&path) {
                    reader.encoding_repair_pending = None;
                }
                if reader.vault_root == root && matches!(&result, Ok(Save::Saved)) {
                    reader.queue_vault_mutation(okilum_core::Changes {
                        changed: std::collections::BTreeSet::from([rel.clone()]),
                        ..Default::default()
                    }, cx);
                }
                if reader.vault_root != root || reader.pane.current_rel != rel { cx.notify(); return; }
                match result {
                    Ok(Save::Saved) => {
                        reader.link_notice = None;
                        reader.prepare_document(&rel, None, None, window, cx);
                        reader_toast::transient("Encoding repaired. Original bytes are in Note history.", window, cx);
                    }
                    Ok(Save::Conflict) => {
                        reader.link_notice = Some("The note changed during Repair. Review its current contents before trying again.".into());
                    }
                    Err(error) => {
                        diagnostic_error!("Encoding Repair failed: {error:#}");
                        reader.link_notice = Some("Encoding could not be repaired. The note and its recovery have been preserved.".into());
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn restore_source_bytes(
        &mut self,
        reviewed: &[u8],
        proposed: &[u8],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.source_is_dirty(cx),
            "Save or discard unsaved edits before restoring a version"
        );
        self.check_move_editors(std::slice::from_ref(&self.pane.current_rel), cx)?;
        if self.pane.editing.is_some() {
            anyhow::ensure!(
                self.leave_source(cx),
                "The editor is still saving; open History again after it finishes"
            );
        }
        let state = self
            .session_directory
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("No recovery storage"))?;
        let result = FileEditor::replace_bytes(
            &self.vault_root.join(&self.pane.current_rel),
            &state.join("editor-drafts"),
            reviewed,
            proposed,
        )?;
        anyhow::ensure!(
            result == Save::Saved,
            "The note changed after preview; open History again"
        );
        self.queue_saved_source(cx);
        let rel = self.pane.current_rel.clone();
        self.prepare_document(&rel, None, None, window, cx);
        Ok(())
    }
}
