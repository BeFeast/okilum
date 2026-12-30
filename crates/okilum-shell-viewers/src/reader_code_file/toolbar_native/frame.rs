use gpui::{AsyncApp, Window, WindowId};
use std::time::{Duration, Instant};

/// A scene `Window::draw` built outside the native frame loop.
pub struct Drawn {
    frames: gpui::profiler::FrameTimingCollector,
    drawn: Instant,
    window: WindowId,
}

/// Call right after `Window::draw`, inside the same window update. The empty
/// next-frame callback wakes demand-driven frame sources (Wayland) as well.
pub fn drawn(window: &Window) -> Drawn {
    window.on_next_frame(|_, _| {});
    Drawn {
        frames: gpui::profiler::FrameTimingCollector::new(),
        drawn: Instant::now(),
        window: window.window_handle().window_id(),
    }
}

/// The submission of the drawn scene: a present of the same window that
/// started after the draw.
fn presented(
    events: Vec<gpui::profiler::FrameEvent>,
    window: WindowId,
    drawn: Instant,
) -> Option<Duration> {
    events.into_iter().find_map(|event| match event {
        gpui::profiler::FrameEvent::Present(frame)
            if frame.window_id == window && frame.present_start >= drawn =>
        {
            Some(frame.present_end.duration_since(frame.present_start))
        }
        _ => None,
    })
}

/// Wait until the native frame loop submits the drawn scene; returns the
/// platform submission time in ms. GPUI 0.3 keeps its synchronous present
/// crate-private (#4145), but a draw marks the window as needing a present and
/// the next frame callback submits it, so no sample starts with an
/// unsubmitted scene (native GPU atlas commands would accumulate otherwise).
pub async fn submit_frame(mut drawn: Drawn, cx: &AsyncApp) -> f64 {
    loop {
        if let Some(present) = presented(drawn.frames.collect_unseen(), drawn.window, drawn.drawn) {
            return present.as_secs_f64() * 1000.;
        }
        assert!(
            drawn.drawn.elapsed() < Duration::from_secs(5),
            "native budget must submit each newly drawn frame"
        );
        cx.background_executor()
            .timer(Duration::from_millis(1))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::profiler::{FrameEvent, PresentTiming};

    fn present(window: u64, start: Instant, ms: u64) -> FrameEvent {
        FrameEvent::Present(PresentTiming {
            window_id: WindowId::from(window),
            present_start: start,
            present_end: start + Duration::from_millis(ms),
            animation_interval: None,
        })
    }

    #[test]
    fn code2810_native_budget_submits_each_draw_before_next_sample() {
        let before = Instant::now();
        let drawn = before + Duration::from_millis(10);
        let window = WindowId::from(1);
        // Positive control: the drawn window's later present is the submission.
        assert_eq!(
            presented(vec![present(1, drawn, 3)], window, drawn),
            Some(Duration::from_millis(3))
        );
        // An earlier present or another window's present never counts.
        assert_eq!(
            presented(
                vec![present(1, before, 2), present(2, drawn, 4)],
                window,
                drawn
            ),
            None
        );
        assert_eq!(
            presented(
                vec![
                    present(2, drawn, 4),
                    present(1, drawn + Duration::from_millis(16), 5)
                ],
                window,
                drawn
            ),
            Some(Duration::from_millis(5))
        );
    }
}
