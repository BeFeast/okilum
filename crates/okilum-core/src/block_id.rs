//! Stable `^id` block link detection, collision-free generation, and lossless
//! byte-exact insertion (#3971).

use std::collections::HashSet;
#[cfg(any(unix, windows))]
use std::ffi::OsStr;
#[cfg(any(unix, windows))]
use std::fs;
use std::path::PathBuf;
#[cfg(any(unix, windows))]
use std::path::{Component, Path};

use uuid::Uuid;

use crate::{agent_source, obsidian, prose, render};
#[cfg(any(unix, windows))]
use crate::{note_symlink, vault};

/// Length of newly generated alphanumeric block IDs.
pub const BLOCK_ID_LEN: usize = 6;

const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockIdError {
    InFrontmatter,
    InCodeBlock,
    EmptyLine,
    NoEligibleBlock,
    ReadOnly,
    Conflict,
    ConflictWithBackup(PathBuf),
    InvalidPath(String),
    InvalidUtf8,
    Io(String),
}

impl std::fmt::Display for BlockIdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InFrontmatter => write!(f, "Cannot link to a block inside frontmatter."),
            Self::InCodeBlock => write!(f, "Cannot attach a block ID to a code block."),
            Self::EmptyLine => {
                write!(
                    f,
                    "Place the cursor on a paragraph or block to copy a block link."
                )
            }
            Self::NoEligibleBlock => write!(f, "No linkable block found in this note."),
            Self::ReadOnly => write!(f, "This vault is read-only; cannot add a block ID."),
            Self::Conflict => {
                write!(
                    f,
                    "The note changed on disk before the block ID could be written."
                )
            }
            Self::ConflictWithBackup(path) => {
                write!(
                    f,
                    "The note changed on disk before the block ID could be written. A recovery copy is at {}",
                    path.display()
                )
            }
            Self::InvalidPath(msg) => write!(f, "Invalid note path: {msg}"),
            Self::InvalidUtf8 => write!(f, "Note is not valid UTF-8."),
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for BlockIdError {}

/// Outcome of planning a `^id` block link for a target block in a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockIdPlan {
    /// The target block already has a valid `^id`; no file write is needed.
    Existing { id: String },
    /// The target block has no `^id`; insert `insertion` at `insert_byte`.
    Insert {
        id: String,
        insert_byte: usize,
        insertion: String,
        expected_revision: String,
        new_bytes: Vec<u8>,
    },
}

impl BlockIdPlan {
    pub fn id(&self) -> &str {
        match self {
            Self::Existing { id } | Self::Insert { id, .. } => id,
        }
    }
}

/// Format a stable wikilink `[[<Note>#^<id>]]` matching `agent_source::note_outline`
/// and `agent_source::read_fragment`.
pub fn format_wikilink(vault_rel_path: &str, id: &str) -> String {
    let note = vault_rel_path.strip_suffix(".md").unwrap_or(vault_rel_path);
    format!("[[{note}#^{id}]]")
}

struct BodySplit<'a> {
    body: &'a str,
    body_offset: usize,
    has_frontmatter: bool,
}

fn split_body(source: &str) -> BodySplit<'_> {
    if let Some((_, body)) = render::split_frontmatter(source) {
        let offset = source.len() - body.len();
        BodySplit {
            body,
            body_offset: offset,
            has_frontmatter: true,
        }
    } else if let Some(rest) = source.strip_prefix('\u{feff}') {
        BodySplit {
            body: rest,
            body_offset: '\u{feff}'.len_utf8(),
            has_frontmatter: false,
        }
    } else {
        BodySplit {
            body: source,
            body_offset: 0,
            has_frontmatter: false,
        }
    }
}

struct LineInfo<'a> {
    start: usize,
    end_no_eol: usize,
    end_with_eol: usize,
    text: &'a str,
}

fn split_lines(body: &str) -> Vec<LineInfo<'_>> {
    let mut lines = Vec::new();
    let mut off = 0;
    for raw in body.split_inclusive('\n') {
        let start = off;
        off += raw.len();
        let text = raw.trim_end_matches(['\n', '\r']);
        let end_no_eol = start + text.len();
        lines.push(LineInfo {
            start,
            end_no_eol,
            end_with_eol: off,
            text,
        });
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineBlockId<'a> {
    Trailing(&'a str),
    Standalone(&'a str),
}

fn line_block_id<'a>(
    line: &LineInfo<'a>,
    prose_ranges: &[std::ops::Range<usize>],
) -> Option<LineBlockId<'a>> {
    let trimmed = line.text.trim_end();
    let (marker, found) = trimmed.rsplit_once('^')?;
    if !obsidian::is_block_id(found) {
        return None;
    }
    let at_marker = line.start + marker.len();
    if !prose_ranges.iter().any(|r| r.contains(&at_marker)) {
        return None;
    }
    if marker.trim_start_matches([' ', '\t', '>']).is_empty() {
        Some(LineBlockId::Standalone(found))
    } else if marker.ends_with([' ', '\t']) {
        Some(LineBlockId::Trailing(found))
    } else {
        None
    }
}

/// Collect all existing valid `^id` block IDs in `source` (lowercased, since
/// block ID resolution is ASCII case-insensitive).
pub fn collect_existing_ids(source: &str) -> HashSet<String> {
    let split = split_body(source);
    let prose_ranges = prose::prose_spans(split.body);
    let mut ids = HashSet::new();
    for line in split_lines(split.body) {
        if let Some(LineBlockId::Trailing(id) | LineBlockId::Standalone(id)) =
            line_block_id(&line, &prose_ranges)
        {
            ids.insert(id.to_ascii_lowercase());
        }
    }
    ids
}

fn random_candidate() -> String {
    let bytes = Uuid::new_v4();
    let raw = bytes.as_bytes();
    let mut out = String::with_capacity(BLOCK_ID_LEN);
    for &b in &raw[..BLOCK_ID_LEN] {
        out.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
    }
    out
}

/// Generate a 6-character lowercase alphanumeric block ID not in `existing_lower`.
pub fn generate_id(existing_lower: &HashSet<String>) -> String {
    generate_id_with(existing_lower, random_candidate)
}

/// Deterministic variant of [`generate_id`] for tests.
pub fn generate_id_with(
    existing_lower: &HashSet<String>,
    mut next_candidate: impl FnMut() -> String,
) -> String {
    for _ in 0..4096 {
        let candidate = next_candidate();
        if candidate.len() == BLOCK_ID_LEN
            && candidate
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && !existing_lower.contains(&candidate)
        {
            return candidate;
        }
    }
    // Unreachable in practice; fall back to random UUID bytes.
    loop {
        let candidate = random_candidate();
        if !existing_lower.contains(&candidate) {
            return candidate;
        }
    }
}

fn block_comrak_options() -> comrak::Options<'static> {
    let mut o = render::comrak_options();
    // Frontmatter has already been split out by `split_body`, so a leading `---`
    // in `body` is a thematic break or setext underline, never frontmatter.
    o.extension.front_matter_delimiter = None;
    o.extension.math_dollars = true;
    o
}

/// Scan `$$` display math block line ranges (0-based inclusive) outside code
/// blocks, matching `obsidian::rewrite_math`.
fn display_math_blocks(
    lines: &[LineInfo<'_>],
    code_lines: &[bool],
    prose_ranges: &[std::ops::Range<usize>],
) -> Vec<(usize, usize)> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if code_lines.get(i).copied().unwrap_or(false) {
            i += 1;
            continue;
        }
        let text = lines[i].text;
        let trimmed = text.trim_start();
        let indent = text.len() - trimmed.len();
        if !trimmed.starts_with("$$") {
            i += 1;
            continue;
        }
        let at = lines[i].start + indent;
        if !prose_ranges.iter().any(|r| r.contains(&at)) {
            i += 1;
            continue;
        }
        let after = &trimmed[2..];
        if let Some(end) = after.find("$$") {
            if after[end + 2..].trim().is_empty() {
                blocks.push((i, i));
                i += 1;
                continue;
            }
        } else {
            let mut closed = None;
            for (j, next) in lines.iter().enumerate().skip(i + 1) {
                if code_lines.get(j).copied().unwrap_or(false) {
                    break;
                }
                let nt = next.text.trim_start();
                if let Some(end) = nt.find("$$") {
                    if nt[end + 2..].trim().is_empty() {
                        closed = Some(j);
                    }
                    break;
                }
            }
            if let Some(end) = closed {
                blocks.push((i, end));
                i = end + 1;
                continue;
            }
            // Even an unclosed standalone `$$` fence should stop a preceding paragraph.
            if after.trim().is_empty() {
                blocks.push((i, i));
            }
        }
        i += 1;
    }
    blocks
}

fn find_code_block_at<'a>(
    node: &'a comrak::nodes::AstNode<'a>,
    line_1: usize,
) -> Option<&'a comrak::nodes::AstNode<'a>> {
    for child in node.children() {
        let pos = child.data.borrow().sourcepos;
        if pos.start.line == 0 || line_1 < pos.start.line || line_1 > pos.end.line {
            continue;
        }
        if matches!(
            child.data.borrow().value,
            comrak::nodes::NodeValue::CodeBlock(_)
        ) {
            return Some(child);
        }
        if let Some(found) = find_code_block_at(child, line_1) {
            return Some(found);
        }
    }
    None
}

fn find_comrak_block<'a>(
    node: &'a comrak::nodes::AstNode<'a>,
    line_1: usize,
) -> Option<&'a comrak::nodes::AstNode<'a>> {
    use comrak::nodes::NodeValue;
    for child in node.children() {
        let pos = child.data.borrow().sourcepos;
        if pos.start.line == 0 || line_1 < pos.start.line || line_1 > pos.end.line {
            continue;
        }
        match &child.data.borrow().value {
            NodeValue::List(_) | NodeValue::Item(_) | NodeValue::FootnoteDefinition(_) => {
                if let Some(inner) = find_comrak_block(child, line_1) {
                    return Some(inner);
                }
                return Some(child);
            }
            NodeValue::BlockQuote | NodeValue::Alert(_) => {
                if let Some(code) = find_code_block_at(child, line_1) {
                    return Some(code);
                }
                return Some(child);
            }
            _ => return Some(child),
        }
    }
    None
}

enum TargetBlock {
    /// Trailing ` ^id` on `anchor`, checking standalone `^id` after `block_end`.
    InlineTrailing { anchor: usize, block_end: usize },
    /// Standalone `^id` on its own line after a blank line following `block_end`.
    StandaloneAfter { block_end: usize },
}

fn classify_target_block(
    body: &str,
    lines: &[LineInfo<'_>],
    code_lines: &[bool],
    prose_ranges: &[std::ops::Range<usize>],
    k: usize,
) -> Result<TargetBlock, BlockIdError> {
    use comrak::nodes::{NodeHeading, NodeValue};

    let math_blocks = display_math_blocks(lines, code_lines, prose_ranges);
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, body, &block_comrak_options());
    let line_1 = k + 1;

    let Some(node) = find_comrak_block(root, line_1) else {
        if let Some(&(_, m_end)) = math_blocks.iter().find(|&&(s, e)| k >= s && k <= e) {
            return Ok(TargetBlock::StandaloneAfter { block_end: m_end });
        }
        return Err(BlockIdError::NoEligibleBlock);
    };

    let data = node.data.borrow();
    let pos = data.sourcepos;
    let start_idx = pos.start.line.saturating_sub(1).min(lines.len() - 1);
    let end_idx = pos.end.line.saturating_sub(1).min(lines.len() - 1);

    match &data.value {
        NodeValue::CodeBlock(_) => Err(BlockIdError::InCodeBlock),
        NodeValue::ThematicBreak => Err(BlockIdError::NoEligibleBlock),
        NodeValue::Table(_)
        | NodeValue::BlockQuote
        | NodeValue::Alert(_)
        | NodeValue::HtmlBlock(_) => Ok(TargetBlock::StandaloneAfter { block_end: end_idx }),
        NodeValue::Heading(NodeHeading { setext: true, .. }) => {
            // Attach to the last heading text line before the `---`/`===` underline
            // so the setext underline remains valid CommonMark.
            let anchor = end_idx.saturating_sub(1).max(start_idx);
            Ok(TargetBlock::InlineTrailing {
                anchor,
                block_end: end_idx,
            })
        }
        NodeValue::Heading(_) => Ok(TargetBlock::InlineTrailing {
            anchor: end_idx,
            block_end: end_idx,
        }),
        NodeValue::Paragraph => {
            if let Some(&(_, m_end)) = math_blocks.iter().find(|&&(s, e)| k >= s && k <= e) {
                return Ok(TargetBlock::StandaloneAfter { block_end: m_end });
            }
            let mut p_start = start_idx;
            let mut p_end = end_idx;
            for &(m_start, m_end) in &math_blocks {
                if m_start > k && m_start <= p_end {
                    p_end = p_end.min(m_start - 1);
                }
                if m_end < k && m_end >= p_start {
                    p_start = p_start.max(m_end + 1);
                }
            }
            let (scan_start, scan_end) = (p_start, p_end);
            for (idx, scan_line) in lines.iter().enumerate().take(scan_end + 1).skip(scan_start) {
                if matches!(
                    line_block_id(scan_line, prose_ranges),
                    Some(LineBlockId::Standalone(_))
                ) {
                    if idx > k {
                        p_end = p_end.min(idx - 1);
                    } else if idx < k {
                        p_start = p_start.max(idx + 1);
                    }
                }
            }
            Ok(TargetBlock::InlineTrailing {
                anchor: p_end,
                block_end: p_end,
            })
        }
        NodeValue::Item(_) | NodeValue::FootnoteDefinition(_) => Ok(TargetBlock::InlineTrailing {
            anchor: k,
            block_end: k,
        }),
        _ => Err(BlockIdError::NoEligibleBlock),
    }
}

/// Plan a block link for the block containing `cursor_byte` in `source`.
pub fn plan_at_offset(source: &str, cursor_byte: usize) -> Result<BlockIdPlan, BlockIdError> {
    plan_at_offset_with(source, cursor_byte, random_candidate)
}

/// Deterministic variant of [`plan_at_offset`] for tests.
pub fn plan_at_offset_with(
    source: &str,
    cursor_byte: usize,
    next_candidate: impl FnMut() -> String,
) -> Result<BlockIdPlan, BlockIdError> {
    let split = split_body(source);
    let cursor = cursor_byte.min(source.len());
    if split.has_frontmatter && cursor < split.body_offset {
        return Err(BlockIdError::InFrontmatter);
    }
    let rel_cursor = cursor.saturating_sub(split.body_offset);
    let lines = split_lines(split.body);
    if lines.is_empty() {
        return Err(BlockIdError::EmptyLine);
    }
    let k = lines
        .iter()
        .position(|l| rel_cursor < l.end_with_eol)
        .unwrap_or(lines.len() - 1);

    let code_lines = prose::code_block_lines(split.body);
    if code_lines.get(k).copied().unwrap_or(false) {
        return Err(BlockIdError::InCodeBlock);
    }

    let line = &lines[k];
    if line.text.trim().is_empty() {
        return Err(BlockIdError::EmptyLine);
    }

    let prose_ranges = prose::prose_spans(split.body);

    // If cursor is directly on a standalone `^id` line, reuse its ID when it
    // attaches to a preceding block.
    if let Some(LineBlockId::Standalone(id)) = line_block_id(line, &prose_ranges) {
        let has_preceding = lines[..k].iter().any(|l| !l.text.trim().is_empty());
        if has_preceding {
            return Ok(BlockIdPlan::Existing { id: id.to_owned() });
        }
    }

    let target = classify_target_block(split.body, &lines, &code_lines, &prose_ranges, k)?;
    let (check_trailing_line, block_end) = match target {
        TargetBlock::InlineTrailing { anchor, block_end } => (anchor, block_end),
        TargetBlock::StandaloneAfter { block_end } => (block_end, block_end),
    };

    // 1. Check trailing `^id` on the anchor/end line itself.
    if let Some(LineBlockId::Trailing(id)) =
        line_block_id(&lines[check_trailing_line], &prose_ranges)
    {
        return Ok(BlockIdPlan::Existing { id: id.to_owned() });
    }

    // 2. Check standalone `^id` line immediately following this block (with
    //    optional blank lines between the block and standalone `^id`, matching
    //    `agent_source::scan_blocks` and Obsidian).
    let mut look = block_end + 1;
    while look < lines.len() && lines[look].text.trim().is_empty() {
        look += 1;
    }
    if look < lines.len() && !code_lines.get(look).copied().unwrap_or(false) {
        if let Some(LineBlockId::Standalone(id)) = line_block_id(&lines[look], &prose_ranges) {
            return Ok(BlockIdPlan::Existing { id: id.to_owned() });
        }
    }

    // 3. No existing `^id`: generate a collision-free 6-char ID and plan a
    //    byte-exact insertion preserving BOM, CRLF/LF, and unrelated bytes.
    let existing = collect_existing_ids(source);
    let id = generate_id_with(&existing, next_candidate);
    let (insert_byte, insertion) = match target {
        TargetBlock::InlineTrailing { anchor, .. } => {
            let insert_byte = split.body_offset + lines[anchor].end_no_eol;
            let needs_space = !lines[anchor].text.ends_with([' ', '\t']);
            let insertion = if needs_space {
                format!(" ^{id}")
            } else {
                format!("^{id}")
            };
            (insert_byte, insertion)
        }
        TargetBlock::StandaloneAfter { block_end } => {
            let eol = if source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let end_line = &lines[block_end];
            let has_eol = end_line.end_with_eol > end_line.end_no_eol;
            let insert_byte = split.body_offset + end_line.end_with_eol;
            let insertion = if !has_eol {
                format!("{eol}{eol}^{id}")
            } else {
                match lines.get(block_end + 1) {
                    None => format!("{eol}^{id}{eol}"),
                    Some(next) if next.text.trim().is_empty() => format!("{eol}^{id}{eol}"),
                    Some(_) => format!("{eol}^{id}{eol}{eol}"),
                }
            };
            (insert_byte, insertion)
        }
    };

    let mut new_bytes = Vec::with_capacity(source.len() + insertion.len());
    new_bytes.extend_from_slice(&source.as_bytes()[..insert_byte]);
    new_bytes.extend_from_slice(insertion.as_bytes());
    new_bytes.extend_from_slice(&source.as_bytes()[insert_byte..]);

    Ok(BlockIdPlan::Insert {
        id,
        insert_byte,
        insertion,
        expected_revision: agent_source::bytes_revision(source.as_bytes()),
        new_bytes,
    })
}

/// Plan a block link for the first eligible prose block in `source` (used when
/// invoked from the command palette in Read mode with no selection or click).
/// Prefers the first non-heading prose block; falls back to the first heading.
pub fn plan_first_block(source: &str) -> Result<BlockIdPlan, BlockIdError> {
    use comrak::nodes::NodeValue;

    let split = split_body(source);
    let lines = split_lines(split.body);
    if lines.is_empty() {
        return Err(BlockIdError::NoEligibleBlock);
    }
    let prose_ranges = prose::prose_spans(split.body);
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, split.body, &block_comrak_options());

    let mut first_heading: Option<usize> = None;
    for child in root.children() {
        let pos = child.data.borrow().sourcepos;
        if pos.start.line == 0 {
            continue;
        }
        let start_idx = pos.start.line.saturating_sub(1).min(lines.len() - 1);
        match &child.data.borrow().value {
            NodeValue::CodeBlock(_) | NodeValue::ThematicBreak => continue,
            NodeValue::Heading(_) => {
                if first_heading.is_none() {
                    first_heading = Some(split.body_offset + lines[start_idx].start);
                }
            }
            NodeValue::Paragraph => {
                let end_idx = pos.end.line.saturating_sub(1).min(lines.len() - 1);
                let first_non_standalone = (start_idx..=end_idx).find(|&idx| {
                    !lines[idx].text.trim().is_empty()
                        && !matches!(
                            line_block_id(&lines[idx], &prose_ranges),
                            Some(LineBlockId::Standalone(_))
                        )
                });
                if let Some(idx) = first_non_standalone {
                    return plan_at_offset(source, split.body_offset + lines[idx].start);
                }
            }
            _ => {
                return plan_at_offset(source, split.body_offset + lines[start_idx].start);
            }
        }
    }

    if let Some(offset) = first_heading {
        return plan_at_offset(source, offset);
    }
    Err(BlockIdError::NoEligibleBlock)
}

/// Locate a selected Markdown snippet inside the body of `source`.
pub fn find_selection_offset(source: &str, selected_markdown: &str) -> Option<usize> {
    let needle = selected_markdown.trim();
    if needle.is_empty() {
        return None;
    }
    let split = split_body(source);
    if let Some(pos) = split.body.find(needle) {
        return Some(split.body_offset + pos);
    }
    let first_line = needle.lines().next()?.trim();
    if first_line.is_empty() {
        return None;
    }
    split
        .body
        .find(first_line)
        .map(|pos| split.body_offset + pos)
}

/// Map a Read-mode rendered offset (`shown_source`, `shown_offset`) back to a
/// byte offset in the raw `source`.
///
/// When `shown_source` differs from the raw note body (for example because of
/// expanded embeds or rewritten syntax), never silently map by raw line count
/// alone: verify the line text matches, or locate a unique text match, or fail
/// cleanly with `None`.
pub fn map_shown_offset_to_source(
    source: &str,
    shown_source: &str,
    shown_offset: usize,
    fallback_text: Option<&str>,
) -> Option<usize> {
    let split = split_body(source);
    if split.body == shown_source {
        return Some(split.body_offset + shown_offset.min(split.body.len()));
    }
    let clamped = shown_offset.min(shown_source.len());
    let line_idx = shown_source.as_bytes()[..clamped]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    let shown_lines = split_lines(shown_source);
    let body_lines = split_lines(split.body);

    if let Some(shown_text) = shown_lines
        .get(line_idx)
        .map(|l| l.text.trim())
        .filter(|t| !t.is_empty())
    {
        if let Some(body_line) = body_lines.get(line_idx) {
            if body_line.text.trim() == shown_text {
                return Some(split.body_offset + body_line.start);
            }
        }
        let mut matches = body_lines.iter().filter(|l| l.text.trim() == shown_text);
        if let (Some(only), None) = (matches.next(), matches.next()) {
            return Some(split.body_offset + only.start);
        }
    }
    fallback_text.and_then(|text| find_selection_offset(source, text))
}

#[cfg(any(unix, windows))]
fn split_parent_and_name(
    vault_root: &Path,
    rel_path: &str,
) -> Result<(PathBuf, String), BlockIdError> {
    if rel_path.is_empty() || rel_path.contains('\\') || rel_path.starts_with('/') {
        return Err(BlockIdError::InvalidPath(format!(
            "path must be vault-relative: {rel_path:?}"
        )));
    }
    let rel = Path::new(rel_path);
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(BlockIdError::InvalidPath(format!(
            "path escapes vault: {rel_path:?}"
        )));
    }
    if vault::service_path(rel) {
        return Err(BlockIdError::InvalidPath(format!(
            "service path cannot be modified: {rel_path:?}"
        )));
    }
    let full = vault_root.join(rel);
    let parent = full
        .parent()
        .ok_or_else(|| BlockIdError::InvalidPath(format!("missing parent for {rel_path:?}")))?
        .to_path_buf();
    let name = full
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| BlockIdError::InvalidPath(format!("missing filename for {rel_path:?}")))?
        .to_owned();
    Ok((parent, name))
}

/// Apply a [`BlockIdPlan`] to a vault file through the lossless, revision-checked
/// atomic write path (`okilum-write-authority` + `okilum-safe-write`).
///
/// - When `plan` is [`BlockIdPlan::Existing`], does not touch disk.
/// - When `plan` is [`BlockIdPlan::Insert`], verifies the file's exact SHA-256
///   revision before replacing atomically; returns [`BlockIdError::Conflict`]
///   without modifying the file if it changed concurrently.
#[cfg(any(unix, windows))]
pub fn apply_plan_to_vault_file(
    vault_root: &Path,
    rel_path: &str,
    plan: &BlockIdPlan,
) -> Result<String, BlockIdError> {
    let BlockIdPlan::Insert {
        id,
        expected_revision,
        new_bytes,
        ..
    } = plan
    else {
        return Ok(plan.id().to_owned());
    };

    let (parent_path, name) = split_parent_and_name(vault_root, rel_path)?;
    let _admission = okilum_write_authority::operation(vault_root)
        .map_err(|err| BlockIdError::Io(format!("writer authority unavailable: {err}")))?;

    let full = vault_root.join(rel_path);
    let current_bytes = note_symlink::read_note_bytes(vault_root, &full)
        .map_err(|err| BlockIdError::Io(format!("read {rel_path}: {err}")))?;
    if agent_source::bytes_revision(&current_bytes) != *expected_revision {
        return Err(BlockIdError::Conflict);
    }

    atomic_replace(&parent_path, &name, &current_bytes, new_bytes)?;
    Ok(id.clone())
}

#[cfg(unix)]
fn atomic_replace(
    parent_path: &Path,
    name: &str,
    expected_bytes: &[u8],
    new_bytes: &[u8],
) -> Result<(), BlockIdError> {
    let dir = okilum_safe_write::unix_files::Directory::open(parent_path)
        .map_err(|err| BlockIdError::Io(format!("open parent directory: {err}")))?;
    let name_os = OsStr::new(name);
    let identity = dir
        .regular_file_identity(name_os)
        .map_err(|err| BlockIdError::Io(format!("inspect {name}: {err}")))?;
    let Some(prepared) = dir
        .prepare_replace(parent_path, name_os, identity, expected_bytes, new_bytes)
        .map_err(|err| BlockIdError::Io(format!("prepare replace {name}: {err}")))?
    else {
        return Err(BlockIdError::Conflict);
    };
    match prepared
        .commit()
        .map_err(|err| BlockIdError::Io(format!("commit replace {name}: {err}")))?
    {
        okilum_safe_write::unix_files::Replacement::Saved { preimage } => {
            let _ = fs::remove_file(preimage);
            Ok(())
        }
        okilum_safe_write::unix_files::Replacement::Conflict => Err(BlockIdError::Conflict),
        okilum_safe_write::unix_files::Replacement::ConflictWithBackup { preimage } => {
            Err(BlockIdError::ConflictWithBackup(preimage))
        }
    }
}

#[cfg(windows)]
fn atomic_replace(
    parent_path: &Path,
    name: &str,
    expected_bytes: &[u8],
    new_bytes: &[u8],
) -> Result<(), BlockIdError> {
    let dir = okilum_safe_write::windows_files::Directory::open(parent_path)
        .map_err(|err| BlockIdError::Io(format!("open parent directory: {err}")))?;
    let name_os = OsStr::new(name);
    // `Directory::replace` is test-support only; release builds use the
    // production prepare/commit pair it delegates to.
    let Some(plan) = dir
        .prepare_replace(name_os, expected_bytes, new_bytes)
        .map_err(|err| BlockIdError::Io(format!("prepare replace {name}: {err}")))?
    else {
        return Err(BlockIdError::Conflict);
    };
    match plan
        .commit()
        .map_err(|err| BlockIdError::Io(format!("commit replace {name}: {err}")))?
    {
        okilum_safe_write::windows_files::Replacement::Saved { preimage } => {
            let _ = fs::remove_file(preimage);
            Ok(())
        }
        okilum_safe_write::windows_files::Replacement::Conflict => Err(BlockIdError::Conflict),
        okilum_safe_write::windows_files::Replacement::ConflictWithBackup { preimage }
        | okilum_safe_write::windows_files::Replacement::ConflictAfterRestore {
            recovery: preimage,
        }
        | okilum_safe_write::windows_files::Replacement::ForeignFileRecovered {
            recovery: preimage,
        } => Err(BlockIdError::ConflictWithBackup(preimage)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_source::{note_outline, read_fragment, FragmentResult};
    use crate::Vault;

    #[test]
    fn detects_existing_trailing_block_id_without_modifying() {
        let src = "# Title\n\nParagraph text. ^abc123\n\nNext.\n";
        let offset = src.find("Paragraph").unwrap();
        let plan = plan_at_offset(src, offset).unwrap();
        assert_eq!(
            plan,
            BlockIdPlan::Existing {
                id: "abc123".to_owned()
            }
        );
    }

    #[test]
    fn detects_existing_id_on_multiline_paragraph_and_standalone_line() {
        let src = "Line one of para.\nLine two of para. ^p42\n\nSecond para.\n\n^stand-1\n";
        let off1 = src.find("Line one").unwrap();
        assert_eq!(
            plan_at_offset(src, off1).unwrap(),
            BlockIdPlan::Existing {
                id: "p42".to_owned()
            }
        );

        let off2 = src.find("Second para").unwrap();
        assert_eq!(
            plan_at_offset(src, off2).unwrap(),
            BlockIdPlan::Existing {
                id: "stand-1".to_owned()
            }
        );

        let off_standalone = src.find("^stand-1").unwrap();
        assert_eq!(
            plan_at_offset(src, off_standalone).unwrap(),
            BlockIdPlan::Existing {
                id: "stand-1".to_owned()
            }
        );
    }

    #[test]
    fn ignores_invalid_or_inline_code_carets() {
        let src = "Math x^2 and `inline ^fake12` here.\n";
        let mut seq = ["fresh1"].into_iter();
        let plan = plan_at_offset_with(src, 0, || seq.next().unwrap().to_owned()).unwrap();
        match plan {
            BlockIdPlan::Insert { id, new_bytes, .. } => {
                assert_eq!(id, "fresh1");
                assert_eq!(
                    String::from_utf8(new_bytes).unwrap(),
                    "Math x^2 and `inline ^fake12` here. ^fresh1\n"
                );
            }
            other => panic!("expected Insert, got {other:?}"),
        }
    }

    #[test]
    fn generates_collision_free_six_char_alphanumeric_id() {
        let src = "First ^aaa111\n\nSecond ^BBB222\n\nThird block.\n";
        let offset = src.find("Third").unwrap();
        let mut candidates = ["aaa111", "bbb222", "c3d4e5"].into_iter();
        let plan =
            plan_at_offset_with(src, offset, || candidates.next().unwrap().to_owned()).unwrap();
        match plan {
            BlockIdPlan::Insert { id, .. } => assert_eq!(id, "c3d4e5"),
            other => panic!("expected Insert, got {other:?}"),
        }

        // Default random generator produces 6-char lowercase alphanumeric IDs.
        let existing = collect_existing_ids(src);
        let generated = generate_id(&existing);
        assert_eq!(generated.len(), BLOCK_ID_LEN);
        assert!(generated
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
        assert!(!existing.contains(&generated));
    }

    #[test]
    fn byte_exact_insertion_preserves_crlf_bom_frontmatter_and_unrelated_bytes() {
        let src = "\u{feff}---\r\ntitle: Test\r\ntags: [a, b]\r\n---\r\n# Heading\r\n\r\nFirst line\r\nSecond line.\r\n\r\nTrailing — café.\r\n";
        let offset = src.find("First line").unwrap();
        let mut seq = ["xy90ab"].into_iter();
        let plan = plan_at_offset_with(src, offset, || seq.next().unwrap().to_owned()).unwrap();
        let BlockIdPlan::Insert {
            id,
            insert_byte,
            insertion,
            new_bytes,
            ..
        } = plan
        else {
            panic!("expected Insert");
        };
        assert_eq!(id, "xy90ab");
        assert_eq!(insertion, " ^xy90ab");
        let expected = "\u{feff}---\r\ntitle: Test\r\ntags: [a, b]\r\n---\r\n# Heading\r\n\r\nFirst line\r\nSecond line. ^xy90ab\r\n\r\nTrailing — café.\r\n";
        assert_eq!(new_bytes, expected.as_bytes());
        assert_eq!(
            &src.as_bytes()[..insert_byte],
            &expected.as_bytes()[..insert_byte]
        );
        assert_eq!(
            &src.as_bytes()[insert_byte..],
            &expected.as_bytes()[insert_byte + insertion.len()..]
        );
    }

    #[test]
    fn refuses_frontmatter_fenced_code_indented_code_and_blank_lines() {
        let src = "---\ntitle: FM\n---\n\n```rust\nlet x = 1;\n```\n\n    indented code\n\nReal paragraph.\n";
        assert_eq!(
            plan_at_offset(src, src.find("title: FM").unwrap()),
            Err(BlockIdError::InFrontmatter)
        );
        assert_eq!(
            plan_at_offset(src, src.find("let x = 1").unwrap()),
            Err(BlockIdError::InCodeBlock)
        );
        assert_eq!(
            plan_at_offset(src, src.find("```rust").unwrap()),
            Err(BlockIdError::InCodeBlock)
        );
        assert_eq!(
            plan_at_offset(src, src.find("indented code").unwrap()),
            Err(BlockIdError::InCodeBlock)
        );
        assert_eq!(
            plan_at_offset(src, src.find("\n\nReal").unwrap() + 1),
            Err(BlockIdError::EmptyLine)
        );
        assert!(plan_at_offset(src, src.find("Real paragraph").unwrap()).is_ok());
    }

    #[test]
    fn list_item_inserts_on_item_line_and_eof_without_newline_stays_lossless() {
        let list_src = "- item one\n- item two\n";
        let mut seq = ["lst123"].into_iter();
        let plan = plan_at_offset_with(list_src, list_src.find("item one").unwrap(), || {
            seq.next().unwrap().to_owned()
        })
        .unwrap();
        let BlockIdPlan::Insert { new_bytes, .. } = plan else {
            panic!("expected Insert");
        };
        assert_eq!(
            String::from_utf8(new_bytes).unwrap(),
            "- item one ^lst123\n- item two\n"
        );

        let eof_src = "No trailing newline";
        let mut seq2 = ["eof999"].into_iter();
        let plan2 = plan_at_offset_with(eof_src, 3, || seq2.next().unwrap().to_owned()).unwrap();
        let BlockIdPlan::Insert { new_bytes, .. } = plan2 else {
            panic!("expected Insert");
        };
        assert_eq!(
            String::from_utf8(new_bytes).unwrap(),
            "No trailing newline ^eof999"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn round_trip_with_note_outline_read_fragment_and_conflict_check() {
        let dir = tempfile::tempdir().unwrap();
        let notes_dir = dir.path().join("Notes");
        fs::create_dir_all(&notes_dir).unwrap();
        let rel = "Notes/target.md";
        let initial =
            "\u{feff}---\r\ntitle: Target\r\n---\r\n# Target\r\n\r\nParagraph for linking.\r\n";
        fs::write(dir.path().join(rel), initial.as_bytes()).unwrap();

        let offset = initial.find("Paragraph for linking").unwrap();
        let plan = plan_at_offset(initial, offset).unwrap();
        let id = apply_plan_to_vault_file(dir.path(), rel, &plan).unwrap();
        let link = format_wikilink(rel, &id);
        assert_eq!(link, format!("[[Notes/target#^{id}]]"));

        // Verify disk bytes preserved BOM, frontmatter, and CRLF.
        let on_disk = fs::read(dir.path().join(rel)).unwrap();
        let expected_disk = format!(
            "\u{feff}---\r\ntitle: Target\r\n---\r\n# Target\r\n\r\nParagraph for linking. ^{id}\r\n"
        );
        assert_eq!(on_disk, expected_disk.as_bytes());

        // Verify note_outline and read_fragment resolve the exact wikilink.
        let vault = Vault::scan(dir.path()).unwrap();
        let outline = note_outline(&vault, rel).unwrap();
        assert_eq!(outline.blocks.len(), 1);
        assert_eq!(outline.blocks[0].id, id);
        assert_eq!(outline.blocks[0].address, format!("Notes/target#^{id}"));

        let frag = read_fragment(&vault, &link, "").unwrap();
        match frag {
            FragmentResult::Resolved {
                address,
                path,
                text,
                ..
            } => {
                assert_eq!(address, format!("Notes/target#^{id}"));
                assert_eq!(path, rel);
                assert_eq!(text, format!("Paragraph for linking. ^{id}"));
            }
            other => panic!("expected Resolved, got {other:?}"),
        }

        // Re-running on the updated note reuses the exact same ID without modifying bytes.
        let updated_str = String::from_utf8(on_disk.clone()).unwrap();
        let second_plan = plan_at_offset(&updated_str, offset).unwrap();
        assert_eq!(second_plan, BlockIdPlan::Existing { id: id.clone() });
        let id2 = apply_plan_to_vault_file(dir.path(), rel, &second_plan).unwrap();
        assert_eq!(id2, id);
        assert_eq!(fs::read(dir.path().join(rel)).unwrap(), on_disk);

        // Stale revision conflict is refused without overwriting.
        let stale_err = apply_plan_to_vault_file(dir.path(), rel, &plan).unwrap_err();
        assert_eq!(stale_err, BlockIdError::Conflict);
        assert_eq!(fs::read(dir.path().join(rel)).unwrap(), on_disk);
    }

    #[test]
    fn setext_heading_attaches_id_to_heading_text_not_underline() {
        let src = "Setext Title\n---\n\nBody paragraph.\n";
        for needle in ["Setext Title", "---"] {
            let offset = src.find(needle).unwrap();
            let mut seq = ["set123"].into_iter();
            let plan = plan_at_offset_with(src, offset, || seq.next().unwrap().to_owned()).unwrap();
            let BlockIdPlan::Insert { id, new_bytes, .. } = plan else {
                panic!("expected Insert for {needle}");
            };
            assert_eq!(id, "set123");
            let updated = String::from_utf8(new_bytes).unwrap();
            assert_eq!(updated, "Setext Title ^set123\n---\n\nBody paragraph.\n");

            // Confirm comrak still parses it as a setext heading, not a paragraph.
            let arena = comrak::Arena::new();
            let root = comrak::parse_document(&arena, &updated, &render::comrak_options());
            let first = root.first_child().unwrap();
            assert!(
                matches!(
                    first.data.borrow().value,
                    comrak::nodes::NodeValue::Heading(comrak::nodes::NodeHeading {
                        setext: true,
                        ..
                    })
                ),
                "expected setext heading, got {:?}",
                first.data.borrow().value
            );

            // Re-running on updated note reuses the existing ID.
            assert_eq!(
                plan_at_offset(&updated, updated.find(needle).unwrap()).unwrap(),
                BlockIdPlan::Existing {
                    id: "set123".to_owned()
                }
            );
        }
    }

    #[test]
    fn paragraph_stops_before_thematic_break_blockquote_table_math_and_html() {
        let cases = [
            (
                "thematic ***",
                "Para line.\n***\n",
                "Para line. ^p00001\n***\n",
            ),
            (
                "thematic ___",
                "Para line.\n___\n",
                "Para line. ^p00001\n___\n",
            ),
            (
                "blockquote",
                "Para line.\n> Quoted line\n",
                "Para line. ^p00001\n> Quoted line\n",
            ),
            (
                "gfm table",
                "Para line.\n| a | b |\n| - | - |\n| 1 | 2 |\n",
                "Para line. ^p00001\n| a | b |\n| - | - |\n| 1 | 2 |\n",
            ),
            (
                "display math",
                "Para line.\n$$\na + b\n$$\n",
                "Para line. ^p00001\n$$\na + b\n$$\n",
            ),
            (
                "html block",
                "Para line.\n<div>\nhello\n</div>\n",
                "Para line. ^p00001\n<div>\nhello\n</div>\n",
            ),
        ];

        for (label, src, expected) in cases {
            let mut seq = ["p00001"].into_iter();
            let plan = plan_at_offset_with(src, 0, || seq.next().unwrap().to_owned())
                .unwrap_or_else(|e| panic!("{label}: unexpected error {e:?}"));
            let BlockIdPlan::Insert { new_bytes, .. } = plan else {
                panic!("{label}: expected Insert");
            };
            assert_eq!(
                String::from_utf8(new_bytes).unwrap(),
                expected,
                "case {label}"
            );
        }

        // Thematic break itself is refused.
        let hr = "Para.\n\n***\n";
        assert_eq!(
            plan_at_offset(hr, hr.find("***").unwrap()),
            Err(BlockIdError::NoEligibleBlock)
        );
    }

    #[test]
    fn table_blockquote_callout_math_and_html_use_standalone_block_id() {
        let cases = [
            (
                "table",
                "| a | b |\n| - | - |\n| 1 | 2 |\n",
                "| 1 | 2 |",
                "| a | b |\n| - | - |\n| 1 | 2 |\n\n^blk001\n",
            ),
            (
                "blockquote",
                "> Line one\n> Line two\n",
                "Line one",
                "> Line one\n> Line two\n\n^blk001\n",
            ),
            (
                "callout",
                "> [!note] Info\n> Details here\n",
                "Details",
                "> [!note] Info\n> Details here\n\n^blk001\n",
            ),
            (
                "display math",
                "$$\nx^2 + y^2\n$$\n",
                "x^2",
                "$$\nx^2 + y^2\n$$\n\n^blk001\n",
            ),
            (
                "html block",
                "<div>\nhello\n</div>\n",
                "hello",
                "<div>\nhello\n</div>\n\n^blk001\n",
            ),
            (
                "blockquote before blank",
                "> Quoted\n\nNext paragraph.\n",
                "Quoted",
                "> Quoted\n\n^blk001\n\nNext paragraph.\n",
            ),
            (
                "math before non-blank",
                "$$\nx + y\n$$\nNext paragraph.\n",
                "x + y",
                "$$\nx + y\n$$\n\n^blk001\n\nNext paragraph.\n",
            ),
            (
                "table crlf",
                "| a | b |\r\n| - | - |\r\n| 1 | 2 |\r\n\r\nAfter.\r\n",
                "| 1 | 2 |",
                "| a | b |\r\n| - | - |\r\n| 1 | 2 |\r\n\r\n^blk001\r\n\r\nAfter.\r\n",
            ),
        ];

        for (label, src, needle, expected) in cases {
            let offset = src.find(needle).unwrap();
            let mut seq = ["blk001"].into_iter();
            let plan = plan_at_offset_with(src, offset, || seq.next().unwrap().to_owned())
                .unwrap_or_else(|e| panic!("{label}: unexpected error {e:?}"));
            let BlockIdPlan::Insert { id, new_bytes, .. } = plan else {
                panic!("{label}: expected Insert");
            };
            assert_eq!(id, "blk001", "case {label}");
            let updated = String::from_utf8(new_bytes).unwrap();
            assert_eq!(updated, expected, "case {label}");

            // Re-running on updated note reuses the standalone ID.
            assert_eq!(
                plan_at_offset(&updated, updated.find(needle).unwrap()).unwrap(),
                BlockIdPlan::Existing {
                    id: "blk001".to_owned()
                },
                "reuse case {label}"
            );
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn round_trip_r1_blocks_with_note_outline_and_read_fragment() {
        let dir = tempfile::tempdir().unwrap();
        let rel = "r1.md";
        let initial = "\
Setext Heading
---

Paragraph before hr.
***

| col1 | col2 |
| --- | --- |
| val1 | val2 |

> [!note] Callout
> Callout body

$$
e^{i\\pi} + 1 = 0
$$

<div>
html content
</div>
";
        fs::write(dir.path().join(rel), initial.as_bytes()).unwrap();

        let targets = [
            ("Setext Heading", true, "Setext Heading"),
            ("Paragraph before hr.", true, "Paragraph before hr."),
            (
                "| val1 | val2 |",
                false,
                "| col1 | col2 |\n| --- | --- |\n| val1 | val2 |",
            ),
            ("Callout body", false, "> [!note] Callout\n> Callout body"),
            ("e^{i\\pi}", false, "$$\ne^{i\\pi} + 1 = 0\n$$"),
            ("html content", false, "<div>\nhtml content\n</div>"),
        ];

        let mut ids = Vec::new();
        for (needle, _, _) in &targets {
            let current = fs::read_to_string(dir.path().join(rel)).unwrap();
            let offset = current.find(needle).unwrap();
            let plan = plan_at_offset(&current, offset).unwrap();
            let id = apply_plan_to_vault_file(dir.path(), rel, &plan).unwrap();
            ids.push(id);
        }

        let vault = Vault::scan(dir.path()).unwrap();
        let outline = note_outline(&vault, rel).unwrap();
        assert_eq!(outline.blocks.len(), targets.len());

        for ((_, trailing, expected_body), id) in targets.iter().zip(ids.iter()) {
            let link = format_wikilink(rel, id);
            let frag = read_fragment(&vault, &link, "").unwrap();
            let expected_text = if *trailing {
                format!("{expected_body} ^{id}")
            } else {
                (*expected_body).to_owned()
            };
            match frag {
                FragmentResult::Resolved { text, .. } => {
                    assert_eq!(text, expected_text, "link {link} resolved mismatch");
                }
                other => panic!("link {link}: expected Resolved, got {other:?}"),
            }
        }
    }

    #[test]
    fn map_shown_offset_does_not_silently_map_to_wrong_block_when_lines_shift() {
        let source = "# Title\n\n![[embed]]\n\nLocal target paragraph.\n\nOther paragraph.\n";
        let shown =
            "# Title\n\nEmbedded line 1.\nEmbedded line 2.\nEmbedded line 3.\n\nLocal target paragraph.\n\nOther paragraph.\n";

        // Clicking inside an expanded embed line must NOT map to an unrelated
        // body line at the same line index.
        let embed_off = shown.find("Embedded line 2.").unwrap();
        assert_eq!(
            map_shown_offset_to_source(source, shown, embed_off, Some("Embedded line 2.")),
            None
        );

        // Clicking on a shifted real body paragraph must map to THAT paragraph,
        // not the wrong line at the shifted index.
        let target_off = shown.find("Local target paragraph.").unwrap();
        let mapped = map_shown_offset_to_source(source, shown, target_off, None).unwrap();
        assert_eq!(mapped, source.find("Local target paragraph.").unwrap());
    }

    #[test]
    fn conflict_with_backup_displays_recovery_path_and_plan_first_block_skips_hr() {
        let err = BlockIdError::ConflictWithBackup(PathBuf::from("/vault/.recovery-copy.md"));
        assert!(err.to_string().contains("/vault/.recovery-copy.md"));

        let src = "Setext Heading\n---\n\n***\n\nFirst body para.\n";
        let plan = plan_first_block(src).unwrap();
        let BlockIdPlan::Insert { new_bytes, id, .. } = plan else {
            panic!("expected Insert");
        };
        assert_eq!(
            String::from_utf8(new_bytes).unwrap(),
            format!("Setext Heading\n---\n\n***\n\nFirst body para. ^{id}\n")
        );
    }
}
