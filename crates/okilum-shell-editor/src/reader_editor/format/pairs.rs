//! Pure typed-autoformat pairing helpers over a persistent [`Text`] rope.
use super::fences::{self, TypedEdit};
use crate::reader_editor::rope_text;
use okilum_core::source_projection::revision::Text;
use std::ops::Range;

/// Typed autoformat switches (Settings → Editor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pairing {
    /// Code fences close independently of inline Markdown pairing (#1893).
    pub fences: bool,
    /// `(` `[` `{` `"` `'` `«` close themselves.
    pub brackets: bool,
    /// `*` `_` `` ` `` close themselves (off by default, as in Typora).
    pub markdown: bool,
}

/// Typing one of these with a selection wraps it (always on).
const WRAP: [char; 5] = ['*', '_', '~', '=', '`'];
const MARKDOWN_PAIRS: [char; 3] = ['*', '_', '`'];

/// The closing character of an auto-paired opening one.
fn closer(open: char) -> Option<char> {
    Some(match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '«' => '»',
        '"' | '\'' | '*' | '_' | '`' => open,
        _ => return None,
    })
}

fn opener(close: char) -> Option<char> {
    Some(match close {
        ')' => '(',
        ']' => '[',
        '}' => '{',
        '»' => '«',
        _ => return None,
    })
}

/// Whether a typed character can start a typed autoformat at all: the
/// hook's cheap first test, before it reads the note.
pub fn may_format(ch: char, selected: bool, pairing: Pairing) -> bool {
    if !selected && pairing.fences && matches!(ch, '`' | '~') {
        return true;
    }
    if selected {
        return WRAP.contains(&ch) || (pairing.brackets && closer(ch).is_some());
    }
    if MARKDOWN_PAIRS.contains(&ch) {
        return pairing.markdown;
    }
    pairing.brackets && (closer(ch).is_some() || opener(ch).is_some())
}

/// What typing `ch` at `selection` does instead of plain typing, without
/// flattening the rope or allocating the current line.
pub fn typed_text(
    text: &Text,
    selection: Range<usize>,
    ch: char,
    pairing: Pairing,
) -> Option<TypedEdit> {
    let b = rope_text::bom(text);
    let selection = selection.start.max(b)..selection.end.max(b);
    if pairing.fences {
        if let Some(edit) = fences::typed_text(text, selection.clone(), ch) {
            return Some(edit);
        }
    }
    if !may_format(ch, !selection.is_empty(), pairing) {
        return None;
    }
    let lstart = rope_text::line_start(text, selection.start);
    let edit = if selection.is_empty() {
        let at = selection.start;
        let next = text.rope().slice(at..).chars().next();
        typed_on_rope(text, lstart, at, next, ch)?
    } else {
        let close = if WRAP.contains(&ch) { ch } else { closer(ch)? };
        let width = ch.len_utf8();
        TypedEdit {
            insert_typed: false,
            edits: vec![
                (selection.start..selection.start, ch.to_string()),
                (selection.end..selection.end, close.to_string()),
            ],
            selection: selection.start + width..selection.end + width,
        }
    };
    // Last: this scans the note from its start to the caret, and most typed
    // quotes and brackets ("don't", a closer) have no edit to refuse (#3564).
    (!rope_text::in_code(text, lstart)).then_some(edit)
}

fn typed_on_rope(
    text: &Text,
    lstart: usize,
    at: usize,
    next: Option<char>,
    ch: char,
) -> Option<TypedEdit> {
    let width = ch.len_utf8();
    let over = TypedEdit {
        insert_typed: false,
        edits: Vec::new(),
        selection: at + width..at + width,
    };
    let pair = |close: char| TypedEdit {
        insert_typed: true,
        edits: vec![(at + width..at + width, close.to_string())],
        selection: at + width..at + width,
    };
    // A pair closes only before a space, the line end or closing punctuation.
    let free = next.is_none_or(|c| c.is_whitespace() || ")]}».,;:!?".contains(c));
    if let Some(open) = opener(ch) {
        if next != Some(ch) {
            return None;
        }
        let mut opens = 0usize;
        let mut closes = 0usize;
        for chunk in text.rope().slice(lstart..at).chunks() {
            for c in chunk.chars() {
                if c == open {
                    opens += 1;
                } else if c == ch {
                    closes += 1;
                }
            }
        }
        return (opens > closes).then_some(over);
    }
    let prev = rope_text::char_before(text, lstart, at);
    if MARKDOWN_PAIRS.contains(&ch) {
        let mark = ch as u8;
        let left = rope_text::run_before(text, at, mark);
        let right = {
            let mut n = 0usize;
            for chunk in text.rope().slice(at..).chunks() {
                let run = chunk.bytes().take_while(|&b| b == mark).count();
                n += run;
                if run < chunk.len() {
                    break;
                }
            }
            n
        };
        if right > 0 {
            let outside = rope_text::char_before(text, 0, at.saturating_sub(left))
                .is_none_or(|c| !c.is_alphanumeric());
            if left == right && outside && ch != '`' {
                return Some(pair(ch));
            }
            return (left <= right).then_some(over);
        }
        let start = text
            .rope()
            .slice(lstart..at)
            .chars()
            .all(char::is_whitespace);
        if prev.is_some_and(|c| c.is_alphanumeric() || c == ch) || (start && ch != '`') || !free {
            return None;
        }
        return Some(pair(ch));
    }
    if ch == '"' || ch == '\'' {
        if next == Some(ch) {
            let mut count = 0usize;
            let mut prev_alnum = false;
            let mut iter = text.rope().slice(lstart..at).chars().peekable();
            while let Some(c) = iter.next() {
                let next_alnum = iter
                    .peek()
                    .copied()
                    .or(next)
                    .is_some_and(char::is_alphanumeric);
                if c == ch && !(prev_alnum && next_alnum) {
                    count += 1;
                }
                prev_alnum = c.is_alphanumeric();
            }
            if count % 2 == 1 {
                return Some(over);
            }
        }
        if prev.is_some_and(|c| c.is_alphanumeric() || c == ch) || !free || next == Some(ch) {
            return None;
        }
        return Some(pair(ch));
    }
    let close = closer(ch)?;
    free.then(|| pair(close))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader_editor::format::run_before;
    use crate::reader_editor::lists;
    use okilum_core::source_projection::revision::{reset_work, take_work};

    /// Verbatim main (`1696c79c9`) `&str` reference implementation of `format::typed`.
    fn main_oracle_typed(
        text: &str,
        selection: Range<usize>,
        ch: char,
        pairing: Pairing,
    ) -> Option<TypedEdit> {
        let b = lists::bom(text);
        let selection = selection.start.max(b)..selection.end.max(b);
        if pairing.fences {
            if let Some(edit) = fences::typed(text, selection.clone(), ch) {
                return Some(edit);
            }
        }
        if !may_format(ch, !selection.is_empty(), pairing)
            || lists::in_code(text, lists::line_start(text, selection.start))
        {
            return None;
        }
        let width = ch.len_utf8();
        if !selection.is_empty() {
            let close = if WRAP.contains(&ch) { ch } else { closer(ch)? };
            return Some(TypedEdit {
                insert_typed: false,
                edits: vec![
                    (selection.start..selection.start, ch.to_string()),
                    (selection.end..selection.end, close.to_string()),
                ],
                selection: selection.start + width..selection.end + width,
            });
        }
        let at = selection.start;
        let before = &text[lists::line_start(text, at)..at];
        let prev = before.chars().next_back();
        let next = text[at..].chars().next();
        let over = TypedEdit {
            insert_typed: false,
            edits: Vec::new(),
            selection: at + width..at + width,
        };
        let pair = |close: char| TypedEdit {
            insert_typed: true,
            edits: vec![(at + width..at + width, close.to_string())],
            selection: at + width..at + width,
        };
        let free = next.is_none_or(|c| c.is_whitespace() || ")]}».,;:!?".contains(c));
        if let Some(open) = opener(ch) {
            let unclosed = before.matches(open).count() > before.matches(ch).count();
            return (next == Some(ch) && unclosed).then_some(over);
        }
        if MARKDOWN_PAIRS.contains(&ch) {
            let mark = ch as u8;
            let left = run_before(text, at, mark);
            let right = text.as_bytes()[at..]
                .iter()
                .take_while(|&&b| b == mark)
                .count();
            if right > 0 {
                let outside = text[..at - left]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric());
                if left == right && outside && ch != '`' {
                    return Some(pair(ch));
                }
                return (left <= right).then_some(over);
            }
            let start = before.trim().is_empty();
            if prev.is_some_and(|c| c.is_alphanumeric() || c == ch) || (start && ch != '`') || !free
            {
                return None;
            }
            return Some(pair(ch));
        }
        if ch == '"' || ch == '\'' {
            if next == Some(ch) {
                let mut count = 0usize;
                let mut prev_alnum = false;
                let mut iter = before.chars().peekable();
                while let Some(c) = iter.next() {
                    let next_alnum = iter
                        .peek()
                        .copied()
                        .or(next)
                        .is_some_and(char::is_alphanumeric);
                    if c == ch && !(prev_alnum && next_alnum) {
                        count += 1;
                    }
                    prev_alnum = c.is_alphanumeric();
                }
                if count % 2 == 1 {
                    return Some(over);
                }
            }
            if prev.is_some_and(|c| c.is_alphanumeric() || c == ch) || !free || next == Some(ch) {
                return None;
            }
            return Some(pair(ch));
        }
        let close = closer(ch)?;
        free.then(|| pair(close))
    }

    /// #3564: a typed character that pairs nothing must not look for fences
    /// from the start of the note; one that pairs still must.
    #[test]
    fn issue3564_only_a_character_with_an_edit_scans_the_note() {
        let pairing = Pairing {
            brackets: true,
            markdown: true,
            fences: true,
        };
        let prose = "plain prose line\n".repeat(8 * 1024);
        let scan = |tail: &str, ch: char| {
            let text = Text::from(format!("{prose}{tail}"));
            let at = text.len();
            reset_work();
            let edit = typed_text(&text, at..at, ch, pairing);
            (edit.is_some(), take_work().scanned_bytes)
        };
        for (tail, ch) in [("don", '\''), ("say \"hi", '"'), ("f(x", ')'), ("a", '*')] {
            let (edited, scanned) = scan(tail, ch);
            assert!(!edited, "{tail}{ch}");
            assert!(scanned < 256, "{tail}{ch} scanned {scanned} bytes");
        }
        let (edited, scanned) = scan("call", '(');
        assert!(edited);
        assert!(scanned >= prose.len(), "control: {scanned}");
    }

    #[test]
    fn typed_text_matches_main_oracle_at_crlf_boundaries_and_ten_mib_single_line() {
        let pairing = Pairing {
            brackets: true,
            markdown: true,
            fences: true,
        };
        for sample in [
            "x\r\ny",
            "\"hello\"\r\n'world'\r\n",
            "(a)\r\n*b*\r\n`c`\r\n",
            "\u{feff}x\r\ny",
        ] {
            let rope = Text::from("").replace(0..0, sample);
            for (at, _) in sample
                .char_indices()
                .chain(std::iter::once((sample.len(), '\0')))
            {
                for ch in ['(', ')', '"', '\'', '*', '_', '`', '[', ']'] {
                    assert_eq!(
                        typed_text(&rope, at..at, ch, pairing),
                        main_oracle_typed(sample, at..at, ch, pairing),
                        "mismatch at byte {at} for {ch:?} in {sample:?}"
                    );
                }
            }
        }
        // Round-2 positive control: at byte 2 of "x\r\ny", main sees CR before caret and pairs `"`.
        let crlf_rope = Text::from("").replace(0..0, "x\r\ny");
        assert!(
            typed_text(&crlf_rope, 2..2, '"', pairing).is_some(),
            "caret between CR and LF must pair quote like main"
        );

        // 10 MiB single-line note: typing '(' at EOF neither flattens nor scans the line.
        let ten_mib = "a".repeat(10 * 1024 * 1024);
        let rope = Text::from("").replace(0..0, &ten_mib);
        let eof = rope.len();
        reset_work();
        let edit = typed_text(&rope, eof..eof, '(', pairing).expect("pair at EOF");
        assert_eq!(edit.edits, vec![(eof + 1..eof + 1, ")".to_owned())]);
        let work = take_work();
        assert_eq!(work.flattened_bytes, 0);
        assert!(
            work.scanned_bytes < 1024,
            "expected O(1) scan on 10 MiB single line, scanned {} bytes",
            work.scanned_bytes
        );
    }
}
