//! Controls and observations for the mounted recent gallery and MRU gesture.
use super::*;
use gpui::Focusable as _;
use gpui_component::input::EditorState;
use okilum_shell_viewers::reader_recent_gallery::Gallery;

impl ReaderView<'_> {
    pub fn gallery_open(&self) -> bool {
        self.reader.recent_switcher.gallery_open()
    }
    pub fn switcher_open(&self) -> bool {
        self.reader.recent_switcher.open()
    }
    pub fn editing_input(&self) -> Option<Entity<EditorState>> {
        self.reader
            .pane
            .editing
            .as_ref()
            .map(|editing| editing.test_input())
    }
}

impl ReaderMut<'_, '_> {
    pub fn set_recent(&mut self, recent: Vec<(String, u64)>) {
        self.reader.sidebar.recent = recent;
    }
    pub fn set_inventory(&mut self, notes: Option<Arc<Vec<okilum_core::vault::Note>>>) {
        self.reader.quick_open.inventory = notes;
    }
    pub fn activate_window(&mut self) {
        self.window.activate_window();
    }
    pub fn toggle_recent_gallery(&mut self) {
        self.reader.toggle_recent_gallery(self.window, self.cx);
    }
    pub fn gallery_view(&self) -> Entity<Gallery> {
        self.reader.recent_switcher.gallery_view()
    }
    pub fn clear_gallery_search(&mut self, gallery: &Entity<Gallery>) {
        self.reader
            .recent_switcher
            .gallery_input()
            .update(self.cx, |input, cx| input.set_value("", self.window, cx));
        gallery.update(self.cx, |gallery, cx| gallery.set_query(String::new(), cx));
    }
    pub fn refresh_recent_gallery_renames(&mut self, renames: &[(String, String)]) {
        self.reader.refresh_recent_gallery_renames(renames, self.cx);
    }
    pub fn title_menu_open(&self) -> bool {
        self.reader.title_nav.menu.is_some()
    }
    pub fn gallery_search_focused(&self) -> bool {
        self.reader
            .recent_switcher
            .gallery_input()
            .read(self.cx)
            .focus_handle(self.cx)
            .is_focused(self.window)
    }
    pub fn content_focused(&self) -> bool {
        self.reader
            .pane
            .content
            .read(self.cx)
            .focus_handle()
            .is_focused(self.window)
    }
}
