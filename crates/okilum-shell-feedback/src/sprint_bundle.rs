//! What a Sprint build adds to a report: its context file and the diagnostics
//! collected by the script in its bundle. The app decides when to ask.
use crate::model::Report;
use anyhow::{Context, Result};
use std::path::Path;

pub fn context() -> serde_json::Value {
    let path = std::env::var_os("OKILUM_SPRINT_CONTEXT")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()?
                .parent()?
                .parent()
                .map(|contents| contents.join("Resources/sprint-context.json"))
        });
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| serde_json::json!({"branch":"unknown"}))
}

pub fn title(source_commit: &str) -> String {
    let context = context();
    let branch = context
        .get("branch")
        .and_then(|s| s.as_str())
        .unwrap_or("unknown");
    let commit: String = source_commit.chars().take(8).collect();
    format!("[Sprint report] {branch} {commit} manual")
}

/// Adds the diagnostics to a report with a log; `enabled` is a Sprint build.
pub fn enrich(enabled: bool, mut report: Report, app_log: Option<&Path>) -> Result<Report> {
    if !enabled || report.log.is_none() {
        return Ok(report);
    }
    let executable = std::env::current_exe()?;
    let resources = executable
        .parent()
        .and_then(Path::parent)
        .context("Sprint bundle resources unavailable; your draft is kept.")?
        .join("Resources");
    let mut command = std::process::Command::new("python3");
    command
        .arg(resources.join("sprint-report.py"))
        .arg("--context")
        .arg(resources.join("sprint-context.json"))
        .arg("--collect")
        .arg("--stage")
        .arg("manual");
    if let Some(path) = app_log {
        command.arg("--app-log").arg(path);
    }
    let output = command
        .output()
        .context("Couldn't collect Sprint diagnostics; your draft is kept.")?;
    anyhow::ensure!(
        output.status.success(),
        "Couldn't collect Sprint diagnostics; your draft is kept."
    );
    let collected: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    report.log = Some(
        collected["log"]
            .as_str()
            .context("Sprint report log unavailable")?
            .to_owned(),
    );
    Ok(report)
}
