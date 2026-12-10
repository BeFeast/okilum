//! Zero-flatten Markdown line and fence helpers over persistent [`Text`] ropes.
//!
//! Typing hooks (`Enter`, `Tab`, brackets/quotes, `Cmd+/`) run synchronously on
//! the UI thread. Flattening a 1–10 MiB rope to a `String` on every keystroke
//! stalls typing; these helpers inspect bounded slices and stream rope chunks
//! directly with identical semantics to the `&str` implementations.
use crate::reader_editor::lists::SCAN_LINES;
use okilum_core::source_projection::revision::Text;
use std::ops::Range;

/// The body of a fenced code block: whole lines between the fences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    pub body: Range<usize>,
    pub language: Option<String>,
}

impl CodeBlock {
    pub fn contains(&self, offset: usize) -> bool {
        self.body.start <= offset && offset <= self.body.end
    }
}

/// Bytes of the UTF-8 byte order mark the note starts with, if any.
pub fn bom(text: &Text) -> usize {
    if text.len() >= 3
        && text.byte(0) == Some(0xEF)
        && text.byte(1) == Some(0xBB)
        && text.byte(2) == Some(0xBF)
    {
        3
    } else {
        0
    }
}

/// The document's newline: the first LF decides (`\r\n` vs `\n`), in O(log n).
pub fn newline(text: &Text) -> &'static str {
    let first = text.line_bounds(0);
    if first.end >= 2
        && text.byte(first.end - 1) == Some(b'\n')
        && text.byte(first.end - 2) == Some(b'\r')
    {
        "\r\n"
    } else {
        "\n"
    }
}

/// Byte offset of the start of the line holding `offset` (past a leading BOM).
pub fn line_start(text: &Text, offset: usize) -> usize {
    let bounds = text.line_bounds(offset);
    if bounds.start == 0 {
        bom(text).min(offset)
    } else {
        bounds.start
    }
}

/// Byte offset of the end of the line starting at `start` (before `\r`/`\n`).
pub fn line_end(text: &Text, start: usize) -> usize {
    let bounds = text.line_bounds(start);
    let mut end = bounds.end;
    if end > start && text.byte(end - 1) == Some(b'\n') {
        end -= 1;
    }
    if end > start && text.byte(end - 1) == Some(b'\r') {
        end -= 1;
    }
    end
}

/// Byte range (`start..end`, before `\r`/`\n`) of the line immediately after `end`.
pub fn next_line(text: &Text, end: usize) -> Option<Range<usize>> {
    let bounds = text.line_bounds(end);
    if bounds.end <= end || text.byte(bounds.end - 1) != Some(b'\n') {
        return None;
    }
    let next_start = bounds.end;
    let next_end = line_end(text, next_start);
    Some(next_start..next_end)
}

/// Return the UTF-8 character immediately preceding `at` within `lstart..at`,
/// without allocating or flattening the rope.
pub fn char_before(text: &Text, lstart: usize, at: usize) -> Option<char> {
    if at <= lstart {
        return None;
    }
    let mut start = at - 1;
    while start > lstart && !text.is_char_boundary(start) {
        start -= 1;
    }
    text.rope().slice(start..at).chars().next()
}

/// How many consecutive `mark` bytes immediately precede `at`.
pub fn run_before(text: &Text, at: usize, mark: u8) -> usize {
    let mut n = 0;
    let mut i = at;
    while i > 0 && text.byte(i - 1) == Some(mark) {
        n += 1;
        i -= 1;
    }
    n
}

/// How many consecutive `mark` bytes start at `at`.
pub fn run_after(text: &Text, at: usize, mark: u8) -> usize {
    let mut n = 0;
    let mut i = at;
    while i < text.len() && text.byte(i) == Some(mark) {
        n += 1;
        i += 1;
    }
    n
}

/// Whether `text[range]` contains an ASCII byte `needle`, without flattening.
pub fn range_contains_byte(text: &Text, range: Range<usize>, needle: u8) -> bool {
    text.rope()
        .slice(range)
        .chunks()
        .any(|chunk| chunk.as_bytes().contains(&needle))
}

/// A fence line: its character, length and info string (up to three spaces,
/// three or more marks).
pub fn fence_line(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent >= 4 {
        return None;
    }
    let body = line[indent..].trim_end_matches(['\r', ' ', '\t']);
    let ch = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = body.chars().take_while(|&c| c == ch).count();
    if run < 3 {
        return None;
    }
    Some((ch, run, body[run..].trim()))
}

fn canonical_language(info: &str) -> Option<String> {
    let word = info.split_whitespace().next()?;
    let word = word.trim_start_matches('{').trim_start_matches('.');
    (!word.is_empty()).then(|| okilum_core::code_language::canonical(word))
}

/// The front matter's closing line end (before `\r`/`\n`), if the note starts
/// with a `---` line closed by `---` or `...` within `SCAN_LINES`.
pub fn front_matter_end(text: &Text) -> Option<usize> {
    let from = bom(text);
    let first_end = line_end(text, from);
    if first_end - from != 3 || text.slice(from..first_end) != "---" {
        return None;
    }
    let mut at = first_end;
    for _ in 0..SCAN_LINES {
        let bounds = text.line_bounds(at);
        if bounds.end <= at || text.byte(bounds.end - 1) != Some(b'\n') {
            break;
        }
        let next = bounds.end;
        at = line_end(text, next);
        let raw = text.slice(next..at);
        let trimmed = raw.trim_end();
        if trimmed == "---" || trimmed == "..." {
            return Some(at);
        }
    }
    None
}

#[derive(Clone, Copy)]
enum LineState {
    Leading(u8),
    Candidate,
    Skip,
}

/// Stream lines of `text[from..limit]` without flattening, invoking `on_line`
/// with `(line_start, next_line_start_opt, candidate_line_bytes_opt)`.
/// `candidate_line_bytes_opt` is `Some(bytes)` (without `\n`, may still have
/// trailing `\r`) only for lines beginning with 0..=3 spaces followed by
/// `` ` `` or `~`; all other lines skip directly to `\n` with zero allocation.
fn stream_lines(
    text: &Text,
    from: usize,
    limit: usize,
    mut on_line: impl FnMut(usize, Option<usize>, Option<&[u8]>) -> bool,
) {
    let mut state = LineState::Leading(0);
    let mut cur_line_start = from;
    let mut pos = from;
    let mut buf: Vec<u8> = Vec::new();

    for chunk in text.rope().slice(from..limit).chunks() {
        let bytes = chunk.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match state {
                LineState::Leading(spaces) => {
                    let b = bytes[i];
                    if b == b' ' && spaces < 3 {
                        state = LineState::Leading(spaces + 1);
                        i += 1;
                        pos += 1;
                    } else if b == b'\n' {
                        let next_start = pos + 1;
                        i += 1;
                        pos = next_start;
                        if !on_line(cur_line_start, Some(next_start), None) {
                            return;
                        }
                        cur_line_start = next_start;
                        state = LineState::Leading(0);
                    } else if b == b'`' || b == b'~' {
                        buf.clear();
                        buf.resize(usize::from(spaces), b' ');
                        buf.push(b);
                        state = LineState::Candidate;
                        i += 1;
                        pos += 1;
                    } else {
                        state = LineState::Skip;
                        i += 1;
                        pos += 1;
                    }
                }
                LineState::Skip => {
                    if let Some(rel) = bytes[i..].iter().position(|&b| b == b'\n') {
                        let next_start = pos + rel + 1;
                        i += rel + 1;
                        pos = next_start;
                        if !on_line(cur_line_start, Some(next_start), None) {
                            return;
                        }
                        cur_line_start = next_start;
                        state = LineState::Leading(0);
                    } else {
                        pos += bytes.len() - i;
                        break;
                    }
                }
                LineState::Candidate => {
                    if let Some(rel) = bytes[i..].iter().position(|&b| b == b'\n') {
                        buf.extend_from_slice(&bytes[i..i + rel]);
                        let next_start = pos + rel + 1;
                        i += rel + 1;
                        pos = next_start;
                        let keep = on_line(cur_line_start, Some(next_start), Some(&buf));
                        if !keep {
                            return;
                        }
                        cur_line_start = next_start;
                        state = LineState::Leading(0);
                    } else {
                        buf.extend_from_slice(&bytes[i..]);
                        pos += bytes.len() - i;
                        break;
                    }
                }
            }
        }
    }

    // Final line (after the last `\n`, or empty when `from == limit` or trailing `\n`).
    let cand = matches!(state, LineState::Candidate).then_some(buf.as_slice());
    let _ = on_line(cur_line_start, None, cand);
}

/// Zero-flatten equivalent of [`crate::reader_editor::lists::in_code`]:
/// whether `start` (a line start) lies inside front matter or a fenced code block.
pub fn in_code(text: &Text, start: usize) -> bool {
    let mut from = bom(text);
    if let Some(fm_end) = front_matter_end(text) {
        if start < fm_end {
            return true;
        }
        from = fm_end;
    }
    let scan_from = from.min(start);
    let mut fence: Option<(char, usize)> = None;
    stream_lines(text, scan_from, start, |_, _, cand| {
        if let Some(bytes) = cand {
            if let Ok(raw) = std::str::from_utf8(bytes) {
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
        }
        true
    });
    fence.is_some()
}

/// Zero-flatten equivalent of `code_comforts::block_at`: the fenced block whose
/// body holds `offset`, if any. Stops immediately once `line_start > offset`
/// outside a fence, and scans non-fence lines directly in rope chunks.
pub fn block_at(text: &Text, offset: usize) -> Option<CodeBlock> {
    let start = front_matter_end(text).unwrap_or_else(|| bom(text));
    if offset < start {
        return None;
    }
    let mut open: Option<(char, usize, usize, Option<String>)> = None;
    let mut result: Option<Option<CodeBlock>> = None;
    let len = text.len();
    stream_lines(text, start, len, |lstart, next, cand| {
        match &open {
            Some((ch, flen, body, lang)) => {
                if let Some(bytes) = cand {
                    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
                    if let Ok(line) = std::str::from_utf8(bytes) {
                        if fence_line(line).is_some_and(|(c, run, info)| {
                            c == *ch && run >= *flen && info.is_empty()
                        }) {
                            if offset < lstart {
                                let body_end = line_end(text, line_start(text, lstart - 1));
                                result =
                                    Some((*body < lstart && offset >= *body).then(|| CodeBlock {
                                        body: *body..body_end,
                                        language: lang.clone(),
                                    }));
                                return false;
                            }
                            open = None;
                        }
                    }
                }
            }
            None => {
                if lstart > offset {
                    result = Some(None);
                    return false;
                }
                if let Some(bytes) = cand {
                    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
                    if let Ok(line) = std::str::from_utf8(bytes) {
                        if let Some((ch, flen, info)) = fence_line(line) {
                            if !(ch == '`' && info.contains('`')) {
                                open = Some((
                                    ch,
                                    flen,
                                    next.unwrap_or(len + 1),
                                    canonical_language(info),
                                ));
                            }
                        }
                    }
                }
            }
        }
        true
    });
    if let Some(found) = result {
        return found;
    }
    let (_, _, body, language) = open?;
    (body <= len && offset >= body).then_some(CodeBlock {
        body: body..len,
        language,
    })
}

/// Ordinary fence inventory for background code-operation metadata. Walks
/// `text` once without flattening.
pub fn blocks(text: &Text) -> Vec<CodeBlock> {
    let mut out = Vec::new();
    let start = front_matter_end(text).unwrap_or_else(|| bom(text));
    let len = text.len();
    let mut open: Option<(char, usize, usize, Option<String>)> = None;
    stream_lines(text, start, len, |lstart, next, cand| {
        if let Some((ch, flen, body, lang)) = &open {
            if let Some(bytes) = cand {
                let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
                if let Ok(line) = std::str::from_utf8(bytes) {
                    if fence_line(line)
                        .is_some_and(|(c, run, info)| c == *ch && run >= *flen && info.is_empty())
                    {
                        if *body < lstart {
                            let body_end = line_end(text, line_start(text, lstart - 1));
                            out.push(CodeBlock {
                                body: *body..body_end,
                                language: lang.clone(),
                            });
                        }
                        open = None;
                    }
                }
            }
        } else if let Some(bytes) = cand {
            let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
            if let Ok(line) = std::str::from_utf8(bytes) {
                if let Some((ch, flen, info)) = fence_line(line) {
                    if !(ch == '`' && info.contains('`')) {
                        open = Some((ch, flen, next.unwrap_or(len + 1), canonical_language(info)));
                    }
                }
            }
        }
        true
    });
    if let Some((_, _, body, language)) = open.filter(|(_, _, body, _)| *body <= len) {
        out.push(CodeBlock {
            body: body..len,
            language,
        });
    }
    out
}

/// Zero-flatten equivalent of `code_comforts::indent_unit`: one indentation
/// level of `body` (tab if any line starts with `\t`, else smallest non-zero
/// space indent clamped to 2..=8, else 4 spaces).
pub fn indent_unit(text: &Text, body: Range<usize>) -> String {
    let mut min_spaces: Option<usize> = None;
    let slice = text.rope().slice(body);
    let mut at_line_start = true;
    let mut leading_spaces = 0usize;
    let mut line_non_ws = false;
    for ch in slice.chars() {
        if ch == '\n' {
            if line_non_ws && leading_spaces > 0 {
                min_spaces = Some(min_spaces.map_or(leading_spaces, |m| m.min(leading_spaces)));
            }
            at_line_start = true;
            leading_spaces = 0;
            line_non_ws = false;
        } else if at_line_start {
            if ch == '\t' && leading_spaces == 0 {
                return "\t".into();
            } else if ch == ' ' {
                leading_spaces += 1;
            } else {
                at_line_start = false;
                if !ch.is_whitespace() {
                    line_non_ws = true;
                }
            }
        } else if !line_non_ws && !ch.is_whitespace() {
            line_non_ws = true;
        }
    }
    if line_non_ws && leading_spaces > 0 {
        min_spaces = Some(min_spaces.map_or(leading_spaces, |m| m.min(leading_spaces)));
    }
    let width = min_spaces.map_or(4, |w| w.clamp(2, 8));
    " ".repeat(width)
}

/// Whether `text[..offset]` contains any `<` that could open a spanning HTML
/// block (kinds 1-5) before `offset`, scanned in chunks without allocating.
pub fn has_html_tag_before(text: &Text, offset: usize) -> bool {
    for chunk in text.rope().slice(0..offset.min(text.len())).chunks() {
        if chunk.as_bytes().contains(&b'<') {
            return true;
        }
    }
    false
}

/// Whether a plain top-level fence line (0..=1 spaces followed by fence chars)
/// at `lstart` is guaranteed to be outside any unclosed frontmatter, HTML
/// block, or top-level fenced code block in `text[..lstart]`.
///
/// Uses exact CommonMark fence opener/closer rules (`fence_line`, including
/// rejecting backtick info strings containing `` ` ``) and falls back
/// conservatively on TOML (`+++`) frontmatter or any `<` before `lstart`.
pub fn can_open_top_level_fence(text: &Text, lstart: usize) -> bool {
    if has_html_tag_before(text, lstart) {
        return false;
    }
    let b = bom(text);
    let mut scan_from = b;
    if lstart > b {
        let first_end = line_end(text, b);
        let first = text.slice(b..first_end);
        if first == "+++" {
            return false;
        }
        if first == "---" {
            let mut at = first_end;
            let mut closed = None;
            while at < lstart {
                let Some(next) = next_line(text, at) else {
                    break;
                };
                if next.start >= lstart {
                    break;
                }
                let line = text.slice(next.clone());
                let trimmed = line.trim_end();
                if trimmed == "---" || trimmed == "..." {
                    closed = Some(next.end);
                    break;
                }
                at = next.end;
            }
            let Some(fm_end) = closed else {
                return false;
            };
            scan_from = fm_end;
        }
    }
    let scan_from = scan_from.min(lstart);
    let mut open: Option<(char, usize)> = None;
    stream_lines(text, scan_from, lstart, |_, _, cand| {
        if let Some(bytes) = cand {
            let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
            if let Ok(line) = std::str::from_utf8(bytes) {
                if let Some((ch, flen)) = open {
                    if fence_line(line)
                        .is_some_and(|(c, run, info)| c == ch && run >= flen && info.is_empty())
                    {
                        open = None;
                    }
                } else if let Some((ch, flen, info)) = fence_line(line) {
                    if !(ch == '`' && info.contains('`')) {
                        open = Some((ch, flen));
                    }
                }
            }
        }
        true
    });
    open.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader_editor::{format::fences, lists};
    use okilum_core::source_projection::revision::{reset_work, take_work};

    fn make_rope(s: &str) -> Text {
        // Construct through a real Rope without pre-populating the flat OnceLock,
        // so any accidental deref/flatten is caught by `take_work().flattened_bytes`.
        let base = Text::from("");
        base.replace(0..0, s)
    }

    #[test]
    fn rope_helpers_match_str_reference_across_edge_cases() {
        let docs = [
            "plain line\n- item 1\n- item 2\n\n1. one\n2. two\n3. three\n",
            "\u{feff}---\ntitle: test\n---\n\n> - [ ] task\n> - [x] done\n",
            "---\r\nkey: val\r\n...\r\n\r\n```rust\r\nfn main() {\r\n  let x = 1;\r\n}\r\n```\r\n\r\nprose\r\n",
            "```py\n\tindented_with_tab()\n  two_spaces()\n```\n\n~~~\nunclosed tilde fence\nline 2",
            "1. a\n1. b\n1. c\n\n> quote line\n> second\n",
            "``\n",
            "```rust\n```\n",
        ];
        for doc in docs {
            let rope = make_rope(doc);
            reset_work();
            assert_eq!(bom(&rope), lists::bom(doc));
            assert_eq!(
                newline(&rope),
                if doc
                    .find('\n')
                    .is_some_and(|i| i > 0 && doc.as_bytes()[i - 1] == b'\r')
                {
                    "\r\n"
                } else {
                    "\n"
                }
            );
            for (offset, _) in doc.char_indices().chain(std::iter::once((doc.len(), '\0'))) {
                let ls = lists::line_start(doc, offset);
                assert_eq!(
                    line_start(&rope, offset),
                    ls,
                    "line_start @{offset} in {doc:?}"
                );
                assert_eq!(
                    line_end(&rope, ls),
                    lists::line_end(doc, ls),
                    "line_end @{ls} in {doc:?}"
                );
                assert_eq!(
                    in_code(&rope, ls),
                    lists::in_code(doc, ls),
                    "in_code @{ls} in {doc:?}"
                );
                for shift in [false, true] {
                    assert_eq!(
                        lists::enter_text(&rope, offset..offset, shift),
                        lists::enter(doc, offset..offset, shift),
                        "enter shift={shift} @{offset} in {doc:?}"
                    );
                }
                for outdent in [false, true] {
                    assert_eq!(
                        lists::indent_text(&rope, offset..offset, outdent),
                        lists::indent(doc, offset..offset, outdent),
                        "indent outdent={outdent} @{offset} in {doc:?}"
                    );
                }
                assert_eq!(
                    fences::enter_text(&rope, offset..offset),
                    fences::enter(doc, offset..offset),
                    "fences::enter @{offset} in {doc:?}"
                );
                for ch in ['`', '~'] {
                    assert_eq!(
                        fences::typed_text(&rope, offset..offset, ch),
                        fences::typed(doc, offset..offset, ch),
                        "fences::typed {ch} @{offset} in {doc:?}"
                    );
                }
            }
            let work = take_work();
            assert_eq!(work.flattened_bytes, 0, "rope must never be flattened");
        }
    }

    #[test]
    fn large_one_mib_rope_never_flattens_on_typing_hooks() {
        let mut big = String::with_capacity(1_200_000);
        for i in 0..20_000 {
            big.push_str(&format!(
                "Paragraph line {i} with plain prose content and words.\n"
            ));
        }
        let list_pos = big.len();
        big.push_str("- alpha\n- beta\n\n");
        let fence_pos = big.len();
        big.push_str("```rust\n    fn demo() {}\n```\n\n");
        let tail_pos = big.len();
        big.push_str("Final ordinary prose line");

        let rope = make_rope(&big);
        assert!(rope.len() > 1_000_000);
        reset_work();

        // Ordinary prose Enter/Tab/fence checks at EOF: zero flatten.
        assert_eq!(lists::enter_text(&rope, tail_pos..tail_pos, false), None);
        assert_eq!(lists::indent_text(&rope, tail_pos..tail_pos, false), None);
        assert_eq!(fences::enter_text(&rope, tail_pos..tail_pos), None);
        assert_eq!(block_at(&rope, tail_pos), None);
        assert!(!in_code(&rope, line_start(&rope, tail_pos)));

        // List Enter and Tab deep inside a huge rope: matches &str reference, zero flatten.
        let at_beta = list_pos + "- alpha\n- beta".len();
        assert_eq!(
            lists::enter_text(&rope, at_beta..at_beta, false),
            lists::enter(&big, at_beta..at_beta, false)
        );
        assert_eq!(
            lists::indent_text(&rope, at_beta..at_beta, false),
            lists::indent(&big, at_beta..at_beta, false)
        );

        // Code block lookup & indent unit deep inside a huge rope: zero flatten.
        let in_fn = fence_pos + "```rust\n    fn".len();
        let block = block_at(&rope, in_fn).expect("inside rust fence");
        assert_eq!(block.language.as_deref(), Some("rust"));
        assert_eq!(indent_unit(&rope, block.body.clone()), "    ");

        let work = take_work();
        assert_eq!(work.flattened_bytes, 0, "huge rope must never be flattened");

        // Typing the 3rd fence backtick at EOF of a 1 MiB note matches `&str` reference
        // without copying or flattening the preceding megabyte.
        let mut with_fence = big.clone();
        with_fence.push_str("\n``");
        let fence_at = with_fence.len();
        let fence_rope = make_rope(&with_fence);
        reset_work();
        let got = fences::typed_text(&fence_rope, fence_at..fence_at, '`');
        let expected = fences::typed(&with_fence, fence_at..fence_at, '`');
        assert_eq!(got, expected);
        assert!(
            got.is_some(),
            "positive control: 3rd backtick opens a fence"
        );
        assert_eq!(take_work().flattened_bytes, 0);
    }

    #[test]
    fn unicode_nbsp_blank_lines_match_str_reference_in_lists_and_code_indent() {
        let list_src = "1. one\n\u{00a0}\n2. two\n";
        let list_rope = make_rope(list_src);
        let at = "1. one".len();
        assert_eq!(
            lists::enter_text(&list_rope, at..at, false),
            lists::enter(list_src, at..at, false),
            "Enter must continue renumbering across U+00A0 blank lines"
        );

        let code_src = "```rust\n  \u{00a0}\n    let x = 1;\n```\n";
        let code_rope = make_rope(code_src);
        let block = block_at(&code_rope, "```rust\n  \u{00a0}\n    let".len()).unwrap();
        assert_eq!(
            indent_unit(&code_rope, block.body),
            "    ",
            "NBSP-only line must be ignored as blank when inferring indent width"
        );
    }
}
