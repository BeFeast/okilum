//! Type-ahead prefix jump for the folder tree and Now feed (#4540).
use crate::reader_tree::Row;
use gpui::Keystroke;
use okilum_core::vault::{EntryKind, LinkKey as _};
use std::time::{Duration, Instant};

/// Consecutive characters typed within this window build a multi-character prefix.
pub const PREFIX_TIMEOUT: Duration = Duration::from_millis(1000);

/// Extract the printable alphanumeric text produced by `keystroke` when no
/// command modifier (Ctrl, Cmd/Super, Alt, Fn) is held. Uses `key_char`
/// (the character produced by the active keyboard layout) so Cyrillic, Hebrew,
/// and other non-Latin layouts work, falling back to single-character `key`
/// when `key_char` is absent.
pub fn printable_key_text(keystroke: &Keystroke) -> Option<&str> {
    let mods = keystroke.modifiers;
    if mods.control || mods.alt || mods.platform || mods.function {
        return None;
    }
    let text = keystroke
        .key_char
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (keystroke.key.chars().count() == 1).then_some(keystroke.key.as_str()))?;
    if text.chars().all(|c| !c.is_control() && !c.is_whitespace())
        && text.chars().any(char::is_alphanumeric)
    {
        Some(text)
    } else {
        None
    }
}

/// Normalize a tree row label or typed character for case- and
/// composition-insensitive comparison (lowercase + NFC).
pub fn normalize(text: &str) -> String {
    text.link_key()
}

/// Stateful type-ahead prefix buffer with a one-second timeout.
#[derive(Clone, Debug, Default)]
pub struct Typeahead {
    prefix: String,
    last_at: Option<Instant>,
}

impl Typeahead {
    pub fn reset(&mut self) {
        self.prefix.clear();
        self.last_at = None;
    }

    /// Record a newly typed character at `now`.
    ///
    /// Returns `(normalized_prefix, advance_past_current)`:
    /// - Starting a fresh prefix or repeating the same single character returns
    ///   `advance = true` so the search moves to the next match after the
    ///   current row (wrapping around).
    /// - Extending a prefix with a different character within [`PREFIX_TIMEOUT`]
    ///   returns `advance = false` so the current row stays selected if it
    ///   already matches the longer prefix.
    pub fn push(&mut self, text: &str, now: Instant) -> Option<(&str, bool)> {
        let norm = normalize(text);
        if norm.is_empty() {
            return None;
        }
        let active = self
            .last_at
            .is_some_and(|at| now.saturating_duration_since(at) <= PREFIX_TIMEOUT)
            && !self.prefix.is_empty();
        self.last_at = Some(now);
        if !active {
            self.prefix = norm;
            return Some((&self.prefix, true));
        }
        if self.prefix.chars().count() == 1 && self.prefix == norm {
            return Some((&self.prefix, true));
        }
        self.prefix.push_str(&norm);
        Some((&self.prefix, false))
    }
}

/// Find the next visible tree row matching `prefix`, checking folders first and
/// falling back to notes and files if no visible folder matches.
pub fn find_tree_match(
    rows: &[Row],
    current: Option<usize>,
    prefix: &str,
    advance: bool,
) -> Option<usize> {
    if rows.is_empty() || prefix.is_empty() {
        return None;
    }
    let start = match current {
        Some(ix) if advance => (ix + 1) % rows.len(),
        Some(ix) => ix % rows.len(),
        None => 0,
    };
    let scan = |wanted_dir: bool| -> Option<usize> {
        (0..rows.len()).find_map(|offset| {
            let ix = (start + offset) % rows.len();
            let row = &rows[ix];
            let is_dir = row.kind == EntryKind::Directory;
            (is_dir == wanted_dir && normalize(&row.label).starts_with(prefix)).then_some(ix)
        })
    };
    scan(true).or_else(|| scan(false))
}

/// Find the next visible item in a flat label list (such as the Now feed)
/// matching `prefix`, wrapping around at the end.
pub fn find_label_match(
    labels: &[&str],
    current: Option<usize>,
    prefix: &str,
    advance: bool,
) -> Option<usize> {
    if labels.is_empty() || prefix.is_empty() {
        return None;
    }
    let start = match current {
        Some(ix) if advance => (ix + 1) % labels.len(),
        Some(ix) => ix % labels.len(),
        None => 0,
    };
    (0..labels.len()).find_map(|offset| {
        let ix = (start + offset) % labels.len();
        normalize(labels[ix]).starts_with(prefix).then_some(ix)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn row(label: &str, kind: EntryKind) -> Row {
        Row {
            path: label.to_owned(),
            label: label.to_owned(),
            kind,
            depth: 0,
            expanded: false,
            archived: false,
            hidden: false,
            index: false,
            agent_rules: None,
            agent_shim: false,
            nested_boundary: None,
        }
    }

    fn keystroke(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        }
    }

    #[test]
    fn prefers_folders_wraps_around_and_falls_back_to_files() {
        let rows = vec![
            row("Alpha", EntryKind::Directory),
            row("Beta", EntryKind::Directory),
            row("Bravo", EntryKind::Directory),
            row("Birch.md", EntryKind::Markdown),
            row("Quarry.md", EntryKind::Markdown),
            row("photo.png", EntryKind::Attachment),
        ];

        // From Alpha (0), 'b' picks Beta (1), then Bravo (2), then wraps to Beta (1),
        // never landing on Birch.md while matching folders exist.
        let mut ta = Typeahead::default();
        let t0 = Instant::now();
        let (p, adv) = ta.push("b", t0).unwrap();
        let ix = find_tree_match(&rows, Some(0), p, adv);
        assert_eq!(ix, Some(1));

        let (p, adv) = ta.push("b", t0 + Duration::from_millis(200)).unwrap();
        let ix = find_tree_match(&rows, ix, p, adv);
        assert_eq!(ix, Some(2));

        let (p, adv) = ta.push("b", t0 + Duration::from_millis(400)).unwrap();
        let ix = find_tree_match(&rows, ix, p, adv);
        assert_eq!(ix, Some(1));

        // No folder starts with 'q' or 'p': falls back to notes and attachments.
        let t1 = t0 + Duration::from_secs(2);
        let (p, adv) = ta.push("q", t1).unwrap();
        assert_eq!(find_tree_match(&rows, ix, p, adv), Some(4));

        let t2 = t1 + Duration::from_secs(2);
        let (p, adv) = ta.push("p", t2).unwrap();
        assert_eq!(find_tree_match(&rows, Some(4), p, adv), Some(5));

        // No match: returns None.
        let t3 = t2 + Duration::from_secs(2);
        let (p, adv) = ta.push("z", t3).unwrap();
        assert_eq!(find_tree_match(&rows, Some(5), p, adv), None);
    }

    #[test]
    fn fast_typing_builds_prefix_and_timeout_resets() {
        let rows = vec![
            row("Alpha", EntryKind::Directory),
            row("Maple", EntryKind::Directory),
            row("Meadow", EntryKind::Directory),
            row("Mercury", EntryKind::Directory),
        ];
        let mut ta = Typeahead::default();
        let t0 = Instant::now();

        // 'm' -> Maple (1)
        let (p, adv) = ta.push("m", t0).unwrap();
        let ix = find_tree_match(&rows, Some(0), p, adv);
        assert_eq!(ix, Some(1));

        // 'e' within 1s -> prefix "me", moves to Meadow (2)
        let (p, adv) = ta.push("e", t0 + Duration::from_millis(300)).unwrap();
        let ix = find_tree_match(&rows, ix, p, adv);
        assert_eq!(ix, Some(2));

        // 'a' within 1s -> prefix "mea", stays on Meadow (2)
        let (p, adv) = ta.push("a", t0 + Duration::from_millis(600)).unwrap();
        let ix = find_tree_match(&rows, ix, p, adv);
        assert_eq!(ix, Some(2));

        // After >1s, 'm' starts a fresh single-letter jump -> Mercury (3)
        let (p, adv) = ta.push("m", t0 + Duration::from_millis(1800)).unwrap();
        let ix = find_tree_match(&rows, ix, p, adv);
        assert_eq!(ix, Some(3));
    }

    #[test]
    fn case_cyrillic_hebrew_digits_and_nfd_nfc_compare_equal() {
        let rows = vec![
            row("01 Inbox", EntryKind::Directory),
            row("Заметки", EntryKind::Directory),
            row("Зима", EntryKind::Directory),
            row("שלום", EntryKind::Directory),
            row("Cafe\u{0301}", EntryKind::Directory), // decomposed NFD
            row("Йошкар", EntryKind::Directory),       // composed NFC
        ];
        let t0 = Instant::now();
        let mut ta = Typeahead::default();

        // Digits
        let (p, adv) = ta.push("0", t0).unwrap();
        assert_eq!(find_tree_match(&rows, None, p, adv), Some(0));

        // Cyrillic case-insensitive + repeated cycling
        let t1 = t0 + Duration::from_secs(2);
        let (p, adv) = ta.push("з", t1).unwrap();
        assert_eq!(find_tree_match(&rows, Some(0), p, adv), Some(1));
        let (p, adv) = ta.push("З", t1 + Duration::from_millis(100)).unwrap();
        assert_eq!(find_tree_match(&rows, Some(1), p, adv), Some(2));

        // Hebrew
        let t2 = t1 + Duration::from_secs(2);
        let (p, adv) = ta.push("ש", t2).unwrap();
        assert_eq!(find_tree_match(&rows, Some(2), p, adv), Some(3));

        // Composed input matches decomposed folder name (Café vs Cafe\u{0301})
        let t3 = t2 + Duration::from_secs(2);
        let (p, adv) = ta.push("café", t3).unwrap();
        assert_eq!(find_tree_match(&rows, Some(3), p, adv), Some(4));

        // Decomposed input matches composed Cyrillic folder name (И\u{0306} vs Й)
        let t4 = t3 + Duration::from_secs(2);
        let (p, adv) = ta.push("и\u{0306}", t4).unwrap();
        assert_eq!(find_tree_match(&rows, Some(4), p, adv), Some(5));
    }

    #[test]
    fn printable_key_text_uses_layout_char_and_rejects_modifiers_and_non_alnum() {
        // Russian layout: physical key 'p', produced char 'з'
        let ru = keystroke("p", Some("з"), Modifiers::none());
        assert_eq!(printable_key_text(&ru), Some("з"));

        // Hebrew layout: physical key 'a', produced char 'ש'
        let he = keystroke("a", Some("ש"), Modifiers::none());
        assert_eq!(printable_key_text(&he), Some("ש"));

        // Shifted uppercase letter is allowed
        let upper = keystroke("a", Some("A"), Modifiers::shift());
        assert_eq!(printable_key_text(&upper), Some("A"));

        // Digit is allowed
        let digit = keystroke("7", Some("7"), Modifiers::none());
        assert_eq!(printable_key_text(&digit), Some("7"));

        // Ctrl, Alt, Cmd/Platform, Fn are rejected
        assert_eq!(
            printable_key_text(&keystroke("a", Some("a"), Modifiers::control())),
            None
        );
        assert_eq!(
            printable_key_text(&keystroke("a", Some("a"), Modifiers::alt())),
            None
        );
        assert_eq!(
            printable_key_text(&keystroke("a", Some("a"), Modifiers::command())),
            None
        );
        assert_eq!(
            printable_key_text(&keystroke(
                "a",
                Some("a"),
                Modifiers {
                    function: true,
                    ..Modifiers::none()
                }
            )),
            None
        );

        // Space, Enter, Escape, F2, arrows, punctuation are rejected
        assert_eq!(
            printable_key_text(&keystroke("space", Some(" "), Modifiers::none())),
            None
        );
        assert_eq!(
            printable_key_text(&keystroke("enter", None, Modifiers::none())),
            None
        );
        assert_eq!(
            printable_key_text(&keystroke("f2", None, Modifiers::none())),
            None
        );
        assert_eq!(
            printable_key_text(&keystroke("-", Some("-"), Modifiers::none())),
            None
        );
    }

    #[test]
    fn find_label_match_cycles_and_wraps() {
        let labels = ["Needs decision", "Alpha task", "Available", "Waiting"];
        assert_eq!(find_label_match(&labels, Some(0), "a", true), Some(1));
        assert_eq!(find_label_match(&labels, Some(1), "a", true), Some(2));
        assert_eq!(find_label_match(&labels, Some(2), "a", true), Some(1));
        assert_eq!(find_label_match(&labels, Some(1), "av", false), Some(2));
        assert_eq!(find_label_match(&labels, Some(1), "z", true), None);
    }
}
