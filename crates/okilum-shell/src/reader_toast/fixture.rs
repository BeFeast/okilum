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
        self.reader.toasts.has_recovery_toast()
    }
    pub fn link_notice_ref(&self) -> Option<&Notice> {
        self.reader.link_notice.as_ref()
    }
    pub fn link_click_notice_ref(&self) -> Option<&Notice> {
        self.reader.link_click_notice.as_ref()
    }
    pub fn persistent_notice_text(&self) -> Option<String> {
        okilum_shell_kit::reader_toast::notice_text(&[
            self.reader.link_notice.clone(),
            self.reader
                .split
                .as_ref()
                .and_then(|split| split.other.notice.clone()),
        ])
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
    pub fn dismiss_link_click_notices(&mut self) {
        self.reader.dismiss_link_click_notices(self.window, self.cx);
    }
    pub fn set_other_pane_notice(&mut self, notice: impl Into<Notice>) {
        if let Some(split) = self.reader.split.as_mut() {
            split.other.notice = Some(notice.into());
        }
    }
    pub fn swap_panes(&mut self) {
        self.reader.swap_panes();
    }
    pub fn clear_notices(&mut self) {
        self.reader.link_notice = None;
        self.reader.link_click_notice = None;
        if let Some(split) = self.reader.split.as_mut() {
            split.other.notice = None;
            split.other.link_click_notice = None;
        }
        self.reader.pane.link_choices.clear();
    }
    pub fn open_beside(&mut self, rel: &str) {
        self.reader
            .open_selected_beside(rel, None, self.window, self.cx);
    }
}
