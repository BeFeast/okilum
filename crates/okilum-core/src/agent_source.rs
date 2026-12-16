//! Lossless source reading, note outline, and fragment extraction for agent tools (#3962).
//!
//! Implements the read-only `SourceRead` contract (`docs/ai-brain-contracts.md`):
//! exact file bytes with SHA-256 revision, no frontmatter stripping, link
//! rewriting, or line-ending/Unicode normalization. Invalid UTF-8 is returned
//! verbatim as base64 without a `text` field.

use std::collections::HashMap;
use std::path::{Component, Path};

use base64::{engine::general_purpose::STANDARD, Engine};
use comrak::{nodes::NodeValue, parse_document, Arena};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{document_links, note_symlink, obsidian, prose, render, vault, Resolution, Vault};

/// Structured error code for lossless source and fragment operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSourceErrorCode {
    NotFound,
    InvalidPath,
    InvalidUtf8,
    IoError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSourceError {
    pub code: AgentSourceErrorCode,
    pub message: String,
}

impl AgentSourceError {
    pub(crate) fn new(code: AgentSourceErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code_str(&self) -> &'static str {
        match self.code {
            AgentSourceErrorCode::NotFound => "not_found",
            AgentSourceErrorCode::InvalidPath => "invalid_path",
            AgentSourceErrorCode::InvalidUtf8 => "invalid_utf8",
            AgentSourceErrorCode::IoError => "io_error",
        }
    }
}

impl std::fmt::Display for AgentSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code_str(), self.message)
    }
}

impl std::error::Error for AgentSourceError {}

/// Exact source bytes and SHA-256 revision per `docs/ai-brain-contracts.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReadResult {
    pub path: String,
    pub revision: String,
    pub content_base64: String,
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A heading entry in a note's outline, with exact `[start, end)` byte range in source bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineHeading {
    pub address: String,
    pub text: String,
    pub level: u8,
    pub byte_range: [usize; 2],
}

/// A `^id` block entry in a note's outline, with exact `[start, end)` byte range in source bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineBlock {
    pub address: String,
    pub id: String,
    pub byte_range: [usize; 2],
}

/// Structural outline of a note: headings and `^id` blocks with stable addresses and byte ranges.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteOutline {
    pub path: String,
    pub revision: String,
    pub headings: Vec<OutlineHeading>,
    pub blocks: Vec<OutlineBlock>,
}

/// Result of `read_fragment`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FragmentResult {
    Resolved {
        address: String,
        path: String,
        revision: String,
        byte_range: [usize; 2],
        content_base64: String,
        text: String,
    },
    Ambiguous {
        candidates: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
}

/// Compute `sha256:<lowercase-hex>` revision over exact bytes.
pub fn bytes_revision(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn media_type_for_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown") => "text/markdown",
        Some("txt") => "text/plain",
        Some("json") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        _ => "application/octet-stream",
    }
}

fn validate_vault_relative_path(path: &str) -> Result<(), AgentSourceError> {
    if path.is_empty() || path.contains('\\') || path.starts_with('/') {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::InvalidPath,
            format!("path must be vault-relative: {path:?}"),
        ));
    }
    let rel = Path::new(path);
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::InvalidPath,
            format!("path escapes or is not a normalized vault-relative path: {path:?}"),
        ));
    }
    if vault::service_path(rel) {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::InvalidPath,
            format!("service paths cannot be read as source: {path:?}"),
        ));
    }
    Ok(())
}

fn read_exact_bytes(vault: &Vault, path: &str) -> Result<Vec<u8>, AgentSourceError> {
    validate_vault_relative_path(path)?;
    let full = vault.root.join(path);
    note_symlink::read_note_bytes(&vault.root, &full).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            AgentSourceError::new(
                AgentSourceErrorCode::NotFound,
                format!("source not found: {path}"),
            )
        } else if err
            .get_ref()
            .is_some_and(|source| source.is::<note_symlink::UnavailableNoteLink>())
            || err.kind() == std::io::ErrorKind::PermissionDenied
            || err.to_string().contains("Not a regular note file")
        {
            AgentSourceError::new(
                AgentSourceErrorCode::InvalidPath,
                format!("path cannot be read inside vault: {path} ({err})"),
            )
        } else {
            AgentSourceError::new(AgentSourceErrorCode::IoError, format!("read {path}: {err}"))
        }
    })
}

/// Read exact source bytes and SHA-256 revision for a vault-relative file.
pub fn read_source(vault: &Vault, path: &str) -> Result<SourceReadResult, AgentSourceError> {
    let bytes = read_exact_bytes(vault, path)?;
    let revision = bytes_revision(&bytes);
    let content_base64 = STANDARD.encode(&bytes);
    let text = std::str::from_utf8(&bytes).ok().map(str::to_owned);
    Ok(SourceReadResult {
        path: path.to_owned(),
        revision,
        content_base64,
        media_type: media_type_for_path(path).to_owned(),
        text,
    })
}

struct ParsedHeading {
    text: String,
    level: u8,
    start: usize,
    end: usize,
    /// Full ancestor chain from outermost ancestor down to this heading itself.
    chain: Vec<String>,
    /// Normalized lowercase segments parallel to `chain`.
    norm_chain: Vec<String>,
    address: String,
}

struct ParsedOutline {
    revision: String,
    bytes: Vec<u8>,
    headings: Vec<ParsedHeading>,
    blocks: Vec<OutlineBlock>,
}

fn body_slice_and_offset(source: &str) -> (&str, usize) {
    if let Some((_, body)) = render::split_frontmatter(source) {
        let offset = source.len() - body.len();
        (body, offset)
    } else if let Some(rest) = source.strip_prefix('\u{feff}') {
        (rest, '\u{feff}'.len_utf8())
    } else {
        (source, 0)
    }
}

fn strip_trailing_block_id(text: &str) -> String {
    let trimmed = text.trim_end();
    if let Some((prefix, id)) = trimmed.rsplit_once('^') {
        if obsidian::is_block_id(id) && prefix.ends_with([' ', '\t']) {
            return prefix.trim_end().to_owned();
        }
    }
    trimmed.to_owned()
}

fn suffix_matches(norm_chain: &[String], query_norm: &[String]) -> bool {
    if query_norm.is_empty() || query_norm.len() > norm_chain.len() {
        return false;
    }
    let start = norm_chain.len() - query_norm.len();
    norm_chain[start..] == *query_norm
}

fn parse_note_outline(vault: &Vault, path: &str) -> Result<ParsedOutline, AgentSourceError> {
    let bytes = read_exact_bytes(vault, path)?;
    let revision = bytes_revision(&bytes);
    let source = std::str::from_utf8(&bytes).map_err(|_| {
        AgentSourceError::new(
            AgentSourceErrorCode::InvalidUtf8,
            format!("note is not valid UTF-8: {path}; use read_source for exact bytes"),
        )
    })?;
    let note_prefix = path.strip_suffix(".md").unwrap_or(path);
    let (body, body_offset) = body_slice_and_offset(source);

    // 1. Parse headings via comrak so code blocks, fences, and setext headings are handled accurately.
    let arena = Arena::new();
    let root = parse_document(&arena, body, &render::comrak_options());
    let line_offsets = render::markdown_line_offsets(body);

    let mut raw_headings: Vec<(String, u8, usize)> = Vec::new();
    for node in root.descendants() {
        let data = node.data.borrow();
        let NodeValue::Heading(h) = &data.value else {
            continue;
        };
        let Some(rel_start) = data
            .sourcepos
            .start
            .line
            .checked_sub(1)
            .and_then(|idx| line_offsets.get(idx).copied())
        else {
            continue;
        };
        let text = strip_trailing_block_id(&document_links::heading_text(node));
        raw_headings.push((text, h.level, body_offset + rel_start));
    }

    // Build section end offsets and ancestor chains.
    let mut headings: Vec<ParsedHeading> = Vec::with_capacity(raw_headings.len());
    let mut stack: Vec<(u8, String)> = Vec::new();
    for (idx, (text, level, start)) in raw_headings.iter().enumerate() {
        let end = raw_headings[idx + 1..]
            .iter()
            .find(|(_, next_lvl, _)| *next_lvl <= *level)
            .map_or(bytes.len(), |(_, _, next_start)| *next_start);
        while stack.last().is_some_and(|(lvl, _)| *lvl >= *level) {
            stack.pop();
        }
        let mut chain: Vec<String> = stack.iter().map(|(_, t)| t.clone()).collect();
        chain.push(text.clone());
        let norm_chain: Vec<String> = chain
            .iter()
            .map(|s| render::normalized_heading(s))
            .collect();
        stack.push((*level, text.clone()));
        headings.push(ParsedHeading {
            text: text.clone(),
            level: *level,
            start: *start,
            end,
            chain,
            norm_chain,
            address: String::new(),
        });
    }

    // Assign minimal stable disambiguated addresses.
    let all_norm_chains: Vec<Vec<String>> = headings.iter().map(|h| h.norm_chain.clone()).collect();
    let mut duplicate_group_counts: HashMap<Vec<String>, usize> = HashMap::new();
    for (idx, h) in headings.iter_mut().enumerate() {
        let mut unique_suffix: Option<Vec<String>> = None;
        for len in 1..=h.chain.len() {
            let suffix_norm = &h.norm_chain[h.norm_chain.len() - len..];
            let count = all_norm_chains
                .iter()
                .filter(|other| suffix_matches(other, suffix_norm))
                .count();
            if count == 1 {
                unique_suffix = Some(h.chain[h.chain.len() - len..].to_vec());
                break;
            }
        }
        if let Some(suffix) = unique_suffix {
            h.address = format!("{note_prefix}#{}", suffix.join("#"));
        } else {
            // Multiple headings share the exact same ancestor chain.
            // Pick the shortest suffix that separates this exact chain from any other distinct chain.
            let mut chosen_len = h.chain.len();
            for len in 1..=h.chain.len() {
                let suffix_norm = &h.norm_chain[h.norm_chain.len() - len..];
                let only_same_chain = all_norm_chains
                    .iter()
                    .enumerate()
                    .filter(|(_, other)| suffix_matches(other, suffix_norm))
                    .all(|(other_idx, _)| all_norm_chains[other_idx] == all_norm_chains[idx]);
                if only_same_chain {
                    chosen_len = len;
                    break;
                }
            }
            let suffix = &h.chain[h.chain.len() - chosen_len..];
            let suffix_norm = h.norm_chain[h.norm_chain.len() - chosen_len..].to_vec();
            let occ = duplicate_group_counts.entry(suffix_norm).or_insert(0);
            *occ += 1;
            h.address = format!("{note_prefix}#{}#{occ}", suffix.join("#"));
        }
    }

    // 2. Scan prose lines for `^id` block markers with exact source byte ranges.
    let blocks = scan_blocks(body, body_offset, note_prefix);

    Ok(ParsedOutline {
        revision,
        bytes,
        headings,
        blocks,
    })
}

struct LineInfo<'a> {
    start: usize,
    end_no_eol: usize,
    text: &'a str,
}

fn scan_blocks(body: &str, body_offset: usize, note_prefix: &str) -> Vec<OutlineBlock> {
    let prose_ranges = prose::prose_spans(body);
    let is_prose = |off: usize| prose_ranges.iter().any(|r| r.contains(&off));

    let mut lines: Vec<LineInfo<'_>> = Vec::new();
    let mut off = 0;
    for raw_line in body.split_inclusive('\n') {
        let start = off;
        off += raw_line.len();
        let text = raw_line.trim_end_matches(['\n', '\r']);
        let end_no_eol = start + text.len();
        lines.push(LineInfo {
            start,
            end_no_eol,
            text,
        });
    }

    let blank = |l: &str| l.trim().is_empty();
    let stops = |l: &str| {
        let t = l.trim_start();
        blank(l) || t.starts_with('#') || t.starts_with("```") || t.starts_with("~~~")
    };

    let mut blocks = Vec::new();
    for (k, line) in lines.iter().enumerate() {
        let t = line.text.trim_end();
        let Some((marker, found)) = t.rsplit_once('^') else {
            continue;
        };
        if !obsidian::is_block_id(found) {
            continue;
        }
        let at_marker = line.start + marker.len();
        if !is_prose(at_marker) {
            continue;
        }
        let standalone = if marker.trim_start_matches([' ', '\t', '>']).is_empty() {
            true
        } else if marker.ends_with([' ', '\t']) {
            false
        } else {
            continue;
        };

        let (start_line, end_line) = if standalone {
            let mut end = k;
            while end > 0 && blank(lines[end - 1].text) {
                end -= 1;
            }
            if end == 0 {
                continue;
            }
            let mut start = end - 1;
            while start > 0 && !blank(lines[start - 1].text) {
                start -= 1;
            }
            (start, end)
        } else if let Some(indent) = obsidian::list_item_indent(line.text) {
            let mut end = k + 1;
            while end < lines.len() {
                let l = lines[end].text;
                if blank(l) || l.len() - l.trim_start().len() <= indent {
                    break;
                }
                end += 1;
            }
            (k, end)
        } else {
            let mut start = k;
            while start > 0 && !stops(lines[start - 1].text) && !stops(lines[start].text) {
                start -= 1;
            }
            (start, k + 1)
        };

        let byte_start = body_offset + lines[start_line].start;
        let byte_end = body_offset + lines[end_line - 1].end_no_eol;
        blocks.push(OutlineBlock {
            address: format!("{note_prefix}#^{found}"),
            id: found.to_owned(),
            byte_range: [byte_start, byte_end],
        });
    }
    blocks
}

/// Return the structural outline (headings and `^id` blocks) of a note with exact source byte ranges.
pub fn note_outline(vault: &Vault, path: &str) -> Result<NoteOutline, AgentSourceError> {
    let parsed = parse_note_outline(vault, path)?;
    Ok(NoteOutline {
        path: path.to_owned(),
        revision: parsed.revision,
        headings: parsed
            .headings
            .into_iter()
            .map(|h| OutlineHeading {
                address: h.address,
                text: h.text,
                level: h.level,
                byte_range: [h.start, h.end],
            })
            .collect(),
        blocks: parsed.blocks,
    })
}

fn unwrap_wikilink(address: &str) -> &str {
    let trimmed = address.trim();
    let inner = trimmed
        .strip_prefix("[[")
        .and_then(|s| s.strip_suffix("]]"))
        .unwrap_or(trimmed);
    let (target, _) = document_links::wiki_parts(inner);
    target
}

/// Read an addressed heading section or `^id` block from a note.
pub fn read_fragment(
    vault: &Vault,
    address: &str,
    from: &str,
) -> Result<FragmentResult, AgentSourceError> {
    let target = unwrap_wikilink(address);
    let Some((note_part, frag_part)) = target.split_once('#') else {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::NotFound,
            format!("address must include a #heading or #^block fragment: {address:?}"),
        ));
    };
    let note_part = note_part.trim();
    let frag_part = frag_part.trim();
    if frag_part.is_empty() || frag_part == "^" {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::NotFound,
            format!("fragment target is empty: {address:?}"),
        ));
    }

    let note_path = if note_part.is_empty() {
        if from.trim().is_empty() {
            return Err(AgentSourceError::new(
                AgentSourceErrorCode::NotFound,
                "same-note fragment address requires `from`",
            ));
        }
        validate_vault_relative_path(from.trim())?;
        from.trim().to_owned()
    } else {
        match vault.resolve_from(note_part, from) {
            Resolution::Resolved { path } => path,
            Resolution::Ambiguous { candidates } => {
                return Ok(FragmentResult::Ambiguous {
                    candidates,
                    path: None,
                    revision: None,
                });
            }
            Resolution::Unresolved => {
                return Err(AgentSourceError::new(
                    AgentSourceErrorCode::NotFound,
                    format!("note not found: {note_part}"),
                ));
            }
        }
    };

    let parsed = parse_note_outline(vault, &note_path)?;

    if let Some(block_id) = frag_part.strip_prefix('^') {
        let want = block_id.trim();
        let matches: Vec<&OutlineBlock> = parsed
            .blocks
            .iter()
            .filter(|b| b.id.eq_ignore_ascii_case(want))
            .collect();
        return match matches.as_slice() {
            [] => Err(AgentSourceError::new(
                AgentSourceErrorCode::NotFound,
                format!("block not found: ^{want} in {note_path}"),
            )),
            [block] => {
                let slice = &parsed.bytes[block.byte_range[0]..block.byte_range[1]];
                let text = std::str::from_utf8(slice).map_err(|_| {
                    AgentSourceError::new(
                        AgentSourceErrorCode::InvalidUtf8,
                        format!("fragment bytes are not valid UTF-8 in {note_path}"),
                    )
                })?;
                Ok(FragmentResult::Resolved {
                    address: block.address.clone(),
                    path: note_path,
                    revision: parsed.revision,
                    byte_range: block.byte_range,
                    content_base64: STANDARD.encode(slice),
                    text: text.to_owned(),
                })
            }
            many => Ok(FragmentResult::Ambiguous {
                candidates: many.iter().map(|b| b.address.clone()).collect(),
                path: Some(note_path),
                revision: Some(parsed.revision),
            }),
        };
    }

    let segments: Vec<&str> = frag_part.split('#').map(str::trim).collect();
    if segments.iter().any(|s| s.is_empty()) {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::NotFound,
            format!("invalid heading fragment: {frag_part:?}"),
        ));
    }
    let norm_segments: Vec<String> = segments
        .iter()
        .map(|s| render::normalized_heading(s))
        .collect();

    let exact_matches: Vec<&ParsedHeading> = parsed
        .headings
        .iter()
        .filter(|h| suffix_matches(&h.norm_chain, &norm_segments))
        .collect();

    let resolved = match exact_matches.as_slice() {
        [single] => Some(*single),
        many if many.len() > 1 => {
            return Ok(FragmentResult::Ambiguous {
                candidates: many.iter().map(|h| h.address.clone()).collect(),
                path: Some(note_path),
                revision: Some(parsed.revision),
            });
        }
        _ => {
            // Try trailing 1-based ordinal disambiguator (e.g. `Note#Repeat#2`).
            if norm_segments.len() >= 2 {
                if let Ok(occ) = segments[segments.len() - 1].parse::<usize>() {
                    if occ >= 1 {
                        let prefix = &norm_segments[..norm_segments.len() - 1];
                        let group: Vec<&ParsedHeading> = parsed
                            .headings
                            .iter()
                            .filter(|h| suffix_matches(&h.norm_chain, prefix))
                            .collect();
                        group.get(occ - 1).copied()
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        }
    };

    let Some(heading) = resolved else {
        return Err(AgentSourceError::new(
            AgentSourceErrorCode::NotFound,
            format!("heading not found: #{frag_part} in {note_path}"),
        ));
    };

    let slice = &parsed.bytes[heading.start..heading.end];
    let text = std::str::from_utf8(slice).map_err(|_| {
        AgentSourceError::new(
            AgentSourceErrorCode::InvalidUtf8,
            format!("fragment bytes are not valid UTF-8 in {note_path}"),
        )
    })?;
    Ok(FragmentResult::Resolved {
        address: heading.address.clone(),
        path: note_path,
        revision: parsed.revision,
        byte_range: [heading.start, heading.end],
        content_base64: STANDARD.encode(slice),
        text: text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn bom_without_frontmatter_still_recognizes_first_heading_with_exact_offset() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"\xEF\xBB\xBF# Title\r\n\r\nBody.\r\n";
        fs::write(dir.path().join("bom.md"), bytes).unwrap();
        let vault = Vault::scan(dir.path()).unwrap();

        let outline = note_outline(&vault, "bom.md").unwrap();
        assert_eq!(outline.headings.len(), 1);
        assert_eq!(outline.headings[0].address, "bom#Title");
        assert_eq!(outline.headings[0].byte_range, [3, bytes.len()]);
        assert_eq!(&bytes[3..bytes.len()], b"# Title\r\n\r\nBody.\r\n");
    }

    #[test]
    fn same_note_fragment_uses_from_path() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("n.md"), "# First\n\nHello.\n\n# Second\n").unwrap();
        let vault = Vault::scan(dir.path()).unwrap();

        let res = read_fragment(&vault, "#First", "n.md").unwrap();
        match res {
            FragmentResult::Resolved { path, text, .. } => {
                assert_eq!(path, "n.md");
                assert_eq!(text, "# First\n\nHello.\n\n");
            }
            other => panic!("expected resolved, got {other:?}"),
        }
    }
}
