//! Sprint-only opt-in app report delivery; the menu click is the Send action.
use anyhow::Result;
use okilum_shell_feedback::{model::Report, sprint_bundle};
pub(crate) use sprint_bundle::context;
use std::path::Path;

pub(crate) fn enabled() -> bool {
    cfg!(target_os = "macos") && env!("OKILUM_RELEASE_VERSION").starts_with("Sprint ")
}
pub(crate) fn title() -> String {
    sprint_bundle::title(env!("OKILUM_SOURCE_COMMIT"))
}
pub(super) fn enrich(report: Report, app_log: Option<&Path>) -> Result<Report> {
    sprint_bundle::enrich(enabled(), report, app_log)
}
