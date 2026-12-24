//! Best-effort diagnostic reports outside canonical notes; never a loading gate.
//! The launch trace, its writer thread and the bounded log (moved from the app
//! crate's `reader_diagnostics`, #3241). Reader dialogs stay in the app crate.
use anyhow::Result;
use gpui::{App, Global, Window};
use okilum_core::vault::Vault;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const LOG_FILE: &str = "reader-diagnostic.log";
pub const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// Timings use one process clock. UI callbacks only enqueue; disk I/O is owned
/// by the diagnostic thread, including startup before a Reader exists.
#[derive(Clone)]
pub struct Trace {
    inner: Arc<TraceInner>,
    root: Option<PathBuf>,
}

enum TraceMail {
    Report(Option<PathBuf>, serde_json::Value),
    Flush(std::sync::mpsc::Sender<()>),
}

struct TraceInner {
    start: std::time::Instant,
    state: Option<PathBuf>,
    launch: String,
    send: std::sync::mpsc::Sender<TraceMail>,
    seen: std::sync::Mutex<std::collections::HashSet<(Option<PathBuf>, &'static str)>>,
    #[cfg(feature = "test-support")]
    pause_writer: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub struct LaunchTrace(pub Trace);
impl Global for LaunchTrace {}

pub struct Phase {
    trace: Trace,
    name: &'static str,
    start: std::time::Instant,
}

#[derive(Default)]
struct WindowCloseRequests(std::collections::HashMap<gpui::WindowId, &'static str>);
impl Global for WindowCloseRequests {}

/// This callback is reached for a native platform close request. App removals
/// are recorded separately, so a disappearing surface is not called a panic.
pub fn window_close_requested(window: &Window, cx: &mut App, origin: &'static str) {
    let id = window.window_handle().window_id();
    cx.default_global::<WindowCloseRequests>()
        .0
        .insert(id, origin);
    if let Some(trace) = trace(cx) {
        trace.event_now(
            "window_close_requested",
            serde_json::json!({
                "window": format!("{id:?}"), "origin": origin, "windows": cx.windows().len(),
                "wayland": std::env::var_os("WAYLAND_DISPLAY").is_some(),
            }),
        );
    }
}

pub static PLATFORM_TRACE: std::sync::Mutex<Option<Trace>> = std::sync::Mutex::new(None);
pub struct PlatformLogger;
static PLATFORM_LOGGER: PlatformLogger = PlatformLogger;
impl log::Log for PlatformLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let trace = PLATFORM_TRACE.lock().ok().and_then(|trace| trace.clone());
            if let Some(trace) = trace {
                trace.event(
                    "platform_log",
                    serde_json::json!({
                        "level": record.level().as_str(), "target": record.target(),
                        "message": record.args().to_string(),
                    }),
                );
            }
        }
    }
    fn flush(&self) {}
}

impl Trace {
    /// Test seam: start a trace with only the OS in the process start line.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(state: Option<PathBuf>, root: Option<PathBuf>) -> Self {
        Self::new_at(
            state,
            root,
            std::time::Instant::now(),
            || serde_json::json!({ "os": std::env::consts::OS }),
        )
    }

    /// `details` builds the process start line's details on the diagnostic
    /// thread; the app crate supplies its version and package report.
    pub fn new_at(
        state: Option<PathBuf>,
        root: Option<PathBuf>,
        start: std::time::Instant,
        details: impl FnOnce() -> serde_json::Value + Send + 'static,
    ) -> Self {
        let (send, receive) = std::sync::mpsc::channel::<TraceMail>();
        let launch = uuid::Uuid::new_v4().to_string();
        let start_elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
        let start_time = timestamp();
        let writer_state = state.clone();
        let writer_root = root.clone();
        let writer_launch = launch.clone();
        #[cfg(feature = "test-support")]
        let pause_writer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(feature = "test-support")]
        let pause = pause_writer.clone();
        std::thread::Builder::new()
            .name("okilum-diagnostics".into())
            .spawn(move || {
                let start_report = serde_json::json!({
                    "time": start_time,
                    "launch": writer_launch,
                    "phase": "process_start",
                    "elapsed_ms": start_elapsed_ms,
                    "vault": writer_root.as_deref().map(okilum_core::vault::display_path),
                    "details": details(),
                });
                let emit = |root: Option<&Path>, report: &serde_json::Value| {
                    #[cfg(feature = "test-support")]
                    while pause.load(std::sync::atomic::Ordering::Relaxed) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    append_report(root, writer_state.as_deref(), report);
                };
                emit(writer_root.as_deref(), &start_report);
                while let Ok(mail) = receive.recv() {
                    match mail {
                        TraceMail::Report(root, report) => emit(root.as_deref(), &report),
                        TraceMail::Flush(done) => drop(done.send(())),
                    }
                }
            })
            .expect("diagnostic thread");
        Self {
            inner: Arc::new(TraceInner {
                start,
                state,
                launch,
                send,
                seen: Default::default(),
                #[cfg(feature = "test-support")]
                pause_writer,
            }),
            root,
        }
    }

    pub fn for_root(&self, root: PathBuf) -> Self {
        Self {
            inner: self.inner.clone(),
            root: Some(root),
        }
    }

    /// The file this trace writes to.
    pub fn log_file(&self) -> Option<PathBuf> {
        log_path(self.inner.state.as_deref()).ok()
    }

    /// Milliseconds on the launch clock.
    pub fn elapsed_ms(&self) -> f64 {
        self.inner.start.elapsed().as_secs_f64() * 1000.
    }

    pub fn phase(&self, name: &'static str) -> Phase {
        Phase {
            trace: self.clone(),
            name,
            start: std::time::Instant::now(),
        }
    }

    pub fn event(&self, phase: &'static str, details: serde_json::Value) {
        let _ = self.inner.send.send(TraceMail::Report(
            self.root.clone(),
            self.report(phase, details),
        ));
    }

    pub fn flush(&self) {
        if std::thread::current().name() == Some("okilum-diagnostics") {
            return;
        }
        let (done, wait) = std::sync::mpsc::channel();
        if self.inner.send.send(TraceMail::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
        }
    }

    pub fn exit_now(&self, phase: &'static str, details: serde_json::Value) {
        self.flush();
        self.event_now(phase, details);
    }

    fn report(&self, phase: &'static str, details: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "time": timestamp(), "launch": self.inner.launch, "phase": phase,
            "elapsed_ms": self.inner.start.elapsed().as_secs_f64() * 1000.,
            "vault": self.root.as_deref().map(okilum_core::vault::display_path), "details": details,
        })
    }

    /// Written before returning: the process may end right after (#1110).
    pub fn event_now(&self, phase: &'static str, details: serde_json::Value) {
        append_report(
            self.root.as_deref(),
            self.inner.state.as_deref(),
            &self.report(phase, details),
        );
    }

    /// Every way out of the GUI leaves a line (#1110): a quit records how
    /// many windows were left (none means the last window closed), a panic
    /// its message and place, before the previous hook runs.
    pub fn record_exits(&self, cx: &mut App) {
        if let Ok(mut trace) = PLATFORM_TRACE.lock() {
            *trace = Some(self.clone());
        }
        if log::set_logger(&PLATFORM_LOGGER).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        self.record_window_closes(cx);
        let trace = self.clone();
        cx.on_app_quit(move |cx| {
            let windows = cx.windows().len();
            trace.exit_now(
                "app_quit",
                serde_json::json!({
                    "windows": windows,
                    "reason": if windows == 0 { "last window closed" } else { "quit" },
                }),
            );
            async {}
        })
        .detach();
        let trace = self.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_default();
            trace.exit_now(
                "panic",
                serde_json::json!({
                    "message": message,
                    "location": info.location().map(|l| format!("{}:{}", l.file(), l.line())),
                    "thread": std::thread::current().name().map(str::to_owned),
                }),
            );
            previous(info);
        }));
    }

    /// End the process if its teardown hangs after `app_quit` (#4193), with
    /// the threads' state in the log. Only for the real app: a test that shuts
    /// its GPUI app down keeps running.
    #[cfg(target_os = "linux")]
    pub fn limit_quit(&self, cx: &mut App) {
        use okilum_shell_kit::quit_watchdog;
        const GRACE: std::time::Duration = std::time::Duration::from_secs(5);
        let trace = self.clone();
        cx.on_app_quit(move |_| {
            let trace = trace.clone();
            let armed = quit_watchdog::arm(GRACE, move |stall, threads| {
                trace.event_now(
                    "quit_stalled",
                    serde_json::json!({
                        "during": match stall {
                            quit_watchdog::Stall::Saving => "saving",
                            quit_watchdog::Stall::Teardown => "teardown",
                        },
                        "threads": threads,
                    }),
                );
            });
            if let Err(error) = armed {
                diagnostic_error!("Cannot limit the quit: {error}");
            }
            async {}
        })
        .detach();
    }

    pub fn record_window_closes(&self, cx: &mut App) {
        let closed_trace = self.clone();
        cx.on_window_closed(move |cx, id| {
            let origin = cx.default_global::<WindowCloseRequests>().0.remove(&id);
            closed_trace.event_now("window_closed", serde_json::json!({
                "window": format!("{id:?}"), "remaining_windows": cx.windows().len(),
                "origin": origin.unwrap_or("no recorded close request; app removal or surface destruction"),
            }));
        }).detach();
    }

    pub fn once(&self, phase: &'static str, details: serde_json::Value) {
        if self
            .inner
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((self.root.clone(), phase))
        {
            self.event(phase, details);
        }
    }

    /// Test seam: holds the diagnostic writer while set.
    #[cfg(feature = "test-support")]
    pub fn pause_writer(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.inner.pause_writer.clone()
    }
}

pub fn trace(cx: &App) -> Option<Trace> {
    cx.try_global::<LaunchTrace>().map(|trace| trace.0.clone())
}

pub fn phase(cx: &App, name: &'static str) -> Option<Phase> {
    trace(cx).map(|trace| trace.phase(name))
}

impl Drop for Phase {
    fn drop(&mut self) {
        self.trace.event(
            self.name,
            serde_json::json!({
                "duration_ms": self.start.elapsed().as_secs_f64() * 1000.,
            }),
        );
    }
}

pub fn log_path(state: Option<&Path>) -> Result<PathBuf> {
    Ok(state
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(okilum_shell_kit::reader_history::state_directory)?
        .join(LOG_FILE))
}

pub fn feedback_log_path(cx: &App) -> Result<PathBuf> {
    let trace = trace(cx);
    log_path(
        trace
            .as_ref()
            .and_then(|trace| trace.inner.state.as_deref()),
    )
}

fn record(root: &Path, state: Option<&Path>, report: serde_json::Value) {
    append_report(Some(root), state, &report);
}

fn append_report(root: Option<&Path>, state: Option<&Path>, report: &serde_json::Value) {
    let result = (|| -> Result<()> {
        use std::io::Write;
        static LOG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let path = log_path(state)?;
        let directory = path.parent().unwrap();
        if let Some(root) = root {
            crate::reader_cache::validate_external_cache(directory, root)?;
        }
        std::fs::create_dir_all(directory)?;
        if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() >= MAX_LOG_BYTES) {
            // Keep the previous bounded log as well, without discarding timings
            // when a later warning/failure is reported.
            let previous = path.with_extension("log.previous");
            if previous.exists() {
                std::fs::remove_file(&previous)?;
            }
            std::fs::rename(&path, previous)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        serde_json::to_writer(&mut file, report)?;
        file.write_all(b"\n")?;
        Ok(())
    })();
    if let Err(error) = result {
        diagnostic_error!("Cannot save Reader diagnostic: {error:#}");
    }
}

/// Transport failures retain their full cause chain outside the vault (#1667).
pub fn network_failure(operation: &str, error: &anyhow::Error) {
    append_report(
        None,
        None,
        &serde_json::json!({
            "time": timestamp(), "phase": "network_error",
            "details": {"operation": operation, "error": format!("{error:#}")},
        }),
    );
}

pub fn feedback_delivery(endpoint: &str) {
    append_report(
        None,
        None,
        &serde_json::json!({
            "time": timestamp(), "phase": "feedback_delivery",
            "details": {"endpoint": endpoint},
        }),
    );
}

fn timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn record_scan_with_warnings(
    vault: &Vault,
    warnings: &[okilum_core::vault::UnreadableEntry],
    state: Option<&Path>,
) {
    if vault.unreadable.is_empty() && warnings.is_empty() {
        return;
    }
    for item in vault.unreadable.iter().chain(warnings) {
        diagnostic_error!(
            "Skipping {} during {}: {}",
            item.path.display(),
            item.operation,
            item.error
        );
    }
    record(
        &vault.root,
        state,
        serde_json::json!({
            "time": timestamp(), "vault": vault.root, "unreadable": vault.unreadable, "preparation_warnings": warnings,
        }),
    );
}

#[cfg(any(unix, windows))]
pub fn record_move_preview(
    root: &Path,
    state: Option<&Path>,
    timings: &okilum_core::link_rewrite::PreviewTimings,
) {
    record(
        root,
        state,
        serde_json::json!({
            "time": timestamp(), "vault": root, "phase": "MOVE_PREVIEW", "details": timings,
        }),
    );
}

pub fn record_failure(root: &Path, state: Option<&Path>, error: &anyhow::Error) {
    diagnostic_error!(
        "Reader preparation failed for {}: {error:#}",
        root.display()
    );
    record(
        root,
        state,
        serde_json::json!({
            "time": timestamp(), "vault": root, "error": format!("{error:#}"),
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn record_scan(vault: &Vault, state: Option<&Path>) {
        record_scan_with_warnings(vault, &[], state);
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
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
            std::thread::sleep(std::time::Duration::from_millis(10));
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
