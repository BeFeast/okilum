//! Inspect landing geometry and exercise the same copy actions as the Reader.
use super::*;
use gpui::{ClipboardItem, Pixels, Point};
use gpui_component::input::EditorState;
use okilum_core::deep_link::Position;

impl ReaderView<'_> {
    pub fn block_center(&self, block: usize) -> Point<Pixels> {
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .bounds_for_item(block)
            .unwrap()
            .center()
    }
    pub fn heading_at(&self, point: Point<Pixels>) -> Option<String> {
        self.reader.heading_at(point, self.cx)
    }
    pub fn flash_block(&self) -> Option<usize> {
        self.reader.pane.navigation.flash.map(|(block, _)| block)
    }
    pub fn editing_caret_line(&self) -> Option<usize> {
        self.reader.editing_caret_line(self.cx)
    }
    pub fn source_input(&self) -> Option<Entity<EditorState>> {
        self.reader.source_input()
    }
}

impl ReaderMut<'_, '_> {
    pub fn set_pointer_link(&mut self, link: Option<String>) {
        self.reader.pointer_link =
            link.map(|link| (link, self.reader.pane.navigation.preparation_generation));
    }
    pub fn write_clipboard(&mut self, text: String) {
        self.cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
    pub fn clipboard_contents(&mut self) -> Option<String> {
        self.cx.read_from_clipboard().unwrap().text()
    }
    pub fn copy_link_target(&mut self, rel: String) {
        let target = crate::reader_context_menu::LinkTarget::Document {
            rel,
            position: Default::default(),
        };
        crate::reader_context_menu::copy_link_target(
            &target,
            &self.reader.vault_root,
            self.reader.link_scope(),
            self.window,
            self.cx,
        );
    }
    pub fn copy_link_to_line(&mut self) {
        self.reader.copy_link_to_line(self.window, self.cx);
    }
    pub fn open_link(&mut self, rel: &str, position: Position) {
        self.reader.open_link(rel, position, self.window, self.cx);
    }
    pub fn set_editor_value(&mut self, value: &str) {
        self.reader
            .pane
            .editing
            .as_ref()
            .unwrap()
            .set_value(value, self.window, self.cx);
    }
}
