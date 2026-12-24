//! Runs startup work that no first frame needs once a window is up (#3563).
//!
//! GPUI's `open_window` draws the window but does not present it: the platform
//! asks for the first frame later, from its event loop. Work queued while the
//! window is built therefore runs before anything is on screen. On Linux the
//! deferred work waits for that first frame instead.
use futures::future::select;
use gpui::App;
use gpui_component::Root;
use std::{pin::pin, time::Duration};

/// What the deferred work waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The first window exists; its first frame may not be on screen yet.
    WindowOpen,
    /// A window has presented its first frame.
    FirstFrame,
}

impl Trigger {
    /// Only Linux waits for the frame. macOS installs its menu bar from this
    /// work when launch opens no window, and must not wait longer for it.
    pub const CURRENT: Self = if cfg!(target_os = "linux") {
        Self::FirstFrame
    } else {
        Self::WindowOpen
    };

    /// When the work runs although the trigger never came: launch opened no
    /// window, or the compositor asks a hidden window for no frame. A slow
    /// launch must not reach the first-frame limit before its frame.
    const fn fallback(self) -> Duration {
        match self {
            Self::WindowOpen => Duration::from_millis(250),
            Self::FirstFrame => Duration::from_secs(2),
        }
    }
}

/// Run `work` once, on the main thread: after `trigger`, or after its fallback
/// delay if that comes first. Call before the first window opens.
pub fn run_once(trigger: Trigger, cx: &mut App, work: impl FnOnce(&mut App) + 'static) {
    let (reached, trigger_reached) = async_channel::bounded(1);
    let windows = cx.observe_new::<Root>(move |_, window, _| match (trigger, window) {
        (Trigger::FirstFrame, Some(window)) => {
            let reached = reached.clone();
            window.on_next_frame(move |_, _| {
                let _ = reached.try_send(());
            });
        }
        (Trigger::FirstFrame, None) => {}
        (Trigger::WindowOpen, _) => {
            let _ = reached.try_send(());
        }
    });
    let fallback = cx.background_executor().timer(trigger.fallback());
    // GPUI runs on_next_frame callbacks before presenting the frame; the main
    // executor resumes this after the frame callback has returned.
    cx.spawn(async move |cx| {
        select(pin!(trigger_reached.recv()), fallback).await;
        drop(windows);
        cx.update(work);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, TestAppContext, VisualTestContext};
    use std::{cell::Cell, rc::Rc};

    struct Empty;
    impl gpui::Render for Empty {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div()
        }
    }

    fn deferred(trigger: Trigger, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
        let runs = Rc::new(Cell::new(0));
        cx.update(|cx| {
            crate::test_init(cx);
            let runs = runs.clone();
            run_once(trigger, cx, move |_| runs.set(runs.get() + 1));
        });
        runs
    }

    fn open(cx: &mut TestAppContext) -> VisualTestContext {
        let (_, window) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Empty);
            Root::new(view, window, cx)
        });
        let window = window.clone();
        window.run_until_parked();
        window
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_startup_waits_for_the_first_frame() {
        assert_eq!(Trigger::CURRENT, Trigger::FirstFrame);
    }

    #[gpui::test]
    fn work_waits_for_the_first_frame_and_runs_once(cx: &mut TestAppContext) {
        let runs = deferred(Trigger::FirstFrame, cx);
        let mut first = open(cx);
        // Past the old 250 ms timer: a slow first frame still comes first.
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert_eq!(runs.get(), 0, "ran before the first frame");

        first.update(|window, cx| {
            assert!(window.simulate_next_frame(cx) > 0);
            assert_eq!(runs.get(), 0, "ran inside the frame callback");
        });
        first.run_until_parked();
        assert_eq!(runs.get(), 1, "did not run after the first frame");

        let mut second = open(cx);
        second.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(runs.get(), 1, "a later window or the timer ran it again");
    }

    #[gpui::test]
    fn work_still_runs_when_no_frame_comes(cx: &mut TestAppContext) {
        let runs = deferred(Trigger::FirstFrame, cx);
        cx.executor().advance_clock(Duration::from_millis(1900));
        cx.run_until_parked();
        assert_eq!(runs.get(), 0);
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(runs.get(), 1);
    }

    #[gpui::test]
    fn window_open_trigger_does_not_wait_for_a_frame(cx: &mut TestAppContext) {
        let runs = deferred(Trigger::WindowOpen, cx);
        open(cx);
        assert_eq!(runs.get(), 1);
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(runs.get(), 1);
    }
}
