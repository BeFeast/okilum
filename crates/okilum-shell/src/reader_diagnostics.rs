//! Best-effort diagnostic reports outside canonical notes; never a loading gate.
//! The trace and its log writer live in `okilum_shell_platform::diagnostic_trace`.
use super::*;

#[cfg(any(unix, windows))]
pub(super) use okilum_shell_platform::diagnostic_trace::record_move_preview;
#[cfg(test)]
pub(crate) use okilum_shell_platform::diagnostic_trace::LOG_FILE;
pub(crate) use okilum_shell_platform::diagnostic_trace::{
    feedback_delivery, feedback_log_path, network_failure, phase, record_failure,
    record_scan_with_warnings, trace, window_close_requested, LaunchTrace, Trace,
};
#[cfg(test)]
use okilum_shell_platform::diagnostic_trace::{PlatformLogger, MAX_LOG_BYTES, PLATFORM_TRACE};

/// The process start line's details: version, package and update channel.
pub(crate) fn start_details() -> impl FnOnce() -> serde_json::Value + Send + 'static {
    let package = crate::version_info::package();
    let channel = crate::updater::channel();
    move || {
        serde_json::json!({
            "version": env!("OKILUM_RELEASE_VERSION"),
            "package": package,
            "build": env!("OKILUM_BUILD_VERSION"),
            "os": std::env::consts::OS,
            "version_info": crate::version_info::report_with(package.as_deref(), channel),
        })
    }
}

/// Test support (#2805): the logged events of one phase, in order.
#[cfg(test)]
// Its callers are Linux window-control tests (macos-sync lint, -D dead-code).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn logged(state: &Path, phase: &str) -> Vec<serde_json::Value> {
    std::fs::read_to_string(state.join(LOG_FILE))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["phase"] == phase)
        .collect()
}

/// Test support (#2805): log closes under a fresh trace and draw GNOME's
/// client-side window controls, which test windows otherwise never show.
#[cfg(test)]
// Its callers are Linux window-control tests (macos-sync lint, -D dead-code).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn record_closes_with_drawn_controls(state: &Path, cx: &mut App) {
    let trace = Trace::new(Some(state.to_owned()), None);
    cx.set_global(LaunchTrace(trace.clone()));
    trace.record_window_closes(cx);
    cx.set_global(gpui_component::ForceClientWindowControls(true));
}

#[cfg(test)]
fn record_scan(vault: &Vault, state: Option<&Path>) {
    record_scan_with_warnings(vault, &[], state);
}

pub(super) use okilum_shell_kit::reader_diagnostics::{
    cloud_file_operation_notice, cloud_status, needs_attention,
};

impl Reader {
    pub(super) fn show_unreadable_items(&self, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<_> = self
            .vault
            .unreadable
            .iter()
            .chain(self.loading.iter().flat_map(|load| &load.warnings))
            .filter(|item| needs_attention(item))
            .collect();
        if items.is_empty() {
            return;
        }
        let reader = cx.entity().downgrade();
        okilum_shell_platform::diagnostic_attention::show_unreadable_items(
            &items,
            &self.vault_root,
            self.session_directory.as_deref(),
            move |window, cx| {
                if let Some(reader) = reader.upgrade() {
                    reader.update(cx, |this, cx| {
                        this.refresh_inventory(okilum_core::Changes::default(), window, cx);
                    });
                }
            },
            window,
            cx,
        );
    }
}

/// File-operation diagnostics share the same root and writer as startup reports.
impl Reader {
    pub(super) fn trace_file_operation(
        &self,
        operation: &'static str,
        outcome: &'static str,
        path: &str,
        reason: Option<&str>,
        cx: &App,
    ) {
        if let Some(trace) = self
            .loading
            .as_ref()
            .and_then(|l| l.opts.diagnostics.clone())
            .or_else(|| trace(cx))
        {
            trace.event(
                "file_operation",
                serde_json::json!({
                    "operation": operation, "outcome": outcome, "path": path, "reason": reason,
                }),
            );
        }
    }

    pub(super) fn file_operation_blocked(
        &mut self,
        operation: &'static str,
        path: &str,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let reason = if self.read_only {
            "This window is read-only."
        } else {
            reason
        };
        self.trace_file_operation(operation, "blocked", path, Some(reason), cx);
        self.link_notice = Some(reason.to_owned().into());
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    struct CloseSurface;
    impl Render for CloseSurface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn json2787_close_requests_and_actual_window_removal_are_recorded(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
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
        cx.update(crate::test_init);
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

    #[test]
    fn json2787_platform_errors_survive_without_a_console() {
        let state = tempfile::tempdir().unwrap();
        let trace = Trace::new(Some(state.path().to_owned()), None);
        let previous = PLATFORM_TRACE.lock().unwrap().replace(trace.clone());
        let args = format_args!("synthetic Wayland protocol error");
        let record = log::Record::builder()
            .args(args)
            .level(log::Level::Error)
            .target("gpui::wayland")
            .build();
        log::Log::log(&PlatformLogger, &record);
        trace.flush();
        *PLATFORM_TRACE.lock().unwrap() = previous;
        let events: Vec<serde_json::Value> = std::fs::read_to_string(state.path().join(LOG_FILE))
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let error = events
            .iter()
            .find(|event| event["phase"] == "platform_log")
            .unwrap();
        assert_eq!(error["details"]["target"], "gpui::wayland");
        assert_eq!(
            error["details"]["message"],
            "synthetic Wayland protocol error"
        );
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

    #[test]
    fn first_paint_markers_are_scoped_to_each_resolved_vault() {
        let base = std::env::temp_dir().join(format!("okilum-root-trace-{}", uuid::Uuid::new_v4()));
        let first = base.join("first");
        let second = base.join("second");
        let state = base.join("state");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let trace = Trace::new(Some(state.clone()), None);
        trace
            .for_root(first.clone())
            .once("inventory_first_paint", serde_json::json!({"control": 1}));
        trace
            .for_root(first.clone())
            .once("inventory_first_paint", serde_json::json!({"control": 2}));
        trace
            .for_root(second.clone())
            .once("inventory_first_paint", serde_json::json!({"control": 3}));
        let mut paints = Vec::new();
        for _ in 0..100 {
            let text = std::fs::read_to_string(state.join(LOG_FILE)).unwrap_or_default();
            paints = text
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|event| event["phase"] == "inventory_first_paint")
                .collect();
            if paints.len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            paints.len(),
            2,
            "both root-specific markers actually reached the log"
        );
        assert_eq!(paints[0]["vault"], okilum_core::vault::display_path(&first));
        assert_eq!(
            paints[1]["vault"],
            okilum_core::vault::display_path(&second)
        );
        assert_eq!(paints[1]["details"]["control"], 3);
        drop(trace);
        std::fs::remove_dir_all(base).unwrap();
    }

    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn asynchronous_phases_and_later_failures_share_a_bounded_log() {
        let base = std::env::temp_dir().join(format!("okilum-phase-log-{}", uuid::Uuid::new_v4()));
        let root = base.join("notes");
        let state = base.join("state");
        std::fs::create_dir_all(&root).unwrap();
        let trace = Trace::new(Some(state.clone()), Some(root.clone()));
        {
            let _phase = trace.phase("TEST_PHASE");
        }
        trace.once("PAINT", serde_json::json!({ "notes": 5000 }));
        trace.once("PAINT", serde_json::json!({ "notes": 1 }));
        record_failure(
            &root,
            Some(&state),
            &anyhow::anyhow!("failure positive control"),
        );
        let path = state.join(LOG_FILE);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let events = loop {
            let events = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .collect::<Vec<_>>();
            if events.len() == 4 {
                break events;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "diagnostic thread did not record phases"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(events.iter().filter(|e| e["phase"] == "PAINT").count(), 1);
        let phase = events.iter().find(|e| e["phase"] == "TEST_PHASE").unwrap();
        assert!(phase["details"]["duration_ms"].as_f64().unwrap() >= 0.);
        assert!(phase["elapsed_ms"].as_f64().unwrap() >= 0.);
        assert!(events
            .iter()
            .any(|e| e["error"] == "failure positive control"));
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize]).unwrap();
        record_failure(&root, Some(&state), &anyhow::anyhow!("rotated"));
        assert!(path.with_extension("log.previous").exists());
        assert!(std::fs::metadata(&path).unwrap().len() < MAX_LOG_BYTES);
        assert!(!root.join(LOG_FILE).exists());
        drop(trace);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn scan_report_contains_the_failed_path_and_never_writes_inside_notes() {
        let base = std::env::temp_dir().join(format!("okilum-diagnostic-{}", uuid::Uuid::new_v4()));
        let root = base.join("notes");
        let state = base.join("state");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.md"), "canonical body").unwrap();
        let mut vault = Vault::from_note_paths(["note.md".into()]);
        vault.root = root.clone();
        vault.unreadable.push(okilum_core::vault::UnreadableEntry {
            path: root.join("locked.md"),
            operation: "read note",
            error: "Access is denied".into(),
        });
        record_scan(&vault, Some(&state));
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state.join(LOG_FILE)).unwrap()).unwrap();
        assert_eq!(
            report["unreadable"][0]["path"],
            root.join("locked.md").to_str().unwrap()
        );
        assert_eq!(report["unreadable"][0]["error"], "Access is denied");
        record_scan(&vault, Some(&root));
        assert!(!root.join(LOG_FILE).exists());
        assert_eq!(
            std::fs::read(root.join("note.md")).unwrap(),
            b"canonical body"
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}
