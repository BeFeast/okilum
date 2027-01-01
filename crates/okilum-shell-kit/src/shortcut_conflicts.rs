//! Shortcut settings rows and conflict warnings for normalized bindings.

use crate::platform_labels::Os;

#[derive(Clone, Debug)]
pub struct Row {
    pub action: String,
    pub args: Option<serde_json::Value>,
    pub label: String,
    pub context: String,
    pub keys: Vec<String>,
    pub defaults: Vec<String>,
    pub changed: bool,
}

/// Warnings describe real overlaps, including chord prefixes. Different Read
/// and Editor contexts are independent; broader/global bindings may be shadowed.
pub fn conflicts(
    row: &Row,
    key: &str,
    rows: &[Row],
    os: Os,
    mut overlaps_context: impl FnMut(&str) -> bool,
) -> (Vec<String>, Vec<String>) {
    let mut same = Vec::new();
    let mut warnings = Vec::new();
    for other in rows {
        if other.action == row.action && other.args == row.args && other.context == row.context {
            continue;
        }
        if !other.keys.iter().any(|other| {
            other == key
                || other.starts_with(&format!("{key} "))
                || key.starts_with(&format!("{other} "))
        }) {
            continue;
        }
        if other.context == row.context && other.keys.iter().any(|other| other == key) {
            same.push(other.label.clone());
            continue;
        }
        if overlaps_context(&other.context) {
            warnings.push(format!(
                "{} ({}) may be shadowed",
                other.label, other.context
            ));
        }
    }
    if os == Os::Windows && key.contains("ctrl-") && key.contains("alt-") {
        warnings.push("Ctrl+Alt can be AltGr on Windows and may interfere with typing.".into());
    }
    let reserved = [
        "alt-tab",
        "alt-f4",
        "ctrl-alt-delete",
        "ctrl-space",
        "cmd-space",
        "cmd-tab",
        "cmd-alt-escape",
    ]
    .into_iter()
    .find(|reserved| *reserved == key);
    if let Some(reserved) = reserved {
        warnings.push(format!(
            "May be reserved by your operating system: {}",
            os.shortcut(reserved)
        ));
    } else if key.contains("super-") {
        warnings.push("Your window manager may reserve this shortcut.".into());
    }
    same.sort();
    same.dedup();
    warnings.sort();
    warnings.dedup();
    (same, warnings)
}
