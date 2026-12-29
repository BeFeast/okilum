//! Pending update-notice queue and multi-window presentation (#4289).
//!
//! A launch refusal from the Linux update helper lives in its own slot so
//! normal progress/ready updates (`clear_pending`, `latest_ready`, `notify`,
//! `offer`, `refused`) cannot erase or overwrite it before it is shown once.
//! When an automatic ready stage is dropped, presenting the refusal in one
//! window also clears stale `UpdateNotice` toasts from every other window.
use gpui::{AnyWindowHandle, App, Window};
use gpui_component::WindowExt as _;
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeMessage {
    pub text: String,
    /// A refusal or failure offers one action; progress offers none.
    pub actionable: bool,
    pub ready: bool,
    /// Said once, in one window, instead of in every open window.
    pub one_window: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LaunchRefusal {
    text: String,
    clear_other_windows: bool,
}

#[derive(Default)]
struct Slots {
    launch_refusal: Option<LaunchRefusal>,
    message: Option<NoticeMessage>,
}

/// Two-slot update notice queue: launch refusals always present once before
/// any pending check/restart message, and cannot be cleared by `clear_message`.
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
            .launch_refusal
            .as_ref()
            .map(|r| r.text.clone())
            .or_else(|| slots.message.as_ref().map(|m| m.text.clone()))
    }

    pub fn clear_all(&self) {
        let mut slots = self.slots.lock().unwrap();
        slots.launch_refusal = None;
        slots.message = None;
    }

    /// Present the next pending notice. Launch refusals take priority and
    /// consume one tick so any queued manual result follows on the next tick.
    pub fn present<Id: 'static>(
        &self,
        cx: &mut App,
        show: impl Fn(&mut Window, &mut App, NoticeMessage),
    ) {
        // A launch notice (#4235) can be posted before the first window exists.
        if cfg!(target_os = "linux") && cx.windows().is_empty() {
            return;
        }
        let next = {
            let mut slots = self.slots.lock().unwrap();
            if let Some(refusal) = slots.launch_refusal.take() {
                Some((
                    NoticeMessage {
                        text: refusal.text,
                        actionable: true,
                        ready: false,
                        one_window: true,
                    },
                    refusal.clear_other_windows,
                ))
            } else {
                slots.message.take().map(|message| (message, false))
            }
        };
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
                        window.defer(cx, |window, cx| window.remove_notification::<Id>(cx));
                    });
                }
                continue;
            }
            let cloned = message.clone();
            if handle
                .update(cx, |_, window, cx| show(window, cx, cloned))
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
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
        queue.set_message(NoticeMessage {
            text: "Checking the latest update before restarting…".into(),
            actionable: false,
            ready: false,
            one_window: false,
        });
        queue.set_message(NoticeMessage {
            text: "Update ready".into(),
            actionable: true,
            ready: true,
            one_window: false,
        });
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
                push_test_notice(
                    window,
                    cx,
                    NoticeMessage {
                        text: "Update ready".into(),
                        actionable: true,
                        ready: true,
                        one_window: false,
                    },
                );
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
        queue.set_message(NoticeMessage {
            text: "Update ready".into(),
            actionable: true,
            ready: true,
            one_window: false,
        });
        // Tick 1: refusal shown once in one window; manual Ready waits for tick 2.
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

        // Tick 2: manual Ready follows as usual in both windows.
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
}
