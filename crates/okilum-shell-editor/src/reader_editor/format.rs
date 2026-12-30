//! Pure helpers of the Reader editor's formatting commands.
pub mod fences;
pub mod pairs;

use super::lists::{self, Edit, ListEdit};
use okilum_core::source_classifier::{self, Style};
use okilum_core::source_projection::Snapshot;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// How many `mark` bytes run up to `at`.
pub fn run_before(text: &str, at: usize, mark: u8) -> usize {
    text.as_bytes()[..at]
        .iter()
        .rev()
        .take_while(|&&b| b == mark)
        .count()
}

/// An inline style a key toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inline {
    Bold,
    Italic,
    Strike,
    Code,
}

impl Inline {
    /// What a new wrapper is written with.
    fn wrapper(self) -> &'static str {
        match self {
            Inline::Bold => "**",
            Inline::Italic => "*",
            Inline::Strike => "~~",
            Inline::Code => "`",
        }
    }

    fn style(self) -> Style {
        match self {
            Inline::Bold => Style::Strong,
            Inline::Italic => Style::Emphasis,
            Inline::Strike => Style::Strike,
            Inline::Code => Style::Code,
        }
    }

    /// The characters an existing wrapper may be written with.
    fn marks(self) -> &'static [u8] {
        match self {
            Inline::Bold | Inline::Italic => b"*_",
            Inline::Strike => b"~",
            Inline::Code => b"`",
        }
    }

    /// Whether runs of `left` and `right` marks around a text make this
    /// style: `*` italic is an odd run, `**` bold at least two.
    fn fits(self, left: usize, right: usize) -> bool {
        match self {
            Inline::Italic => left % 2 == 1 && right % 2 == 1,
            Inline::Bold | Inline::Strike => left >= 2 && right >= 2,
            Inline::Code => left == right && left >= 1,
        }
    }

    /// Marks one side of the wrapper removes from runs of `left` and `right`.
    fn width(self, left: usize) -> usize {
        match self {
            Inline::Italic => 1,
            Inline::Bold | Inline::Strike => 2,
            Inline::Code => left,
        }
    }
}

/// Lines and bytes a paragraph is looked at around the selection.
const PARAGRAPH_LINES: usize = 200;
const PARAGRAPH_BYTES: usize = 32 * 1024;

/// The paragraph around `selection`: whole lines, out to the blank lines
/// around it (bounded).
fn paragraph(text: &str, selection: &Range<usize>) -> Range<usize> {
    let first = lists::line_start(text, selection.start);
    let mut start = first;
    for _ in 0..PARAGRAPH_LINES {
        if start <= lists::bom(text) {
            break;
        }
        let above = lists::line_start(text, start - 1);
        if text[above..start].trim().is_empty() || first - above > PARAGRAPH_BYTES {
            break;
        }
        start = above;
    }
    let last = lists::line_end(text, lists::line_start(text, selection.end));
    let mut end = last;
    for _ in 0..PARAGRAPH_LINES {
        let Some(newline) = text[end..].find('\n') else {
            break;
        };
        let next = end + newline + 1;
        let next_end = lists::line_end(text, next);
        if text[next..next_end].trim().is_empty() || next_end - last > PARAGRAPH_BYTES {
            break;
        }
        end = next_end;
    }
    start..end
}

/// The styled ranges (their content, without the marks) the Live Preview
/// classifier finds in `block`: what it conceals is what a toggle sees.
fn styles(text: &str, block: Range<usize>) -> Vec<(Style, Range<usize>)> {
    let snapshot = Snapshot::new("format", 0, &text[block.clone()]);
    let classification = source_classifier::classify(&snapshot);
    classification
        .styles_for(&snapshot)
        .map(|styles| {
            styles
                .iter()
                .map(|span| {
                    (
                        span.style,
                        span.range.start + block.start..span.range.end + block.start,
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn run_after(text: &str, at: usize, mark: u8) -> usize {
    text.as_bytes()[at..]
        .iter()
        .take_while(|&&b| b == mark)
        .count()
}

/// The wrapper of `kind` around the selection or the caret: its whole range
/// and its content. The innermost classified span wins; an empty wrapper
/// around the caret, or in a paragraph the classifier keeps raw the marks
/// right at the selection, count too.
fn existing(
    text: &str,
    selection: &Range<usize>,
    kind: Inline,
) -> Option<(Range<usize>, Range<usize>)> {
    let styles = styles(text, paragraph(text, selection));
    let raw = styles.is_empty();
    let mut best: Option<(Range<usize>, Range<usize>)> = None;
    for (style, content) in styles {
        if style != kind.style() {
            continue;
        }
        let width = match kind {
            Inline::Code => run_before(text, content.start, b'`'),
            _ => kind.width(0),
        };
        if width == 0 || content.start < width || content.end + width > text.len() {
            continue;
        }
        let outer = content.start - width..content.end + width;
        let inside = if selection.is_empty() {
            outer.start < selection.start && selection.start < outer.end
        } else {
            outer.start <= selection.start && selection.end <= outer.end
        };
        if inside && best.as_ref().is_none_or(|(o, _)| outer.len() < o.len()) {
            best = Some((outer, content));
        }
    }
    best.or_else(|| {
        (raw || selection.is_empty())
            .then(|| adjacent(text, selection, kind))
            .flatten()
    })
}

/// Marks right at the selection: outside it (`**|text|**`), inside it
/// (`|**text**|`), or an empty wrapper around the caret (`**|**`).
fn adjacent(
    text: &str,
    selection: &Range<usize>,
    kind: Inline,
) -> Option<(Range<usize>, Range<usize>)> {
    let (start, end) = (selection.start, selection.end);
    for &mark in kind.marks() {
        let (left, right) = (run_before(text, start, mark), run_after(text, end, mark));
        let empty = start == end;
        let exact = match kind {
            Inline::Italic => left == 1 && right == 1,
            Inline::Bold | Inline::Strike => left == 2 && right == 2,
            Inline::Code => left == right && left >= 1,
        };
        if (!empty && kind.fits(left, right)) || (empty && exact) {
            let width = kind.width(left);
            return Some((start - width..end + width, start..end));
        }
        if empty {
            continue;
        }
        let inner = &text[start..end];
        let left = run_after(inner, 0, mark);
        let right = run_before(inner, inner.len(), mark);
        if left + right < inner.len() && kind.fits(left, right) {
            let width = kind.width(left);
            return Some((start..end, start + width..end - width));
        }
    }
    None
}

/// The word the caret is strictly inside, on its line.
fn word_at(text: &str, caret: usize) -> Option<Range<usize>> {
    let start = lists::line_start(text, caret);
    let end = lists::line_end(text, start);
    text[start..end]
        .split_word_bound_indices()
        .map(|(at, word)| (start + at..start + at + word.len(), word))
        .find(|(range, word)| {
            range.start < caret && caret < range.end && word.chars().any(char::is_alphanumeric)
        })
        .map(|(range, _)| range)
}

/// The backticks around inline code `content`: one more than its longest
/// run, with a space inside when it starts or ends with one.
fn code_marks(content: &str) -> (String, String) {
    let longest = content.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    if content.starts_with('`') || content.ends_with('`') {
        (format!("{ticks} "), format!(" {ticks}"))
    } else {
        (ticks.clone(), ticks)
    }
}

/// Cmd/Ctrl+B, I, Shift+X, `: remove the wrapper around the selection or
/// the caret, or wrap the selection (its spaces stay outside), the word the
/// caret is in, or an empty pair at the caret. The selection stays on the
/// same text.
pub fn toggle(text: &str, selection: Range<usize>, kind: Inline) -> Option<ListEdit> {
    let selection = past_bom(text, selection);
    if lists::in_code(text, lists::line_start(text, selection.start)) {
        return None;
    }
    if let Some((outer, content)) = existing(text, &selection, kind) {
        let edits: Vec<Edit> = vec![
            (outer.start..content.start, String::new()),
            (content.end..outer.end, String::new()),
        ];
        let start = lists::map_offset(&edits, selection.start, false);
        let end = lists::map_offset(&edits, selection.end, false);
        return Some(ListEdit {
            edits,
            selection: start..end,
            revert: None,
        });
    }
    let target = if !selection.is_empty() {
        let raw = &text[selection.clone()];
        let lead = raw.len() - raw.trim_start().len();
        let trail = raw.len() - raw.trim_end().len();
        if lead == raw.len() {
            selection.clone()
        } else {
            selection.start + lead..selection.end - trail
        }
    } else {
        word_at(text, selection.start).unwrap_or_else(|| selection.clone())
    };
    let (open, close) = match kind {
        Inline::Code => code_marks(&text[target.clone()]),
        _ => (kind.wrapper().to_string(), kind.wrapper().to_string()),
    };
    let shift = open.len();
    let selection = if !selection.is_empty() {
        target.start + shift..target.end + shift
    } else if target.is_empty() {
        target.start + shift..target.start + shift
    } else {
        selection.start + shift..selection.start + shift
    };
    let edits = if target.is_empty() {
        vec![(target.clone(), format!("{open}{close}"))]
    } else {
        vec![
            (target.start..target.start, open),
            (target.end..target.end, close),
        ]
    };
    Some(ListEdit {
        edits,
        selection,
        revert: None,
    })
}

/// `selection` moved past the note's byte order mark: marks go after it.
fn past_bom(text: &str, selection: Range<usize>) -> Range<usize> {
    let bom = lists::bom(text);
    selection.start.max(bom)..selection.end.max(bom)
}

/// Toggle one outer quote level on whole selected lines. Mixed selections get
/// one new level on every line, so toggling again restores the original bytes.
/// A selection ending at the next line's start does not include that line.
pub fn quote(text: &str, selection: Range<usize>) -> Option<ListEdit> {
    let selection = past_bom(text, selection);
    let first = lists::line_start(text, selection.start);
    let last = if !selection.is_empty() && text[..selection.end].ends_with('\n') {
        selection.end - 1
    } else {
        selection.end
    };
    // Match the other formatting commands: never rewrite front matter or a
    // selection whose boundary is inside a code fence.
    if lists::in_code(text, first) || lists::in_code(text, lists::line_start(text, last)) {
        return None;
    }
    let mut lines = Vec::new();
    let mut start = first;
    loop {
        if lines.len() == lists::SCAN_LINES {
            return None; // Refuse a too-large selection instead of a partial edit.
        }
        let end = lists::line_end(text, start);
        let raw = &text[start..end];
        let indent = raw.bytes().take_while(|&b| b == b' ').take(3).count();
        let marker = start + indent;
        let prefix = (text.as_bytes().get(marker) == Some(&b'>')).then(|| {
            let after = marker + 1;
            let space = usize::from(matches!(text.as_bytes().get(after), Some(b' ' | b'\t')));
            marker..after + space
        });
        lines.push((start, prefix));
        let Some(newline) = text[end..].find('\n') else {
            break;
        };
        start = end + newline + 1;
        if start > last {
            break;
        }
    }
    let remove = lines.iter().all(|(_, prefix)| prefix.is_some());
    let edits: Vec<Edit> = lines
        .into_iter()
        .map(|(start, prefix)| {
            if remove {
                (prefix.unwrap(), String::new())
            } else {
                (start..start, "> ".into())
            }
        })
        .collect();
    let selection = lists::map_offset(&edits, selection.start, true)
        ..lists::map_offset(&edits, selection.end, true);
    Some(ListEdit {
        edits,
        selection,
        revert: None,
    })
}

/// Cmd/Ctrl+1…6 (`level`) and Cmd/Ctrl+Alt+0 (0): every line of the
/// selection becomes a heading of that level, or a paragraph. A list item
/// keeps its marker, a quote its `>`.
pub fn heading(text: &str, selection: Range<usize>, level: usize) -> Option<ListEdit> {
    let first = lists::line_start(text, selection.start);
    if lists::in_code(text, first) {
        return None;
    }
    // A selection that ends at a line start leaves that line alone.
    let mut last = selection.end;
    if !selection.is_empty() && last > first && text[..last].ends_with('\n') {
        last -= 1;
    }
    let mut edits: Vec<Edit> = Vec::new();
    let mut start = first;
    let single = lists::line_start(text, last) == first;
    for _ in 0..lists::SCAN_LINES {
        let line = lists::line_at(text, start);
        if single || !line.blank(text) {
            edits.extend(heading_edit(text, &line, level));
        }
        let Some(newline) = text[line.end..].find('\n') else {
            break;
        };
        start = line.end + newline + 1;
        if start > last {
            break;
        }
    }
    if edits.is_empty() {
        return None;
    }
    let selection = if selection.is_empty() {
        let at = lists::map_offset(&edits, selection.start, true);
        at..at
    } else {
        lists::map_offset(&edits, selection.start, false)
            ..lists::map_offset(&edits, selection.end, true)
    };
    Some(ListEdit {
        edits,
        selection,
        revert: None,
    })
}

fn heading_edit(text: &str, line: &lists::Line, level: usize) -> Option<Edit> {
    // Four columns of indentation outside a list is a code block.
    if !line.item() && line.width(text) >= 4 {
        return None;
    }
    let base = if line.item() {
        line.content
    } else {
        line.indent_end
    };
    let rest = &text[base..line.end];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    let marker = if (1..=6).contains(&hashes)
        && rest
            .as_bytes()
            .get(hashes)
            .is_none_or(|b| matches!(b, b' ' | b'\t'))
    {
        hashes
            + rest[hashes..]
                .bytes()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count()
    } else {
        0
    };
    let new = if level == 0 {
        String::new()
    } else {
        format!("{} ", "#".repeat(level))
    };
    let old = &text[base..base + marker];
    if old == new {
        return None;
    }
    // Only the bytes that differ: `## ` → `### ` inserts one `#`.
    let common = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    Some((base + common..base + marker, new[common..].to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::{
        fences::TypedEdit,
        pairs::{typed_text, Pairing},
    };

    fn typed(text: &str, selection: Range<usize>, ch: char, pairing: Pairing) -> Option<TypedEdit> {
        let rope = okilum_core::source_projection::revision::Text::from("").replace(0..0, text);
        typed_text(&rope, selection, ch, pairing)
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

    fn show(mut text: String, selection: Range<usize>) -> String {
        if selection.is_empty() {
            text.insert(selection.start, '|');
        } else {
            text.insert(selection.end, ']');
            text.insert(selection.start, '[');
        }
        text
    }

    fn run(
        text: &str,
        command: impl FnOnce(&str, Range<usize>) -> Option<ListEdit>,
    ) -> Option<String> {
        let (text, selection) = marked(text);
        let edit = command(&text, selection)?;
        Some(show(lists::apply(&text, &edit.edits), edit.selection))
    }

    fn inline(text: &str, kind: Inline) -> Option<String> {
        run(text, |t, s| toggle(t, s, kind))
    }

    fn level(text: &str, level: usize) -> Option<String> {
        run(text, |t, s| heading(t, s, level))
    }

    #[test]
    fn quote_2625_lines_selection_boundaries_and_nested_levels() {
        for (before, after) in [
            ("he|llo", "> he|llo"),
            ("|", "> |"),
            ("> he|llo", "he|llo"),
            (">> he|llo", "> he|llo"),
            ("  > he|llo", "  he|llo"),
            (">\the|llo", "he|llo"),
            ("[one\ntwo\n]three", "> [one\n> two\n]three"),
            ("[one\n\ntwo]", "> [one\n> \n> two]"),
            ("[> one\ntwo]", "> [> one\n> two]"),
            ("[> one\n> > two]", "[one\n> two]"),
            ("[one\n- two]", "> [one\n> - two]"),
        ] {
            assert_eq!(run(before, quote).as_deref(), Some(after), "{before:?}");
        }
    }

    #[test]
    fn quote_2625_preserves_bom_unicode_crlf_and_mixed_selection_roundtrip() {
        let original = "\u{feff}שלום α\r\n> мир\r\n\r\nnext";
        let start = '\u{feff}'.len_utf8();
        let end = original.find("next").unwrap();
        let added = quote(original, start..end).unwrap();
        let quoted = lists::apply(original, &added.edits);
        assert_eq!(quoted, "\u{feff}> שלום α\r\n> > мир\r\n> \r\nnext");
        assert!(quoted.is_char_boundary(added.selection.start));
        assert_eq!(&quoted[added.selection.end..], "next");
        let removed = quote(&quoted, added.selection).unwrap();
        assert_eq!(lists::apply(&quoted, &removed.edits), original);
        assert_eq!(removed.selection, start..end);
        assert_eq!(run("\u{feff}|", quote).as_deref(), Some("\u{feff}> |"));
    }

    #[test]
    fn quote_2625_code_frontmatter_and_oversize_are_atomic_noops() {
        assert!(run("---\ntitle: a|\n---\nbody", quote).is_none());
        assert!(run("```\na|\n```", quote).is_none());
        let text = "line\n".repeat(lists::SCAN_LINES + 1);
        assert!(quote(&text, 0..text.len()).is_none());
    }

    const ON: Pairing = Pairing {
        fences: true,
        brackets: true,
        markdown: true,
    };
    const DEFAULT: Pairing = Pairing {
        fences: true,
        brackets: true,
        markdown: false,
    };

    /// Type `ch` at the marked selection, the way the hook applies it.
    fn type_char(text: &str, ch: char, pairing: Pairing) -> Option<String> {
        let (text, selection) = marked(text);
        let edit = typed(&text, selection.clone(), ch, pairing)?;
        let mut text = text;
        if edit.insert_typed {
            text.replace_range(selection, &ch.to_string());
        }
        Some(show(lists::apply(&text, &edit.edits), edit.selection))
    }

    /// A note that starts with a byte order mark (common from Windows): the
    /// first line is formatted after it, and nothing panics there.
    #[test]
    fn the_first_line_of_a_note_with_a_bom() {
        let bom = '\u{feff}';
        assert_eq!(
            inline(&format!("{bom}a [word] b"), Inline::Bold),
            Some(format!("{bom}a **[word]** b"))
        );
        assert_eq!(
            inline(&format!("{bom}a wo|rd"), Inline::Italic),
            Some(format!("{bom}a *wo|rd*"))
        );
        assert_eq!(
            level(&format!("{bom}Title|\n\nbody"), 2),
            Some(format!("{bom}## Title|\n\nbody"))
        );
        assert_eq!(
            level(&format!("{bom}# Title|"), 0),
            Some(format!("{bom}Title|"))
        );
        assert_eq!(
            type_char(&format!("{bom}|"), '(', DEFAULT),
            Some(format!("{bom}(|)"))
        );
        assert_eq!(
            type_char(&format!("{bom}[x]"), '*', DEFAULT),
            Some(format!("{bom}*[x]*"))
        );
        // Select All starts before the mark; the wrapper goes after it.
        assert_eq!(
            inline(&format!("[{bom}word]"), Inline::Bold),
            Some(format!("{bom}**[word]**"))
        );
        assert_eq!(
            inline(&format!("{bom}```\n[x]\n```"), Inline::Bold),
            None,
            "code"
        );
    }

    #[test]
    fn bold_wraps_the_selection_the_word_or_an_empty_pair() {
        use Inline::Bold;
        for (before, after) in [
            ("a [word] b", "a **[word]** b"),
            ("a[ word ]b", "a **[word]** b"),
            ("a wo|rd b", "a **wo|rd** b"),
            ("a | b", "a **|** b"),
            ("word|", "word**|**"),
            ("[слово]", "**[слово]**"),
            ("при|вет мир", "**при|вет** мир"),
            ("[שלום]", "**[שלום]**"),
        ] {
            assert_eq!(inline(before, Bold).as_deref(), Some(after), "{before:?}");
        }
    }

    #[test]
    fn bold_finds_its_wrapper_around_the_selection_or_the_caret() {
        use Inline::Bold;
        for (before, after) in [
            ("a **[word]** b", "a [word] b"),
            ("a [**word**] b", "a [word] b"),
            ("a **bo|ld** b", "a bo|ld b"),
            ("a **b[ol]d** b", "a b[ol]d b"),
            ("a **two [words]** b", "a two [words] b"),
            ("__a|b__", "a|b"),
            ("**|**", "|"),
            ("- **[item]**", "- [item]"),
            ("> ## **[quote]**", "> ## [quote]"),
            ("**[слово]**", "[слово]"),
        ] {
            assert_eq!(inline(before, Bold).as_deref(), Some(after), "{before:?}");
        }
    }

    #[test]
    fn italic_and_bold_tell_their_marks_apart() {
        assert_eq!(
            inline("**[x]**", Inline::Italic).as_deref(),
            Some("***[x]***"),
            "italic inside bold wraps"
        );
        assert_eq!(inline("***[x]***", Inline::Bold).as_deref(), Some("*[x]*"));
        assert_eq!(
            inline("***[x]***", Inline::Italic).as_deref(),
            Some("**[x]**")
        );
        assert_eq!(inline("*[x]*", Inline::Italic).as_deref(), Some("[x]"));
        assert_eq!(inline("_a|b_ c", Inline::Italic).as_deref(), Some("a|b c"));
        assert_eq!(
            inline("*[x]*", Inline::Bold).as_deref(),
            Some("***[x]***"),
            "bold around italic wraps"
        );
    }

    #[test]
    fn strikethrough_and_inline_code_toggle() {
        assert_eq!(
            inline("a [x] b", Inline::Strike).as_deref(),
            Some("a ~~[x]~~ b")
        );
        assert_eq!(
            inline("a ~~[x]~~ b", Inline::Strike).as_deref(),
            Some("a [x] b")
        );
        assert_eq!(inline("[code]", Inline::Code).as_deref(), Some("`[code]`"));
        assert_eq!(
            inline("`co|de` x", Inline::Code).as_deref(),
            Some("co|de x")
        );
        assert_eq!(
            inline("[a`b]", Inline::Code).as_deref(),
            Some("``[a`b]``"),
            "a backtick inside takes a longer fence"
        );
        assert_eq!(inline("[`a]", Inline::Code).as_deref(), Some("`` [`a] ``"));
    }

    #[test]
    fn a_paragraph_the_classifier_keeps_raw_still_toggles_marks_at_the_selection() {
        // Inline HTML keeps its paragraph out of Live Preview.
        assert_eq!(
            inline("<kbd>k</kbd> **[b]**", Inline::Bold).as_deref(),
            Some("<kbd>k</kbd> [b]")
        );
    }

    #[test]
    fn nothing_toggles_in_code_or_front_matter() {
        assert_eq!(inline("```\n[x]\n```", Inline::Bold), None);
        assert_eq!(inline("---\ntitle: [x]\n---\n", Inline::Bold), None);
        assert_eq!(
            inline("```\nc\n```\n[x]", Inline::Bold).as_deref(),
            Some("```\nc\n```\n**[x]**"),
            "after the fence"
        );
    }

    #[test]
    fn heading_keys_set_the_level_or_a_paragraph() {
        for (before, n, after) in [
            ("Title|", 2, Some("## Title|")),
            ("## Title|", 3, Some("### Title|")),
            ("### Ti|tle", 1, Some("# Ti|tle")),
            ("### T|", 0, Some("T|")),
            ("|", 1, Some("# |")),
            ("#tag|", 1, Some("# #tag|")),
            ("- item|", 2, Some("- ## item|")),
            ("> quote|", 2, Some("> ## quote|")),
            ("[a\n\nb]", 1, Some("[# a\n\n# b]")),
            ("[a\n]b", 1, Some("[# a\n]b")),
            ("## T|", 2, None),
            ("x|", 0, None),
            ("    code|", 1, None),
            ("```\nx|", 1, None),
            ("Заголовок|", 1, Some("# Заголовок|")),
        ] {
            assert_eq!(level(before, n).as_deref(), after, "{before:?} → {n}");
        }
    }

    #[test]
    fn typing_a_mark_with_a_selection_wraps_it() {
        for ch in ['*', '_', '~', '=', '`'] {
            assert_eq!(
                type_char("a [word] b", ch, DEFAULT),
                Some(format!("a {ch}[word]{ch} b")),
                "{ch}"
            );
        }
        assert_eq!(type_char("[x]", '(', DEFAULT).as_deref(), Some("([x])"));
        assert_eq!(type_char("[x]", '«', DEFAULT).as_deref(), Some("«[x]»"));
        let off = Pairing {
            fences: true,
            brackets: false,
            markdown: false,
        };
        assert_eq!(type_char("[x]", '(', off), None, "brackets off");
        assert_eq!(
            type_char("[x]", '*', off).as_deref(),
            Some("*[x]*"),
            "wrapping stays on"
        );
        assert_eq!(type_char("[x]", 'a', ON), None);
        assert_eq!(type_char("```\n[x]", '*', ON), None, "code");
    }

    #[test]
    fn brackets_and_quotes_close_themselves() {
        for (before, ch, after) in [
            ("|", '(', Some("(|)")),
            ("f|", '(', Some("f(|)")),
            ("| x", '[', Some("[|] x")),
            ("|x", '(', None),
            ("(|)", ')', Some("()|")),
            ("(a|)", ')', Some("(a)|")),
            ("|)", ')', None),
            ("|", '"', Some("\"|\"")),
            ("\"a|\"", '"', Some("\"a\"|")),
            ("don|", '\'', None),
            ("it's 'a|'", '\'', Some("it's 'a'|")),
            ("צה\"ל \"א|\"", '"', Some("צה\"ל \"א\"|")),
            ("|", '«', Some("«|»")),
            ("«a|»", '»', Some("«a»|")),
        ] {
            assert_eq!(
                type_char(before, ch, DEFAULT).as_deref(),
                after,
                "{before:?} + {ch}"
            );
        }
        let off = Pairing {
            fences: true,
            brackets: false,
            markdown: false,
        };
        assert_eq!(type_char("|", '(', off), None);
        assert_eq!(type_char("(|)", ')', off), None);
    }

    #[test]
    fn markdown_marks_close_themselves_only_when_switched_on() {
        assert_eq!(type_char("a |", '*', DEFAULT), None, "off by default");
        assert_eq!(type_char("a |", '_', DEFAULT), None);
        for (before, ch, after) in [
            ("a |", '*', Some("a *|*")),
            ("a *|*", '*', Some("a **|**")),
            ("a **b|**", '*', Some("a **b*|*")),
            ("a **b*|*", '*', Some("a **b**|")),
            ("|", '*', None),
            ("snake|", '_', None),
            ("2|", '*', None),
            ("a |", '`', Some("a `|`")),
            ("a `|`", '`', Some("a ``|")),
            ("a ``|", '`', None),
        ] {
            assert_eq!(
                type_char(before, ch, ON).as_deref(),
                after,
                "{before:?} + {ch}"
            );
        }
    }

    /// Plain typing of a whole construct ends with the same text: every
    /// closer a pair added is typed over.
    #[test]
    fn typing_through_pairs_gives_the_typed_text() {
        for typed_text in [
            "[link](url) and (a [b] {c}) \"q\" «r»",
            "f(x) - [x] done",
            // An apostrophe in a word before a quote: no stray closer.
            "it's 'fine' and \"don't\" too",
            // Hebrew geresh and gershayim inside words.
            "צה\"ל אמר \"שלום\" ו-ג'ירפה 'כן'",
        ] {
            let mut text = String::new();
            let mut at = 0;
            for ch in typed_text.chars() {
                match typed(&text, at..at, ch, DEFAULT) {
                    Some(edit) => {
                        if edit.insert_typed {
                            text.insert(at, ch);
                        }
                        text = lists::apply(&text, &edit.edits);
                        at = edit.selection.start;
                    }
                    None => {
                        text.insert(at, ch);
                        at += ch.len_utf8();
                    }
                }
            }
            assert_eq!(text, typed_text);
        }
    }
}
