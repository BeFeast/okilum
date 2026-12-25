//! Bounded, live-updating view over the same diagnostic log tail attached to
//! Feedback reports (#3802). Reads through `model::read_log_selection` so
//! Live Logs and Copy Diagnostics match the `log` attachment byte-for-byte
//! without introducing a new logging framework or exposing extra paths/secrets.
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use crate::model;

/// Return and ensure the directory holding the diagnostic log file.
pub fn ensure_logs_dir(log_path: Option<&Path>) -> Result<PathBuf> {
    let dir = log_path
        .and_then(Path::parent)
        .context("Diagnostic log folder unavailable")?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("Couldn't open logs folder: {}", dir.display()))?;
    Ok(dir.to_path_buf())
}

/// Stable display categories derived from Okilum's existing `reader-diagnostic.log`
/// `phase` and `platform_log` `target` fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Startup,
    Vault,
    Editor,
    Window,
    Network,
    Platform,
    Other,
}

impl Category {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Startup => "Startup",
            Self::Vault => "Vault",
            Self::Editor => "Editor",
            Self::Window => "Window",
            Self::Network => "Network",
            Self::Platform => "Platform",
            Self::Other => "Other",
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Vault => "vault",
            Self::Editor => "editor",
            Self::Window => "window",
            Self::Network => "network",
            Self::Platform => "platform",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveLogLine {
    pub category: Category,
    /// Existing `phase` or `platform_log` `target` name from the log line.
    pub tag: String,
    /// Compact display summary built only from fields already in `raw`.
    pub summary: String,
    /// Exact original line from the bounded diagnostic tail.
    pub raw: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveLogSnapshot {
    /// Exact UTF-8 text identical to the Feedback `log` attachment.
    pub attachment_text: String,
    /// Parsed lines in chronological order (at most 250 lines).
    pub lines: Vec<LiveLogLine>,
}

impl LiveLogSnapshot {
    /// Load the bounded tail using the exact same routine as the `log` attachment.
    pub fn load(path: &Path, max_bytes: usize) -> Result<Self> {
        Ok(Self::load_selection(path, max_bytes, None)?.0)
    }

    /// Load the lines of the first attempt, or the current tail when the log no
    /// longer has them. The flag tells whether they are the first attempt's.
    pub fn load_selection(
        path: &Path,
        max_bytes: usize,
        repeated: Option<&model::LogSelection>,
    ) -> Result<(Self, bool)> {
        let (attachment_text, selection) = model::read_log_selection(path, max_bytes, repeated)?;
        Ok((Self::parse(attachment_text), repeated == Some(&selection)))
    }

    pub fn parse(attachment_text: String) -> Self {
        let lines = attachment_text
            .lines()
            .filter(|line| !line.is_empty())
            .map(parse_line)
            .collect();
        Self {
            attachment_text,
            lines,
        }
    }

    /// Categories present in this snapshot, in stable display order.
    pub fn categories(&self) -> Vec<Category> {
        self.lines
            .iter()
            .map(|line| line.category)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Categories to display as filter chips, keeping any active selection visible.
    pub fn filter_categories(&self, selected: Option<Category>) -> Vec<Category> {
        let mut set: BTreeSet<Category> = self.lines.iter().map(|line| line.category).collect();
        if let Some(category) = selected {
            set.insert(category);
        }
        set.into_iter().collect()
    }

    pub fn filtered(&self, selected: Option<Category>) -> Vec<&LiveLogLine> {
        match selected {
            None => self.lines.iter().collect(),
            Some(category) => self
                .lines
                .iter()
                .filter(|line| line.category == category)
                .collect(),
        }
    }

    pub fn count(&self, selected: Option<Category>) -> usize {
        match selected {
            None => self.lines.len(),
            Some(category) => self
                .lines
                .iter()
                .filter(|line| line.category == category)
                .count(),
        }
    }
}

/// Quick file-change fingerprint so live polling skips full reads when idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

fn parse_line(raw: &str) -> LiveLogLine {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return LiveLogLine {
            category: Category::Other,
            tag: "log".into(),
            summary: truncate_summary(raw),
            raw: raw.to_owned(),
        };
    };
    let (category, tag) = classify(&value);
    let summary = summarize(&value);
    LiveLogLine {
        category,
        tag,
        summary,
        raw: raw.to_owned(),
    }
}

fn classify(value: &Value) -> (Category, String) {
    if let Some(phase) = value
        .get("phase")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if phase == "platform_log" {
            let target = value
                .get("details")
                .and_then(|d| d.get("target"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("platform_log");
            return (Category::Platform, target.to_owned());
        }
        return (classify_phase(phase), phase.to_owned());
    }
    if value.get("unreadable").is_some() || value.get("preparation_warnings").is_some() {
        return (Category::Vault, "scan".into());
    }
    if value.get("error").is_some() {
        return (Category::Other, "error".into());
    }
    (Category::Other, "log".into())
}

fn classify_phase(phase: &str) -> Category {
    if phase.starts_with("network_") || phase == "feedback_delivery" || phase.starts_with("sync_") {
        Category::Network
    } else if phase.starts_with("editor_") {
        Category::Editor
    } else if phase.starts_with("window_")
        || phase.starts_with("ui_scale")
        || phase.starts_with("render_scale")
        || matches!(phase, "app_quit" | "panic")
    {
        Category::Window
    } else if matches!(
        phase,
        "process_start"
            | "requested_path_resolve"
            | "warm_cache"
            | "primary_selection"
            | "inventory_first_paint"
            | "last_document_cache"
    ) || phase.starts_with("app_run_")
        || phase.starts_with("deferred_startup")
        || phase.starts_with("startup_")
        || phase.starts_with("first_")
        || phase.starts_with("ready_")
        || phase.starts_with("vault_cache_")
    {
        Category::Startup
    } else if phase.starts_with("reconcile_")
        || phase.starts_with("search_")
        || phase.starts_with("trash_")
        || matches!(
            phase,
            "document_published" | "shared_ui_publish" | "MOVE_PREVIEW"
        )
    {
        Category::Vault
    } else {
        Category::Other
    }
}

fn summarize(value: &Value) -> String {
    if let Some(details) = value.get("details").and_then(Value::as_object) {
        let operation = details.get("operation").and_then(Value::as_str);
        let error = details.get("error").and_then(Value::as_str);
        let message = details.get("message").and_then(Value::as_str);
        if let (Some(op), Some(err)) = (operation, error) {
            return truncate_summary(&format!("{op}: {err}"));
        }
        if let Some(err) = error {
            return truncate_summary(err);
        }
        if let Some(msg) = message {
            return truncate_summary(msg);
        }
        let mut parts = Vec::new();
        for (key, val) in details {
            if val.is_null() {
                continue;
            }
            let rendered = match val {
                Value::String(s) if !s.is_empty() => s.clone(),
                Value::String(_) => continue,
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            parts.push(format!("{key}={rendered}"));
            if parts.len() >= 4 {
                break;
            }
        }
        if !parts.is_empty() {
            return truncate_summary(&parts.join(" "));
        }
    }
    if let Some(err) = value.get("error").and_then(Value::as_str) {
        return truncate_summary(err);
    }
    if let Some(unreadable) = value.get("unreadable").and_then(Value::as_array) {
        return format!("unreadable={}", unreadable.len());
    }
    String::new()
}

fn truncate_summary(text: &str) -> String {
    let single_line: String = text
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .take(240)
        .collect();
    single_line.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn snapshot_matches_attachment_tail_and_filters_by_category() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let lines = [
            r#"{"time":1,"phase":"process_start","details":{"version":"0.4.0"}}"#,
            r#"{"time":2,"phase":"network_error","details":{"operation":"sync","error":"alpha-network-marker"}}"#,
            r#"{"time":3,"phase":"editor_frame_layout","details":{"message":"beta-editor-marker"}}"#,
            r#"{"time":4,"phase":"platform_log","details":{"level":"WARN","target":"gpui::wayland","message":"gamma-platform-marker"}}"#,
            r#"{"time":5,"phase":"window_closed","details":{"windows":1}}"#,
            r#"{"time":6,"phase":"document_published","details":{"notes":42}}"#,
            r#"{"time":7,"vault":"~/Notes","unreadable":[{"path":"locked"}]}"#,
            "plain text diagnostic line",
        ];
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
        let expected_attachment = model::log_tail_with_limit(file.path(), model::MAX_LOG).unwrap();
        let snapshot = LiveLogSnapshot::load(file.path(), model::MAX_LOG).unwrap();
        assert_eq!(snapshot.attachment_text, expected_attachment);
        assert_eq!(snapshot.lines.len(), lines.len());

        assert_eq!(
            snapshot.categories(),
            vec![
                Category::Startup,
                Category::Vault,
                Category::Editor,
                Category::Window,
                Category::Network,
                Category::Platform,
                Category::Other,
            ]
        );

        let network = snapshot.filtered(Some(Category::Network));
        assert_eq!(network.len(), 1);
        assert_eq!(network[0].tag, "network_error");
        assert!(network[0].summary.contains("alpha-network-marker"));

        let editor = snapshot.filtered(Some(Category::Editor));
        assert_eq!(editor.len(), 1);
        assert_eq!(editor[0].summary, "beta-editor-marker");

        let platform = snapshot.filtered(Some(Category::Platform));
        assert_eq!(platform.len(), 1);
        assert_eq!(platform[0].tag, "gpui::wayland");
        assert_eq!(platform[0].summary, "gamma-platform-marker");

        let vault = snapshot.filtered(Some(Category::Vault));
        assert_eq!(vault.len(), 2);
        assert_eq!(vault[1].tag, "scan");
    }

    #[test]
    fn snapshot_bounds_to_last_250_lines_matching_attachment() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for i in 0..300 {
            writeln!(
                file,
                r#"{{"time":{i},"phase":"network_error","details":{{"error":"line-{i}"}}}}"#
            )
            .unwrap();
        }
        let expected = model::log_tail_with_limit(file.path(), model::MAX_LOG).unwrap();
        let snapshot = LiveLogSnapshot::load(file.path(), model::MAX_LOG).unwrap();
        assert_eq!(snapshot.attachment_text, expected);
        assert_eq!(snapshot.lines.len(), 250);
        assert_eq!(snapshot.lines.first().unwrap().summary, "line-50");
        assert_eq!(snapshot.lines.last().unwrap().summary, "line-299");
    }

    #[test]
    fn filter_categories_keeps_active_selection_even_when_empty() {
        let snapshot = LiveLogSnapshot::parse(
            r#"{"time":1,"phase":"process_start","details":{"version":"0.4.0"}}"#.into(),
        );
        assert_eq!(
            snapshot.filter_categories(Some(Category::Network)),
            vec![Category::Startup, Category::Network]
        );
        assert!(snapshot.filtered(Some(Category::Network)).is_empty());
    }
}
