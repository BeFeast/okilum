//! Notification clock, delivery state and reminder actions for the Reader harness.
use super::*;
use crate::reader_reminder_notify;
use okilum_core::reminder_schedule::Ledger;
use okilum_shell_text::reader_reminder_settings::Preferences;

pub fn install_notifications(cx: &mut App) {
    reader_reminder_notify::install(cx);
}

pub fn set_notification_time(now: Option<time::PrimitiveDateTime>) {
    reader_reminder_notify::TEST_NOW.with(|cell| cell.set(now));
}

impl ReaderView<'_> {
    pub fn reminder_ledger(&self) -> Option<Ledger> {
        self.reader.reminder_notifier.ledger().cloned()
    }
    pub fn reminders_lens(&self) -> Option<Arc<str>> {
        self.reader.reminders_lens()
    }
    pub fn reminders_view(&self) -> bool {
        self.reader.reminders_view
    }
}

impl ReaderMut<'_, '_> {
    pub fn reminder_tick(&mut self) {
        self.reader.reminder_tick(self.cx);
    }
    pub fn reset_reminder_banner(&mut self) {
        self.reader.reminder_notifier.reset_banner();
        self.cx.notify();
    }
    pub fn set_reminder_prefs(&mut self, prefs: Preferences) {
        self.reader.set_reminder_prefs(prefs, self.cx);
    }
    pub fn show_reminders_view(&mut self) {
        self.reader.show_reminders_view(self.window, self.cx);
    }
    pub fn history_move(&mut self, delta: isize) {
        self.reader.history_move(delta, self.window, self.cx);
    }
}
