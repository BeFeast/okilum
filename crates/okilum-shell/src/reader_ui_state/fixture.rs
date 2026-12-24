//! Reader access for `tests/reader.rs` (`reader_ui_state`) (#4104).
use crate::reader_open::fixture::{ReaderMut, ReaderView};
use crate::{reader_layout, reader_ui_state};
use gpui::{App, Pixels, Point, ScrollStrategy};
use std::collections::BTreeSet;

impl ReaderView<'_> {
    pub fn ui_ready(&self) -> bool {
        self.reader.ui_state.ready
    }
    pub fn load_status(&self) -> (bool, bool) {
        let load = self.reader.loading.as_ref().unwrap();
        (load.active, load.published)
    }
    pub fn restoring_source(&self) -> bool {
        self.reader.restoring_source()
    }
    pub fn source_live_preview(&self) -> bool {
        self.reader.source_live_preview()
    }
    pub fn source_scroll_offset(&self) -> Option<Point<Pixels>> {
        self.reader.source_scroll_offset(self.cx)
    }
    pub fn pending_landing(&self) -> bool {
        self.reader.pane.navigation.pending_landing.is_some()
    }
    pub fn panels(&self) -> &reader_layout::Panels {
        &self.reader.panels
    }
    pub fn panel_widths(&self) -> &reader_layout::Widths {
        &self.reader.panel_widths
    }
    pub fn collapsed(&self) -> &BTreeSet<crate::reader_sidebar::Section> {
        &self.reader.sidebar.collapsed
    }
    pub fn expanded_paths(&self) -> &BTreeSet<String> {
        self.reader.tree.expanded_paths()
    }
    pub fn tree_offset(&self) -> Pixels {
        self.reader.tree_scroll.0.borrow().base_handle.offset().y
    }
    pub fn editor_text(&self) -> String {
        self.reader
            .pane
            .editing
            .as_ref()
            .unwrap()
            .test_input()
            .read(self.cx)
            .value()
            .to_string()
    }
    /// The topic page on screen.
    pub fn topic_page(&self) -> Option<gpui::Entity<gpui_component::text::TextViewState>> {
        let page = self.reader.pane.query_navigation.active.borrow();
        page.as_ref().map(|page| page.text.clone())
    }
    pub fn history_index(&self) -> usize {
        self.reader.pane.navigation.history_ix
    }
    pub fn source_reader_position(&self) -> usize {
        self.reader.ui_state.source_reader_position.unwrap().item
    }
}

impl ReaderMut<'_, '_> {
    pub fn restore_tree(&mut self, saved: reader_ui_state::Layout) {
        self.reader.ui_state.tree = Some(saved);
        self.reader
            .tree_scroll
            .scroll_to_item(0, ScrollStrategy::Center);
        self.reader.restore_ui_tree();
    }
    pub fn open_source_find(&mut self) {
        self.reader.open_source_find(self.cx)
    }
    pub fn record_ui_state(&mut self, active: bool) {
        self.reader.record_ui_state(active, self.cx)
    }
    pub fn app(&self) -> &App {
        self.cx
    }
}
