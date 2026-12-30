//! Restart is an explicit transaction: every click and asynchronous outcome is
//! recorded in the same diagnostic log attached to Feedback.
//!
//! #2679: every update message — «Update ready», restart progress and
//! failures — shares one notification id, so a window shows at most one
//! update notice and a newer message replaces the older one in place.
use gpui::App;
#[cfg(any(target_os = "linux", windows, target_os = "macos", test))]
pub(super) use okilum_shell_platform::update_notice::Announced;
use okilum_shell_platform::update_notice::{NoticeMessage as Message, UpdateNoticeQueue};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

static TRACE: Mutex<Option<crate::reader_diagnostics::Trace>> = Mutex::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static QUEUE: UpdateNoticeQueue = UpdateNoticeQueue::new();

/// The single update notice's id on every platform.
pub(super) struct UpdateNotice;
/// Separate id for the Linux rollback restored-version notice (#4314).
pub(super) struct RestoredNotice;

#[cfg(test)]
pub(super) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(all(test, target_os = "linux", not(feature = "linux-sprint")))]
pub(super) fn pending_message() -> Option<String> {
    QUEUE.pending_text()
}

pub(super) fn install(cx: &App) {
    if let Some(trace) = crate::reader_diagnostics::trace(cx) {
        *TRACE.lock().unwrap() = Some(trace);
    }
}

pub(super) fn record(outcome: &str, reason: &str) {
    if let Some(trace) = TRACE.lock().unwrap().as_ref() {
        // The accepted outcome can immediately terminate the process.
        trace.event_now(
            "update_restart",
            serde_json::json!({
                "outcome": outcome, "reason": reason, "platform": std::env::consts::OS,
            }),
        );
    }
}

pub(super) fn attempt() {
    ACTIVE.store(true, Ordering::Release);
    record("attempt", "Restart now clicked");
}

fn post(outcome: &str, reason: String, actionable: bool) {
    record(outcome, &reason);
    QUEUE.set_message(Message::plain(reason, actionable));
}

// Replacement downloads and the macOS bridge share the existing update notice.
pub(super) fn notify(outcome: &str, reason: impl Into<String>) {
    post(outcome, reason.into(), false);
}

/// A completed replacement must not be overwritten by queued download progress.
#[cfg(any(target_os = "linux", windows))]
pub(super) fn clear_pending() {
    QUEUE.clear_message();
}

#[cfg(all(test, target_os = "linux", not(feature = "linux-sprint")))]
pub(super) fn clear_all_pending() {
    QUEUE.clear_all();
}

/// Replace download progress in every window, including ones that lost focus.
#[cfg(any(target_os = "linux", windows, test))]
pub(super) fn latest_ready() {
    record("ready", "The latest update is ready");
    QUEUE.set_message(Message::ready(false));
}

#[cfg(target_os = "linux")]
pub(super) fn ready_settled(replacing: bool, failed_last_time: bool) {
    if failed_last_time {
        record("ready", "The latest update is ready");
        QUEUE.set_message(Message::ready(true));
    } else if replacing || QUEUE.has_launch_refusal() {
        latest_ready();
    } else {
        clear_pending();
    }
}

#[cfg(target_os = "linux")]
pub(super) fn restored_at_launch(reason: &str) {
    record("rolled_back", reason);
    QUEUE.set_restored(reason.into());
}

#[cfg(target_os = "linux")]
pub(super) fn acknowledge_restored() {
    QUEUE.acknowledge_restored();
}

pub(super) fn ready_held(cx: &App) -> bool {
    QUEUE.ready_held(cx.background_executor().now())
}

#[cfg(any(target_os = "linux", windows))]
pub(super) fn offer(reason: impl Into<String>) {
    post("available", reason.into(), true);
}

pub(super) fn refused(reason: impl Into<String>) {
    ACTIVE.store(false, Ordering::Release);
    post("refused", reason.into(), true);
}

/// A refusal reported by the update helper at launch (#4235, #4289).
#[cfg(target_os = "linux")]
pub(super) fn refused_at_launch(reason: &str, clear_other_windows: bool) {
    record("refused", reason);
    QUEUE.set_launch_refusal(reason.into(), clear_other_windows);
}

#[cfg(target_os = "macos")]
pub(super) fn report(kind: i32, reason: &str) {
    if matches!(kind, 0 | 1) {
        if let Some(trace) = TRACE.lock().unwrap().as_ref() {
            trace.event(
                "macos_update_discovery",
                serde_json::json!({ "available": kind == 1 }),
            );
        }
    }
    if kind == 2 {
        record("Sparkle error", reason);
    }
    if !ACTIVE.load(Ordering::Acquire) && !matches!(kind, 13 | 14) {
        return;
    }
    match kind {
        2 => refused(format!(
            "{reason} Open Settings → {} and check for updates again. Okilum is staying open.",
            okilum_shell_kit::reader_settings::Section::About.label()
        )),
        // Sparkle can offer its retry continuation while GPUI's asynchronous
        // quit is already completing. An empty signal is waiting, not proof
        // of a failed restart. Keep ACTIVE for subsequent install outcomes.
        10 if reason.is_empty() => post(
            "waiting",
            "Finishing restart. If Okilum stays open, choose Restart now again.".into(),
            true,
        ),
        10 | 14 => refused(if reason.is_empty() {
            "Okilum is still open. Save or close any pending dialog, then choose Restart now again."
        } else {
            reason
        }),
        4 => notify(
            "verifying",
            "Verifying the update. Restart will continue automatically; your edits will be protected first.",
        ),
        6 => notify("accepted", "Restarting to install the update…"),
        7 => refused("Update cancelled. Check for updates and download it again."),
        8 => {
            ACTIVE.store(false, Ordering::Release);
            record("relaunched", "Sparkle confirmed installation and relaunch");
        }
        13 => notify("waiting", reason),
        _ => {}
    }
}

/// «Update ready» with Restart (#683). It stays until the user closes it or
/// restarts: a downloaded update must not pass unnoticed. A newer package or
/// any restart outcome replaces it in place (#2679).
pub(super) fn show_ready(
    window: &mut gpui::Window,
    cx: &mut App,
    failed_last_time: bool,
    restart: impl Fn(&mut App) + 'static,
) {
    let message = if failed_last_time {
        Message::ready_label(true, false)
    } else if cfg!(target_os = "macos") {
        super::install_on_quit::READY_MESSAGE
    } else {
        "Update ready"
    };
    UpdateNoticeQueue::push_ready_notification::<UpdateNotice>(window, cx, message, restart);
}

fn is_available() -> bool {
    matches!(
        super::status::get(),
        super::status::CheckStatus::Available(_)
    )
}

fn show_message(window: &mut gpui::Window, cx: &mut App, message: Message) {
    UpdateNoticeQueue::push_message_notification::<UpdateNotice>(
        window,
        cx,
        message,
        || {
            if is_available() {
                "Download update"
            } else {
                super::action_label()
            }
        },
        |cx| {
            if is_available() {
                super::install_update()
            } else {
                super::activate(cx)
            }
        },
    );
}

fn show_restored(window: &mut gpui::Window, cx: &mut App, text: String) {
    UpdateNoticeQueue::push_restored_notification::<RestoredNotice>(
        window,
        cx,
        text,
        |window, cx| {
            #[cfg(target_os = "linux")]
            super::appimage::acknowledge_restored_notice();
            UpdateNoticeQueue::dismiss_other_windows::<RestoredNotice>(window, cx);
        },
        |cx| {
            #[cfg(target_os = "linux")]
            super::appimage::acknowledge_restored_notice();
            UpdateNoticeQueue::dismiss_all_windows::<RestoredNotice>(cx);
            super::check();
        },
    );
}

pub(super) fn present(cx: &mut App) {
    QUEUE.present_all::<UpdateNotice, RestoredNotice>(
        cx,
        |window, cx, message| {
            if message.ready {
                show_ready(window, cx, message.failed_last_time, super::restart_now);
            } else {
                show_message(window, cx, message);
            }
        },
        show_restored,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, Render};
    use gpui_component::{Root, WindowExt};

    struct NoticeHost;
    impl Render for NoticeHost {
        fn render(
            &mut self,
            _window: &mut gpui::Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::Styled;
            gpui::div().size_full()
        }
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn termination_wait_does_not_report_a_false_refusal_or_drop_later_install_outcomes(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        *TRACE.lock().unwrap() = Some(crate::reader_diagnostics::Trace::new(
            Some(directory.path().into()),
            None,
        ));
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
        });
        let app = cx.clone();
        let (_, visual) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        attempt();
        report(6, "");
        report(10, "");
        app.update(present);
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            window.draw(cx).clear(cx);
        });
        assert!(visual.debug_bounds("update-notice-action").is_some());
        report(8, "");
        // A later explicit attempt with a real refusal keeps the failure path.
        attempt();
        report(10, "Your latest edits could not be protected.");
        app.update(present);
        visual.run_until_parked();
        visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
        let log = std::fs::read_to_string(directory.path().join("reader-diagnostic.log")).unwrap();
        let events: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|event: &serde_json::Value| event["phase"] == "update_restart")
            .collect();
        let outcomes: Vec<_> = events
            .iter()
            .map(|event| event["details"]["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(
            outcomes,
            [
                "attempt",
                "accepted",
                "waiting",
                "relaunched",
                "attempt",
                "refused"
            ]
        );
        assert!(events.last().unwrap()["details"]["reason"]
            .as_str()
            .unwrap()
            .contains("latest edits could not be protected"));
        *TRACE.lock().unwrap() = None;
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_notice_posted_before_the_first_window_is_kept_and_shown_once(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
        });
        refused("The update was not installed.");
        cx.update(present);
        let app = cx.clone();
        let (_, visual) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        app.update(present);
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            window.remove_notification::<UpdateNotice>(cx);
        });
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
        app.update(present);
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(
                window.notifications(cx).len(),
                0,
                "dismissed for this start"
            );
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_launch_refusal_is_shown_in_one_of_several_windows(cx: &mut gpui::TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
        });
        for _ in 0..3 {
            cx.add_window(|window, cx| {
                let host = cx.new(|_| NoticeHost);
                Root::new(host, window, cx)
            });
        }
        let notices = |cx: &mut gpui::TestAppContext| -> usize {
            cx.run_until_parked();
            cx.windows()
                .into_iter()
                .map(|handle| {
                    handle
                        .update(cx, |_, window, cx| window.notifications(cx).len())
                        .unwrap()
                })
                .sum()
        };
        refused_at_launch("The update was not installed.", false);
        cx.update(present);
        assert_eq!(notices(cx), 1);
        // Control: an ordinary outcome still reaches every window.
        refused("Restart failed.");
        cx.update(present);
        assert_eq!(notices(cx), 3);
        clear_all_pending();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn r2_restored_toast_button_dismisses_both_windows_on_uptodate_and_error(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap();
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
        });
        let app = cx.clone();
        let (_, w1) = cx.add_window_view(|w, cx| Root::new(cx.new(|_| NoticeHost), w, cx));
        let mut w1 = w1.clone();
        let (_, w2) = cx.add_window_view(|w, cx| Root::new(cx.new(|_| NoticeHost), w, cx));
        for outcome in [
            super::super::status::CheckStatus::UpToDate(std::time::SystemTime::now()),
            super::super::status::CheckStatus::Failed("offline".into()),
        ] {
            clear_all_pending();
            restored_at_launch(okilum_appimage::RESTORED_MESSAGE);
            app.update(present);
            w1.run_until_parked();
            w2.run_until_parked();
            let pos = w1.debug_bounds("restored-notice-action").unwrap().center();
            w1.simulate_mouse_down(pos, gpui::MouseButton::Left, gpui::Modifiers::default());
            w1.simulate_mouse_up(pos, gpui::MouseButton::Left, gpui::Modifiers::default());
            super::super::status::set(outcome);
            for _ in 0..2 {
                w1.executor()
                    .advance_clock(std::time::Duration::from_secs(1));
                w1.run_until_parked();
                w2.run_until_parked();
                app.update(present);
            }
            w1.update(|w, cx| assert_eq!(w.notifications(cx).len(), 0));
            w2.update(|w, cx| assert_eq!(w.notifications(cx).len(), 0));
        }
        clear_all_pending();
        super::super::status::set(super::super::status::CheckStatus::Idle);
    }

    #[gpui::test]
    fn repeated_refusals_are_visible_after_focus_changes_and_recorded_in_feedback_log(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let trace = crate::reader_diagnostics::Trace::new(Some(directory.path().into()), None);
        *TRACE.lock().unwrap() = Some(trace);
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
        });
        let app = cx.clone();
        let (_, visual) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| NoticeHost);
            Root::new(host, window, cx)
        });
        for _ in 0..2 {
            visual.deactivate_window();
            attempt();
            refused("Save or close the note first, then choose Restart now again.");
            // The production scheduler owns App, without borrowing a Window.
            // Holding this window while the presenter updates every window
            // would correctly reject its reentrant handle.update call.
            app.update(present);
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.activate_window();
                assert_eq!(
                    window.notifications(cx).len(),
                    1,
                    "the persistent outcome replaces the previous attempt"
                );
            });
        }
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(60));
        visual.run_until_parked();
        visual.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
        let log = std::fs::read_to_string(directory.path().join("reader-diagnostic.log")).unwrap();
        let events: Vec<serde_json::Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|event: &serde_json::Value| event["phase"] == "update_restart")
            .collect();
        assert_eq!(
            events
                .iter()
                .filter(|e| e["details"]["outcome"] == "attempt")
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e["details"]["outcome"] == "refused")
                .count(),
            2
        );
        assert!(events.iter().any(|e| {
            e["details"]["reason"]
                .as_str()
                .unwrap()
                .contains("Save or close")
        }));
        *TRACE.lock().unwrap() = None;
    }
}
