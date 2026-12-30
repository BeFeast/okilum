//! Launch work that must not compete with the first window (#3814, #4107).
use gpui::App;
use gpui_component::Root;
use std::time::Duration;

/// A launch that has opened no window by now runs its work anyway. Windows are
/// restored asynchronously, so a slow Linux launch opens its first one late and
/// the work must not overtake that frame (#4256). macOS installs its menu bar
/// from this work when launch opens no window, and must not wait longer for it.
const fn window_grace(linux: bool) -> Duration {
    if linux {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(250)
    }
}
/// A window that draws no frame (covered, minimized) holds the work this much longer.
const FRAME_GRACE: Duration = Duration::from_secs(2);

/// What the work waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// The first window's root view exists; its first frame may still be pending.
    WindowCreated,
    /// The first window's first frame callback has returned to the run loop.
    FirstFrame,
}

/// Run `work` once on the main thread at `moment`, or after a bounded wait
/// when that moment never comes. Call before the first window is opened.
pub fn run_once(moment: Moment, cx: &mut App, work: impl FnOnce(&mut App) + 'static) {
    run_within(window_grace(cfg!(target_os = "linux")), moment, cx, work);
}

fn run_within(
    window_grace: Duration,
    moment: Moment,
    cx: &mut App,
    work: impl FnOnce(&mut App) + 'static,
) {
    let (signal, reached) = async_channel::bounded(1);
    let windows = cx.observe_new::<Root>(move |_, window, _| match moment {
        Moment::WindowCreated => {
            let _ = signal.try_send(());
        }
        Moment::FirstFrame => {
            if let Some(window) = window {
                let signal = signal.clone();
                window.on_next_frame(move |_, _| {
                    let _ = signal.try_send(());
                });
            }
        }
    });
    // GPUI runs on_next_frame callbacks before presenting the frame. This task
    // resumes on the main executor after the callback has returned.
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        let arrived = before(&reached, executor.timer(window_grace)).await;
        if !arrived && moment == Moment::FirstFrame && cx.update(|cx| !cx.windows().is_empty()) {
            before(&reached, executor.timer(FRAME_GRACE)).await;
        }
        drop(windows);
        cx.update(work);
    })
    .detach();
}

/// Whether the signal came before the timer.
async fn before(reached: &async_channel::Receiver<()>, timer: gpui::Task<()>) -> bool {
    let signal = std::pin::pin!(reached.recv());
    matches!(
        futures::future::select(signal, timer).await,
        futures::future::Either::Left(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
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

    /// The grace of the platform the test runs on, as `run_once` uses it.
    const WINDOW_GRACE: Duration = window_grace(cfg!(target_os = "linux"));

    fn schedule(moment: Moment, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
        schedule_with(cx, |cx, work| run_once(moment, cx, work))
    }

    /// The launch of one platform, whichever the test runs on.
    fn schedule_on(linux: bool, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
        schedule_with(cx, |cx, work| {
            run_within(window_grace(linux), Moment::FirstFrame, cx, work)
        })
    }

    fn schedule_with(
        cx: &mut TestAppContext,
        run: impl FnOnce(&mut App, Box<dyn FnOnce(&mut App)>),
    ) -> Rc<Cell<usize>> {
        let runs = Rc::new(Cell::new(0));
        cx.update(|cx| {
            gpui_component::init(cx);
            let runs = runs.clone();
            run(cx, Box::new(move |_| runs.set(runs.get() + 1)));
        });
        runs
    }

    fn open(cx: &mut TestAppContext) -> VisualTestContext {
        let (_, window) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Empty);
            Root::new(view, window, cx)
        });
        window.clone()
    }

    #[gpui::test]
    fn work_waits_for_the_first_frame_and_runs_once(cx: &mut TestAppContext) {
        let runs = schedule(Moment::FirstFrame, cx);
        let mut first = open(cx);
        let mut second = open(cx);
        first.run_until_parked();
        assert_eq!(runs.get(), 0, "ran before the first frame");
        // A frame slower than the no-window grace still comes first.
        cx.executor().advance_clock(WINDOW_GRACE + FRAME_GRACE / 2);
        cx.run_until_parked();
        assert_eq!(runs.get(), 0, "the no-window fallback overtook the frame");

        first.update(|window, cx| {
            window.simulate_next_frame(cx);
            assert_eq!(runs.get(), 0, "ran inside the frame callback");
        });
        first.run_until_parked();
        assert_eq!(runs.get(), 1, "did not run after the first frame");

        second.update(|window, cx| window.simulate_next_frame(cx));
        cx.executor().advance_clock(FRAME_GRACE * 2);
        cx.run_until_parked();
        assert_eq!(runs.get(), 1, "ran again");
    }

    /// #4256: a restored window that opens 500 ms into the launch.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn a_late_first_window_still_draws_before_the_work(cx: &mut TestAppContext) {
        let runs = schedule(Moment::FirstFrame, cx);
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert_eq!(runs.get(), 0, "ran before the first window");
        let mut window = open(cx);
        window.run_until_parked();
        assert_eq!(runs.get(), 0, "ran before the first frame");
        window.update(|window, cx| {
            assert!(window.simulate_next_frame(cx) > 0);
        });
        window.run_until_parked();
        assert_eq!(runs.get(), 1, "did not run after the first frame");
    }

    /// Control: macOS keeps its short wait for the menu bar, Linux its long one.
    #[gpui::test]
    fn a_launch_without_a_window_waits_as_long_as_its_platform_allows(cx: &mut TestAppContext) {
        let macos = schedule_on(false, cx);
        let linux = schedule_on(true, cx);
        let advance = |ms| {
            cx.executor().advance_clock(Duration::from_millis(ms));
            cx.run_until_parked();
            (macos.get(), linux.get())
        };
        assert_eq!(advance(249), (0, 0));
        assert_eq!(advance(1), (1, 0));
        assert_eq!(advance(1749), (1, 0));
        assert_eq!(advance(1), (1, 1));
        assert_eq!(advance(5000), (1, 1), "ran again");
    }

    #[gpui::test]
    fn a_window_without_frames_only_delays_the_work(cx: &mut TestAppContext) {
        let runs = schedule(Moment::FirstFrame, cx);
        let _window = open(cx);
        cx.executor().advance_clock(WINDOW_GRACE);
        cx.run_until_parked();
        assert_eq!(runs.get(), 0);
        cx.executor().advance_clock(FRAME_GRACE);
        cx.run_until_parked();
        assert_eq!(runs.get(), 1);
    }

    #[gpui::test]
    fn a_launch_without_a_window_still_runs_the_work(cx: &mut TestAppContext) {
        let runs = schedule(Moment::FirstFrame, cx);
        cx.run_until_parked();
        assert_eq!(runs.get(), 0);
        cx.executor().advance_clock(WINDOW_GRACE);
        cx.run_until_parked();
        assert_eq!(runs.get(), 1);
    }

    /// Control: the earlier moment does run before any frame.
    #[gpui::test]
    fn window_creation_does_not_wait_for_a_frame(cx: &mut TestAppContext) {
        let runs = schedule(Moment::WindowCreated, cx);
        cx.run_until_parked();
        assert_eq!(runs.get(), 0);
        let _window = open(cx);
        cx.run_until_parked();
        assert_eq!(runs.get(), 1);
    }
}
