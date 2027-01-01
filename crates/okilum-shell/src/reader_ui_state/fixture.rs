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
        self.reader.pane.navigation.landing.position().is_some()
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
    /// The note as written, which stands in for a page that is not ready.
    pub fn written_note(&self) -> gpui::Entity<gpui_component::text::TextViewState> {
        self.reader.pane.content.clone()
    }
    pub fn agent_queue(&self) -> &okilum_core::agent_edit_queue::DocumentQueue {
        self.reader.pane.agent_edit_queue.document()
    }
    /// What Agent: Queue edit takes now, or the reason that it shows.
    pub fn queue_selection(&self) -> Result<(std::ops::Range<usize>, String), &'static str> {
        self.reader.selection_for_queue(self.cx)
    }
    pub fn note_stands_in(&self) -> bool {
        self.reader.pane.query_navigation.note_shown()
    }
    pub fn reading_place(&self) -> reader_ui_state::Position {
        self.reader.retained_document_position(self.cx)
    }
    pub fn history_index(&self) -> usize {
        self.reader.pane.navigation.history.index()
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
    pub fn find_in_note(&mut self, term: &str) {
        let input = self.reader.pane.find_input.clone();
        input.update(self.cx, |input, cx| input.set_value(term, self.window, cx));
        self.reader.open_find(self.window, self.cx);
    }
    /// Agent: Queue edit, as the palette runs it.
    pub fn queue_agent_edit(&mut self) {
        self.reader.begin_queue_agent_edit(self.window, self.cx);
    }
    pub fn step_note_find(&mut self, delta: isize) {
        self.reader.find_step(delta, self.cx);
    }
    pub fn close_note_find(&mut self) {
        self.reader.close_find(self.window, self.cx);
    }
    pub fn refresh_note(&mut self) {
        self.reader
            .reconcile_document_source(None, self.window, self.cx);
    }
    pub fn app(&self) -> &App {
        self.cx
    }
}
