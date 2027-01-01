//! Shortcut sheet model and display formatting for normalized keystrokes.

use crate::platform_labels::Os;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Navigation,
    Notes,
    Format,
    Search,
    View,
    /// Keys bound only in the start screen's `ReaderEntry` context (#3208).
    StartScreen,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Navigation => "Navigation",
            Group::Notes => "Notes",
            Group::Format => "Format",
            Group::Search => "Search",
            Group::View => "View",
            Group::StartScreen => "Start screen",
        }
    }
}

/// One action in the shortcut sheet catalog, including menu-only actions.
pub struct Entry {
    pub action: &'static str,
    pub label: &'static str,
    pub group: Group,
    pub default_binding: bool,
}

pub fn action_label(entries: &[Entry], action: &str) -> String {
    entries
        .iter()
        .find(|entry| entry.action == action)
        .map(|entry| entry.label)
        .unwrap_or_else(|| action.rsplit("::").next().unwrap_or(action))
        .to_owned()
}

/// Build the sheet from the live bindings, preserving catalog order within a group.
pub fn rows(
    entries: impl IntoIterator<Item = Entry>,
    mut keys_for: impl FnMut(&str) -> Vec<String>,
) -> Vec<Row> {
    let mut rows: Vec<_> = entries
        .into_iter()
        .filter_map(|entry| {
            let keys = keys_for(entry.action);
            (!keys.is_empty()).then_some(Row {
                group: entry.group,
                label: entry.label,
                keys,
            })
        })
        .collect();
    rows.sort_by_key(|row| row.group);
    rows
}

/// Format the normalized strokes of one binding in their original order.
pub fn format_chord(os: Os, strokes: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    strokes
        .into_iter()
        .map(|stroke| os.shortcut(stroke.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Keep distinct display strings in precedence order. On macOS, hide a Ctrl
/// alias when the corresponding Command binding is also present.
pub fn display_chords(os: Os, chords: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut keys = Vec::new();
    for chord in chords {
        if !keys.contains(&chord) {
            keys.push(chord);
        }
    }
    if os == Os::Mac {
        let all = keys.clone();
        keys.retain(|key| mac_native(key).is_none_or(|cmd| !all.contains(&cmd)));
    }
    keys
}

/// The ⌘ form of a macOS ⌃ shortcut without ⌘: "⌃⇧." → "⇧⌘.".
fn mac_native(key: &str) -> Option<String> {
    const GLYPHS: [char; 4] = ['⌃', '⌥', '⇧', '⌘'];
    let modifiers: String = key.chars().take_while(|c| GLYPHS.contains(c)).collect();
    if !modifiers.contains('⌃') || modifiers.contains('⌘') {
        return None;
    }
    let rest = &key[modifiers.len()..];
    Some(format!("{}⌘{rest}", modifiers.replace('⌃', "")))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub group: Group,
    pub label: &'static str,
    pub keys: Vec<String>,
}

/// Case-insensitive match on the label, the group or the key text, so both
/// "trash" and "⌘N" (or "ctrl+n") find a row.
pub fn matches(row: &Row, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || row.label.to_lowercase().contains(&query)
        || row.group.title().to_lowercase().contains(&query)
        || row
            .keys
            .iter()
            .any(|key| key.to_lowercase().contains(&query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_native_requires_control_without_command() {
        assert_eq!(mac_native("⌃⇧."), Some("⇧⌘.".into()));
        assert_eq!(mac_native("⌥⌘\\\\"), None);
        assert_eq!(mac_native("J"), None);
    }

    #[test]
    fn filter_matches_label_group_and_key() {
        let row = Row {
            group: Group::Notes,
            label: "Move to Trash",
            keys: vec!["Ctrl+Backspace".into()],
        };
        assert!(matches(&row, ""));
        assert!(matches(&row, "  trash "));
        assert!(matches(&row, "NOTES"));
        assert!(matches(&row, "ctrl+back"));
        assert!(!matches(&row, "search"));
    }
}
