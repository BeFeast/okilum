//! Stable `^id` block link detection, collision-free generation, and lossless
//! byte-exact insertion (#3971).

use std::collections::HashSet;
#[cfg(any(unix, windows))]
use std::ffi::OsStr;
#[cfg(any(unix, windows))]
use std::fs;
#[cfg(any(unix, windows))]
use std::path::{Component, Path, PathBuf};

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

fn is_paragraph_stop(line: &str) -> bool {
    let t = line.trim_start();
    line.trim().is_empty() || t.starts_with('#') || t.starts_with("```") || t.starts_with("~~~")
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

    // Determine the anchor line where `^id` lives or should be appended.
    let anchor = if line.text.trim_start().starts_with('#')
        || obsidian::list_item_indent(line.text).is_some()
    {
        k
    } else {
        let mut end = k;
        while end + 1 < lines.len() {
            let next_idx = end + 1;
            if code_lines.get(next_idx).copied().unwrap_or(false) {
                break;
            }
            let next = &lines[next_idx];
            if is_paragraph_stop(next.text) || obsidian::list_item_indent(next.text).is_some() {
                break;
            }
            if matches!(
                line_block_id(next, &prose_ranges),
                Some(LineBlockId::Standalone(_))
            ) {
                break;
            }
            end = next_idx;
        }
        end
    };

    // 1. Check trailing `^id` on the anchor line itself.
    if let Some(LineBlockId::Trailing(id)) = line_block_id(&lines[anchor], &prose_ranges) {
        return Ok(BlockIdPlan::Existing { id: id.to_owned() });
    }

    // 2. Check standalone `^id` line immediately following this block (with
    //    optional blank lines between the block and standalone `^id`, matching
    //    `agent_source::scan_blocks` and Obsidian).
    let mut look = anchor + 1;
    while look < lines.len() && lines[look].text.trim().is_empty() {
        look += 1;
    }
    if look < lines.len() && !code_lines.get(look).copied().unwrap_or(false) {
        if let Some(LineBlockId::Standalone(id)) = line_block_id(&lines[look], &prose_ranges) {
            return Ok(BlockIdPlan::Existing { id: id.to_owned() });
        }
    }

    // 3. No existing `^id`: generate a collision-free 6-char ID and plan a
    //    byte-exact insertion right before the line ending of `anchor`.
    let existing = collect_existing_ids(source);
    let id = generate_id_with(&existing, next_candidate);
    let insert_byte = split.body_offset + lines[anchor].end_no_eol;
    let needs_space = !lines[anchor].text.ends_with([' ', '\t']);
    let insertion = if needs_space {
        format!(" ^{id}")
    } else {
        format!("^{id}")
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
    let split = split_body(source);
    let lines = split_lines(split.body);
    let code_lines = prose::code_block_lines(split.body);
    let prose_ranges = prose::prose_spans(split.body);

    let mut first_heading: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        if line.text.trim().is_empty() || code_lines.get(idx).copied().unwrap_or(false) {
            continue;
        }
        if matches!(
            line_block_id(line, &prose_ranges),
            Some(LineBlockId::Standalone(_))
        ) {
            continue;
        }
        if line.text.trim_start().starts_with('#') {
            if first_heading.is_none() {
                first_heading = Some(split.body_offset + line.start);
            }
            continue;
        }
        return plan_at_offset(source, split.body_offset + line.start);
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
    let body_lines = split_lines(split.body);
    if let Some(line) = body_lines.get(line_idx) {
        if !line.text.trim().is_empty() {
            return Some(split.body_offset + line.start);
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
            let _ = fs::remove_file(preimage);
            Err(BlockIdError::Conflict)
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
    match dir
        .replace(name_os, expected_bytes, new_bytes)
        .map_err(|err| BlockIdError::Io(format!("replace {name}: {err}")))?
    {
        okilum_safe_write::windows_files::Replacement::Saved { preimage } => {
            let _ = fs::remove_file(preimage);
            Ok(())
        }
        okilum_safe_write::windows_files::Replacement::Conflict
        | okilum_safe_write::windows_files::Replacement::ConflictWithBackup { .. }
        | okilum_safe_write::windows_files::Replacement::ConflictAfterRestore { .. }
        | okilum_safe_write::windows_files::Replacement::ForeignFileRecovered { .. } => {
            Err(BlockIdError::Conflict)
        }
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
}
