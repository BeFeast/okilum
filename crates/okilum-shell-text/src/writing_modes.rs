//! Pure focus-mode block scanning over a `Rope` (#1643, epic #3241).
//!
//! Focus dims every block but the caret's and the list items it is nested in.
//! The scan never reads more than [`SCAN`] lines around the caret, so a 1 MiB
//! note costs what a short one does.
use gpui_component::input::RopeExt as _;
use gpui_component::Rope;
use std::ops::Range;

/// The most lines read above or below the caret to find its block, its code
/// fence and its parent items. A block longer than this is cut there.
pub const SCAN: usize = 1_000;
/// How much of the surface covers a dimmed line: the text shows at 40 %.
pub const WASH: f32 = 0.6;
/// The longest line prefix read to classify a line.
const HEAD: usize = 256;

/// What a line starts with, read from at most [`HEAD`] characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Blank,
    /// An opening or closing code fence: its character and run length.
    Fence(char, usize),
    Heading,
    /// A list item, with the column of its marker.
    Item(usize),
    /// Any other text, with its indentation in columns.
    Text(usize),
}

fn kind(text: &Rope, row: usize) -> Kind {
    // Classification runs for up to SCAN lines on each caret move. Keep the
    // bounded UTF-8 prefix on the stack rather than allocating once per line.
    let mut bytes = [0; HEAD * 4];
    let mut len = 0;
    let mut chars = 0;
    for ch in text.slice_line(row).chars().take(HEAD) {
        len += ch.encode_utf8(&mut bytes[len..]).len();
        chars += 1;
    }
    let head = std::str::from_utf8(&bytes[..len]).expect("encoded UTF-8 prefix");
    let body = head.trim_start_matches([' ', '\t']);
    let indent = head[..head.len() - body.len()].chars().fold(0, |col, ch| {
        if ch == '\t' {
            col + 4 - col % 4
        } else {
            col + 1
        }
    });
    let body = body.trim_end_matches(['\r', '\n']);
    if body.trim().is_empty() {
        // A line longer than the prefix with only spaces in it is still text.
        return if chars < HEAD {
            Kind::Blank
        } else {
            Kind::Text(indent)
        };
    }
    let run = |ch: char| body.chars().take_while(|&c| c == ch).count();
    if indent < 4 {
        if let Some(ch) = ['`', '~'].into_iter().find(|&ch| run(ch) >= 3) {
            return Kind::Fence(ch, run(ch));
        }
        let hashes = run('#');
        if (1..=6).contains(&hashes)
            && body[hashes..]
                .chars()
                .next()
                .is_none_or(|c| c == ' ' || c == '\t')
        {
            return Kind::Heading;
        }
    }
    let spaced = |rest: &str| rest.chars().next().is_none_or(|c| c == ' ' || c == '\t');
    let bullet = body.strip_prefix(['-', '*', '+']).is_some_and(spaced);
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    let ordered =
        (1..=9).contains(&digits) && body[digits..].strip_prefix(['.', ')']).is_some_and(spaced);
    if bullet || ordered {
        Kind::Item(indent)
    } else {
        Kind::Text(indent)
    }
}

/// The code fence the line `row` is in, as the rows from its opening to its
/// closing fence. Fences are counted from at most [`SCAN`] lines above: when
/// the note is longer than that, the count starts outside any fence.
fn fence_around(text: &Rope, row: usize, rows: usize) -> Option<Range<usize>> {
    let mut open: Option<(usize, char, usize)> = None;
    for at in row.saturating_sub(SCAN)..row {
        match (kind(text, at), open) {
            (Kind::Fence(ch, len), Some((_, open_ch, open_len)))
                if ch == open_ch && len >= open_len =>
            {
                open = None
            }
            (Kind::Fence(ch, len), None) => open = Some((at, ch, len)),
            _ => {}
        }
    }
    let (start, ch, len) = match (open, kind(text, row)) {
        (Some((start, ch, len)), _) => (start, ch, len),
        (None, Kind::Fence(ch, len)) => (row, ch, len),
        (None, _) => return None,
    };
    let last = rows.min(row.max(start) + SCAN);
    let end = (row.max(start + 1)..last)
        .find(|&at| matches!(kind(text, at), Kind::Fence(c, l) if c == ch && l >= len))
        .map_or(last, |at| at + 1);
    Some(start..end)
}

/// The buffer lines focus mode keeps bright with the caret at `cursor`: the
/// caret's block (a paragraph, a heading, a code fence, or a list item with
/// its continuation lines) and the line of every item it is nested in.
pub fn focus_lines(text: &Rope, cursor: usize) -> Vec<Range<usize>> {
    let rows = text.lines_len().max(1);
    let row = text
        .offset_to_point(cursor.min(text.len()))
        .row
        .min(rows - 1);
    if let Some(fence) = fence_around(text, row, rows) {
        return vec![fence];
    }
    let here = kind(text, row);
    if matches!(here, Kind::Blank | Kind::Heading) {
        let line = row..row + 1;
        return vec![line];
    }
    // A paragraph line belongs to the item above it when nothing but
    // paragraph lines lie between them.
    let mut start = row;
    if !matches!(here, Kind::Item(_)) {
        for at in (row.saturating_sub(SCAN)..row).rev() {
            match kind(text, at) {
                Kind::Text(_) => start = at,
                Kind::Item(_) => {
                    start = at;
                    break;
                }
                _ => break,
            }
        }
    }
    let item = match kind(text, start) {
        Kind::Item(column) => Some(column),
        _ => None,
    };
    let mut end = row + 1;
    while end < rows.min(row + SCAN) && matches!(kind(text, end), Kind::Text(_)) {
        end += 1;
    }
    let block = start..end;
    let mut lines = vec![block];
    // The items it is nested in: the nearest item above with a smaller
    // column, then the one above that, up to the list's margin. A paragraph
    // at the margin ends the list.
    let Some(mut column) = item else {
        return lines;
    };
    for at in (start.saturating_sub(SCAN)..start).rev() {
        if column == 0 {
            break;
        }
        match kind(text, at) {
            Kind::Item(parent) if parent < column => {
                lines.push(at..at + 1);
                column = parent;
            }
            Kind::Text(0) | Kind::Heading | Kind::Fence(..) => break,
            _ => {}
        }
    }
    lines.reverse();
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn lines(text: &str, at: &str) -> Vec<Range<usize>> {
        let cursor = text.find(at).expect("marker in text");
        focus_lines(&Rope::from(text), cursor)
    }

    #[test]
    fn a_paragraph_is_its_lines_between_blank_lines() {
        let text = "Intro line\n\nfirst line\nsecond CARET\nthird\n\nOutro\n";
        assert_eq!(lines(text, "CARET"), vec![2..5]);
        assert_eq!(lines(text, "Outro"), vec![6..7]);
    }

    #[test]
    fn a_heading_is_its_own_block() {
        let text = "# Title\nBody under it\n";
        assert_eq!(lines(text, "Title"), vec![0..1]);
        assert_eq!(lines(text, "Body"), vec![1..2]);
    }

    #[test]
    fn a_code_fence_is_one_block_with_blank_lines_inside() {
        let text = "Before\n\n```rust\nfn a() {}\n\nfn CARET() {}\n```\n\nAfter\n";
        assert_eq!(lines(text, "CARET"), vec![2..7]);
        // On the opening fence itself.
        assert_eq!(lines(text, "```rust"), vec![2..7]);
        // After the closing fence the count is even again.
        assert_eq!(lines(text, "After"), vec![8..9]);
    }

    #[test]
    fn a_list_item_keeps_its_parents_but_not_its_siblings() {
        let text = "- one\n- two\n  - two.a\n  - two.b\n    - CARET\n      more of it\n  - two.c\n- three\n";
        assert_eq!(lines(text, "CARET"), vec![1..2, 3..4, 4..6]);
        // Its continuation line belongs to it too.
        assert_eq!(lines(text, "more of it"), vec![1..2, 3..4, 4..6]);
        // A top-level item has no parents.
        assert_eq!(lines(text, "three"), vec![7..8]);
    }

    #[test]
    fn a_paragraph_at_the_margin_ends_the_list_above() {
        let text = "- item\n\nParagraph\n\n  - CARET\n";
        assert_eq!(lines(text, "CARET"), vec![4..5]);
    }

    #[test]
    fn a_blank_line_keeps_only_itself_and_the_end_of_the_note_is_safe() {
        let text = "Para\n\n\nNext";
        assert_eq!(focus_lines(&Rope::from(text), 5), vec![1..2]);
        assert_eq!(focus_lines(&Rope::from(text), text.len()), vec![3..4]);
        assert_eq!(focus_lines(&Rope::from(""), 0), vec![0..1]);
    }

    /// The lines read do not depend on the note's length: a caret in the
    /// middle of a 1 MiB note of one long paragraph is cut at SCAN lines.
    #[test]
    fn the_block_is_found_within_a_bounded_window_in_a_1_mib_note() {
        let line = "word ".repeat(15) + "\n";
        let text = line.repeat((1 << 20) / line.len() + 1);
        assert!(text.len() >= 1 << 20);
        let rope = Rope::from(text.as_str());
        let middle = text.len() / 2;
        let row = rope.offset_to_point(middle).row;
        let found = focus_lines(&rope, middle);
        assert_eq!(found.len(), 1);
        assert!(found[0].contains(&row), "{found:?} row {row}");
        assert!(found[0].len() <= 2 * SCAN + 1, "{found:?}");
    }
}
