//! Best-effort diagnostic reports outside canonical notes; never a loading gate.
//! The trace and its log writer live in `okilum_shell_platform::diagnostic_trace`.
use super::*;

#[cfg(any(unix, windows))]
pub(super) use okilum_shell_platform::diagnostic_trace::record_move_preview;
#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) use okilum_shell_platform::diagnostic_trace::LOG_FILE;
pub(crate) use okilum_shell_platform::diagnostic_trace::{
    feedback_delivery, feedback_log_path, network_failure, phase, record_failure,
    record_scan_with_warnings, trace, window_close_requested, LaunchTrace, Trace,
};
#[cfg(test)]
use okilum_shell_platform::diagnostic_trace::{PlatformLogger, PLATFORM_TRACE};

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
#[cfg(any(test, feature = "reader-test-support"))]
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
#[cfg(any(test, feature = "reader-test-support"))]
// Its callers are Linux window-control tests (macos-sync lint, -D dead-code).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn record_closes_with_drawn_controls(state: &Path, cx: &mut App) {
    let trace = Trace::new(Some(state.to_owned()), None);
    cx.set_global(LaunchTrace(trace.clone()));
    trace.record_window_closes(cx);
    cx.set_global(gpui_component::ForceClientWindowControls(true));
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
