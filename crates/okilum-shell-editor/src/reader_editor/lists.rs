//! Lists that continue themselves (#1635), as pure text transformations. In
//! a Markdown note Enter on a list item starts the next one (`-`, `*`, `+`,
//! `1.`, `1)`, `>`; a task starts unchecked), Enter on an empty item outdents
//! it and then leaves the list, Shift+Enter breaks the line without a marker,
//! and Tab / Shift+Tab move the item with its children from anywhere in the
//! line or a whole multi-line selection. Ordered lists renumber below the
//! edit.
//!
//! Every command returns one minimal edit set; the app crate applies it as
//! one Undo step (patch 0087) and decides when a command may run (input
//! method composition, completions, editability). Nothing here changes a
//! code fence or front matter. Backspace right after a continuation takes
//! back only the marker ([`revert`]): the line stays, as a soft break would
//! have left it.
use std::ops::Range;

/// Replace `range` of the text with the string.
pub type Edit = (Range<usize>, String);

/// What a list command does: minimal edits of the current source, sorted,
/// and the selection after them.
#[derive(Debug, PartialEq, Eq)]
pub struct ListEdit {
    pub edits: Vec<Edit>,
    pub selection: Range<usize>,
    /// For a continuation, what Backspace right after it does.
    pub revert: Option<Revert>,
}

/// The marker a continuation inserted, in the text after it: Backspace with
/// the caret still right after it puts `soft` there instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revert {
    pub prefix: Range<usize>,
    pub soft: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Marker {
    Bullet(u8),
    Ordered { number: u64, delim: u8 },
}

/// One line of the source, split into its Markdown prefix. Offsets are
/// absolute; `end` is before the newline (and a CR before it).
#[derive(Clone, Debug)]
pub struct Line {
    pub start: usize,
    pub end: usize,
    /// After the `>` markers of block quotes and the space after each.
    pub quote_end: usize,
    /// After the indentation inside the quote.
    pub indent_end: usize,
    /// The marker characters: a bullet, or digits and their delimiter.
    marker: Option<(Marker, Range<usize>)>,
    task: bool,
    /// Where the text starts: after the marker, its spaces and a task box.
    pub content: usize,
    /// Where an item's own content column is: after the marker and its
    /// spaces, before a task box.
    marker_end: usize,
}

impl Line {
    /// A list item: it has a bullet or a number.
    pub fn item(&self) -> bool {
        self.marker.is_some()
    }

    fn depth(&self, text: &str) -> usize {
        text[self.start..self.quote_end].matches('>').count()
    }

    fn indent<'a>(&self, text: &'a str) -> &'a str {
        &text[self.quote_end..self.indent_end]
    }

    pub fn width(&self, text: &str) -> usize {
        columns(self.indent(text))
    }

    pub fn blank(&self, text: &str) -> bool {
        text[self.quote_end..self.end].trim().is_empty()
    }

    fn ordered(&self) -> Option<(u64, u8, Range<usize>)> {
        match self.marker {
            Some((Marker::Ordered { number, delim }, ref range)) => {
                Some((number, delim, range.start..range.end - 1))
            }
            _ => None,
        }
    }
}

/// Indentation width in columns, tabs to the next multiple of four.
fn columns(indent: &str) -> usize {
    indent.chars().fold(0, |col, ch| match ch {
        '\t' => col + 4 - col % 4,
        _ => col + 1,
    })
}

/// Lines scanned up or down from the edit before giving up: bounds the cost
/// of an Enter in a very long note.
pub const SCAN_LINES: usize = 10_000;

/// Bytes of the UTF-8 byte order mark the note starts with, if any: the
/// first line starts after it.
pub fn bom(text: &str) -> usize {
    if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    }
}

pub fn line_start(text: &str, offset: usize) -> usize {
    text[..offset]
        .rfind('\n')
        .map_or(bom(text).min(offset), |at| at + 1)
}

pub fn line_end(text: &str, start: usize) -> usize {
    let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    if end > start && text.as_bytes()[end - 1] == b'\r' {
        end - 1
    } else {
        end
    }
}

pub fn line_at(text: &str, offset: usize) -> Line {
    let start = line_start(text, offset);
    parse(text, start, line_end(text, start))
}

fn previous_line(text: &str, line: &Line) -> Option<Line> {
    (line.start > bom(text)).then(|| line_at(text, line.start - 1))
}

fn next_line(text: &str, line: &Line) -> Option<Line> {
    let newline = text[line.end..].find('\n')? + line.end;
    let start = newline + 1;
    Some(parse(text, start, line_end(text, start)))
}

/// A `---`, `***` or `___` rule is not a list item.
fn thematic_break(rest: &[u8]) -> bool {
    let Some(&first) = rest.first() else {
        return false;
    };
    matches!(first, b'-' | b'*' | b'_')
        && rest.iter().filter(|&&b| b == first).count() >= 3
        && rest.iter().all(|&b| b == first || b == b' ' || b == b'\t')
}

fn parse(text: &str, start: usize, end: usize) -> Line {
    let bytes = &text.as_bytes()[start..end];
    let mut quote = 0;
    loop {
        let mut at = quote;
        while at < bytes.len() && at - quote < 3 && bytes[at] == b' ' {
            at += 1;
        }
        if bytes.get(at) != Some(&b'>') {
            break;
        }
        at += 1;
        if bytes.get(at) == Some(&b' ') {
            at += 1;
        }
        quote = at;
    }
    let indent = quote
        + bytes[quote..]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
    let mut line = Line {
        start,
        end,
        quote_end: start + quote,
        indent_end: start + indent,
        marker: None,
        task: false,
        content: start + indent,
        marker_end: start + indent,
    };
    let rest = &bytes[indent..];
    if thematic_break(rest) {
        return line;
    }
    let (marker, len) = match rest.first() {
        Some(&bullet @ (b'-' | b'*' | b'+')) => (Marker::Bullet(bullet), 1),
        Some(b'0'..=b'9') => {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            match rest.get(digits) {
                Some(&delim @ (b'.' | b')')) if digits <= 9 => {
                    let number = text[start + indent..start + indent + digits]
                        .parse()
                        .unwrap_or(1);
                    (Marker::Ordered { number, delim }, digits + 1)
                }
                _ => return line,
            }
        }
        _ => return line,
    };
    let gap = rest[len..]
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    if gap == 0 {
        return line;
    }
    let mut content = len + gap;
    let after = &rest[content..];
    let task = after.len() >= 3
        && after[0] == b'['
        && matches!(after[1], b' ' | b'x' | b'X')
        && after[2] == b']'
        && matches!(after.get(3), None | Some(b' ' | b'\t'));
    let marker_end = start + indent + content;
    if task {
        content += 3 + after[3..]
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .count();
    }
    line.marker = Some((marker, start + indent..start + indent + len));
    line.task = task;
    line.content = start + indent + content;
    line.marker_end = marker_end;
    line
}

/// The document's newline: the first one decides, as the editor does.
fn newline(text: &str) -> &'static str {
    match text.find('\n') {
        Some(at) if at > 0 && text.as_bytes()[at - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// True when the line at `start` is inside a code fence or the front matter:
/// no list there.
pub fn in_code(text: &str, start: usize) -> bool {
    let mut from = bom(text);
    let body = &text[from..];
    // Front matter: a `---` first line up to a closing `---` or `...`.
    if body.starts_with("---") && line_end(text, from) - from == 3 {
        let mut at = line_end(text, from);
        for _ in 0..SCAN_LINES {
            let Some(newline) = text[at..].find('\n') else {
                break;
            };
            let next = at + newline + 1;
            at = line_end(text, next);
            let raw = text[next..at].trim_end();
            if raw == "---" || raw == "..." {
                if start < at {
                    return true;
                }
                from = at;
                break;
            }
        }
    }
    let mut fence: Option<(char, usize)> = None;
    for raw in text[from.min(start)..start].split('\n') {
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let body = raw
            .trim_start_matches(' ')
            .trim_end_matches(['\r', ' ', '\t']);
        let run = |ch: char| body.chars().take_while(|&c| c == ch).count();
        if let Some((ch, len)) = fence {
            if indent < 4 && run(ch) >= len && body.chars().all(|c| c == ch) {
                fence = None;
            }
        } else if indent < 4 {
            if let Some(ch) = ['`', '~'].into_iter().find(|&ch| run(ch) >= 3) {
                fence = Some((ch, run(ch)));
            }
        }
    }
    fence.is_some()
}

/// The nearest item above `line` in the same quote whose indentation is at
/// most `max` columns. Blank lines, deeper items and indented text are
/// passed over; a paragraph at the quote's own margin ends the list.
fn item_above(text: &str, line: &Line, max: usize) -> Option<Line> {
    let depth = line.depth(text);
    let mut current = line.clone();
    for _ in 0..SCAN_LINES {
        current = previous_line(text, &current)?;
        if current.depth(text) != depth {
            return None;
        }
        if current.blank(text) {
            continue;
        }
        let width = current.width(text);
        if current.marker.is_some() {
            if width <= max {
                return Some(current);
            }
        } else if width == 0 {
            return None;
        }
    }
    None
}

/// The item's children and continuation lines: what moves with it.
fn subtree(text: &str, item: &Line) -> Vec<Line> {
    let depth = item.depth(text);
    let width = item.width(text);
    let mut lines = Vec::new();
    let mut current = item.clone();
    for _ in 0..SCAN_LINES {
        let Some(next) = next_line(text, &current) else {
            break;
        };
        current = next;
        if current.depth(text) != depth {
            break;
        }
        if current.blank(text) || current.width(text) > width {
            lines.push(current.clone());
        } else {
            break;
        }
    }
    while lines.last().is_some_and(|line| line.blank(text)) {
        lines.pop();
    }
    lines
}

/// The ordered items of the list `item` is in: same quote, same indentation
/// and delimiter, above and below it, the item itself included. Deeper lines
/// are passed over; a shallower line or another kind of item ends the list.
fn siblings(text: &str, item: &Line) -> Vec<Line> {
    let Some((_, delim, _)) = item.ordered() else {
        return Vec::new();
    };
    let depth = item.depth(text);
    let width = item.width(text);
    let same = |line: &Line| match line.ordered() {
        Some((_, d, _)) => d == delim,
        None => false,
    };
    let mut items = Vec::new();
    let mut current = item.clone();
    for _ in 0..SCAN_LINES {
        let Some(line) = previous_line(text, &current) else {
            break;
        };
        current = line;
        if current.depth(text) != depth {
            break;
        }
        if current.blank(text) || current.width(text) > width {
            continue;
        }
        if current.width(text) < width || !same(&current) {
            break;
        }
        items.push(current.clone());
    }
    items.reverse();
    items.push(item.clone());
    let mut current = item.clone();
    for _ in 0..SCAN_LINES {
        let Some(line) = next_line(text, &current) else {
            break;
        };
        current = line;
        if current.depth(text) != depth {
            break;
        }
        if current.blank(text) || current.width(text) > width {
            continue;
        }
        if current.width(text) < width || !same(&current) {
            break;
        }
        items.push(current.clone());
    }
    items
}

/// The number every item of `item`'s list carries when the list is written
/// `1.` `1.` `1.` (any one number, at least two items): such a list is not
/// renumbered. `skip` (a line start) is the item an edit just placed, left out.
fn lazy_number(text: &str, item: &Line, skip: Option<usize>) -> Option<u64> {
    let numbers: Vec<u64> = siblings(text, item)
        .iter()
        .filter(|line| Some(line.start) != skip)
        .filter_map(|line| line.ordered().map(|(number, _, _)| number))
        .collect();
    numbers
        .first()
        .copied()
        .filter(|&first| numbers.len() >= 2 && numbers.iter().all(|&n| n == first))
}

/// Edits that number the ordered siblings after the item at `anchor` (a line
/// start) on from it; `first` renumbers the item itself. In a list numbered
/// `1.` throughout (`skip`, the item just placed, aside) every item gets that
/// number instead.
fn renumber(text: &str, anchor: usize, first: Option<u64>, skip: Option<usize>) -> Vec<Edit> {
    let item = line_at(text, anchor);
    let Some((number, delim, digits)) = item.ordered() else {
        return Vec::new();
    };
    let lazy = first
        .is_none()
        .then(|| lazy_number(text, &item, skip))
        .flatten();
    let step = if lazy.is_some() { 0 } else { 1 };
    let mut edits = Vec::new();
    let mut next = number;
    if let Some(first) = first.or(lazy) {
        if first != number {
            edits.push((digits, first.to_string()));
        }
        next = first;
    }
    let depth = item.depth(text);
    let width = item.width(text);
    let mut current = item;
    for _ in 0..SCAN_LINES {
        let Some(line) = next_line(text, &current) else {
            break;
        };
        current = line;
        if current.depth(text) != depth {
            break;
        }
        if current.blank(text) {
            continue;
        }
        let at = current.width(text);
        if at > width {
            continue;
        }
        if at < width {
            break;
        }
        match current.ordered() {
            Some((number, d, digits)) if d == delim => {
                next += step;
                if number != next {
                    edits.push((digits, next.to_string()));
                }
            }
            _ => break,
        }
    }
    edits
}

pub fn apply(text: &str, edits: &[Edit]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut at = 0;
    for (range, new) in edits {
        out.push_str(&text[at..range.start]);
        out.push_str(new);
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// Where `offset` lands after sorted `edits`. `right`: an insertion at the
/// offset goes before it.
pub fn map_offset(edits: &[Edit], offset: usize, right: bool) -> usize {
    let mut delta = 0isize;
    for (range, new) in edits {
        let grow = new.len() as isize - range.len() as isize;
        if range.is_empty() {
            if offset > range.start || (offset == range.start && right) {
                delta += grow;
                continue;
            }
            break;
        }
        if offset <= range.start {
            break;
        }
        if offset >= range.end {
            delta += grow;
            continue;
        }
        let start = range.start as isize + delta;
        return (start + if right { new.len() as isize } else { 0 }) as usize;
    }
    (offset as isize + delta) as usize
}

/// The edit without the bytes its old and new text share at either end.
fn minimal(text: &str, (range, new): Edit) -> Option<Edit> {
    let old = &text[range.clone()];
    if old == new {
        return None;
    }
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    Some((
        range.start + prefix..range.end - suffix,
        new[prefix..new.len() - suffix].to_string(),
    ))
}

/// Where a command renumbers: the line start of an ordered item in the text
/// after its primary edits, the number it gets (`None`: it keeps its own),
/// and the line start of the item the command placed, which does not decide
/// whether the list is numbered `1.` throughout.
type Anchor = (usize, Option<u64>, Option<usize>);

/// Combine a command's `primary` edits (of `text`) with the renumbering of
/// the ordered lists at `anchors` (line starts in the text after `primary`)
/// into one minimal edit set. `selection` is in the text after `primary`.
fn finish(
    text: &str,
    mut primary: Vec<Edit>,
    anchors: &[Anchor],
    selection: Range<usize>,
    revert: Option<Revert>,
) -> Option<ListEdit> {
    primary.sort_by_key(|(range, _)| (range.start, range.end));
    let after = apply(text, &primary);
    let mut numbers: Vec<Edit> = anchors
        .iter()
        .flat_map(|&(anchor, first, skip)| renumber(&after, anchor, first, skip))
        .collect();
    numbers.sort_by_key(|(range, _)| (range.start, range.end));
    numbers.dedup_by(|a, b| a.0 == b.0);
    let map = |offset: usize, right: bool| map_offset(&numbers, offset, right);
    let selection = if selection.is_empty() {
        let at = map(selection.start, true);
        at..at
    } else {
        map(selection.start, false)..map(selection.end, true)
    };
    let revert = revert.map(|revert| Revert {
        prefix: map(revert.prefix.start, false)..map(revert.prefix.end, true),
        soft: revert.soft,
    });
    // The primary edits' ranges in `after`.
    let mut delta = 0isize;
    let placed: Vec<Range<usize>> = primary
        .iter()
        .map(|(range, new)| {
            let start = (range.start as isize + delta) as usize;
            delta += new.len() as isize - range.len() as isize;
            start..start + new.len()
        })
        .collect();
    let mut folds: Vec<Vec<Edit>> = vec![Vec::new(); primary.len()];
    let mut edits = Vec::new();
    for (range, new) in numbers {
        if let Some(ix) = placed
            .iter()
            .position(|p| range.start < p.end && range.end > p.start)
        {
            let p = &placed[ix];
            if range.start < p.start || range.end > p.end {
                return None;
            }
            folds[ix].push((range.start - p.start..range.end - p.start, new));
            continue;
        }
        let shift: isize = primary
            .iter()
            .zip(&placed)
            .filter(|(_, p)| p.end <= range.start)
            .map(|((old, new), _)| new.len() as isize - old.len() as isize)
            .sum();
        let start = (range.start as isize - shift) as usize;
        edits.push((start..start + range.len(), new));
    }
    for ((_, new), fold) in primary.iter_mut().zip(folds) {
        for (range, digits) in fold.into_iter().rev() {
            new.replace_range(range, &digits);
        }
    }
    edits.extend(primary);
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    if edits.windows(2).any(|pair| pair[0].0.end > pair[1].0.start) {
        return None;
    }
    let edits: Vec<Edit> = edits
        .into_iter()
        .filter_map(|edit| minimal(text, edit))
        .collect();
    (!edits.is_empty()).then_some(ListEdit {
        edits,
        selection,
        revert,
    })
}

fn marker_text(marker: Marker) -> String {
    match marker {
        Marker::Bullet(bullet) => (bullet as char).to_string(),
        Marker::Ordered { number, delim } => format!("{number}{}", delim as char),
    }
}

/// What a soft break leaves at the start of the new line: the quote, and
/// spaces up to where the item's text starts.
fn soft_prefix(text: &str, line: &Line) -> String {
    let mut prefix = text[line.start..line.indent_end].to_string();
    if line.marker.is_some() {
        prefix.push_str(&" ".repeat(text[line.indent_end..line.content].chars().count()));
    }
    prefix
}

/// Enter (or Shift+Enter) with `selection` in a Markdown note.
pub fn enter(text: &str, selection: Range<usize>, shift: bool) -> Option<ListEdit> {
    enter_inner(text, selection, shift, true, newline(text))
}

fn enter_inner(
    text: &str,
    selection: Range<usize>,
    shift: bool,
    check_code: bool,
    nl: &'static str,
) -> Option<ListEdit> {
    if selection.end > text.len()
        || !text.is_char_boundary(selection.start)
        || !text.is_char_boundary(selection.end)
        || text[selection.clone()].contains('\n')
    {
        return None;
    }
    let line = line_at(text, selection.start);
    if line.marker.is_none() && line.quote_end == line.start {
        return None;
    }
    if selection.start < line.content.min(line.end) || (check_code && in_code(text, line.start)) {
        return None;
    }
    if shift {
        let insert = format!("{nl}{}", soft_prefix(text, &line));
        let caret = selection.start + insert.len();
        return finish(text, vec![(selection, insert)], &[], caret..caret, None);
    }
    let empty =
        selection.is_empty() && text[line.content.min(line.end)..line.end].trim().is_empty();
    if empty {
        return empty_item(text, &line);
    }
    let mut lazy = false;
    let next = match line.marker {
        Some((Marker::Ordered { number, delim }, _)) => {
            // `1.` on every item: keep it, renumber nothing.
            lazy = lazy_number(text, &line, None) == Some(number);
            let number = if lazy { number } else { number + 1 };
            Some(Marker::Ordered { number, delim })
        }
        Some((marker, _)) => Some(marker),
        None => None,
    };
    let mut prefix = text[line.start..line.indent_end].to_string();
    if let (Some(next), Some((_, range))) = (next, &line.marker) {
        prefix.push_str(&marker_text(next));
        prefix.push_str(&text[range.end..line.marker_end]);
        if line.task {
            prefix.push_str("[ ] ");
        }
    }
    let insert = format!("{nl}{prefix}");
    let new_line = selection.start + nl.len();
    let caret = new_line + prefix.len();
    let anchors = if line.ordered().is_some() && !lazy {
        vec![(new_line, None, Some(new_line))]
    } else {
        Vec::new()
    };
    let revert = Revert {
        prefix: new_line..caret,
        soft: soft_prefix(text, &line),
    };
    finish(
        text,
        vec![(selection, insert)],
        &anchors,
        caret..caret,
        Some(revert),
    )
}

/// Enter on an item with no text: a nested item moves out to its parent's
/// level, a top-level item leaves the list, an empty quote line leaves one
/// quote.
fn empty_item(text: &str, line: &Line) -> Option<ListEdit> {
    let Some((marker, _)) = line.marker else {
        let last = text[line.start..line.quote_end].rfind('>')? + line.start;
        let caret = last;
        return finish(
            text,
            vec![(last..line.end, String::new())],
            &[],
            caret..caret,
            None,
        );
    };
    let width = line.width(text);
    if width == 0 {
        let sibling = item_above(text, line, 0).filter(|above| above.width(text) == 0);
        let anchors: Vec<Anchor> = sibling
            .filter(|above| above.ordered().is_some())
            .map(|above| (above.start, None, None))
            .into_iter()
            .collect();
        let caret = line.quote_end;
        return finish(
            text,
            vec![(line.quote_end..line.end, String::new())],
            &anchors,
            caret..caret,
            None,
        );
    }
    let parent = item_above(text, line, width - 1);
    let (indent, marker) = match &parent {
        Some(parent) => (
            parent.indent(text).to_string(),
            match parent.marker {
                Some((Marker::Ordered { number, delim }, _)) => Marker::Ordered {
                    number: lazy_number(text, parent, None).unwrap_or(number + 1),
                    delim,
                },
                Some((marker, _)) => marker,
                None => marker,
            },
        ),
        None => (String::new(), marker),
    };
    let replacement = format!(
        "{indent}{} {}",
        marker_text(marker),
        if line.task { "[ ] " } else { "" }
    );
    let caret = line.quote_end + replacement.len();
    let anchors: Vec<Anchor> = parent
        .filter(|parent| parent.ordered().is_some())
        .map(|parent| (parent.start, None, Some(line.start)))
        .into_iter()
        .collect();
    finish(
        text,
        vec![(line.quote_end..line.end, replacement)],
        &anchors,
        caret..caret,
        None,
    )
}

/// Backspace right after a continuation: the marker it inserted becomes the
/// soft-break indentation, and the numbers below go back.
pub fn revert(text: &str, revert: &Revert) -> Option<ListEdit> {
    let Revert { prefix, soft } = revert;
    if prefix.end > text.len() || !text.is_char_boundary(prefix.start) {
        return None;
    }
    let caret = prefix.start + soft.len();
    let line = line_at(text, prefix.start);
    let anchors: Vec<Anchor> = previous_line(text, &line)
        .filter(|above| above.ordered().is_some())
        .map(|above| (above.start, None, None))
        .into_iter()
        .collect();
    finish(
        text,
        vec![(prefix.clone(), soft.clone())],
        &anchors,
        caret..caret,
        None,
    )
}

/// How many bytes at the start of `indent` cover `cols` columns: all of it
/// when it is narrower, and a whole tab when one crosses the limit.
fn indent_bytes(indent: &str, cols: usize) -> usize {
    let mut col = 0;
    let mut bytes = 0;
    for ch in indent.chars() {
        if col >= cols {
            break;
        }
        col = match ch {
            '\t' => col + 4 - col % 4,
            _ => col + 1,
        };
        bytes += ch.len_utf8();
    }
    bytes
}

/// Tab (`outdent`: Shift+Tab) with `selection` in a Markdown note: the item
/// on the caret line with its children, or every line of a multi-line
/// selection, one level in or out.
pub fn indent(text: &str, selection: Range<usize>, outdent: bool) -> Option<ListEdit> {
    indent_inner(text, selection, outdent, true)
}

fn indent_inner(
    text: &str,
    selection: Range<usize>,
    outdent: bool,
    check_code: bool,
) -> Option<ListEdit> {
    if selection.end > text.len()
        || selection.start > selection.end
        || !text.is_char_boundary(selection.start)
        || !text.is_char_boundary(selection.end)
    {
        return None;
    }
    let first = line_at(text, selection.start);
    let mut last_offset = selection.end;
    // A selection that ends right after a newline leaves that line alone.
    // Only a newline counts: a selection of just the byte order mark also
    // ends at a line start, and one byte back would be inside the mark.
    if selection.end > selection.start && text[..selection.end].ends_with('\n') {
        last_offset -= 1;
    }
    let last = line_at(text, last_offset.max(first.start));
    if check_code && in_code(text, first.start) {
        return None;
    }
    let mut block = vec![first.clone()];
    let mut current = first.clone();
    while current.start < last.start {
        current = next_line(text, &current)?;
        block.push(current.clone());
    }
    let multi = block.len() > 1;
    if !multi && first.marker.is_none() {
        return None;
    }
    if let Some(item) = block.last().filter(|line| line.marker.is_some()).cloned() {
        block.extend(subtree(text, &item));
    }
    let lead = block.iter().find(|line| line.marker.is_some()).cloned();
    let tabs = block
        .iter()
        .any(|line| !line.blank(text) && line.indent(text).starts_with('\t'));
    let unit = if tabs { 4 } else { 2 };
    let mut old_sibling = None;
    let (add, remove) = match &lead {
        Some(lead) => {
            let width = lead.width(text);
            old_sibling = item_above(text, lead, width).filter(|above| above.width(text) == width);
            if outdent {
                let parent = if width > 0 {
                    item_above(text, lead, width - 1)
                } else {
                    None
                };
                let target = parent.map_or(0, |parent| parent.width(text));
                (0, width - target)
            } else {
                let step = old_sibling.as_ref().map_or(unit, |sibling| {
                    columns(&text[sibling.indent_end..sibling.marker_end])
                });
                (step, 0)
            }
        }
        None if outdent => (0, unit),
        None => (unit, 0),
    };
    let insert = if tabs {
        "\t".to_string()
    } else {
        " ".repeat(add)
    };
    let mut primary = Vec::new();
    for line in &block {
        if line.blank(text) {
            continue;
        }
        if outdent {
            let bytes = indent_bytes(line.indent(text), remove);
            if bytes > 0 {
                primary.push((line.quote_end..line.quote_end + bytes, String::new()));
            }
        } else {
            primary.push((line.quote_end..line.quote_end, insert.clone()));
        }
    }
    if primary.is_empty() {
        return None;
    }
    let selection = if selection.is_empty() {
        let at = map_offset(&primary, selection.start, true);
        at..at
    } else {
        map_offset(&primary, selection.start, false)..map_offset(&primary, selection.end, true)
    };
    let mut anchors = Vec::new();
    if let Some(lead) = &lead {
        let after = apply(text, &primary);
        let moved = line_at(&after, map_offset(&primary, lead.start, false));
        let width = moved.width(&after);
        let sibling =
            item_above(&after, &moved, width).filter(|above| above.width(&after) == width);
        match sibling {
            Some(sibling) if sibling.ordered().is_some() => {
                anchors.push((sibling.start, None, Some(moved.start)))
            }
            None if !outdent && moved.ordered().is_some() => {
                anchors.push((moved.start, Some(1), None))
            }
            _ => {}
        }
        // The level it left: the items after it close up.
        if let Some(old) = old_sibling.filter(|old| old.ordered().is_some()) {
            anchors.push((old.start, None, None));
        }
    }
    finish(text, primary, &anchors, selection, None)
}

fn shift_list_edit(mut edit: ListEdit, base: usize) -> ListEdit {
    if base == 0 {
        return edit;
    }
    for (range, _) in &mut edit.edits {
        range.start += base;
        range.end += base;
    }
    edit.selection.start += base;
    edit.selection.end += base;
    if let Some(rev) = &mut edit.revert {
        rev.prefix.start += base;
        rev.prefix.end += base;
    }
    edit
}

fn is_list_barrier(
    text: &okilum_core::source_projection::revision::Text,
    row: usize,
    forbid_bom_lead: bool,
) -> bool {
    let start = text.line_start(row);
    let end = crate::reader_editor::rope_text::line_end(text, start);
    if end <= start {
        return false;
    }
    let Some(b) = text.byte(start) else {
        return false;
    };
    if forbid_bom_lead && b == 0xEF {
        return false;
    }
    if b >= 0x80
        && text
            .rope()
            .slice(start..end)
            .chars()
            .all(char::is_whitespace)
    {
        return false;
    }
    !matches!(b, b' ' | b'\t' | b'>' | b'-' | b'*' | b'+' | b'0'..=b'9')
}

/// Bounded local byte window around `first_row..=last_row` covering every list
/// or blockquote line any scan (`item_above`, `subtree`, `siblings`, `renumber`)
/// can visit, without flattening a multi-megabyte rope.
fn local_window(
    text: &okilum_core::source_projection::revision::Text,
    first_row: usize,
    last_row: usize,
) -> Range<usize> {
    let limit_up = first_row.saturating_sub(SCAN_LINES + 2);
    let mut top_row = first_row;
    while top_row > limit_up {
        top_row -= 1;
        if is_list_barrier(text, top_row, true) {
            break;
        }
    }
    while top_row > 0 && text.byte(text.line_start(top_row)) == Some(0xEF) {
        top_row -= 1;
    }
    let total_rows = text.line_at(text.len()) + 1;
    let limit_down = (last_row + SCAN_LINES + 2).min(total_rows.saturating_sub(1));
    let mut bot_row = last_row.min(total_rows.saturating_sub(1));
    while bot_row < limit_down {
        bot_row += 1;
        if is_list_barrier(text, bot_row, false) {
            break;
        }
    }
    let win_start = text.line_start(top_row);
    let win_end = text.line_bounds(text.line_start(bot_row)).end;
    win_start..win_end
}

/// Zero-flatten [`enter`] over a persistent [`okilum_core::source_projection::revision::Text`] rope.
pub fn enter_text(
    text: &okilum_core::source_projection::revision::Text,
    selection: Range<usize>,
    shift: bool,
) -> Option<ListEdit> {
    use crate::reader_editor::rope_text;
    if selection.start > selection.end
        || selection.end > text.len()
        || !text.is_char_boundary(selection.start)
        || !text.is_char_boundary(selection.end)
        || rope_text::range_contains_byte(text, selection.clone(), b'\n')
    {
        return None;
    }
    let cur_start = rope_text::line_start(text, selection.start);
    let cur_end = rope_text::line_end(text, cur_start);
    let cur_line = text.slice(cur_start..cur_end);
    let line = parse(&cur_line, 0, cur_line.len());
    if line.marker.is_none() && line.quote_end == 0 {
        return None;
    }
    if selection.start < cur_start + line.content.min(line.end)
        || rope_text::in_code(text, cur_start)
    {
        return None;
    }
    let row = text.line_at(cur_start);
    let win = local_window(text, row, row);
    let slice = text.slice(win.clone());
    let local_sel = (selection.start - win.start)..(selection.end - win.start);
    let edit = enter_inner(&slice, local_sel, shift, false, rope_text::newline(text))?;
    Some(shift_list_edit(edit, win.start))
}

/// Zero-flatten [`indent`] over a persistent [`okilum_core::source_projection::revision::Text`] rope.
pub fn indent_text(
    text: &okilum_core::source_projection::revision::Text,
    selection: Range<usize>,
    outdent: bool,
) -> Option<ListEdit> {
    use crate::reader_editor::rope_text;
    if selection.start > selection.end
        || selection.end > text.len()
        || !text.is_char_boundary(selection.start)
        || !text.is_char_boundary(selection.end)
    {
        return None;
    }
    let first_start = rope_text::line_start(text, selection.start);
    let mut last_offset = selection.end;
    if selection.end > selection.start && text.byte(selection.end - 1) == Some(b'\n') {
        last_offset -= 1;
    }
    let last_start = rope_text::line_start(text, last_offset.max(first_start));
    if first_start == last_start {
        let first_end = rope_text::line_end(text, first_start);
        let first_line = text.slice(first_start..first_end);
        parse(&first_line, 0, first_line.len()).marker.as_ref()?;
    }
    if rope_text::in_code(text, first_start) {
        return None;
    }
    let first_row = text.line_at(first_start);
    let last_row = text.line_at(last_start);
    let win = local_window(text, first_row, last_row);
    let slice = text.slice(win.clone());
    let local_sel = (selection.start - win.start)..(selection.end - win.start);
    let edit = indent_inner(&slice, local_sel, outdent, false)?;
    Some(shift_list_edit(edit, win.start))
}

/// Zero-flatten [`revert`] over a persistent [`okilum_core::source_projection::revision::Text`] rope.
pub fn revert_text(
    text: &okilum_core::source_projection::revision::Text,
    rev: &Revert,
) -> Option<ListEdit> {
    if rev.prefix.end > text.len()
        || !text.is_char_boundary(rev.prefix.start)
        || !text.is_char_boundary(rev.prefix.end)
    {
        return None;
    }
    let row = text.line_at(rev.prefix.start);
    let win = local_window(text, row, row);
    let slice = text.slice(win.clone());
    let local_rev = Revert {
        prefix: (rev.prefix.start - win.start)..(rev.prefix.end - win.start),
        soft: rev.soft.clone(),
    };
    let edit = revert(&slice, &local_rev)?;
    Some(shift_list_edit(edit, win.start))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply the command at the `|` in `text`; the result with its caret.
    fn run(
        text: &str,
        command: impl FnOnce(&str, Range<usize>) -> Option<ListEdit>,
    ) -> Option<String> {
        let (text, selection) = marked(text);
        let edit = command(&text, selection)?;
        let mut out = apply(&text, &edit.edits);
        if edit.selection.is_empty() {
            out.insert(edit.selection.start, '|');
        } else {
            out.insert(edit.selection.end, ']');
            out.insert(edit.selection.start, '[');
        }
        Some(out)
    }

    /// `|` is the caret; `[` and `]` a selection.
    fn marked(text: &str) -> (String, Range<usize>) {
        if let Some(at) = text.find('|') {
            return (text.replacen('|', "", 1), at..at);
        }
        let start = text.find('[').unwrap();
        let end = text.find(']').unwrap() - 1;
        (text.replacen('[', "", 1).replacen(']', "", 1), start..end)
    }

    fn enter_at(text: &str) -> Option<String> {
        run(text, |t, s| enter(t, s, false))
    }

    fn tab(text: &str, outdent: bool) -> Option<String> {
        run(text, |t, s| indent(t, s, outdent))
    }

    #[test]
    fn enter_continues_every_prefix() {
        for (before, after) in [
            ("- a|", "- a\n- |"),
            ("* a|", "* a\n* |"),
            ("+ a|", "+ a\n+ |"),
            ("1. a|", "1. a\n2. |"),
            ("1) a|", "1) a\n2) |"),
            ("> a|", "> a\n> |"),
            ("- [x] a|", "- [x] a\n- [ ] |"),
            ("- [ ] a|", "- [ ] a\n- [ ] |"),
            ("3. [X] a|", "3. [X] a\n4. [ ] |"),
            ("  - a|", "  - a\n  - |"),
            ("> - a|", "> - a\n> - |"),
            ("> > 9. a|", "> > 9. a\n> > 10. |"),
            ("-   a|", "-   a\n-   |"),
            ("- a|bc", "- a\n- |bc"),
            ("- [a]bc", "- \n- |bc"),
        ] {
            assert_eq!(enter_at(before).as_deref(), Some(after), "{before:?}");
        }
    }

    /// A note that starts with a byte order mark: its first line is a list
    /// item like any other, and the mark stays only at the start.
    #[test]
    fn the_first_line_of_a_note_with_a_bom() {
        let bom = '\u{feff}';
        assert_eq!(
            enter_at(&format!("{bom}- a|")),
            Some(format!("{bom}- a\n- |"))
        );
        assert_eq!(
            enter_at(&format!("{bom}1. a\n2. |")),
            Some(format!("{bom}1. a\n|"))
        );
        assert_eq!(
            enter_at(&format!("{bom}- a\n  - b|")),
            Some(format!("{bom}- a\n  - b\n  - |"))
        );
        assert_eq!(
            tab(&format!("{bom}- a\n- b|"), false),
            Some(format!("{bom}- a\n  - b|"))
        );
        assert_eq!(
            tab(&format!("{bom}- a\n  - b|"), true),
            Some(format!("{bom}- a\n- b|"))
        );
        // Tab with only the mark selected (Shift+Right from byte zero) used
        // to step one byte back into the mark and panic; a range that starts
        // or ends inside the mark is no list command either.
        let text = format!("{bom}- a");
        assert_eq!(indent(&text, 0..bom.len_utf8(), false), None);
        assert_eq!(indent(&text, 0..1, false), None);
        assert_eq!(indent(&text, 1..text.len(), true), None);
        assert_eq!(enter_at(&format!("{bom}```\n- a|")), None, "code");
        assert_eq!(
            enter_at(&format!("{bom}---\n- a|\n---\n")),
            None,
            "front matter"
        );
    }

    #[test]
    fn enter_on_no_list_or_in_code_does_nothing() {
        for text in [
            "a|",
            "|- a",
            "-a|",
            "---|",
            "* * *|",
            "#1. a|",
            "```\n- a|",
            "~~~md\n> a|",
            "---\ntags:\n- a|\n---\n",
        ] {
            assert_eq!(enter_at(text), None, "{text:?}");
        }
        assert_eq!(
            enter_at("```\ncode\n```\n- a|").as_deref(),
            Some("```\ncode\n```\n- a\n- |"),
            "after the fence closes"
        );
        assert_eq!(
            enter_at("---\ntags: x\n---\n- a|").as_deref(),
            Some("---\ntags: x\n---\n- a\n- |"),
            "after the front matter"
        );
    }

    #[test]
    fn enter_on_an_empty_item_outdents_then_leaves() {
        assert_eq!(enter_at("- a\n  - |").as_deref(), Some("- a\n- |"));
        assert_eq!(enter_at("- a\n- |").as_deref(), Some("- a\n|"));
        assert_eq!(enter_at("1. a\n   - |").as_deref(), Some("1. a\n2. |"));
        assert_eq!(enter_at("- a\n  - [ ] |").as_deref(), Some("- a\n- [ ] |"));
        assert_eq!(enter_at("- [ ] |").as_deref(), Some("|"));
        assert_eq!(enter_at("> - a\n> - |").as_deref(), Some("> - a\n> |"));
        assert_eq!(enter_at("> a\n> |").as_deref(), Some("> a\n|"));
        assert_eq!(enter_at("> > |").as_deref(), Some("> |"));
        assert_eq!(
            enter_at("1. a\n   1. b\n   2. |\n2. c").as_deref(),
            Some("1. a\n   1. b\n2. |\n3. c"),
            "the outdented item joins its parent's numbering"
        );
    }

    #[test]
    fn shift_enter_breaks_without_a_marker() {
        let soft = |text: &str| run(text, |t, s| enter(t, s, true));
        assert_eq!(soft("- a|").as_deref(), Some("- a\n  |"));
        assert_eq!(soft("10. a|b").as_deref(), Some("10. a\n    |b"));
        assert_eq!(soft("- [ ] a|").as_deref(), Some("- [ ] a\n      |"));
        assert_eq!(soft("> a|").as_deref(), Some("> a\n> |"));
        assert_eq!(soft("a|"), None);
    }

    #[test]
    fn ordered_lists_renumber_below_the_edit() {
        assert_eq!(
            enter_at("1. a|\n2. b\n   - x\n3. c\n\n4. d\npara\n5. e").as_deref(),
            Some("1. a\n2. |\n3. b\n   - x\n4. c\n\n5. d\npara\n5. e")
        );
        assert_eq!(
            enter_at("1. a\n1. b|\n1. c").as_deref(),
            Some("1. a\n1. b\n1. |\n1. c"),
            "a list numbered 1. throughout stays so"
        );
        assert_eq!(
            enter_at("1. a|\n2) b").as_deref(),
            Some("1. a\n2. |\n2) b"),
            "another delimiter is another list"
        );
    }

    /// A list written `1.` on every item stays so whichever command runs in
    /// it, from its first item too; a single `1.` item still counts on.
    #[test]
    fn a_list_numbered_one_throughout_stays_so() {
        assert_eq!(
            enter_at("1. a|\n1. b\n1. c").as_deref(),
            Some("1. a\n1. |\n1. b\n1. c"),
            "Enter on the first item"
        );
        assert_eq!(enter_at("1. a|").as_deref(), Some("1. a\n2. |"));
        assert_eq!(
            enter_at("1. a\n   1. |\n1. c").as_deref(),
            Some("1. a\n1. |\n1. c"),
            "an empty nested item outdents into it"
        );
        assert_eq!(
            tab("1. a\n1. b|\n1. c", false).as_deref(),
            Some("1. a\n   1. b|\n1. c"),
            "Tab leaves the level it left alone"
        );
        assert_eq!(
            tab("1. a\n   1. b|\n1. c", true).as_deref(),
            Some("1. a\n1. b|\n1. c"),
            "Shift+Tab joins it as 1."
        );
        assert_eq!(
            tab("1. a\n   1. x\n   1. y\n2. b|", false).as_deref(),
            Some("1. a\n   1. x\n   1. y\n   1. b|"),
            "Tab into such a list takes its number"
        );
        let (text, selection) = marked("1. a\n1. b|");
        let edit = enter(&text, selection, false).unwrap();
        let after = apply(&text, &edit.edits);
        let back = super::revert(&after, &edit.revert.unwrap()).unwrap();
        assert_eq!(apply(&after, &back.edits), "1. a\n1. b\n   ");
    }

    #[test]
    fn edits_are_minimal() {
        let (text, selection) = marked("1. a|\n2. b\n3. c");
        let edit = enter(&text, selection, false).unwrap();
        assert_eq!(
            edit.edits,
            vec![
                (4..4, "\n2. ".to_string()),
                (5..6, "3".to_string()),
                (10..11, "4".to_string())
            ]
        );
        let (text, selection) = marked("- a\n    - |");
        let edit = enter(&text, selection, false).unwrap();
        assert_eq!(
            edit.edits,
            vec![(4..8, String::new())],
            "outdent removes only spaces"
        );
    }

    #[test]
    fn tab_moves_the_item_and_its_children_from_anywhere_in_the_line() {
        assert_eq!(tab("- a\n- b|c", false).as_deref(), Some("- a\n  - b|c"));
        assert_eq!(tab("- a\n  - b|c", true).as_deref(), Some("- a\n- b|c"));
        assert_eq!(
            tab("- a\n- |b\n  - c\n  text\n- d", false).as_deref(),
            Some("- a\n  - |b\n    - c\n    text\n- d")
        );
        assert_eq!(
            tab("- a\n  - |b\n    - c\n- d", true).as_deref(),
            Some("- a\n- |b\n  - c\n- d")
        );
        assert_eq!(
            tab("\t- a\n\t- |b", false).as_deref(),
            Some("\t- a\n\t\t- |b")
        );
        assert_eq!(
            tab("> - a\n> - b|", false).as_deref(),
            Some("> - a\n>   - b|")
        );
        assert_eq!(tab("- |a", true), None, "nothing to take out");
        assert_eq!(tab("plain| text", false), None, "Tab keeps its own meaning");
    }

    #[test]
    fn tab_renumbers_both_levels() {
        assert_eq!(
            tab("1. a\n2. b|\n3. c", false).as_deref(),
            Some("1. a\n   1. b|\n2. c")
        );
        assert_eq!(
            tab("1. a\n   1. b|\n2. c", true).as_deref(),
            Some("1. a\n2. b|\n3. c")
        );
        assert_eq!(
            tab("1. a\n   1. x\n2. b|", false).as_deref(),
            Some("1. a\n   1. x\n   2. b|")
        );
    }

    #[test]
    fn tab_on_a_multi_line_selection_moves_every_line() {
        assert_eq!(
            tab("- a\n[- b\n- c]\n- d", false).as_deref(),
            Some("- a\n[  - b\n  - c]\n- d")
        );
        assert_eq!(
            tab("- a\n[  - b\n\n  - c\n]- d", true).as_deref(),
            Some("- a\n[- b\n\n- c\n]- d"),
            "a selection ending at a line start leaves that line"
        );
        assert_eq!(
            tab("[para\nmore]", false).as_deref(),
            Some("[  para\n  more]")
        );
    }

    #[test]
    fn backspace_after_a_continuation_takes_back_only_the_marker() {
        let (text, selection) = marked("1. a|\n2. b");
        let edit = enter(&text, selection, false).unwrap();
        let after = apply(&text, &edit.edits);
        assert_eq!(after, "1. a\n2. \n3. b");
        let revert = edit.revert.unwrap();
        assert_eq!(edit.selection.start, revert.prefix.end);
        let back = super::revert(&after, &revert).unwrap();
        assert_eq!(apply(&after, &back.edits), "1. a\n   \n2. b");
        assert_eq!(back.selection, 8..8);
    }

    #[test]
    fn crlf_notes_keep_crlf() {
        assert_eq!(enter_at("x\r\n- a|").as_deref(), Some("x\r\n- a\r\n- |"));
    }
}
