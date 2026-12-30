//! Pending update-notice queue and multi-window presentation (#4289).
//!
//! A launch refusal from the Linux update helper lives in its own slot so
//! normal progress/ready updates (`clear_pending`, `latest_ready`, `notify`,
//! `offer`, `refused`) cannot erase or overwrite it before it is shown once.
//! When an automatic ready stage is dropped, presenting the refusal in one
//! window also clears stale `UpdateNotice` toasts from every other window.
use gpui::{AnyWindowHandle, App, InteractiveElement as _, Window, WindowId};
use gpui_component::{button::Button, notification::Notification, Sizable as _, WindowExt as _};
use std::{
    collections::HashSet,
    rc::Rc,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Remembers which ready package was announced in a window, so the same
/// package is not announced twice while a newer one always is (#2679).
#[derive(Debug, Default)]
pub struct Announced(Option<String>);

impl Announced {
    /// True once per distinct ready package.
    pub fn claim(&mut self, package: &str) -> bool {
        if self.0.as_deref() == Some(package) {
            return false;
        }
        self.0 = Some(package.to_owned());
        true
    }

    /// Nothing is ready any more: the same package may be announced again.
    pub fn reset(&mut self) {
        self.0 = None;
    }
}

/// Minimum time a launch refusal stays visible before a queued manual follow-up
/// message (such as "Update ready") may replace it (#4314, #4533 review).
pub const LAUNCH_REFUSAL_MIN_DISPLAY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeMessage {
    pub text: String,
    /// A refusal or failure offers one action; progress offers none.
    pub actionable: bool,
    pub ready: bool,
    /// Said once, in one window, instead of in every open window.
    pub one_window: bool,
    /// True when the offered/ready build previously failed to open (#4314).
    pub failed_last_time: bool,
}

impl NoticeMessage {
    pub fn plain(text: String, actionable: bool) -> Self {
        Self {
            text,
            actionable,
            ready: false,
            one_window: false,
            failed_last_time: false,
        }
    }

    pub fn ready(failed_last_time: bool) -> Self {
        Self {
            text: Self::ready_label(failed_last_time, false).into(),
            actionable: true,
            ready: true,
            one_window: false,
            failed_last_time,
        }
    }

    pub fn ready_label(failed_last_time: bool, macos_quit_label: bool) -> &'static str {
        if failed_last_time {
            "Update ready. This update failed to open last time."
        } else if macos_quit_label {
            "Update ready — installs on quit"
        } else {
            "Update ready"
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LaunchRefusal {
    text: String,
    clear_other_windows: bool,
}

#[derive(Default)]
struct Slots {
    launch_refusal: Option<LaunchRefusal>,
    refusal_until: Option<Instant>,
    restored_text: Option<String>,
    restored_shown: Option<HashSet<WindowId>>,
    restored_dismiss_pending: bool,
    clear_update_windows_pending: bool,
    message: Option<NoticeMessage>,
}

/// Multi-slot update notice queue:
/// - Restored-version notices live on their own notification id and are tracked
///   per live window so windows opened later also receive them and no update
///   notice can overwrite them (#4314).
/// - Launch refusals stay visible for [`LAUNCH_REFUSAL_MIN_DISPLAY`] before a
///   queued manual "Update ready" notice may replace them (#4289, #4314).
pub struct UpdateNoticeQueue {
    slots: Mutex<Slots>,
}

impl Default for UpdateNoticeQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateNoticeQueue {
    pub const fn new() -> Self {
        Self {
            slots: Mutex::new(Slots {
                launch_refusal: None,
                refusal_until: None,
                restored_text: None,
                restored_shown: None,
                restored_dismiss_pending: false,
                clear_update_windows_pending: false,
                message: None,
            }),
        }
    }

    pub fn set_message(&self, message: NoticeMessage) {
        self.slots.lock().unwrap().message = Some(message);
    }

    pub fn clear_message(&self) {
        self.slots.lock().unwrap().message = None;
    }

    /// Record an unread restored-version notice (#4314). Shown on its own
    /// notification id in every live window (including windows opened later)
    /// until [`Self::acknowledge_restored`] is called.
    pub fn set_restored(&self, text: String) {
        let mut slots = self.slots.lock().unwrap();
        slots.restored_text = Some(text);
        slots.restored_shown = None;
        slots.restored_dismiss_pending = false;
    }

    /// Mark the restored-version notice as closed or acted on by the user.
    pub fn acknowledge_restored(&self) {
        let mut slots = self.slots.lock().unwrap();
        if slots.restored_text.take().is_some() || slots.restored_shown.is_some() {
            slots.restored_dismiss_pending = true;
        }
        slots.restored_shown = None;
    }

    pub fn is_restored_unread(&self) -> bool {
        self.slots.lock().unwrap().restored_text.is_some()
    }

    /// Remove any stale `UpdateNotice` (such as a dropped automatic "Update
    /// ready" for a rolled-back build) from every window on the next tick.
    pub fn clear_update_windows(&self) {
        let mut slots = self.slots.lock().unwrap();
        slots.message = None;
        slots.clear_update_windows_pending = true;
    }

    /// True while a launch refusal is queued or still within its 5-second dwell.
    pub fn has_active_refusal(&self) -> bool {
        let slots = self.slots.lock().unwrap();
        slots.launch_refusal.is_some() || slots.refusal_until.is_some()
    }

    /// True while a recently presented launch refusal is still within its
    /// minimum display window and must not be replaced by "Update ready".
    pub fn ready_held(&self, now: Instant) -> bool {
        self.slots
            .lock()
            .unwrap()
            .refusal_until
            .is_some_and(|until| now < until)
    }

    /// Remove `Id` from every live window.
    pub fn dismiss_all_windows<Id: 'static>(cx: &mut App) {
        cx.defer(move |cx| {
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, cx| {
                    window.remove_notification::<Id>(cx);
                });
            }
        });
    }

    /// Remove `Id` from every window other than `current` (e.g. when the user
    /// dismisses a multi-window restored-version notice in one window).
    pub fn dismiss_other_windows<Id: 'static>(current: &Window, cx: &mut App) {
        let this = current.window_handle().window_id();
        cx.defer(move |cx| {
            for handle in cx.windows() {
                if handle.window_id() != this {
                    let _ = handle.update(cx, |_, window, cx| {
                        window.remove_notification::<Id>(cx);
                    });
                }
            }
        });
    }

    /// Record a launch refusal. When `clear_other_windows` is true (an
    /// automatic update was dropped/suppressed), any stale check message is
    /// also cleared so it cannot follow the refusal.
    pub fn set_launch_refusal(&self, text: String, clear_other_windows: bool) {
        let mut slots = self.slots.lock().unwrap();
        if clear_other_windows {
            slots.message = None;
        }
        slots.launch_refusal = Some(LaunchRefusal {
            text,
            clear_other_windows,
        });
    }

    pub fn has_launch_refusal(&self) -> bool {
        self.slots.lock().unwrap().launch_refusal.is_some()
    }

    pub fn pending_text(&self) -> Option<String> {
        let slots = self.slots.lock().unwrap();
        slots
            .restored_text
            .clone()
            .or_else(|| slots.launch_refusal.as_ref().map(|r| r.text.clone()))
            .or_else(|| slots.message.as_ref().map(|m| m.text.clone()))
    }

    pub fn clear_all(&self) {
        let mut slots = self.slots.lock().unwrap();
        slots.launch_refusal = None;
        slots.refusal_until = None;
        slots.restored_text = None;
        slots.restored_shown = None;
        slots.restored_dismiss_pending = false;
        slots.clear_update_windows_pending = false;
        slots.message = None;
    }

    /// Present pending update notices on `UpdateId` and restored-version
    /// notices on their separate `RestoredId` (#4314).
    pub fn present_all<UpdateId: 'static, RestoredId: 'static>(
        &self,
        cx: &mut App,
        show_update: impl Fn(&mut Window, &mut App, NoticeMessage),
        show_restored: impl Fn(&mut Window, &mut App, String),
    ) {
        // A launch notice (#4235) can be posted before the first window exists.
        if cfg!(target_os = "linux") && cx.windows().is_empty() {
            return;
        }
        let windows = cx.windows();
        let live_ids: HashSet<WindowId> = windows.iter().map(|h| h.window_id()).collect();

        // 1. Restored-version notice (separate notification id, per live window).
        let (dismiss_restored, restored_targets) = {
            let mut slots = self.slots.lock().unwrap();
            if let Some(shown) = slots.restored_shown.as_mut() {
                shown.retain(|id| live_ids.contains(id));
            }
            if slots.restored_dismiss_pending {
                slots.restored_dismiss_pending = false;
                slots.restored_shown = None;
                (true, None)
            } else if let Some(text) = slots.restored_text.clone() {
                let shown = slots.restored_shown.get_or_insert_with(HashSet::new);
                let targets: Vec<AnyWindowHandle> = windows
                    .iter()
                    .copied()
                    .filter(|h| shown.insert(h.window_id()))
                    .collect();
                (false, (!targets.is_empty()).then_some((text, targets)))
            } else {
                (false, None)
            }
        };
        if dismiss_restored {
            for handle in &windows {
                let _ = handle.update(cx, |_, window, cx| {
                    window.defer(cx, |window, cx| {
                        window.remove_notification::<RestoredId>(cx);
                    });
                });
            }
        } else if let Some((text, targets)) = restored_targets {
            for handle in targets {
                let cloned = text.clone();
                let _ = handle.update(cx, |_, window, cx| show_restored(window, cx, cloned));
            }
        }

        // 2. Ordinary / refusal update notices on UpdateId.
        let now = cx.background_executor().now();
        let (clear_all_update, refusal_expired, next) = {
            let mut slots = self.slots.lock().unwrap();
            let clear_all = std::mem::take(&mut slots.clear_update_windows_pending);
            if let Some(refusal) = slots.launch_refusal.take() {
                slots.refusal_until = Some(now + LAUNCH_REFUSAL_MIN_DISPLAY);
                (
                    clear_all,
                    false,
                    Some((
                        NoticeMessage {
                            text: refusal.text,
                            actionable: true,
                            ready: false,
                            one_window: true,
                            failed_last_time: false,
                        },
                        refusal.clear_other_windows,
                    )),
                )
            } else if slots.refusal_until.is_some_and(|until| now < until)
                && slots.message.as_ref().is_some_and(|m| m.ready)
            {
                (clear_all, false, None)
            } else {
                let expired = slots.refusal_until.is_some_and(|until| now >= until);
                let taken = slots.message.take();
                if taken.is_some() || expired {
                    slots.refusal_until = None;
                }
                (clear_all, expired, taken.map(|message| (message, false)))
            }
        };
        if clear_all_update && next.is_none() {
            for handle in &windows {
                let _ = handle.update(cx, |_, window, cx| {
                    window.defer(cx, |window, cx| {
                        window.remove_notification::<UpdateId>(cx);
                    });
                });
            }
        }
        if refusal_expired {
            cx.refresh_windows();
        }
        let Some((message, clear_other_windows)) = next else {
            return;
        };
        let one_window = message.one_window;
        let active = cx.active_window().filter(|_| one_window);
        let mut shown_in: Option<AnyWindowHandle> = None;
        for handle in active.into_iter().chain(cx.windows()) {
            if shown_in == Some(handle) {
                continue;
            }
            if shown_in.is_some() {
                if clear_other_windows {
                    let _ = handle.update(cx, |_, window, cx| {
                        window.defer(cx, |window, cx| window.remove_notification::<UpdateId>(cx));
                    });
                }
                continue;
            }
            let cloned = message.clone();
            if handle
                .update(cx, |_, window, cx| show_update(window, cx, cloned))
                .is_ok()
                && one_window
            {
                shown_in = Some(handle);
                if !clear_other_windows {
                    break;
                }
            }
        }
    }

    pub fn present<Id: 'static>(
        &self,
        cx: &mut App,
        show: impl Fn(&mut Window, &mut App, NoticeMessage),
    ) {
        self.present_all::<Id, Id>(cx, &show, |window, cx, text| {
            show(window, cx, NoticeMessage::plain(text, true));
        });
    }

    pub fn push_ready_notification<Id: 'static>(
        window: &mut Window,
        cx: &mut App,
        message: &'static str,
        restart: impl Fn(&mut App) + 'static,
    ) {
        let restart = Rc::new(restart);
        window.defer(cx, move |window, cx| {
            window.push_notification(
                Notification::new()
                    .id::<Id>()
                    .message(message)
                    .autohide(false)
                    .placement(gpui::Anchor::BottomRight)
                    .action(move |_, _, _| {
                        let restart = restart.clone();
                        Button::new("restart-update")
                            .debug_selector(|| "restart-update".into())
                            .small()
                            .label("Restart now")
                            .on_click(move |_, _, cx| restart(cx))
                    }),
                cx,
            );
        });
    }

    pub fn push_message_notification<Id: 'static>(
        window: &mut Window,
        cx: &mut App,
        message: NoticeMessage,
        label: impl Fn() -> &'static str + 'static,
        action: impl Fn(&mut App) + 'static,
    ) {
        let mut notice = Notification::new()
            .id::<Id>()
            .message(message.text)
            .autohide(false)
            .placement(gpui::Anchor::BottomRight);
        if message.actionable {
            let label = Rc::new(label);
            let action = Rc::new(action);
            notice = notice.action(move |_, _, _| {
                let action = action.clone();
                Button::new("update-notice-action")
                    .debug_selector(|| "update-notice-action".into())
                    .small()
                    .label(label())
                    .on_click(move |_, _, cx| action(cx))
            });
        }
        window.push_notification(notice, cx);
    }

    pub fn push_restored_notification<Id: 'static>(
        window: &mut Window,
        cx: &mut App,
        text: String,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
        on_action: impl Fn(&mut App) + 'static,
    ) {
        let on_action = Rc::new(on_action);
        let notice = Notification::new()
            .id::<Id>()
            .message(text)
            .autohide(false)
            .placement(gpui::Anchor::BottomRight)
            .on_close(on_close)
            .action(move |_, _, _| {
                let on_action = on_action.clone();
                Button::new("restored-notice-action")
                    .debug_selector(|| "restored-notice-action".into())
                    .small()
                    .label("Check for Updates…")
                    .on_click(move |_, _, cx| on_action(cx))
            });
        window.push_notification(notice, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use gpui::{AppContext, Render};
    use gpui_component::{notification::Notification, Root};

    struct TestNotice;

    struct NoticeHost;
    impl Render for NoticeHost {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::Styled;
            gpui::div().size_full()
        }
    }

    fn push_test_notice(window: &mut Window, cx: &mut App, msg: NoticeMessage) {
        window.push_notification(
            Notification::new()
                .id::<TestNotice>()
                .message(msg.text)
                .autohide(false),
            cx,
        );
    }

    fn init_gpui(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            gpui_component::init(cx);
        });
    }

    #[test]
    fn launch_refusal_survives_clear_and_overwrites_then_presents_before_manual_result() {
        let queue = UpdateNoticeQueue::new();
        queue.set_launch_refusal("The update was not installed.".into(), false);
        // Siblings that previously erased or overwrote the single slot:
        queue.clear_message();
        assert!(queue.has_launch_refusal());
        assert_eq!(
            queue.pending_text().as_deref(),
            Some("The update was not installed.")
        );
        queue.set_message(NoticeMessage::plain(
            "Checking the latest update before restarting…".into(),
            false,
        ));
        queue.set_message(NoticeMessage::ready(false));
        assert_eq!(
            queue.pending_text().as_deref(),
            Some("The update was not installed."),
            "launch refusal stays ahead of the manual result"
        );
    }

    #[gpui::test]
    fn launch_refusal_clears_stale_update_ready_in_other_windows_and_shows_reason_once(
        cx: &mut gpui::TestAppContext,
    ) {
        init_gpui(cx);
        let w1 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let w2 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        for w in [w1, w2] {
            w.update(cx, |_, window, cx| {
                push_test_notice(window, cx, NoticeMessage::ready(false));
            })
            .unwrap();
        }
        cx.run_until_parked();
        for w in [w1, w2] {
            assert_eq!(
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap(),
                1,
                "control: both windows show Update ready before refusal"
            );
        }

        let queue = UpdateNoticeQueue::new();
        queue.set_launch_refusal("The update was not installed.".into(), true);
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();

        let counts: Vec<usize> = [w1, w2]
            .into_iter()
            .map(|w| {
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap()
            })
            .collect();
        assert_eq!(
            counts,
            vec![1, 0],
            "reason shown in one window and stale Update ready cleared in the other"
        );
        // Second tick has nothing left to present.
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.run_until_parked();
        let counts_after: Vec<usize> = [w1, w2]
            .into_iter()
            .map(|w| {
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap()
            })
            .collect();
        assert_eq!(counts_after, vec![1, 0]);
    }

    #[gpui::test]
    fn manual_win_refusal_presents_once_then_manual_ready_follows_on_next_tick(
        cx: &mut gpui::TestAppContext,
    ) {
        init_gpui(cx);
        let w1 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let w2 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let queue = UpdateNoticeQueue::new();
        queue.set_launch_refusal("The update was not installed.".into(), false);
        queue.set_message(NoticeMessage::ready(false));
        // Tick 1: refusal shown once in one window; manual Ready waits for min display time.
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.run_until_parked();
        let tick1: Vec<usize> = [w1, w2]
            .into_iter()
            .map(|w| {
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap()
            })
            .collect();
        assert_eq!(tick1, vec![1, 0]);
        assert!(!queue.has_launch_refusal());
        assert_eq!(queue.pending_text().as_deref(), Some("Update ready"));

        // Tick 2 (1 s later): refusal stays on screen, manual Ready does not overwrite it yet.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.run_until_parked();
        let tick_early: Vec<usize> = [w1, w2]
            .into_iter()
            .map(|w| {
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap()
            })
            .collect();
        assert_eq!(tick_early, vec![1, 0]);
        assert_eq!(queue.pending_text().as_deref(), Some("Update ready"));

        // After LAUNCH_REFUSAL_MIN_DISPLAY: manual Ready follows in both windows.
        cx.executor().advance_clock(LAUNCH_REFUSAL_MIN_DISPLAY);
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.run_until_parked();
        let tick2: Vec<usize> = [w1, w2]
            .into_iter()
            .map(|w| {
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap()
            })
            .collect();
        assert_eq!(tick2, vec![1, 1]);
        assert_eq!(queue.pending_text(), None);
    }

    #[gpui::test]
    fn restored_notice_uses_separate_id_reaches_late_window_and_dismissal_keeps_update_notice(
        cx: &mut gpui::TestAppContext,
    ) {
        struct TestRestored;

        init_gpui(cx);
        let w1 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let w2 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let queue = UpdateNoticeQueue::new();
        queue.set_restored(
            "The update could not open, so Okilum restored the previous version.".into(),
        );
        // A newer build's "Update ready" coexists on TestNotice without replacing TestRestored.
        queue.set_message(NoticeMessage::ready(false));
        let push_restored = |window: &mut Window, cx: &mut App, text: String| {
            window.push_notification(
                Notification::new()
                    .id::<TestRestored>()
                    .message(text)
                    .autohide(false),
                cx,
            );
        };
        cx.update(|cx| {
            queue.present_all::<TestNotice, TestRestored>(cx, push_test_notice, push_restored)
        });
        cx.run_until_parked();
        for w in [w1, w2] {
            assert_eq!(
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap(),
                2,
                "both TestRestored and TestNotice coexist in each window"
            );
        }

        // A 3rd window opened later while restored notice is unread also receives it.
        let w3 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        cx.update(|cx| {
            queue.present_all::<TestNotice, TestRestored>(cx, push_test_notice, push_restored)
        });
        cx.run_until_parked();
        assert_eq!(
            w3.update(cx, |_, window, cx| window.notifications(cx).len())
                .unwrap(),
            1,
            "late-opened window must also receive unread restored notice"
        );

        // Acknowledging removes TestRestored from every window without removing TestNotice.
        queue.acknowledge_restored();
        cx.update(|cx| {
            queue.present_all::<TestNotice, TestRestored>(cx, push_test_notice, push_restored)
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        for w in [w1, w2] {
            assert_eq!(
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap(),
                1,
                "dismissing TestRestored must leave TestNotice intact"
            );
        }
        assert_eq!(
            w3.update(cx, |_, window, cx| window.notifications(cx).len())
                .unwrap(),
            0
        );
    }

    #[gpui::test]
    fn dismissing_restored_notice_in_one_window_clears_it_in_the_other_window(
        cx: &mut gpui::TestAppContext,
    ) {
        init_gpui(cx);
        let w1 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let w2 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let queue = UpdateNoticeQueue::new();
        queue.set_restored(
            "The update could not open, so Okilum restored the previous version.".into(),
        );
        cx.update(|cx| {
            queue.present::<TestNotice>(cx, |window, cx, msg| {
                window.push_notification(
                    Notification::new()
                        .id::<TestNotice>()
                        .message(msg.text)
                        .autohide(false)
                        .on_close(|window, cx| {
                            UpdateNoticeQueue::dismiss_other_windows::<TestNotice>(window, cx);
                        }),
                    cx,
                );
            })
        });
        cx.run_until_parked();
        for w in [w1, w2] {
            assert_eq!(
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap(),
                1
            );
        }
        w1.update(cx, |_, window, cx| {
            window.remove_notification::<TestNotice>(cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        for w in [w1, w2] {
            assert_eq!(
                w.update(cx, |_, window, cx| window.notifications(cx).len())
                    .unwrap(),
                0,
                "closing in one window clears both windows"
            );
        }
    }

    #[gpui::test]
    fn r3_ready_held_during_refusal_dwell_appears_on_periodic_tick_without_redraw(
        cx: &mut gpui::TestAppContext,
    ) {
        init_gpui(cx);
        let w1 = cx.add_window(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        let queue = UpdateNoticeQueue::new();
        queue.set_launch_refusal("The update was not installed.".into(), false);
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.run_until_parked();
        assert!(queue.has_active_refusal());
        // Manual non-replacing download finishes 1 s into the 5 s dwell.
        cx.executor().advance_clock(Duration::from_secs(1));
        assert!(queue.has_active_refusal());
        queue.set_message(NoticeMessage::ready(false));
        cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
        cx.run_until_parked();
        assert_eq!(queue.pending_text().as_deref(), Some("Update ready"));
        // Only advance the clock and run periodic ticks — no redraw from elsewhere.
        for _ in 0..5 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.update(|cx| queue.present::<TestNotice>(cx, push_test_notice));
            cx.run_until_parked();
        }
        assert_eq!(queue.pending_text(), None);
        assert!(!queue.has_active_refusal());
        assert_eq!(
            w1.update(cx, |_, window, cx| window.notifications(cx).len())
                .unwrap(),
            1
        );
    }
}
