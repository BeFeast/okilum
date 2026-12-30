//! LanguageTool `/v2/check` client (#3919, slice #3927).
//!
//! Pure parts: Markdown → LanguageTool `data` annotation (code, links, URLs,
//! front matter and HTML are sent as markup, so they are never checked),
//! size-capped chunks, the form fields, and response parsing with offsets
//! mapped back to byte ranges of the note. The only I/O is [`check`], one
//! blocking request through `okilum_http`; callers run it off the UI thread.
use serde::Deserialize;
use std::ops::Range;
use std::time::Duration;
use zeroize::Zeroizing;

/// Source bytes per request. LanguageTool's free service accepts 20 KB of
/// text per request; Premium accepts more, but one cap keeps behaviour the
/// same for both.
pub const MAX_CHUNK_BYTES: usize = 20_000;
/// Requests per check. A longer note is checked up to here and the rest is
/// reported as unchecked: the free service allows 20 requests a minute.
pub const MAX_CHUNKS: usize = 4;
/// Replacements kept per match; LanguageTool can list dozens.
pub const MAX_REPLACEMENTS: usize = 5;
/// One request's whole budget (connect, upload, answer).
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Optional LanguageTool Premium credentials. The key never appears in
/// `Debug` output and is erased on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub api_key: Zeroizing<String>,
}

impl Credentials {
    /// Both parts trimmed; `None` when either is empty.
    pub fn new(username: &str, api_key: &str) -> Option<Self> {
        let (username, api_key) = (username.trim(), api_key.trim());
        (!username.is_empty() && !api_key.is_empty()).then(|| Self {
            username: username.to_string(),
            api_key: Zeroizing::new(api_key.to_string()),
        })
    }

    /// From a credential store entry (account, secret bytes); the bytes are
    /// erased either way.
    pub fn from_saved(username: &str, secret: Vec<u8>) -> Option<Self> {
        let secret = Zeroizing::new(secret);
        Self::new(username, std::str::from_utf8(&secret).ok()?)
    }
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// How one stretch of the note is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Checked prose.
    Text,
    /// Not checked; LanguageTool reads it as the given text (often empty).
    Markup(&'static str),
}

/// A stretch of the note. Consecutive segments cover the note exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub range: Range<usize>,
    pub kind: Kind,
}

/// Placeholder for an inline element inside a sentence, so the sentence
/// still reads as one (LanguageTool's own suggestion for markup).
const WORD: &str = "Dummy";
const BLOCK: &str = "\n\n";

/// Split Markdown into checked text and markup.
pub fn annotate(source: &str) -> Vec<Segment> {
    Annotator::new(source).run()
}

struct Annotator<'a> {
    source: &'a str,
    out: Vec<Segment>,
}

impl<'a> Annotator<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            out: Vec::new(),
        }
    }

    fn push(&mut self, range: Range<usize>, kind: Kind) {
        if range.is_empty() {
            return;
        }
        if let Some(last) = self.out.last_mut() {
            if last.range.end == range.start && last.kind == kind && kind == Kind::Text {
                last.range.end = range.end;
                return;
            }
        }
        self.out.push(Segment { range, kind });
    }

    fn run(mut self) -> Vec<Segment> {
        let source = self.source;
        let lines = line_ranges(source);
        let mut index = 0;
        if let Some(end) = front_matter_end(source, &lines) {
            self.push(0..lines[end].end, Kind::Markup(BLOCK));
            index = end + 1;
        }
        while index < lines.len() {
            let line = lines[index].clone();
            let content = &source[line.clone()];
            if let Some(fence) = fence_open(content) {
                let mut end = index;
                for (next, range) in lines.iter().enumerate().skip(index + 1) {
                    end = next;
                    if fence_closes(&source[range.clone()], &fence) {
                        break;
                    }
                }
                self.push(line.start..lines[end].end, Kind::Markup(BLOCK));
                index = end + 1;
                continue;
            }
            if is_table_rule(content) {
                self.push(line, Kind::Markup(BLOCK));
                index += 1;
                continue;
            }
            self.line(line);
            index += 1;
        }
        self.out
    }

    /// One line outside code blocks: block markers, then inline markup.
    fn line(&mut self, line: Range<usize>) {
        let text = &self.source[line.clone()];
        let mut at = line.start + (text.len() - text.trim_start_matches([' ', '\t']).len());
        self.push(line.start..at, Kind::Text);
        loop {
            let rest = &self.source[at..line.end];
            let marker = block_marker(rest);
            if marker == 0 {
                break;
            }
            self.push(at..at + marker, Kind::Markup(""));
            at += marker;
        }
        self.inline(at..line.end);
    }

    fn inline(&mut self, range: Range<usize>) {
        let source = self.source;
        let mut text_start = range.start;
        let mut at = range.start;
        while at < range.end {
            let rest = &source[at..range.end];
            let before = source[..at].chars().next_back();
            let found = inline_markup(rest, before);
            match found {
                Some(Inline::Markup(len, kind)) => {
                    self.push(text_start..at, Kind::Text);
                    self.push(at..at + len, kind);
                    at += len;
                    text_start = at;
                }
                Some(Inline::Link { open, text, close }) => {
                    self.push(text_start..at, Kind::Text);
                    self.push(at..at + open, Kind::Markup(""));
                    // The link text is prose and may hold its own code.
                    self.inline(at + open..at + open + text);
                    let tail = at + open + text;
                    self.push(tail..tail + close, Kind::Markup(""));
                    at = tail + close;
                    text_start = at;
                }
                None => at += rest.chars().next().map_or(1, char::len_utf8),
            }
        }
        self.push(text_start..range.end, Kind::Text);
    }
}

/// Byte ranges of each line, newline included.
fn line_ranges(source: &str) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            lines.push(start..index + 1);
            start = index + 1;
        }
    }
    if start < source.len() {
        lines.push(start..source.len());
    }
    lines
}

fn bare(line: &str) -> &str {
    line.trim_end_matches(['\n', '\r'])
}

/// The index of the line that closes a leading `---` block.
fn front_matter_end(source: &str, lines: &[Range<usize>]) -> Option<usize> {
    let first = lines.first()?;
    if bare(&source[first.clone()]) != "---" {
        return None;
    }
    lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, range)| matches!(bare(&source[(*range).clone()]).trim_end(), "---" | "..."))
        .map(|(index, _)| index)
}

struct Fence {
    marker: char,
    len: usize,
}

fn fence_open(line: &str) -> Option<Fence> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    if rest.starts_with("$$") && !bare(&rest[2..]).contains("$$") {
        return Some(Fence {
            marker: '$',
            len: 2,
        });
    }
    let marker = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = rest.chars().take_while(|c| *c == marker).count();
    if len < 3 || (marker == '`' && rest[len..].contains('`')) {
        return None;
    }
    Some(Fence { marker, len })
}

fn fence_closes(line: &str, fence: &Fence) -> bool {
    let text = bare(line).trim();
    let len = text.chars().take_while(|c| *c == fence.marker).count();
    len >= fence.len && text[len..].trim().is_empty()
}

/// `|---|:---:|`, `--- | ---`: a table's alignment row.
fn is_table_rule(line: &str) -> bool {
    let text = bare(line).trim();
    text.contains('-')
        && text.contains('|')
        && text.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// Length of one block marker at the start of `rest` (heading, quote, list
/// item, task box), or 0.
fn block_marker(rest: &str) -> usize {
    let bytes = rest.as_bytes();
    let spaced = |len: usize| {
        let after = rest[len..].len() - rest[len..].trim_start_matches([' ', '\t']).len();
        (after > 0 || rest[len..].trim_end_matches(['\n', '\r']).is_empty()).then_some(len + after)
    };
    let hashes = bytes.iter().take_while(|b| **b == b'#').count();
    if (1..=6).contains(&hashes) {
        if let Some(len) = spaced(hashes) {
            return len;
        }
    }
    if bytes.first() == Some(&b'>') {
        return 1 + usize::from(bytes.get(1) == Some(&b' '));
    }
    if matches!(bytes.first(), Some(b'-' | b'*' | b'+')) {
        if let Some(len) = spaced(1) {
            return len;
        }
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=9).contains(&digits) && matches!(bytes.get(digits), Some(b'.' | b')')) {
        if let Some(len) = spaced(digits + 1) {
            return len;
        }
    }
    for task in ["[ ]", "[x]", "[X]"] {
        if rest.starts_with(task) {
            if let Some(len) = spaced(3) {
                return len;
            }
        }
    }
    0
}

enum Inline {
    Markup(usize, Kind),
    Link {
        open: usize,
        text: usize,
        close: usize,
    },
}

fn inline_markup(rest: &str, before: Option<char>) -> Option<Inline> {
    let word_start = before.is_none_or(|c| !c.is_alphanumeric());
    let first = rest.chars().next()?;
    let markup = |len: usize, kind: Kind| Some(Inline::Markup(len, kind));
    match first {
        '`' => {
            let ticks = rest.bytes().take_while(|b| *b == b'`').count();
            let fence = &rest[..ticks];
            let mut from = ticks;
            while let Some(found) = rest[from..].find(fence) {
                let end = from + found;
                let run = rest[end..].bytes().take_while(|b| *b == b'`').count();
                if run == ticks {
                    return markup(end + ticks, Kind::Markup(WORD));
                }
                from = end + run;
            }
            markup(ticks, Kind::Markup(""))
        }
        '!' if rest.starts_with("![[") => {
            let end = rest.find("]]")?;
            markup(end + 2, Kind::Markup(""))
        }
        '!' if rest.starts_with("![") => {
            let (text, tail) = bracketed(&rest[1..])?;
            markup(1 + text + tail, Kind::Markup(""))
        }
        '[' if rest.starts_with("[[") => {
            let end = rest.find("]]")?;
            markup(end + 2, Kind::Markup(WORD))
        }
        '[' if rest.starts_with("[^") => {
            let end = rest.find(']')?;
            markup(end + 1, Kind::Markup(""))
        }
        '[' => {
            let (text, tail) = bracketed(rest)?;
            (tail > 0).then_some(Inline::Link {
                open: 1,
                text: text - 2,
                close: tail + 1,
            })
        }
        '<' => {
            let end = rest.find('>')?;
            let inner = &rest[1..end];
            let autolink = inner.contains("://") || inner.starts_with("mailto:");
            let tag = inner
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!'));
            if autolink {
                markup(end + 1, Kind::Markup(WORD))
            } else if tag && !inner.contains('\n') {
                markup(end + 1, Kind::Markup(""))
            } else {
                None
            }
        }
        'h' | 'w' if word_start => {
            let url = ["https://", "http://", "www."]
                .iter()
                .any(|prefix| rest.starts_with(prefix));
            url.then(|| {
                let len = rest
                    .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"'))
                    .unwrap_or(rest.len());
                let trimmed =
                    rest[..len].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'']);
                Inline::Markup(trimmed.len(), Kind::Markup(WORD))
            })
        }
        '#' if word_start => {
            let len = 1 + rest[1..]
                .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '/')))
                .unwrap_or(rest.len() - 1);
            (len > 1 && !rest[1..len].chars().all(|c| c.is_ascii_digit()))
                .then_some(Inline::Markup(len, Kind::Markup(WORD)))
        }
        // Table cells are separate texts.
        '|' => markup(1, Kind::Markup(BLOCK)),
        '*' | '~' | '=' => {
            let len = rest.bytes().take_while(|b| *b == first as u8).count();
            (first == '*' || len >= 2).then_some(Inline::Markup(len, Kind::Markup("")))
        }
        '_' => {
            let len = rest.bytes().take_while(|b| *b == b'_').count();
            let after = rest[len..].chars().next();
            let joins = !word_start && after.is_some_and(char::is_alphanumeric);
            (!joins).then_some(Inline::Markup(len, Kind::Markup("")))
        }
        _ => None,
    }
}

/// For `[text](url)` or `[text][ref]` at the start of `rest`: the length of
/// `[text]` and of the `(url)` / `[ref]` that follows (0 when none).
fn bracketed(rest: &str) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    let mut close = None;
    for (index, c) in rest.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    let text = close? + 1;
    let after = &rest[text..];
    let tail = match after.chars().next() {
        Some('(') => after.find(')').map_or(0, |end| end + 1),
        Some('[') => after.find(']').map_or(0, |end| end + 1),
        _ => 0,
    };
    Some((text, tail))
}

/// One request's worth of the note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    /// Byte range of the note this chunk covers. With [`Languages::Detect`],
    /// several chunks can share a range, one per writing system in it.
    pub range: Range<usize>,
    /// The `data` form field.
    pub data: String,
}

/// The planned requests for a note.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub chunks: Vec<Chunk>,
    /// Where checking stops when the note needs more than [`MAX_CHUNKS`].
    pub unchecked_from: Option<usize>,
}

/// Split the note into requests of at most `max_bytes` of source each,
/// preferring paragraph breaks, then line ends. Chunks with nothing to check
/// (only code, front matter or blank lines) are not sent.
pub fn plan(source: &str, max_bytes: usize, max_chunks: usize) -> Plan {
    plan_within(source, 0..source.len(), max_bytes, max_chunks)
}

/// How the language of the text is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Languages {
    /// One language set in Settings: each stretch is one request.
    Fixed,
    /// `auto`: LanguageTool detects one language per request, so lines in
    /// different writing systems go in separate requests (#3945). Each
    /// request covers the same stretch, with the other lines sent as markup,
    /// so offsets stay those of the note.
    Detect,
}

impl Languages {
    pub fn of(language: &str) -> Self {
        if language.eq_ignore_ascii_case(super::AUTO_LANGUAGE) {
            Self::Detect
        } else {
            Self::Fixed
        }
    }
}

/// [`plan`] for the part of the note in `range` only (Edit mode checks the
/// paragraphs that changed, #3929). The whole note is still annotated, so a
/// paragraph inside a code fence or front matter stays markup.
pub fn plan_within(source: &str, range: Range<usize>, max_bytes: usize, max_chunks: usize) -> Plan {
    plan_languages(source, range, Languages::Fixed, max_bytes, max_chunks)
}

/// [`plan_within`], split by writing system when `languages` is
/// [`Languages::Detect`]. `max_chunks` counts requests.
pub fn plan_languages(
    source: &str,
    range: Range<usize>,
    languages: Languages,
    max_bytes: usize,
    max_chunks: usize,
) -> Plan {
    let segments = annotate(source);
    let mut plan = Plan::default();
    let mut limit = range.end.min(source.len());
    while !source.is_char_boundary(limit) {
        limit += 1;
    }
    let mut start = range.start.min(limit);
    while !source.is_char_boundary(start) {
        start -= 1;
    }
    while start < limit {
        let end = chunk_end(&source[..limit], start, max_bytes.max(4));
        let parts = slice(&segments, start..end);
        let checkable = parts
            .iter()
            .any(|s| s.kind == Kind::Text && !source[s.range.clone()].trim().is_empty());
        if checkable {
            let requests = match languages {
                Languages::Fixed => vec![parts],
                Languages::Detect => by_script(source, &parts),
            };
            if plan.chunks.len() + requests.len() > max_chunks {
                plan.unchecked_from = Some(start);
                break;
            }
            plan.chunks.extend(requests.iter().map(|parts| Chunk {
                range: start..end,
                data: data_json(source, parts),
            }));
        }
        start = end;
    }
    plan
}

fn chunk_end(source: &str, start: usize, max_bytes: usize) -> usize {
    if source.len() - start <= max_bytes {
        return source.len();
    }
    let mut limit = start + max_bytes;
    while !source.is_char_boundary(limit) {
        limit -= 1;
    }
    let window = &source[start..limit];
    if let Some(at) = window.rfind("\n\n") {
        return start + at + 2;
    }
    if let Some(at) = window.rfind('\n') {
        return start + at + 1;
    }
    if let Some(at) = window.rfind(' ') {
        return start + at + 1;
    }
    limit.max(start + source[start..].chars().next().map_or(1, char::len_utf8))
}

/// Segments clipped to `range`.
fn slice(segments: &[Segment], range: Range<usize>) -> Vec<Segment> {
    segments
        .iter()
        .filter(|s| s.range.end > range.start && s.range.start < range.end)
        .map(|s| Segment {
            range: s.range.start.max(range.start)..s.range.end.min(range.end),
            kind: s.kind,
        })
        .collect()
}

/// A rough writing system of a letter. Letters of different systems are
/// never one language, which is all the split needs; LanguageTool still tells
/// apart the languages that share one (English, German, …).
fn script(c: char) -> Option<u32> {
    if !c.is_alphabetic() {
        return None;
    }
    let code = u32::from(c);
    Some(match code {
        0..=0x024F | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF | 0xFF21..=0xFF5A => 0,
        0x0370..=0x03FF | 0x1F00..=0x1FFF => 1,
        0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => 2,
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => 3,
        0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => 4,
        // Han with kana: Japanese mixes them, LanguageTool tells it from Chinese.
        0x3040..=0x30FF | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => {
            5
        }
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => 6,
        // Any other system: its 128-character block.
        _ => 0x100 + (code >> 7),
    })
}

/// The parts of one stretch, once per writing system its lines are in. Each
/// line goes with the system most of its letters are in; a line without
/// letters goes with the line before (the first such lines with the next).
/// In each request, the checked text of the other systems' lines is sent as
/// paragraph-break markup. One system: the parts unchanged.
fn by_script(source: &str, parts: &[Segment]) -> Vec<Vec<Segment>> {
    // The parts split at line ends, each with its line number.
    let mut pieces: Vec<(usize, Segment)> = Vec::new();
    let mut line = 0;
    for part in parts {
        let mut at = part.range.start;
        for (index, _) in source[part.range.clone()].match_indices('\n') {
            let end = part.range.start + index + 1;
            pieces.push((
                line,
                Segment {
                    range: at..end,
                    kind: part.kind,
                },
            ));
            at = end;
            line += 1;
        }
        if at < part.range.end {
            pieces.push((
                line,
                Segment {
                    range: at..part.range.end,
                    kind: part.kind,
                },
            ));
        }
    }
    let lines = pieces.last().map_or(0, |(line, _)| line + 1);
    let mut counts: Vec<Vec<(u32, usize)>> = vec![Vec::new(); lines];
    for (line, piece) in &pieces {
        if piece.kind != Kind::Text {
            continue;
        }
        for script in source[piece.range.clone()].chars().filter_map(script) {
            let counts = &mut counts[*line];
            match counts.iter_mut().find(|(s, _)| *s == script) {
                Some((_, n)) => *n += 1,
                None => counts.push((script, 1)),
            }
        }
    }
    let mut systems: Vec<Option<u32>> = counts
        .iter()
        .map(|counts| {
            // The first of equal counts wins.
            counts
                .iter()
                .fold(None, |best: Option<(u32, usize)>, &(s, n)| match best {
                    Some((_, m)) if m >= n => best,
                    _ => Some((s, n)),
                })
                .map(|(s, _)| s)
        })
        .collect();
    let first = systems.iter().flatten().next().copied();
    let mut previous = first;
    for system in &mut systems {
        match system {
            Some(found) => previous = Some(*found),
            None => *system = previous,
        }
    }
    let mut order: Vec<u32> = Vec::new();
    for system in systems.iter().flatten() {
        if !order.contains(system) {
            order.push(*system);
        }
    }
    if order.len() <= 1 {
        return vec![parts.to_vec()];
    }
    order
        .iter()
        .map(|wanted| {
            pieces
                .iter()
                .map(|(line, piece)| {
                    let other = piece.kind == Kind::Text && systems[*line] != Some(*wanted);
                    Segment {
                        range: piece.range.clone(),
                        kind: if other {
                            Kind::Markup(BLOCK)
                        } else {
                            piece.kind
                        },
                    }
                })
                .collect()
        })
        .collect()
}

/// LanguageTool's `data` field for these segments.
pub fn data_json(source: &str, segments: &[Segment]) -> String {
    let annotation: Vec<serde_json::Value> = segments
        .iter()
        .map(|s| {
            let text = &source[s.range.clone()];
            match s.kind {
                Kind::Text => serde_json::json!({ "text": text }),
                Kind::Markup("") => serde_json::json!({ "markup": text }),
                Kind::Markup(read_as) => {
                    serde_json::json!({ "markup": text, "interpretAs": read_as })
                }
            }
        })
        .collect();
    serde_json::json!({ "annotation": annotation }).to_string()
}

/// The form fields of one `/v2/check` request.
pub fn form(
    data: &str,
    language: &str,
    credentials: Option<&Credentials>,
) -> Vec<(&'static str, Zeroizing<String>)> {
    let mut fields = vec![
        ("data", Zeroizing::new(data.to_string())),
        ("language", Zeroizing::new(language.to_string())),
    ];
    if let Some(credentials) = credentials {
        fields.push(("username", Zeroizing::new(credentials.username.clone())));
        fields.push(("apiKey", credentials.api_key.clone()));
    }
    fields
}

/// A mistake LanguageTool reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// Byte range in the note.
    pub range: Range<usize>,
    pub message: String,
    pub short_message: String,
    /// At most [`MAX_REPLACEMENTS`].
    pub replacements: Vec<String>,
    pub rule_id: String,
    /// `misspelling`, `grammar`, `typographical`, …
    pub issue_type: String,
    /// The rule's category as LanguageTool names it (`rule.category.name`,
    /// "Possible Typo", "Grammar", …); empty when the server sent none.
    pub category: String,
}

impl Match {
    /// The text shown for the mistake: `message`, or `shortMessage` when the
    /// server left the message empty.
    pub fn text(&self) -> &str {
        if self.message.is_empty() {
            &self.short_message
        } else {
            &self.message
        }
    }
}

/// Matches the user chose to ignore for this session (#3947): one rule on
/// one word, wherever it occurs. Nothing here is sent to LanguageTool.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ignored(std::collections::HashSet<(String, String)>);

impl Ignored {
    /// Ignore `rule_id` on `word`. Returns whether it was new.
    pub fn insert(&mut self, rule_id: &str, word: &str) -> bool {
        self.0.insert((rule_id.to_owned(), word.to_owned()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `found`, a match in `text`, is ignored.
    pub fn covers(&self, found: &Match, text: &str) -> bool {
        !self.0.is_empty()
            && text
                .get(found.range.clone())
                .is_some_and(|word| self.0.contains(&(found.rule_id.clone(), word.to_owned())))
    }

    /// Drop the ignored matches of a check of `text`. Returns whether any
    /// was dropped.
    pub fn retain(&self, checked: &mut Checked, text: &str) -> bool {
        let before = checked.matches.len();
        checked.matches.retain(|found| !self.covers(found, text));
        checked.matches.len() != before
    }
}

/// What one check found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    pub matches: Vec<Match>,
    /// The language LanguageTool checked in (`en-US`, …).
    pub language: Option<String>,
    /// LanguageTool said it stopped early (`warnings.incompleteResults`).
    pub incomplete: bool,
    /// Where checking stopped because the note was too long.
    pub unchecked_from: Option<usize>,
}

/// Why a check produced nothing. Each is shown as one quiet status line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    /// 400: the server's own reason (unknown language, …).
    BadRequest(String),
    /// 401/403, or credentials a server does not accept.
    Unauthorized(String),
    /// 413.
    TooLarge,
    /// 429, with numeric `Retry-After` bounded to one second through one day.
    RateLimited(Option<Duration>),
    /// 5xx.
    Server(u16),
    /// Any other status.
    Status(u16),
    Timeout,
    Network(String),
    /// A 200 whose body is not a LanguageTool answer.
    Response,
}

impl CheckError {
    pub fn status_text(&self) -> String {
        match self {
            Self::BadRequest(reason) => format!("LanguageTool refused the request: {reason}"),
            Self::Unauthorized(_) => {
                "LanguageTool refused the username or API key. Check them in Settings → Spelling."
                    .into()
            }
            Self::TooLarge => "The text is larger than LanguageTool accepts.".into(),
            Self::RateLimited(Some(wait)) => format!(
                "LanguageTool asked Okilum to slow down; checking again in {} s.",
                wait.as_secs().max(1)
            ),
            Self::RateLimited(None) => {
                "LanguageTool asked Okilum to slow down; checking pauses for a minute.".into()
            }
            Self::Server(status) => format!("LanguageTool had a server error (HTTP {status})."),
            Self::Status(status) => format!("LanguageTool returned HTTP {status}."),
            Self::Timeout => "LanguageTool didn’t answer in time.".into(),
            Self::Network(reason) => format!("LanguageTool couldn’t be reached: {reason}"),
            Self::Response => "LanguageTool sent an answer Okilum doesn’t understand.".into(),
        }
    }
}

/// The server's plain-text error body, shortened to one line.
fn reason(body: &str) -> String {
    let line = body.lines().next().unwrap_or_default().trim();
    let line = line.strip_prefix("Error:").unwrap_or(line).trim();
    let mut short: String = line.chars().take(160).collect();
    if short.len() < line.len() {
        short.push('…');
    }
    short
}

/// Map an HTTP answer for `chunk` to matches in the note.
pub fn parse(
    status: u16,
    retry_after: Option<&str>,
    body: &str,
    source: &str,
    chunk: &Range<usize>,
) -> Result<Checked, CheckError> {
    match status {
        200 => {}
        400 if body.contains("Credentials") || body.contains("AuthException") => {
            return Err(CheckError::Unauthorized(reason(body)))
        }
        400 => return Err(CheckError::BadRequest(reason(body))),
        401 | 403 => return Err(CheckError::Unauthorized(reason(body))),
        413 => return Err(CheckError::TooLarge),
        429 => {
            let wait = retry_after
                .and_then(|value| value.trim().parse::<u64>().ok())
                // Bound the shared pause before adding it to an Instant.
                .map(|seconds| Duration::from_secs(seconds.clamp(1, 86_400)));
            return Err(CheckError::RateLimited(wait));
        }
        500..=599 => return Err(CheckError::Server(status)),
        _ => return Err(CheckError::Status(status)),
    }
    let answer: Answer = serde_json::from_str(body).map_err(|_| CheckError::Response)?;
    let text = source.get(chunk.clone()).ok_or(CheckError::Response)?;
    let units = Utf16Offsets::new(text);
    let matches = answer
        .matches
        .into_iter()
        .filter_map(|raw| {
            let start = units.byte(raw.offset)?;
            let end = units.byte(raw.offset.checked_add(raw.length)?)?;
            (start < end).then(|| {
                let rule = raw.rule.unwrap_or_default();
                Match {
                    range: chunk.start + start..chunk.start + end,
                    message: raw.message,
                    short_message: raw.short_message,
                    replacements: raw
                        .replacements
                        .into_iter()
                        .filter_map(|r| r.value)
                        .take(MAX_REPLACEMENTS)
                        .collect(),
                    rule_id: rule.id,
                    issue_type: rule.issue_type.unwrap_or_default(),
                    category: rule.category.map(|c| c.name).unwrap_or_default(),
                }
            })
        })
        .collect();
    Ok(Checked {
        matches,
        language: answer.language.map(|l| l.code),
        incomplete: answer.warnings.is_some_and(|w| w.incomplete_results),
        unchecked_from: None,
    })
}

/// LanguageTool counts offsets in UTF-16 code units (Java strings).
struct Utf16Offsets {
    /// Byte offset of each UTF-16 unit boundary, plus the end.
    bytes: Vec<Option<usize>>,
}

impl Utf16Offsets {
    fn new(text: &str) -> Self {
        let mut bytes = Vec::with_capacity(text.len() + 1);
        for (at, c) in text.char_indices() {
            bytes.push(Some(at));
            if c.len_utf16() == 2 {
                bytes.push(None);
            }
        }
        bytes.push(Some(text.len()));
        Self { bytes }
    }

    fn byte(&self, unit: usize) -> Option<usize> {
        self.bytes.get(unit).copied().flatten()
    }
}

#[derive(Deserialize)]
struct Answer {
    matches: Vec<RawMatch>,
    #[serde(default)]
    language: Option<RawLanguage>,
    #[serde(default)]
    warnings: Option<RawWarnings>,
}

#[derive(Deserialize)]
struct RawLanguage {
    code: String,
}

#[derive(Deserialize)]
struct RawWarnings {
    #[serde(default, rename = "incompleteResults")]
    incomplete_results: bool,
}

#[derive(Deserialize)]
struct RawMatch {
    #[serde(default)]
    message: String,
    #[serde(default, rename = "shortMessage")]
    short_message: String,
    #[serde(default)]
    replacements: Vec<RawReplacement>,
    offset: usize,
    length: usize,
    #[serde(default)]
    rule: Option<RawRule>,
}

#[derive(Deserialize)]
struct RawReplacement {
    value: Option<String>,
}

#[derive(Default, Deserialize)]
struct RawRule {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "issueType")]
    issue_type: Option<String>,
    #[serde(default)]
    category: Option<RawCategory>,
}

#[derive(Default, Deserialize)]
struct RawCategory {
    #[serde(default)]
    name: String,
}

/// What [`check`] sends.
pub struct Request<'a> {
    pub endpoint: &'a str,
    pub language: &'a str,
    pub credentials: Option<&'a Credentials>,
    pub timeout: Duration,
}

/// Check a whole note: one blocking request per planned chunk, stopping at
/// the first failure or when `cancelled` turns true between requests.
/// Returns `Ok(None)` when cancelled.
pub fn check(
    request: &Request<'_>,
    source: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Checked>, CheckError> {
    check_within(request, source, 0..source.len(), cancelled)
}

/// [`check`] for the part of the note in `range`; match ranges stay byte
/// ranges of the whole note.
pub fn check_within(
    request: &Request<'_>,
    source: &str,
    range: Range<usize>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<Checked>, CheckError> {
    let languages = Languages::of(request.language);
    let plan = plan_languages(source, range, languages, MAX_CHUNK_BYTES, MAX_CHUNKS);
    let mut checked = Checked {
        unchecked_from: plan.unchecked_from,
        ..Checked::default()
    };
    if plan.chunks.is_empty() {
        return Ok(Some(checked));
    }
    let client = okilum_http::builder(request.endpoint, env!("CARGO_PKG_VERSION"), request.timeout)
        .and_then(|builder| builder.build().map_err(Into::into))
        .map_err(|error| CheckError::Network(okilum_http::reason(&error)))?;
    for chunk in &plan.chunks {
        if cancelled() {
            return Ok(None);
        }
        let fields = form(&chunk.data, request.language, request.credentials);
        let fields: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let response = client
            .post(request.endpoint)
            .form(&fields)
            .send()
            .map_err(transport)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.text().map_err(transport)?;
        let part = parse(status, retry_after.as_deref(), &body, source, &chunk.range)?;
        checked.matches.extend(part.matches);
        checked.language = checked.language.or(part.language);
        checked.incomplete |= part.incomplete;
    }
    if cancelled() {
        return Ok(None);
    }
    // Requests per writing system return their matches out of note order.
    checked
        .matches
        .sort_by_key(|m| (m.range.start, m.range.end));
    Ok(Some(checked))
}

fn transport(error: reqwest::Error) -> CheckError {
    if error.is_timeout() {
        CheckError::Timeout
    } else {
        CheckError::Network(okilum_http::reason(&anyhow::Error::from(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn markup_texts(source: &str) -> Vec<&str> {
        annotate(source)
            .into_iter()
            .filter(|s| s.kind != Kind::Text)
            .map(|s| &source[s.range])
            .collect()
    }

    fn checked_text(source: &str) -> String {
        annotate(source)
            .into_iter()
            .filter(|s| s.kind == Kind::Text)
            .map(|s| &source[s.range])
            .collect()
    }

    #[test]
    fn segments_cover_the_note_exactly() {
        let source = "---\ntitle: Notr\n---\n# Heading\n\nSome *text* with `cde`, a [lnk](https://x.org/a_b) and https://example.org/path.\n\n```rust\nlet speling = 1;\n```\n- [ ] task itme\n> quoted <b>bold</b> [[Wiki Nte]] #tag\n| a | b |\n|---|---|\n![imge](pic.png) ";
        let segments = annotate(source);
        let mut at = 0;
        for segment in &segments {
            assert_eq!(segment.range.start, at, "{segments:?}");
            at = segment.range.end;
        }
        assert_eq!(at, source.len());
        let checked = checked_text(source);
        for hidden in [
            "Notr",
            "cde",
            "https://",
            "example.org",
            "speling",
            "Wiki Nte",
            "tag",
            "imge",
            "pic.png",
            "<b>",
            "|---|",
        ] {
            assert!(
                !checked.contains(hidden),
                "{hidden} was checked: {checked:?}"
            );
        }
        for shown in [
            "Heading",
            "Some ",
            "text",
            " with ",
            "lnk",
            "task itme",
            "quoted ",
            "bold",
        ] {
            assert!(checked.contains(shown), "{shown} not checked: {checked:?}");
        }
    }

    #[test]
    fn inline_elements_read_as_a_word_and_blocks_as_breaks() {
        let source = "Run `cargo biuld` now.\n\n```\ncode\n```\n";
        let segments = annotate(source);
        assert!(segments.contains(&Segment {
            range: 4..17,
            kind: Kind::Markup(WORD)
        }));
        assert!(segments.contains(&Segment {
            range: 24..source.len(),
            kind: Kind::Markup(BLOCK)
        }));
        let data: serde_json::Value = serde_json::from_str(&data_json(source, &segments)).unwrap();
        assert_eq!(data["annotation"][0], serde_json::json!({"text": "Run "}));
        assert_eq!(
            data["annotation"][1],
            serde_json::json!({"markup": "`cargo biuld`", "interpretAs": "Dummy"})
        );
    }

    #[test]
    fn snake_case_and_arithmetic_stay_prose() {
        assert!(markup_texts("a snake_case word and 2 * 3 = 6").contains(&"*"));
        assert!(!markup_texts("a snake_case word").contains(&"_"));
        assert_eq!(markup_texts("_emphasis_ here"), ["_", "_"]);
        assert!(markup_texts("issue #123 stays").is_empty());
    }

    #[test]
    fn an_unclosed_fence_hides_the_rest() {
        let source = "Prose.\n```\nunterminated speling\n";
        assert_eq!(checked_text(source), "Prose.\n");
    }

    #[test]
    fn plans_cap_each_request_and_the_count() {
        let paragraph = "Word ".repeat(30) + "\n\n";
        let source = paragraph.repeat(20);
        let plan = plan(&source, 400, 3);
        assert_eq!(plan.chunks.len(), 3);
        let mut at = 0;
        for chunk in &plan.chunks {
            assert_eq!(chunk.range.start, at);
            assert!(chunk.range.len() <= 400, "{}", chunk.range.len());
            assert!(source[..chunk.range.end].ends_with("\n\n"));
            at = chunk.range.end;
        }
        assert_eq!(plan.unchecked_from, Some(at));
        let whole = super::plan(&source, MAX_CHUNK_BYTES, MAX_CHUNKS);
        assert_eq!(whole.chunks.len(), 1);
        assert_eq!(whole.unchecked_from, None);
    }

    #[test]
    fn plans_skip_code_only_parts_and_split_long_lines() {
        let source = format!("```\n{}\n```\n\nShort prose.\n", "x".repeat(900));
        let plan = plan(&source, 300, 10);
        assert_eq!(plan.chunks.len(), 1);
        assert!(source[plan.chunks[0].range.clone()].contains("Short prose."));
        let long = "ä".repeat(500);
        let plan = super::plan(&long, 301, 10);
        assert!(plan.chunks.iter().all(|c| c.range.len() <= 301));
        assert_eq!(plan.chunks.last().unwrap().range.end, long.len());
    }

    #[test]
    fn a_planned_range_keeps_the_whole_notes_markup() {
        // #3929: Edit mode sends only the changed paragraph, but a paragraph
        // inside a fence is still code, and offsets stay those of the note.
        let source = "Intro speling.\n\n```\nfenced speling\n\nstill code\n```\n\nLast teh line.\n";
        let fenced = source.find("still code").unwrap();
        let inside = plan_within(source, fenced..fenced + 10, MAX_CHUNK_BYTES, MAX_CHUNKS);
        assert!(inside.chunks.is_empty(), "{inside:?}");
        let last = source.find("Last").unwrap();
        let plan = plan_within(source, last..source.len(), MAX_CHUNK_BYTES, MAX_CHUNKS);
        assert_eq!(plan.chunks.len(), 1);
        assert_eq!(plan.chunks[0].range, last..source.len());
        assert!(plan.chunks[0].data.contains("Last teh line."));
        assert!(!plan.chunks[0].data.contains("Intro"));
        // A range ending inside a character is widened to its end.
        let text = "Ünïcode wörds\n";
        let plan = plan_within(text, 0..1, MAX_CHUNK_BYTES, MAX_CHUNKS);
        assert_eq!(plan.chunks[0].range, 0..'Ü'.len_utf8());
    }

    /// The checked text of one planned request.
    fn chunk_text(chunk: &Chunk) -> String {
        let data: serde_json::Value = serde_json::from_str(&chunk.data).unwrap();
        data["annotation"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect()
    }

    #[test]
    fn auto_detection_gets_one_request_per_writing_system() {
        // #3945: with `auto`, LanguageTool detects one language per request,
        // so a Russian paragraph and an English one in one request were
        // checked in one language only.
        let source = "# Заметка\n\nЭто праверка орфографии.\n- English item with speling\n\n\
                      Ещё строка, 2026.\n\n```\ncode\n```\nLast teh line.\n";
        let fixed = plan_languages(
            source,
            0..source.len(),
            Languages::Fixed,
            MAX_CHUNK_BYTES,
            4,
        );
        assert_eq!(fixed.chunks.len(), 1);
        let plan = plan_languages(
            source,
            0..source.len(),
            Languages::Detect,
            MAX_CHUNK_BYTES,
            4,
        );
        assert_eq!(plan.chunks.len(), 2, "{plan:?}");
        assert!(plan.chunks.iter().all(|c| c.range == (0..source.len())));
        let russian = chunk_text(&plan.chunks[0]);
        let english = chunk_text(&plan.chunks[1]);
        for line in ["Заметка", "Это праверка орфографии.", "Ещё строка, 2026."]
        {
            assert!(russian.contains(line) && !english.contains(line), "{line}");
        }
        for line in ["English item with speling", "Last teh line."] {
            assert!(english.contains(line) && !russian.contains(line), "{line}");
        }
        assert!(!russian.contains("code") && !english.contains("code"));
        // Every request still spells out the whole stretch, so LanguageTool
        // offsets map to the same note bytes.
        for chunk in &plan.chunks {
            let data: serde_json::Value = serde_json::from_str(&chunk.data).unwrap();
            let all: String = data["annotation"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["text"].as_str().or(p["markup"].as_str()).unwrap())
                .collect();
            assert_eq!(all, source);
        }
        // One writing system: one request, as before.
        let english = "First speling.\n\nSecond teh paragraph.\n";
        let plan = plan_languages(
            english,
            0..english.len(),
            Languages::Detect,
            MAX_CHUNK_BYTES,
            4,
        );
        assert_eq!(plan.chunks.len(), 1);
        assert_eq!(
            plan.chunks[0],
            super::plan(english, MAX_CHUNK_BYTES, 4).chunks[0]
        );
        // The request cap counts each writing system's request.
        let plan = plan_languages(
            source,
            0..source.len(),
            Languages::Detect,
            MAX_CHUNK_BYTES,
            1,
        );
        assert!(plan.chunks.is_empty());
        assert_eq!(plan.unchecked_from, Some(0));
        assert_eq!(Languages::of("AUTO"), Languages::Detect);
        assert_eq!(Languages::of("en-US"), Languages::Fixed);
    }

    #[test]
    fn form_carries_credentials_only_when_given() {
        let plain = form("{}", "auto", None);
        assert_eq!(
            plain.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
            ["data", "language"]
        );
        let credentials = Credentials::new(" me@example.org ", " k3y ").unwrap();
        let premium = form("{}", "en-US", Some(&credentials));
        let get = |key| {
            premium
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("username"), Some("me@example.org"));
        assert_eq!(get("apiKey"), Some("k3y"));
        assert!(!format!("{credentials:?}").contains("k3y"));
        assert!(Credentials::new("me", " ").is_none());
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        let source = "Zürich 😀 has a speling mistake.";
        let units = Utf16Offsets::new(source);
        let start = units.byte(16).unwrap();
        assert_eq!(&source[start..units.byte(23).unwrap()], "speling");
        // Inside the surrogate pair.
        assert_eq!(units.byte(8), None);
    }

    #[test]
    fn statuses_map_to_quiet_errors() {
        let range = 0..2;
        let parse = |status, retry, body| parse(status, retry, body, "Hi", &range);
        assert_eq!(
            parse(
                400,
                None,
                "Error: 'xx' is not a language code known to LanguageTool."
            ),
            Err(CheckError::BadRequest(
                "'xx' is not a language code known to LanguageTool.".into()
            ))
        );
        assert!(matches!(
            parse(403, None, "nope"),
            Err(CheckError::Unauthorized(_))
        ));
        assert_eq!(
            parse(429, Some("12"), ""),
            Err(CheckError::RateLimited(Some(Duration::from_secs(12))))
        );
        assert_eq!(
            parse(429, Some("soon"), ""),
            Err(CheckError::RateLimited(None))
        );
        assert_eq!(parse(503, None, ""), Err(CheckError::Server(503)));
        assert_eq!(parse(413, None, ""), Err(CheckError::TooLarge));
        assert_eq!(parse(302, None, ""), Err(CheckError::Status(302)));
        assert_eq!(parse(200, None, "<html>"), Err(CheckError::Response));
        let long = format!("Error: {}", "x".repeat(400));
        let CheckError::BadRequest(reason) = parse(400, None, &long).unwrap_err() else {
            panic!()
        };
        assert!(reason.chars().count() <= 161);
        for error in [
            CheckError::Timeout,
            CheckError::RateLimited(None),
            CheckError::Network("refused".into()),
        ] {
            assert!(error.status_text().starts_with("LanguageTool"));
        }
    }

    #[test]
    fn category_comes_from_the_rule_and_text_falls_back_to_the_short_message() {
        let body = r#"{"matches":[
            {"message":"","shortMessage":"Agreement","offset":0,"length":2,
             "rule":{"id":"R","issueType":"grammar","category":{"id":"GRAMMAR","name":"Grammar"}}},
            {"message":"m","offset":0,"length":2,"rule":{"id":"S"}}]}"#;
        let checked = parse(200, None, body, "Hi", &(0..2)).unwrap();
        assert_eq!(checked.matches[0].category, "Grammar");
        assert_eq!(checked.matches[0].text(), "Agreement");
        assert_eq!(checked.matches[1].category, "");
        assert_eq!(checked.matches[1].text(), "m");
    }

    #[test]
    fn out_of_range_matches_are_dropped() {
        let body = r#"{"matches":[{"message":"m","offset":1,"length":50},{"message":"ok","offset":0,"length":2}]}"#;
        let checked = parse(200, None, body, "xHi", &(1..3)).unwrap();
        assert_eq!(checked.matches.len(), 1);
        assert_eq!(checked.matches[0].range, 1..3);
    }
}
