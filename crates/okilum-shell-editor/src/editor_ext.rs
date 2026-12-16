//! Source-identity and source-edit helpers on Kit's `EditorState` (#3957).
//!
//! Replaces the retired `0118` Kit patch using GPUI Kit 1.0.0's public
//! `EditorState::document_revision()`, `text()`, and `replace_source_edits()`.
use crate::projection::{SourceSnapshot, SourceStamp, SourceText};
use gpui::{Context, Window};
use gpui_base::input::EditorState;
use std::ops::Range;

/// Stable document identity for an `EditorState` (heap-allocated inside GPUI's `EntityMap`).
pub fn editor_document_id(editor: &EditorState) -> u64 {
    std::ptr::from_ref(editor) as usize as u64
}

pub const fn host_os() -> gpui::OperatingSystem {
    if cfg!(target_os = "macos") {
        gpui::OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        gpui::OperatingSystem::Windows
    } else {
        gpui::OperatingSystem::Linux
    }
}

pub trait EditorSourceExt {
    fn source_stamp(&self) -> SourceStamp;
    fn source_snapshot(&self) -> SourceSnapshot;
    fn replace_source_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool
    where
        Self: Sized;
    fn set_selected_range_preserving_view(
        &mut self,
        range: Range<usize>,
        anchor: usize,
        cx: &mut Context<Self>,
    ) where
        Self: Sized;
}

impl EditorSourceExt for EditorState {
    fn source_stamp(&self) -> SourceStamp {
        SourceStamp {
            document: editor_document_id(self),
            generation: self.document_revision(),
        }
    }

    fn source_snapshot(&self) -> SourceSnapshot {
        SourceSnapshot {
            stamp: self.source_stamp(),
            text: SourceText::from_rope(self.text().clone()),
        }
    }

    fn replace_source_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let end = range.start + replacement.len();
        self.replace_source_edits(&[(range, replacement.to_owned())], end..end, window, cx)
    }

    fn set_selected_range_preserving_view(
        &mut self,
        range: Range<usize>,
        _anchor: usize,
        cx: &mut Context<Self>,
    ) {
        let offset = self.scroll_offset();
        let reversed = range.end < range.start;
        let ordered = range.start.min(range.end)..range.start.max(range.end);
        self.set_selected_range_with_direction(ordered, reversed, cx);
        self.set_scroll_offset(offset, cx);
    }
}
