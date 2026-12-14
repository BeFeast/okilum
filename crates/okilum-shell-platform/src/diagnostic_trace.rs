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
    /// Test seam: the app crate's tests start a trace without its version
    /// report, so the process start line carries only the OS.
    #[cfg(feature = "test-support")]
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
