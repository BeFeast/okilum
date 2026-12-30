//! Reader access for `tests/reader.rs` (`reader_toast`) (#4104).
use super::Notice;
use crate::reader_open::fixture::{ReaderMut, ReaderView};
use gpui::{App, Window};

impl ReaderView<'_> {
    pub fn file_menu_open(&self) -> bool {
        self.reader.file_menu.is_some()
    }
    pub fn file_preview_open(&self) -> bool {
        self.reader.pane.file_preview.is_some()
    }
    pub fn recovery_toast(&self) -> bool {
        self.reader.recovery_toast.is_some()
    }
    pub fn link_notice_ref(&self) -> Option<&Notice> {
        self.reader.link_notice.as_ref()
    }
    pub fn link_click_notice_ref(&self) -> Option<&Notice> {
        self.reader.link_click_notice.as_ref()
    }
}

impl ReaderMut<'_, '_> {
    pub fn link_handler(&self) -> impl FnOnce(&str, &mut Window, &mut App) + use<> {
        let weak = self.cx.weak_entity();
        move |url, window, cx| crate::handle_link(&weak, url, window, cx)
    }
    pub fn start_recovery_check(&mut self) {
        self.reader.pane.recovery_startup = true;
        self.reader.pane.recovery_checked = true;
    }
    pub fn set_recovery_dismissed(&mut self, value: bool) {
        self.reader.pane.recovery_dismissed = value;
    }
    pub fn set_recovery_offer(&mut self, value: bool) {
        self.reader.pane.recovery_offer = value;
    }
    pub fn sync_notice_toast(&mut self) {
        self.reader.sync_notice_toast(self.window, self.cx)
    }
    pub fn set_link_choices(&mut self, choices: Vec<(String, Option<String>)>) {
        self.reader.pane.link_choices = choices;
    }
    pub fn set_notice(&mut self, notice: Notice) {
        self.reader.link_notice = Some(notice);
    }
    pub fn set_link_click_notice(&mut self, notice: impl Into<String>) {
        self.reader.set_link_click_notice(notice);
    }
}
