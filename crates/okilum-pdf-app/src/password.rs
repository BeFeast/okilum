//! Masked GPUI password buffer with zeroizing storage and no undo or clipboard export.
//!
//! Follows the #3368 zeroizing rules (`crates/okilum-shell-viewers/src/reader_pdf/password.rs`).

use okilum_pdf::SecretString;
use std::ops::Range;
use zeroize::Zeroizing;

pub struct PasswordEntry {
    value: Zeroizing<String>,
    max_bytes: usize,
    pub selected: Range<usize>,
    pub marked: Option<Range<usize>>,
}

impl Default for PasswordEntry {
    fn default() -> Self {
        Self {
            value: Zeroizing::default(),
            max_bytes: 4096,
            selected: 0..0,
            marked: None,
        }
    }
}

impl PasswordEntry {
    pub fn clear(&mut self) {
        *self = Self {
            max_bytes: self.max_bytes,
            ..Self::default()
        };
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub fn submit(&mut self) -> SecretString {
        let secret = SecretString::from(self.value.as_str());
        self.clear();
        secret
    }

    pub fn display(&self) -> String {
        "•".repeat(self.value.chars().count())
    }

    pub fn select_all(&mut self) {
        self.selected = 0..self.value.encode_utf16().count();
    }

    pub fn backspace(&mut self) {
        if self.selected.is_empty() {
            let prefix = &self.value[..self.byte_index(self.selected.start)];
            self.selected.start -= prefix.chars().next_back().map_or(0, char::len_utf16);
        }
        self.replace(None, "");
    }

    fn byte_index(&self, offset: usize) -> usize {
        let mut units = 0;
        for (byte, ch) in self.value.char_indices() {
            if units >= offset {
                return byte;
            }
            units += ch.len_utf16();
        }
        self.value.len()
    }

    pub fn replace(&mut self, range: Option<Range<usize>>, text: &str) -> Option<Range<usize>> {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        let (start, end) = (self.byte_index(range.start), self.byte_index(range.end));
        if start > end {
            return None;
        }
        let len = self
            .value
            .len()
            .saturating_sub(end - start)
            .saturating_add(text.len());
        if len > self.max_bytes || text.contains(['\n', '\r', '\0']) {
            return None;
        }
        // Allocate once; replacing wipes the entire previous allocation.
        let mut value = Zeroizing::new(String::with_capacity(len));
        value.push_str(&self.value[..start]);
        value.push_str(text);
        value.push_str(&self.value[end..]);
        self.value = value;
        let inserted = range.start..(range.start + text.encode_utf16().count());
        self.selected = inserted.end..inserted.end;
        self.marked = None;
        Some(inserted)
    }
}

/// Unmasked page selection. Password prompts still expose only their masked
/// display and the secret returned on submission.
pub struct PageEntry {
    pub edit: PasswordEntry,
}

impl Default for PageEntry {
    fn default() -> Self {
        Self {
            edit: PasswordEntry {
                max_bytes: usize::MAX,
                ..PasswordEntry::default()
            },
        }
    }
}

impl PageEntry {
    pub fn text(&self) -> &str {
        self.edit.value.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    #[test]
    fn entry_masks_edits_and_clears_on_submit() {
        let mut entry = PasswordEntry::default();
        assert!(entry.is_empty());
        assert_eq!(entry.display(), "");

        entry.replace(None, "user123");
        assert_eq!(entry.display(), "•••••••");
        assert!(entry.replace(None, "bad\nline").is_none());

        entry.backspace();
        assert_eq!(entry.display(), "••••••");
        entry.replace(None, "3");

        let secret = entry.submit();
        assert_eq!(secret.expose_secret(), "user123");
        assert!(entry.is_empty());
        assert_eq!(entry.display(), "");
    }

    #[test]
    fn page_order_can_exceed_the_password_limit() {
        let order = (1..=1500)
            .map(|page| page.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut entry = PageEntry::default();
        entry.edit.clear();
        assert!(entry.edit.replace(None, &order).is_some());
        assert_eq!(entry.text(), order);
        assert!(PasswordEntry::default().replace(None, &order).is_none());
    }

    #[test]
    fn select_all_and_replace_replaces_entire_value() {
        let mut entry = PasswordEntry::default();
        entry.replace(None, "wrong");
        entry.select_all();
        entry.replace(None, "ok");
        assert_eq!(entry.submit().expose_secret(), "ok");
    }
}
