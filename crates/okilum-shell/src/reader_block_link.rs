//! «Copy link to block»: stable `[[Note#^id]]` wikilink command (#3971).

use super::*;
use gpui_component::text::SelectionFormat;
use okilum_core::agent_source;
use okilum_core::block_id::{self, BlockIdError, BlockIdPlan};

gpui::actions!(reader_block_link, [CopyLinkToBlock]);

/// Captured Read-mode right-click position for «Copy link to block».
#[derive(Clone, Debug)]
pub(super) struct ReadBlockTarget {
    pub(super) segment: usize,
    pub(super) segment_offset: usize,
    pub(super) text: Option<String>,
}

impl Reader {
    pub(super) fn copy_link_to_block(
        &mut self,
        read_target: Option<ReadBlockTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self.selected_file().to_owned();
        if path.is_empty() {
            return;
        }
        if self.pane.outside_link || self.single_file {
            reader_toast::error(
                "Copy link to block is only available for vault notes.",
                window,
                cx,
            );
            return;
        }

        // Edit mode: operate on the active editor buffer so unsaved edits,
        // Undo history, and FileEditor encoding/CRLF preservation stay intact.
        if let Some(editing) = self.pane.editing.as_ref().filter(|e| e.is_markdown()) {
            let input = editing.input().clone();
            let (live_text, cursor_byte, saved_selection) = {
                let state = input.read(cx);
                (
                    state.value().to_string(),
                    state.cursor(),
                    state.selected_range(),
                )
            };
            let plan = match block_id::plan_at_offset(&live_text, cursor_byte) {
                Ok(plan) => plan,
                Err(err) => {
                    reader_toast::error(err.to_string(), window, cx);
                    return;
                }
            };
            match plan {
                BlockIdPlan::Existing { id } => {
                    let link = block_id::format_wikilink(&path, &id);
                    cx.write_to_clipboard(ClipboardItem::new_string(link));
                    reader_toast::transient(format!("Copied block link ^{id}"), window, cx);
                }
                BlockIdPlan::Insert {
                    id,
                    insert_byte,
                    insertion,
                    ..
                } => {
                    if self.read_only || self.note_encoding.read_only() {
                        reader_toast::error(BlockIdError::ReadOnly.to_string(), window, cx);
                        return;
                    }
                    let inserted = input.update(cx, |state, cx| {
                        let ok = state.replace_source_range(
                            insert_byte..insert_byte,
                            &insertion,
                            window,
                            cx,
                        );
                        if ok {
                            state.set_selected_range(saved_selection, cx);
                        }
                        ok
                    });
                    if !inserted {
                        reader_toast::error(BlockIdError::ReadOnly.to_string(), window, cx);
                        return;
                    }
                    let link = block_id::format_wikilink(&path, &id);
                    cx.write_to_clipboard(ClipboardItem::new_string(link));
                    reader_toast::transient(format!("Copied block link ^{id}"), window, cx);
                }
            }
            return;
        }

        if self.pane.file_preview.is_some() {
            return;
        }

        // Read mode: read exact bytes via lossless `agent_source::read_source`,
        // plan against the clicked/selected/first block, and write atomically
        // with revision verification only when a new `^id` must be appended.
        let read = match agent_source::read_source(&self.vault, &path) {
            Ok(read) => read,
            Err(err) => {
                reader_toast::error(format!("Copy link to block failed: {err}"), window, cx);
                return;
            }
        };
        let Some(source) = read.text else {
            reader_toast::error(BlockIdError::InvalidUtf8.to_string(), window, cx);
            return;
        };

        let plan = if let Some(target) = read_target {
            let mapped = self
                .pane
                .content
                .read(cx)
                .source_offset_at(target.segment, target.segment_offset)
                .and_then(|(shown, shown_offset)| {
                    block_id::map_shown_offset_to_source(
                        &source,
                        shown.as_str(),
                        shown_offset,
                        target.text.as_deref(),
                    )
                })
                .or_else(|| {
                    target
                        .text
                        .as_deref()
                        .and_then(|txt| block_id::find_selection_offset(&source, txt))
                });
            match mapped {
                Some(offset) => block_id::plan_at_offset(&source, offset),
                None => Err(BlockIdError::NoEligibleBlock),
            }
        } else {
            let selected = self
                .pane
                .content
                .read(cx)
                .selected_text_as(SelectionFormat::Source);
            if selected.is_empty() {
                block_id::plan_first_block(&source)
            } else {
                match block_id::find_selection_offset(&source, &selected) {
                    Some(offset) => block_id::plan_at_offset(&source, offset),
                    None => Err(BlockIdError::NoEligibleBlock),
                }
            }
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(err) => {
                reader_toast::error(err.to_string(), window, cx);
                return;
            }
        };

        match &plan {
            BlockIdPlan::Existing { id } => {
                let link = block_id::format_wikilink(&path, id);
                cx.write_to_clipboard(ClipboardItem::new_string(link));
                reader_toast::transient(format!("Copied block link ^{id}"), window, cx);
            }
            BlockIdPlan::Insert { .. } => {
                if self.read_only || self.note_encoding.read_only() {
                    reader_toast::error(BlockIdError::ReadOnly.to_string(), window, cx);
                    return;
                }
                match block_id::apply_plan_to_vault_file(&self.vault_root, &path, &plan) {
                    Ok(id) => {
                        let link = block_id::format_wikilink(&path, &id);
                        cx.write_to_clipboard(ClipboardItem::new_string(link));
                        self.open_note(&path, None, window, cx);
                        reader_toast::transient(format!("Copied block link ^{id}"), window, cx);
                    }
                    Err(err) => {
                        reader_toast::error(err.to_string(), window, cx);
                    }
                }
            }
        }
    }
}
