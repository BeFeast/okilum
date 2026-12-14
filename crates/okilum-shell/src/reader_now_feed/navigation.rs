use super::*;
pub(super) use okilum_shell_kit::now_feed_navigation::{
    entries, group_key, Entry, Key, KeyOutcome, Navigation, RowId,
};

impl Reader {
    pub(super) fn select_feed_row(
        &mut self,
        child_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.now_feed.navigation.select_child(child_index) {
            self.now_feed_focus.focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn feed_key(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if !self.now_feed_focus.is_focused(window) {
            cx.propagate();
            return;
        }
        match self.now_feed.navigation.handle_key(key) {
            KeyOutcome::Propagate => {
                cx.propagate();
                return;
            }
            KeyOutcome::PropagateAndNotify => cx.propagate(),
            KeyOutcome::Handled => {}
            KeyOutcome::FocusField(field) => field.focus(window, cx),
            KeyOutcome::ActivateItem(open) => self.activate_feed_item(&open, window, cx),
            KeyOutcome::ToggleSection { id, expanded_store } => {
                self.toggle_now_section(&id, expanded_store, cx);
            }
        }
        cx.notify();
    }
}
