use ::core::prelude::v1::test;
use gpui::{div, AppContext as _, Context, IntoElement, Render, TestAppContext, Window};
#[cfg(target_os = "linux")]
use gpui::{ParentElement as _, Styled as _};
use gpui_component::Root;
use okilum_shell::project_fixture::test_init;
#[cfg(target_os = "linux")]
use okilum_shell::reader_editor_fixture::{logged, record_closes_with_drawn_controls};
use okilum_shell_platform::diagnostic_trace::{
    window_close_requested, LaunchTrace, PlatformLogger, Trace, LOG_FILE, PLATFORM_TRACE,
};

struct CloseSurface;
impl Render for CloseSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn json2787_close_requests_and_actual_window_removal_are_recorded(cx: &mut TestAppContext) {
    cx.update(test_init);
    let state = tempfile::tempdir().unwrap();
    let trace = Trace::new(Some(state.path().to_owned()), None);
    cx.update(|cx| {
        cx.set_global(LaunchTrace(trace.clone()));
        trace.record_window_closes(cx);
    });
    let (_, visual) =
        cx.add_window_view(|window, cx| Root::new(cx.new(|_| CloseSurface), window, cx));
    visual.update(|window, cx| {
        window_close_requested(window, cx, "native platform request");
        window.remove_window();
    });
    cx.update(|_| ());
    let events: Vec<serde_json::Value> = std::fs::read_to_string(state.path().join(LOG_FILE))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(events
        .iter()
        .any(|event| event["phase"] == "window_close_requested"));
    let closed = events
        .iter()
        .find(|event| event["phase"] == "window_closed")
        .expect("actual GPUI removal must fire the observer");
    assert_eq!(closed["details"]["origin"], "native platform request");
    assert_eq!(closed["details"]["remaining_windows"], 0);
}

/// Negative control for the #2805 title-bar tests: the drawn close button
/// without a handler removes the window with no recorded request. A test
/// that clicks a handled button is therefore not vacuous.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2805_unhandled_drawn_close_button_is_unattributed(cx: &mut TestAppContext) {
    struct TitleSurface;
    impl Render for TitleSurface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div()
                .size_full()
                .child(gpui_component::TitleBar::new().child("Unhandled"))
        }
    }
    cx.update(test_init);
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| record_closes_with_drawn_controls(state.path(), cx));
    let (_, visual) =
        cx.add_window_view(|window, cx| Root::new(cx.new(|_| TitleSurface), window, cx));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let close = visual
        .debug_bounds("window-control-close")
        .expect("forced client controls draw the close button");
    visual.simulate_click(close.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let closed = logged(state.path(), "window_closed");
    assert_eq!(closed.len(), 1);
    assert_eq!(
        closed[0]["details"]["origin"],
        "no recorded close request; app removal or surface destruction"
    );
    assert!(logged(state.path(), "window_close_requested").is_empty());
}

struct ClearPause(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for ClearPause {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}
fn pause(trace: &Trace) -> ClearPause {
    let pause = trace.pause_writer();
    pause.store(true, std::sync::atomic::Ordering::Relaxed);
    ClearPause(pause)
}
fn log_text(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
fn wait_for(path: &std::path::Path, needle: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !log_text(path).contains(needle) {
        assert!(std::time::Instant::now() < deadline, "log missing {needle}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn issue3333_platform_log_stays_off_the_caller_thread() {
    let state = tempfile::tempdir().unwrap();
    let trace = Trace::new(Some(state.path().to_owned()), None);
    let path = state.path().join(LOG_FILE);
    wait_for(&path, "process_start");
    let hold = pause(&trace);
    let previous = PLATFORM_TRACE.lock().unwrap().replace(trace.clone());
    let args = format_args!("synthetic platform warning");
    let record = log::Record::builder()
        .args(args)
        .level(log::Level::Warn)
        .target("gpui::platform")
        .build();
    log::Log::log(&PlatformLogger, &record);
    *PLATFORM_TRACE.lock().unwrap() = previous;
    let during = log_text(&path);
    drop(hold);
    assert!(!during.contains("synthetic platform warning"));
    trace.flush();
    let after = log_text(&path);
    assert!(after.contains("\"phase\":\"platform_log\""));
    assert!(after.contains("synthetic platform warning") && after.contains("gpui::platform"));
}

#[test]
fn issue3333_panic_and_quit_flush_async_events_before_the_sync_line() {
    let state = tempfile::tempdir().unwrap();
    let trace = Trace::new(Some(state.path().to_owned()), None);
    let path = state.path().join(LOG_FILE);
    wait_for(&path, "process_start");
    let hold = pause(&trace);
    trace.event("queued_before_exit", serde_json::json!({ "n": 1 }));
    let exiting = trace.clone();
    let handle = std::thread::spawn(move || {
        exiting.exit_now(
            "app_quit",
            serde_json::json!({ "windows": 0, "reason": "quit" }),
        );
        exiting.exit_now(
            "panic",
            serde_json::json!({ "message": "boom", "location": "here:1" }),
        );
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!log_text(&path).contains("app_quit"));
    assert!(!log_text(&path).contains("\"phase\":\"panic\""));
    drop(hold);
    handle.join().unwrap();
    let text = log_text(&path);
    let queued = text.find("queued_before_exit").expect("async event");
    let quit = text.find("app_quit").expect("quit");
    let panic_at = text.find("\"phase\":\"panic\"").expect("panic");
    assert!(queued < quit && quit < panic_at);
}
