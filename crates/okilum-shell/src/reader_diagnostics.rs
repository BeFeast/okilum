//! Best-effort diagnostic reports outside canonical notes; never a loading gate.
use super::*;
use anyhow::Result;
use gpui_component::WindowExt;

pub(crate) const LOG_FILE: &str = "reader-diagnostic.log";
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// Timings use one process clock. UI callbacks only enqueue; disk I/O is owned
/// by the diagnostic thread, including startup before a Reader exists.
#[derive(Clone)]
pub(crate) struct Trace {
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
    #[cfg(test)]
    pause_writer: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub(crate) struct LaunchTrace(pub Trace);
impl Global for LaunchTrace {}

pub(crate) struct Phase {
    trace: Trace,
    name: &'static str,
    start: std::time::Instant,
}

#[derive(Default)]
struct WindowCloseRequests(std::collections::HashMap<gpui::WindowId, &'static str>);
impl Global for WindowCloseRequests {}

/// This callback is reached for a native platform close request. App removals
/// are recorded separately, so a disappearing surface is not called a panic.
pub(crate) fn window_close_requested(window: &Window, cx: &mut App, origin: &'static str) {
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

static PLATFORM_TRACE: std::sync::Mutex<Option<Trace>> = std::sync::Mutex::new(None);
struct PlatformLogger;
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
    #[cfg(test)]
    pub(crate) fn new(state: Option<PathBuf>, root: Option<PathBuf>) -> Self {
        Self::new_at(state, root, std::time::Instant::now())
    }

    pub(crate) fn new_at(
        state: Option<PathBuf>,
        root: Option<PathBuf>,
        start: std::time::Instant,
    ) -> Self {
        let (send, receive) = std::sync::mpsc::channel::<TraceMail>();
        let launch = uuid::Uuid::new_v4().to_string();
        let start_elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
        let start_time = timestamp();
        let package = crate::version_info::package();
        let channel = crate::updater::channel();
        let writer_state = state.clone();
        let writer_root = root.clone();
        let writer_launch = launch.clone();
        #[cfg(test)]
        let pause_writer = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(test)]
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
                    "details": {
                        "version": env!("OKILUM_RELEASE_VERSION"),
                        "package": package,
                        "build": env!("OKILUM_BUILD_VERSION"),
                        "os": std::env::consts::OS,
                        "version_info": crate::version_info::report_with(package.as_deref(), channel),
                    },
                });
                let emit = |root: Option<&Path>, report: &serde_json::Value| {
                    #[cfg(test)]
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
                #[cfg(test)]
                pause_writer,
            }),
            root,
        }
    }

    pub(crate) fn for_root(&self, root: PathBuf) -> Self {
        Self {
            inner: self.inner.clone(),
            root: Some(root),
        }
    }

    /// Milliseconds on the launch clock.
    pub(crate) fn elapsed_ms(&self) -> f64 {
        self.inner.start.elapsed().as_secs_f64() * 1000.
    }

    pub(crate) fn phase(&self, name: &'static str) -> Phase {
        Phase {
            trace: self.clone(),
            name,
            start: std::time::Instant::now(),
        }
    }

    pub(crate) fn event(&self, phase: &'static str, details: serde_json::Value) {
        let _ = self.inner.send.send(TraceMail::Report(
            self.root.clone(),
            self.report(phase, details),
        ));
    }

    fn flush(&self) {
        if std::thread::current().name() == Some("okilum-diagnostics") {
            return;
        }
        let (done, wait) = std::sync::mpsc::channel();
        if self.inner.send.send(TraceMail::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
        }
    }

    fn exit_now(&self, phase: &'static str, details: serde_json::Value) {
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
    pub(crate) fn event_now(&self, phase: &'static str, details: serde_json::Value) {
        append_report(
            self.root.as_deref(),
            self.inner.state.as_deref(),
            &self.report(phase, details),
        );
    }

    /// Every way out of the GUI leaves a line (#1110): a quit records how
    /// many windows were left (none means the last window closed), a panic
    /// its message and place, before the previous hook runs.
    pub(crate) fn record_exits(&self, cx: &mut App) {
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

    pub(crate) fn record_window_closes(&self, cx: &mut App) {
        let closed_trace = self.clone();
        cx.on_window_closed(move |cx, id| {
            let origin = cx.default_global::<WindowCloseRequests>().0.remove(&id);
            closed_trace.event_now("window_closed", serde_json::json!({
                "window": format!("{id:?}"), "remaining_windows": cx.windows().len(),
                "origin": origin.unwrap_or("no recorded close request; app removal or surface destruction"),
            }));
        }).detach();
    }

    pub(crate) fn once(&self, phase: &'static str, details: serde_json::Value) {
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

pub(crate) fn trace(cx: &App) -> Option<Trace> {
    cx.try_global::<LaunchTrace>().map(|trace| trace.0.clone())
}

pub(crate) fn phase(cx: &App, name: &'static str) -> Option<Phase> {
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

fn log_path(state: Option<&Path>) -> Result<PathBuf> {
    Ok(state
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(reader_history::state_directory)?
        .join(LOG_FILE))
}

pub(crate) fn feedback_log_path(cx: &App) -> Result<PathBuf> {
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
            reader_loading::validate_external_cache(directory, root)?;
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
pub(crate) fn network_failure(operation: &str, error: &anyhow::Error) {
    append_report(
        None,
        None,
        &serde_json::json!({
            "time": timestamp(), "phase": "network_error",
            "details": {"operation": operation, "error": format!("{error:#}")},
        }),
    );
}

pub(crate) fn feedback_delivery(endpoint: &str) {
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

#[cfg(test)]
fn record_scan(vault: &Vault, state: Option<&Path>) {
    record_scan_with_warnings(vault, &[], state);
}

pub(super) fn record_scan_with_warnings(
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
pub(super) fn record_move_preview(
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

pub(super) fn record_failure(root: &Path, state: Option<&Path>, error: &anyhow::Error) {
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

#[derive(Default)]
struct DiagnosticDisclosure {
    expanded: bool,
    copied: bool,
}

fn item_summary(item: &okilum_core::vault::UnreadableEntry) -> Option<&'static str> {
    if okilum_core::vault::is_note_encoding_diagnostic(item.operation, &item.error)
        || okilum_core::vault::is_cloud_placeholder_diagnostic(item.operation, &item.error)
    {
        return None;
    }
    Some(if item.operation.contains("search") {
        match item.operation {
            "persist search cache" => "Search data could not be saved.",
            "prepare search (unavailable)" => "Content search is unavailable.",
            _ => "Saved search data could not be reused.",
        }
    } else if item.operation.starts_with("watch vault") {
        "Automatic refresh is unavailable. Retry to check for changes."
    } else {
        match item.operation {
            "decode note" => "This note’s text encoding could not be read.",
            "read note" => "This note could not be read.",
            "list siblings" => "This folder could not be listed.",
            _ => "This item could not be read.",
        }
    })
}

pub(super) fn needs_attention(item: &okilum_core::vault::UnreadableEntry) -> bool {
    item_summary(item).is_some()
}

pub(super) fn cloud_status(count: usize) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{count} file{} still in iCloud",
            if count == 1 { "" } else { "s" }
        )
    })
}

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
        let rows: Vec<_> = items
            .iter()
            .map(|item| {
                let (title, summary) = if item.operation.contains("search") {
                    ("Search".to_string(), item_summary(item).unwrap())
                } else if item.operation.starts_with("watch vault") {
                    ("Vault updates".to_string(), item_summary(item).unwrap())
                } else {
                    let name = item
                        .path
                        .file_name()
                        .unwrap_or(item.path.as_os_str())
                        .to_string_lossy();
                    let title = if item
                        .path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    {
                        item.path
                            .file_stem()
                            .unwrap_or(item.path.as_os_str())
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        name.into_owned()
                    };
                    (title, item_summary(item).unwrap())
                };
                let location = item
                    .path
                    .strip_prefix(&self.vault_root)
                    .ok()
                    .and_then(Path::parent)
                    .map(|parent| {
                        parent
                            .components()
                            .map(|part| part.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>()
                            .join(" › ")
                    })
                    .filter(|location| !location.is_empty());
                (title, summary, location)
            })
            .collect();
        // Keep complete paths and original errors in the optional report and
        // clipboard, where they are needed to diagnose duplicate file names.
        let reports: Vec<_> = items
            .iter()
            .map(|item| {
                format!(
                    "{}\n{}: {}",
                    okilum_core::vault::display_path(&item.path),
                    item.operation,
                    okilum_core::vault::display_error(&item.error),
                )
            })
            .collect();
        let mut details = format!(
            "Vault: {}\n\n{}",
            okilum_core::vault::display_path(&self.vault_root),
            reports.join("\n\n")
        );
        if let Ok(path) = log_path(self.session_directory.as_deref()) {
            details.push_str(&format!(
                "\n\nDiagnostic log: {}",
                okilum_core::vault::display_path(&path)
            ));
        }
        let disclosure = cx.new(|_| DiagnosticDisclosure::default());
        let reader = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let expanded = disclosure.read(cx).expanded;
            let copied = disclosure.read(cx).copied;
            let toggle = disclosure.clone();
            let copy_state = disclosure.clone();
            let copy_details = details.clone();
            let reader = reader.clone();
            let muted = cx.theme().muted_foreground;
            dialog
                .title("Items needing attention")
                .width(px(560.).min((window.viewport_size().width - px(80.)).max(px(280.))))
                .max_h((window.viewport_size().height - px(80.)).max(px(240.)))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child("You can keep reading your other notes."),
                        )
                        .child(
                            div()
                                .id("unreadable-items")
                                .debug_selector(|| "reader-attention-items".into())
                                .max_h(px(280.))
                                .overflow_y_scroll()
                                .child(v_flex().gap_3().children(rows.iter().map(
                                    |(title, summary, location)| {
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(title.clone()),
                                            )
                                            .when_some(location.as_ref(), |view, location| {
                                                view.child(
                                                    div()
                                                        .text_sm()
                                                        .text_color(muted)
                                                        .child(location.clone()),
                                                )
                                            })
                                            .child(
                                                div().text_sm().text_color(muted).child(*summary),
                                            )
                                    },
                                ))),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_1()
                                .child(
                                    Button::new("unreadable-details")
                                        .ghost()
                                        .small()
                                        .icon(if expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::Info
                                        })
                                        .tooltip(if expanded {
                                            "Hide technical details"
                                        } else {
                                            "Show technical details"
                                        })
                                        .on_click(move |_, window, cx| {
                                            toggle.update(cx, |state, _| {
                                                state.expanded = !state.expanded
                                            });
                                            window.refresh();
                                        }),
                                )
                                .child(
                                    Button::new("copy-unreadable-paths")
                                        .ghost()
                                        .small()
                                        .icon(if copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .tooltip(if copied { "Copied" } else { "Copy details" })
                                        .on_click(move |_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_details.clone(),
                                            ));
                                            copy_state.update(cx, |state, _| state.copied = true);
                                            window.refresh();
                                        }),
                                )
                                .child(
                                    Button::new("retry-unreadable-paths")
                                        .ghost()
                                        .small()
                                        .icon(IconName::RotateCw)
                                        .tooltip("Retry")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            if let Some(reader) = reader.upgrade() {
                                                reader.update(cx, |this, cx| {
                                                    this.refresh_inventory(
                                                        okilum_core::Changes::default(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        }),
                                ),
                        )
                        .when(expanded, |view| {
                            view.child(
                                div()
                                    .id("unreadable-technical-details")
                                    .max_h(px(180.))
                                    .overflow_y_scroll()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(details.clone()),
                            )
                        }),
                )
        });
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
        trace
            .inner
            .pause_writer
            .store(true, std::sync::atomic::Ordering::Relaxed);
        ClearPause(trace.inner.pause_writer.clone())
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
    fn encoding_damage_is_inline_even_with_legacy_cached_diagnostics() {
        use okilum_core::vault::{UnreadableEntry, DECODE_NOTE};
        for (operation, error) in [
            (DECODE_NOTE, "invalid UTF-8"),
            ("previous scan", "decode note: invalid UTF-8"),
            ("previous scan", "previous scan: decode note: invalid UTF-8"),
        ] {
            assert!(!needs_attention(&UnreadableEntry {
                path: "synthetic/Damaged.md".into(),
                operation,
                error: error.into()
            }));
        }
        assert!(needs_attention(&UnreadableEntry {
            path: "synthetic/Unavailable.md".into(),
            operation: "previous scan",
            error: "read note: Permission denied".into()
        }));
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

    #[test]
    fn cloud_placeholder_diagnostics_never_map_to_attention_rows() {
        use okilum_core::vault::{UnreadableEntry, CLOUD_PLACEHOLDER};
        for (operation, error) in [
            (CLOUD_PLACEHOLDER, "not downloaded"),
            ("read note", "iCloud placeholder is not downloaded"),
            (
                "previous scan",
                "read note: iCloud placeholder is not downloaded",
            ),
        ] {
            let item = UnreadableEntry {
                path: "synthetic/Pending.md".into(),
                operation,
                error: error.into(),
            };
            assert_eq!(item_summary(&item), None);
            assert!(!needs_attention(&item));
        }
        let failed = UnreadableEntry {
            path: "synthetic/Pending.md".into(),
            operation: "read note",
            error: "Permission denied".into(),
        };
        assert_eq!(item_summary(&failed), Some("This note could not be read."));
        assert!(
            needs_attention(&failed),
            "real I/O failures still have an attention row"
        );
        assert_eq!(cloud_status(0), None);
        assert_eq!(cloud_status(1).as_deref(), Some("1 file still in iCloud"));
        assert_eq!(cloud_status(2).as_deref(), Some("2 files still in iCloud"));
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

pub(super) fn cloud_file_operation_notice(error: &str) -> Option<&'static str> {
    (error.contains("iCloud placeholder") || error.contains("cloud placeholder is not downloaded"))
        .then_some("Download this note from iCloud first.")
}

#[cfg(test)]
mod file_operation_tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[test]
    fn cloud_notice_requires_a_placeholder_failure() {
        assert_eq!(
            cloud_file_operation_notice(
                "The moved note is an iCloud placeholder; download it first"
            ),
            Some("Download this note from iCloud first.")
        );
        assert_eq!(
            cloud_file_operation_notice("read note: iCloud placeholder is not downloaded"),
            Some("Download this note from iCloud first.")
        );
        assert_eq!(cloud_file_operation_notice("Permission denied"), None);
        assert_eq!(
            cloud_file_operation_notice("Destination already exists"),
            None
        );
    }
}
