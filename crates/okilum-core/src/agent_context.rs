//! Read-only «Copy for agent» context packets (`okilum-context/v1`, #3967).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::agent_source::{note_outline, read_fragment, read_source, AgentSourceError};
use crate::vault::{Backlink, EntryKind, Vault};

pub const PACKET_SCHEMA: &str = "okilum-context/v1";
pub const DEFAULT_TOKEN_BUDGET: u32 = 4000;

/// Deterministic token estimate for budget checks (4 UTF-8 bytes per token, rounded up).
pub fn estimate_tokens(text: &str) -> u32 {
    let bytes = text.len() as u64;
    ((bytes + 3) / 4) as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSubjectKind {
    Note,
    Fragment,
    FolderNote,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSubject {
    pub kind: ContextSubjectKind,
    pub path: String,
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub excerpt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt_truncated: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBacklinkEntry {
    pub path: String,
    pub revision: String,
    pub link: String,
    pub excerpt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt_truncated: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPacket {
    pub schema: String,
    pub vault_root: String,
    pub token_budget: u32,
    pub tokens_used: u32,
    pub truncated: bool,
    pub subjects: Vec<ContextSubject>,
    pub backlinks: Vec<ContextBacklinkEntry>,
}

#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub token_budget: u32,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            token_budget: DEFAULT_TOKEN_BUDGET,
        }
    }
}

/// Serialize a packet to compact, deterministic JSON (field order fixed by struct layout).
pub fn serialize_packet(packet: &ContextPacket) -> String {
    serde_json::to_string(packet).expect("context packet serializes")
}

pub fn build_for_note(
    vault: &Vault,
    vault_root: &str,
    path: &str,
    options: &BuildOptions,
) -> Result<String, AgentSourceError> {
    let source = read_source(vault, path)?;
    let text = source.text.as_deref().unwrap_or("");
    let mut packet = ContextPacket {
        schema: PACKET_SCHEMA.to_owned(),
        vault_root: vault_root.to_owned(),
        token_budget: options.token_budget,
        tokens_used: 0,
        truncated: false,
        subjects: vec![ContextSubject {
            kind: ContextSubjectKind::Note,
            path: path.to_owned(),
            revision: source.revision,
            address: None,
            excerpt: text.to_owned(),
            excerpt_truncated: None,
        }],
        backlinks: collect_backlinks(vault, path)?,
    };
    apply_token_budget(&mut packet);
    Ok(serialize_packet(&packet))
}

pub fn build_for_selection(
    vault: &Vault,
    vault_root: &str,
    path: &str,
    selected_markdown: &str,
    options: &BuildOptions,
) -> Result<String, AgentSourceError> {
    if selected_markdown.is_empty() {
        return build_for_note(vault, vault_root, path, options);
    }
    let source = read_source(vault, path)?;
    let full = source.text.as_deref().unwrap_or("");
    let (start, end) = find_subrange(full, selected_markdown).ok_or_else(|| {
        AgentSourceError::new(
            crate::agent_source::AgentSourceErrorCode::NotFound,
            "selection not found in note source",
        )
    })?;
    let address = address_for_range(vault, path, start, end)?;
    let excerpt = full[start..end].to_owned();
    let mut packet = ContextPacket {
        schema: PACKET_SCHEMA.to_owned(),
        vault_root: vault_root.to_owned(),
        token_budget: options.token_budget,
        tokens_used: 0,
        truncated: false,
        subjects: vec![ContextSubject {
            kind: ContextSubjectKind::Fragment,
            path: path.to_owned(),
            revision: source.revision.clone(),
            address: Some(address),
            excerpt,
            excerpt_truncated: None,
        }],
        backlinks: collect_backlinks(vault, path)?,
    };
    apply_token_budget(&mut packet);
    Ok(serialize_packet(&packet))
}

pub fn build_for_folder(
    vault: &Vault,
    vault_root: &str,
    folder: &str,
    options: &BuildOptions,
) -> Result<String, AgentSourceError> {
    let paths = immediate_markdown_notes(vault, folder);
    let mut subjects = Vec::new();
    for path in paths {
        let source = read_source(vault, &path)?;
        let text = source.text.as_deref().unwrap_or("");
        subjects.push(ContextSubject {
            kind: ContextSubjectKind::FolderNote,
            path: path.clone(),
            revision: source.revision,
            address: None,
            excerpt: text.to_owned(),
            excerpt_truncated: None,
        });
    }
    let mut backlink_paths: BTreeSet<String> = BTreeSet::new();
    let mut backlinks = Vec::new();
    for subject in &subjects {
        for bl in collect_backlinks(vault, &subject.path)? {
            if backlink_paths.insert(format!("{}|{}", bl.path, bl.link)) {
                backlinks.push(bl);
            }
        }
    }
    backlinks.sort_by(|a, b| a.path.cmp(&b.path).then(a.link.cmp(&b.link)));
    let mut packet = ContextPacket {
        schema: PACKET_SCHEMA.to_owned(),
        vault_root: vault_root.to_owned(),
        token_budget: options.token_budget,
        tokens_used: 0,
        truncated: false,
        subjects,
        backlinks,
    };
    apply_token_budget(&mut packet);
    Ok(serialize_packet(&packet))
}

fn immediate_markdown_notes(vault: &Vault, folder: &str) -> Vec<String> {
    let folder = folder.trim_end_matches('/');
    vault
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::Markdown && e.markdown_document())
        .filter(|e| {
            if folder.is_empty() {
                !e.path.contains('/')
            } else {
                let prefix = format!("{folder}/");
                e.path
                    .strip_prefix(&prefix)
                    .is_some_and(|tail| !tail.contains('/'))
            }
        })
        .map(|e| e.path.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn find_subrange(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let start = haystack.find(needle)?;
    Some((start, start + needle.len()))
}

fn address_for_range(
    vault: &Vault,
    path: &str,
    start: usize,
    end: usize,
) -> Result<String, AgentSourceError> {
    let outline = note_outline(vault, path)?;
    let mut best: Option<(usize, String)> = None;
    for block in &outline.blocks {
        let (b_start, b_end) = (block.byte_range[0], block.byte_range[1]);
        if b_start <= start && end <= b_end {
            let span = b_end - b_start;
            if best.as_ref().is_none_or(|(s, _)| span < *s) {
                best = Some((span, block.address.clone()));
            }
        }
    }
    for heading in &outline.headings {
        let (b_start, b_end) = (heading.byte_range[0], heading.byte_range[1]);
        if b_start <= start && end <= b_end {
            let span = b_end - b_start;
            if best.as_ref().is_none_or(|(s, _)| span < *s) {
                best = Some((span, heading.address.clone()));
            }
        }
    }
    best.map(|(_, addr)| addr).ok_or_else(|| {
        AgentSourceError::new(
            crate::agent_source::AgentSourceErrorCode::NotFound,
            format!("no fragment address contains selection in {path}"),
        )
    })
}

fn collect_backlinks(
    vault: &Vault,
    target: &str,
) -> Result<Vec<ContextBacklinkEntry>, AgentSourceError> {
    let mut out = Vec::new();
    for bl in vault.backlinks(target) {
        out.push(backlink_entry(vault, bl)?);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.link.cmp(&b.link)));
    Ok(out)
}

fn backlink_entry(vault: &Vault, bl: Backlink) -> Result<ContextBacklinkEntry, AgentSourceError> {
    let revision = read_source(vault, &bl.path)?.revision;
    let excerpt = bl.context_plain();
    Ok(ContextBacklinkEntry {
        path: bl.path,
        revision,
        link: bl.link,
        excerpt,
        excerpt_truncated: None,
    })
}

fn apply_token_budget(packet: &mut ContextPacket) {
    let budget = packet.token_budget;
    truncate_packet(packet, budget);
    let json = serialize_packet(packet);
    packet.tokens_used = estimate_tokens(&json);
    while packet.tokens_used > budget && shrink_packet(packet) {
        let json = serialize_packet(packet);
        packet.tokens_used = estimate_tokens(&json);
    }
    packet.truncated = packet
        .subjects
        .iter()
        .any(|s| s.excerpt_truncated == Some(true))
        || packet
            .backlinks
            .iter()
            .any(|b| b.excerpt_truncated == Some(true));
}

fn truncate_packet(packet: &mut ContextPacket, budget: u32) {
    // Deterministic excerpt limits before structural shrinking.
    let per_subject = (budget as usize).saturating_mul(3);
    for subject in &mut packet.subjects {
        truncate_field(
            &mut subject.excerpt,
            per_subject,
            &mut subject.excerpt_truncated,
        );
    }
    let per_backlink = (budget as usize).max(32);
    for backlink in &mut packet.backlinks {
        truncate_field(
            &mut backlink.excerpt,
            per_backlink,
            &mut backlink.excerpt_truncated,
        );
    }
}

fn truncate_field(text: &mut String, max_chars: usize, flag: &mut Option<bool>) {
    if text.chars().count() <= max_chars {
        return;
    }
    let mut end = 0usize;
    let mut count = 0usize;
    for (i, ch) in text.char_indices() {
        if count >= max_chars {
            break;
        }
        end = i + ch.len_utf8();
        count += 1;
    }
    text.truncate(end);
    text.push('…');
    *flag = Some(true);
}

fn shrink_packet(packet: &mut ContextPacket) -> bool {
    if packet.backlinks.pop().is_some() {
        return true;
    }
    let count = packet.subjects.len();
    if count == 0 {
        return false;
    }
    if packet.subjects[count - 1].excerpt.len() > 64 {
        let excerpt = &mut packet.subjects[count - 1].excerpt;
        let new_len = excerpt.len() / 2;
        excerpt.truncate(new_len);
        excerpt.push('…');
        packet.subjects[count - 1].excerpt_truncated = Some(true);
        return true;
    }
    if count > 1 {
        packet.subjects.pop();
        return true;
    }
    if packet.subjects[0].excerpt.len() > 8 {
        packet.subjects[0].excerpt.truncate(8);
        packet.subjects[0].excerpt.push('…');
        packet.subjects[0].excerpt_truncated = Some(true);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_source::FragmentResult;
    use std::fs;

    fn fixture_vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("target.md"),
            "# Target\n\nBody line.\n\n## Detail ^blk-1\n\nBlock body.\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("linker.md"),
            "# Linker\n\nSee [[target]] in the vault.\n",
        )
        .unwrap();
        let vault = Vault::scan(dir.path()).unwrap();
        (dir, vault)
    }

    #[test]
    fn serialization_is_deterministic_and_round_trips_fragment_addresses() {
        let (_dir, vault) = fixture_vault();
        let root = vault.root.to_string_lossy().into_owned();
        let json_a = build_for_note(&vault, &root, "target.md", &BuildOptions::default()).unwrap();
        let json_b = build_for_note(&vault, &root, "target.md", &BuildOptions::default()).unwrap();
        assert_eq!(json_a, json_b);
        let packet: ContextPacket = serde_json::from_str(&json_a).unwrap();
        assert_eq!(packet.schema, PACKET_SCHEMA);
        assert!(!packet.backlinks.is_empty());
        assert!(packet.tokens_used <= packet.token_budget);

        let selection = "Body line.";
        let json_sel = build_for_selection(
            &vault,
            &root,
            "target.md",
            selection,
            &BuildOptions::default(),
        )
        .unwrap();
        let packet_sel: ContextPacket = serde_json::from_str(&json_sel).unwrap();
        let subject = &packet_sel.subjects[0];
        let address = subject.address.as_ref().expect("fragment address");
        match read_fragment(&vault, address, &subject.path).unwrap() {
            FragmentResult::Resolved { text, .. } => assert!(text.contains(selection)),
            other => panic!("expected resolved fragment, got {other:?}"),
        }
    }

    #[test]
    fn folder_packet_lists_immediate_notes_only() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("Folder/nested")).unwrap();
        fs::write(dir.path().join("Folder/a.md"), "# A\n").unwrap();
        fs::write(dir.path().join("Folder/b.md"), "# B\n").unwrap();
        fs::write(dir.path().join("Folder/nested/c.md"), "# C\n").unwrap();
        let vault = Vault::scan(dir.path()).unwrap();
        let root = vault.root.to_string_lossy().into_owned();
        let json = build_for_folder(&vault, &root, "Folder", &BuildOptions::default()).unwrap();
        let packet: ContextPacket = serde_json::from_str(&json).unwrap();
        let paths: Vec<_> = packet.subjects.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, vec!["Folder/a.md", "Folder/b.md"]);
    }

    #[test]
    fn token_budget_truncation_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        let mut body = String::from("# Big\n\n");
        body.push_str(&"word ".repeat(10_000));
        fs::write(dir.path().join("big.md"), &body).unwrap();
        let vault = Vault::scan(dir.path()).unwrap();
        let root = vault.root.to_string_lossy().into_owned();
        let opts = BuildOptions { token_budget: 200 };
        let a = build_for_note(&vault, &root, "big.md", &opts).unwrap();
        let b = build_for_note(&vault, &root, "big.md", &opts).unwrap();
        assert_eq!(a, b);
        let packet: ContextPacket = serde_json::from_str(&a).unwrap();
        assert!(packet.truncated);
        assert!(packet.tokens_used <= 200);
    }
}
