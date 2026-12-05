//! Shared loading and validation for read-only dashboard projections.
use std::path::Path;

use chrono::NaiveDate;
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    Missing,
    Invalid(String),
    Unsupported(u64),
    Ready(T),
}

pub(crate) fn load<T>(root: &Path, name: &str, parse: fn(&[u8]) -> Outcome<T>) -> Outcome<T> {
    match crate::now_feed::read_output(root, name) {
        Ok(None) => Outcome::Missing,
        Ok(Some(bytes)) => parse(&bytes),
        Err(error) => Outcome::Invalid(error),
    }
}

pub(crate) fn parse_v1<T>(
    bytes: &[u8],
    decode: impl FnOnce(Value) -> Result<T, String>,
) -> Outcome<T> {
    let value: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(error) => return Outcome::Invalid(error.to_string()),
    };
    match value.get("version").and_then(Value::as_u64) {
        Some(1) => {}
        Some(version) => return Outcome::Unsupported(version),
        None => return Outcome::Invalid("missing or invalid version".into()),
    }
    match decode(value) {
        Ok(feed) => Outcome::Ready(feed),
        Err(error) => Outcome::Invalid(error),
    }
}

pub(crate) fn changed(changes: &crate::Changes, feed_path: &str) -> bool {
    changes.rescan
        || changes
            .changed
            .iter()
            .chain(&changes.removed)
            .any(|path| path == feed_path)
        || changes
            .directories
            .iter()
            .any(|path| matches!(path.as_str(), "@views" | "@views/out") || path == feed_path)
}

pub(crate) fn validate_note(path: &str) -> Result<(), &'static str> {
    if crate::frontmatter_edit::validate_relative_path(path).is_err()
        || path.chars().any(char::is_control)
        || crate::vault::service_path(Path::new(path))
        || !Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        return Err("invalid vault-relative Markdown path");
    }
    Ok(())
}

pub(crate) fn parse_date(date: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .filter(|parsed| parsed.format("%Y-%m-%d").to_string() == date)
}
