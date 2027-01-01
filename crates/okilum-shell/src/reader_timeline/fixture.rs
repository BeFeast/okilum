//! History state and actions for the Reader timeline harness (#4098).
use super::*;
use crate::reader_open::fixture::{ReaderMut, ReaderView};
use gpui_component::WindowExt;
use okilum_core::source_history::Version;

pub struct History<'a> {
    pub versions: &'a [Version],
    pub selected: Option<usize>,
    pub current: Option<&'a str>,
    pub content: Option<&'a Entity<TextViewState>>,
    pub source: Option<String>,
    pub changes: bool,
    pub loading: bool,
    pub message: Option<&'a str>,
}

impl<'a> ReaderView<'a> {
    pub fn timeline(&self) -> Option<History<'a>> {
        self.reader.active_timeline().map(|t| History {
            versions: t.entries.versions(),
            selected: t.selected,
            current: t.current.as_deref(),
            content: t.content.as_ref(),
            source: t
                .source
                .as_ref()
                .map(|s| s.read(self.cx).value().to_string()),
            changes: t.changes,
            loading: t.loading,
            message: t.message.as_deref(),
        })
    }
    pub fn scroll_offset(&self) -> gpui::ListOffset {
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .logical_scroll_top()
    }
    pub fn notice(&self) -> Option<&reader_toast::Notice> {
        self.reader.link_notice.as_ref()
    }
}

impl ReaderMut<'_, '_> {
    pub fn timeline(&self) -> Option<History<'_>> {
        self.view().timeline()
    }
    pub fn has_timeline(&self) -> bool {
        self.reader.pane.timeline.is_some()
    }
    pub fn has_active_dialog(&mut self) -> bool {
        self.window.has_active_dialog(self.cx)
    }
    pub fn select_timeline_version(&mut self, index: usize) {
        self.reader
            .select_timeline_version(index, self.window, self.cx);
    }
    pub fn preview_source_version(&mut self, version: Version, root: PathBuf) {
        self.reader
            .preview_source_version(version, root, self.window, self.cx);
    }
    pub fn request_source_save(&mut self) {
        self.reader.request_source_save(self.cx);
    }
    pub fn save_source(&mut self) -> bool {
        self.reader.save_source(self.cx)
    }
    pub fn open_timeline(&mut self) {
        self.reader.open_timeline(self.window, self.cx);
    }
    pub fn back_from_timeline(&mut self) {
        self.reader.back_from_timeline(self.window, self.cx);
    }
    pub fn restore_timeline(&mut self) {
        self.reader.restore_timeline(self.window, self.cx);
    }
    pub fn show_timeline_changes(&mut self) {
        self.reader.show_timeline_changes(self.window, self.cx);
    }
    pub fn toggle_timeline_source(&mut self) {
        self.reader.toggle_timeline_source(self.window, self.cx);
    }
    pub fn show_empty_vault(&mut self) {
        self.reader.show_empty_vault(self.window, self.cx);
    }
}
