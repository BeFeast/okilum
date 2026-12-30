//! Edit mode's spelling marks (#3919, slice #3929): the mistakes found in a
//! note that is being typed in, kept current across edits without a new
//! request, and the paragraphs that still need checking.
//!
//! Pure: the editor hands in the text before and after an edit; nothing here
//! knows about the UI or the network.
use super::languagetool::{Checked, Match};
use std::ops::Range;

/// One edit between two versions of a note: `old` bytes of the old text were
/// replaced by `new_len` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub old: Range<usize>,
    pub new_len: usize,
}

impl Edit {
    /// The edited bytes in the new text.
    pub fn new_range(&self) -> Range<usize> {
        self.old.start..self.old.start + self.new_len
    }

    /// Where a byte offset of the old text is in the new one (an offset
    /// inside the edit moves to its end).
    fn map(&self, offset: usize) -> usize {
        if offset <= self.old.start {
            offset
        } else if offset >= self.old.end {
            offset - self.old.len() + self.new_len
        } else {
            self.old.start + self.new_len
        }
    }
}

/// The single edit that turns `old` into `new` (common prefix and suffix on
/// character boundaries); `None` when they are equal.
pub fn edit_between(old: &str, new: &str) -> Option<Edit> {
    if old == new {
        return None;
    }
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let room = a.len().min(b.len()) - prefix;
    let mut suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    while !old.is_char_boundary(a.len() - suffix) || !new.is_char_boundary(b.len() - suffix) {
        suffix -= 1;
    }
    Some(Edit {
        old: prefix..a.len() - suffix,
        new_len: b.len() - suffix - prefix,
    })
}

/// Widen `range` to whole paragraphs: back to the start of its first line
/// after a blank line, forward to the blank line after it (or the note's
/// ends). A paragraph is what LanguageTool needs for sentence context.
/// Line breaks at the edges of `range` do not pull in the paragraph they
/// end: Return then typing starts a new paragraph, checked alone.
pub fn paragraphs(source: &str, range: Range<usize>) -> Range<usize> {
    let mut end = range.end.min(source.len());
    let mut start = range.start.min(end);
    let newline = |b: u8| b == b'\n' || b == b'\r';
    while start < end && newline(source.as_bytes()[start]) {
        start += 1;
    }
    while end > start && newline(source.as_bytes()[end - 1]) {
        end -= 1;
    }
    let start = source[..start].rfind("\n\n").map_or(0, |at| at + 2);
    let end = source[end..]
        .find("\n\n")
        .map_or(source.len(), |at| end + at + 1);
    start..end
}

/// The marks of one note in Edit mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// Sorted by start, disjoint as LanguageTool reports them.
    matches: Vec<Match>,
    /// Bytes edited since they were last checked.
    dirty: Option<Range<usize>>,
}

impl Marks {
    /// A note nobody has checked: all of it is dirty.
    pub fn unchecked(len: usize) -> Self {
        Self {
            matches: Vec::new(),
            dirty: Some(0..len),
        }
    }

    pub fn matches(&self) -> &[Match] {
        &self.matches
    }

    pub fn dirty(&self) -> Option<Range<usize>> {
        self.dirty.clone()
    }

    /// Follow an edit: a mark the edit touches (even only at its ends, which
    /// changes the word) is dropped, later ones move, and the edited bytes
    /// become dirty. Returns whether any mark was dropped.
    pub fn edit(&mut self, edit: &Edit) -> bool {
        let before = self.matches.len();
        self.matches.retain_mut(|found| {
            if found.range.end < edit.old.start {
                true
            } else if found.range.start > edit.old.end {
                found.range = edit.map(found.range.start)..edit.map(found.range.end);
                true
            } else {
                false
            }
        });
        let edited = edit.new_range();
        self.dirty = Some(match self.dirty.take() {
            Some(dirty) => {
                let dirty = edit.map(dirty.start)..edit.map(dirty.end);
                dirty.start.min(edited.start)..dirty.end.max(edited.end)
            }
            None => edited,
        });
        self.matches.len() != before
    }

    /// Take a check of `checked` bytes: the marks there are replaced by what
    /// was found, and dirty bytes inside it are clean again.
    pub fn checked(&mut self, checked: Range<usize>, found: Checked) {
        let range = match found.unchecked_from {
            Some(stop) => checked.start..stop.clamp(checked.start, checked.end),
            None => checked,
        };
        self.matches
            .retain(|m| m.range.end <= range.start || m.range.start >= range.end);
        self.matches.extend(
            found
                .matches
                .into_iter()
                .filter(|m| m.range.start >= range.start && m.range.end <= range.end),
        );
        self.matches.sort_by_key(|m| m.range.start);
        if let Some(dirty) = self.dirty.take() {
            let left = dirty.start..dirty.end.min(range.start);
            let right = dirty.start.max(range.end)..dirty.end;
            self.dirty = match (left.is_empty(), right.is_empty()) {
                (true, true) => None,
                (false, true) => Some(left),
                (true, false) => Some(right),
                // A check in the middle of a larger dirty stretch: keep it
                // all; the next check covers it.
                (false, false) => Some(dirty),
            };
        }
    }

    /// Forget the mark at exactly `range` (its word is being replaced).
    pub fn remove(&mut self, range: &Range<usize>) -> bool {
        let before = self.matches.len();
        self.matches.retain(|m| m.range != *range);
        self.matches.len() != before
    }

    /// Forget the marks `ignored` covers in `text`, the text the marks are
    /// for (#3947). Returns whether any was dropped.
    pub fn ignore(&mut self, ignored: &super::languagetool::Ignored, text: &str) -> bool {
        let before = self.matches.len();
        self.matches.retain(|m| !ignored.covers(m, text));
        self.matches.len() != before
    }

    /// The mark under the caret: the caret inside it or at either end.
    pub fn at(&self, offset: usize) -> Option<&Match> {
        self.matches
            .iter()
            .find(|m| m.range.start <= offset && offset <= m.range.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spellcheck::languagetool::Ignored;

    fn found(range: Range<usize>) -> Match {
        Match {
            range,
            message: "Possible spelling mistake found.".into(),
            short_message: String::new(),
            replacements: vec!["fix".into()],
            rule_id: "MORFOLOGIK_RULE_EN_US".into(),
            issue_type: "misspelling".into(),
            category: "Possible Typo".into(),
        }
    }

    fn checked(ranges: &[Range<usize>]) -> Checked {
        Checked {
            matches: ranges.iter().cloned().map(found).collect(),
            ..Checked::default()
        }
    }

    #[test]
    fn edits_are_the_changed_middle_on_character_boundaries() {
        assert_eq!(edit_between("same", "same"), None);
        let edit = edit_between("a speling b", "a spelling b").unwrap();
        assert_eq!(edit.old, 6..6);
        assert_eq!(edit.new_len, 1);
        // Typing a letter that repeats the one before it is still one byte.
        let edit = edit_between("aa", "aaa").unwrap();
        assert_eq!(edit.new_range().len(), 1);
        // ä → ö share their first UTF-8 byte; the edit is the whole letter.
        let edit = edit_between("bär", "bör").unwrap();
        assert_eq!(edit.old, 1..3);
        assert_eq!(edit.new_len, 2);
        let edit = edit_between("💡x", "x").unwrap();
        assert_eq!(edit.old, 0..4);
        assert_eq!(edit.new_len, 0);
    }

    #[test]
    fn paragraphs_end_at_blank_lines() {
        let source = "One.\n\nTwo a\nTwo b.\n\nThree.";
        let two = source.find("Two b").unwrap();
        let range = paragraphs(source, two..two + 1);
        assert_eq!(&source[range], "Two a\nTwo b.\n");
        assert_eq!(paragraphs(source, 0..0), 0..5);
        let three = source.find("Three").unwrap();
        assert_eq!(paragraphs(source, three..source.len()), three..source.len());
        assert_eq!(paragraphs(source, 0..source.len()), 0..source.len());
        // Return at the end of a paragraph, then a new one typed.
        let old = "Clean.\n";
        let new = "Clean.\n\nA speling slip";
        let edit = edit_between(old, new).unwrap();
        assert_eq!(&new[paragraphs(new, edit.new_range())], "A speling slip");
    }

    #[test]
    fn an_edit_drops_touched_marks_and_moves_later_ones() {
        // "a speling and teh end"
        let mut marks = Marks::default();
        marks.checked(0..21, checked(&[2..9, 14..17]));
        assert_eq!(marks.dirty(), None);
        // Insert "l" inside "speling": that mark goes, "teh" moves by one.
        let dropped = marks.edit(&Edit {
            old: 6..6,
            new_len: 1,
        });
        assert!(dropped);
        assert_eq!(marks.matches().len(), 1);
        assert_eq!(marks.matches()[0].range, 15..18);
        assert_eq!(marks.dirty(), Some(6..7));
        // Typing right after a word changes it too.
        assert!(marks.edit(&Edit {
            old: 18..18,
            new_len: 1
        }));
        assert!(marks.matches().is_empty());
        assert_eq!(marks.dirty(), Some(6..19));
    }

    #[test]
    fn an_edit_before_moves_the_dirty_range() {
        let mut marks = Marks::default();
        marks.edit(&Edit {
            old: 10..10,
            new_len: 2,
        });
        marks.edit(&Edit {
            old: 0..3,
            new_len: 0,
        });
        assert_eq!(marks.dirty(), Some(0..9));
    }

    #[test]
    fn a_check_replaces_marks_only_in_its_range() {
        let mut marks = Marks::unchecked(30);
        marks.checked(0..30, checked(&[1..3, 20..24]));
        marks.edit(&Edit {
            old: 10..11,
            new_len: 1,
        });
        // The paragraph 8..15 was checked again and found one mistake; the
        // mark at 20 stays, a match a server reports outside the range is
        // ignored.
        marks.checked(8..15, checked(&[9..12, 25..27]));
        let ranges: Vec<_> = marks.matches().iter().map(|m| m.range.clone()).collect();
        assert_eq!(ranges, [1..3, 9..12, 20..24]);
        assert_eq!(marks.dirty(), None);
        assert_eq!(marks.at(12).map(|m| m.range.clone()), Some(9..12));
        assert_eq!(marks.at(9).map(|m| m.range.clone()), Some(9..12));
        assert!(marks.at(15).is_none());
        assert!(marks.remove(&(9..12)));
        assert!(!marks.remove(&(9..12)));
        assert!(marks.at(10).is_none());
    }

    #[test]
    fn a_partial_check_leaves_the_rest_dirty() {
        let mut marks = Marks::unchecked(100);
        let partial = Checked {
            unchecked_from: Some(60),
            ..checked(&[70..72, 80..82])
        };
        marks.checked(0..100, partial);
        assert!(marks.matches().is_empty());
        assert_eq!(marks.dirty(), Some(60..100));
    }

    #[test]
    fn ignoring_a_rule_on_a_word_drops_every_occurrence_only() {
        let text = "a teh b teh c tehx";
        let mut marks = Marks::default();
        marks.checked(0..text.len(), checked(&[2..5, 8..11, 14..18]));
        let mut ignored = Ignored::default();
        assert!(!marks.ignore(&ignored, text));
        assert!(ignored.insert("OTHER_RULE", "teh"));
        assert!(!marks.ignore(&ignored, text));
        assert!(ignored.insert("MORFOLOGIK_RULE_EN_US", "teh"));
        assert!(!ignored.insert("MORFOLOGIK_RULE_EN_US", "teh"));
        assert!(marks.ignore(&ignored, text));
        let starts: Vec<_> = marks.matches().iter().map(|m| m.range.start).collect();
        assert_eq!(starts, [14]);
        let mut found = checked(&[2..5, 14..18]);
        assert!(ignored.retain(&mut found, text));
        assert_eq!(found.matches.len(), 1);
        assert_eq!(found.matches[0].text(), "Possible spelling mistake found.");
    }
}
