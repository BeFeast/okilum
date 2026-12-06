//! Vault Markdown discovery and field extraction.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{mpsc, OnceLock};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

const MAX_BODY_BYTES: usize = 512 * 1024;
const EXCERPT_CHARS: usize = 320;

const KNOWN_LAYERS: &[&str] = &["inbox", "sources", "knowledge", "state", "log"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct ParsedNote {
    pub path: String,
    pub title: String,
    pub headings: String,
    pub body: String,
    pub tags: String,
    pub layer: String,
    pub area: String,
    pub excerpt: String,
    pub kind: String,
    pub citations: Vec<String>,
    pub superseded: bool,
}

/// Discover all eligible Markdown files in a vault with their (mtime, size) stamps.
pub fn scan_vault(vault_root: &Path) -> io::Result<BTreeMap<String, FileStamp>> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let opaque_roots = load_opaque_roots(vault_root);
    let (send, receive) = mpsc::channel();

    // Check every note on every sync: modifying a file need not change its directory's mtime.
    // Use a private, bounded pool so the embedded caller's work does not compete for Rayon workers.
    let pool = POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(4).build().ok());
    if let Some(pool) = pool {
        pool.scope(|scope| {
            scan_directory(Some(scope), vault_root, vault_root, &opaque_roots, &send);
        });
    } else {
        scan_directory(None, vault_root, vault_root, &opaque_roots, &send);
    }
    drop(send);
    Ok(receive.into_iter().flatten().collect())
}

fn scan_directory<'scope>(
    scope: Option<&rayon::Scope<'scope>>,
    vault_root: &'scope Path,
    directory: &Path,
    opaque_roots: &'scope [String],
    send: &'scope mpsc::Sender<Vec<(String, FileStamp)>>,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if file_type.is_dir() {
            if is_excluded_directory(&name) {
                continue;
            }
        } else if !file_type.is_file() || !name.ends_with(".md") {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(vault_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if is_opaque(&rel_str, &opaque_roots) {
            continue;
        }
        if file_type.is_dir() {
            if rel_str.ends_with("/.claude/worktrees") || rel_str == ".claude/worktrees" {
                continue;
            }
            if let Some(scope) = scope {
                scope.spawn(move |scope| {
                    scan_directory(Some(scope), vault_root, &path, opaque_roots, send);
                });
            } else {
                scan_directory(None, vault_root, &path, opaque_roots, send);
            }
        } else if !is_excluded_file(&rel_str) {
            if let Ok(meta) = entry.metadata() {
                files.push((rel_str, file_stamp(&meta)));
            }
        }
    }
    if !files.is_empty() {
        send.send(files).expect("vault scan receiver is active");
    }
}

fn load_opaque_roots(vault_root: &Path) -> Vec<String> {
    let path = vault_root.join("@Schema/opaque-roots.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_opaque(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| {
        path.strip_prefix(root.as_str())
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
    })
}

fn is_excluded_directory(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".obsidian"
            | ".trash"
            | ".stfolder"
            | ".stversions"
            | ".okilum"
            | "node_modules"
            | "worktrees"
    )
}

fn is_excluded_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let lower = name.to_ascii_lowercase();
    lower.contains(".sync-conflict-") || lower.ends_with(".tmp") || name.ends_with('~')
}

fn file_stamp(meta: &fs::Metadata) -> FileStamp {
    let (mtime_secs, mtime_nanos) = match meta.modified() {
        Ok(time) => match time.duration_since(UNIX_EPOCH) {
            Ok(dur) => (dur.as_secs() as i64, dur.subsec_nanos()),
            Err(err) => {
                let dur = err.duration();
                (-(dur.as_secs() as i64), dur.subsec_nanos())
            }
        },
        Err(_) => (0, 0),
    };
    FileStamp {
        mtime_secs,
        mtime_nanos,
        size: meta.len(),
    }
}

/// Parse a Markdown note into searchable fields.
pub fn parse_markdown(rel_path: &str, raw: &str) -> ParsedNote {
    let (fm_str, body_raw) = split_frontmatter(raw);
    let fm = fm_str.and_then(|s| serde_yaml::from_str::<serde_yaml::Value>(s).ok());

    let fm_title = fm
        .as_ref()
        .and_then(|v| v.get("title"))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let fm_area = fm
        .as_ref()
        .and_then(|v| v.get("area"))
        .and_then(serde_yaml::Value::as_str)
        .map(normalize_area)
        .filter(|s| !s.is_empty());

    let fm_tags = extract_tags(fm.as_ref());
    let kind = fm
        .as_ref()
        .and_then(|value| value.get("type"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let (first_h1, headings) = extract_headings(body_raw);
    let title = fm_title
        .or(first_h1)
        .unwrap_or_else(|| title_from_path(rel_path));

    let layer = infer_layer(rel_path);
    let area = fm_area.unwrap_or_else(|| infer_area_from_path(rel_path));

    let body = truncate_utf8(body_raw, MAX_BODY_BYTES).to_owned();
    let excerpt = make_excerpt(body_raw);
    let superseded = fm.as_ref().is_some_and(|value| {
        value.get("status").and_then(serde_yaml::Value::as_str) == Some("superseded")
            || value
                .get("superseded_by")
                .and_then(serde_yaml::Value::as_str)
                .is_some_and(|link| !link.trim().is_empty())
    }) || body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("# "))
        .and_then(|line| {
            line.split(|ch: char| !ch.is_alphanumeric())
                .find(|word| !word.is_empty())
        })
        .is_some_and(|word| word.eq_ignore_ascii_case("superseded"));
    let citations = if kind == "practice" {
        practice_citations(&body)
    } else {
        Vec::new()
    };

    ParsedNote {
        path: rel_path.to_owned(),
        title,
        headings,
        body,
        tags: fm_tags,
        layer,
        area,
        excerpt,
        kind,
        citations,
        superseded,
    }
}

// The knowledge compiler writes each thesis with a trailing vault-relative source.
fn practice_citations(body: &str) -> Vec<String> {
    let Some((_, content)) = body.split_once("<!-- knowledge-compiler:practice -->") else {
        return Vec::new();
    };
    content
        .lines()
        .skip_while(|line| *line != "## Тезисы")
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with("- "))
        .filter_map(|line| {
            let (_, target) = line.trim_end().strip_suffix("]]")?.rsplit_once(" — [[")?;
            let target = target.split(['|', '#']).next()?.trim();
            let (root, _) = target.split_once('/')?;
            if !KNOWN_LAYERS.contains(&root) {
                return None;
            }
            Some(if target.ends_with(".md") {
                target.to_owned()
            } else {
                format!("{target}.md")
            })
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let rest = if let Some(r) = raw.strip_prefix("---\n") {
        r
    } else if let Some(r) = raw.strip_prefix("---\r\n") {
        r
    } else {
        return (None, raw);
    };

    if let Some((fm, body)) = rest.split_once("\n---\n") {
        return (Some(fm), body);
    }
    if let Some((fm, body)) = rest.split_once("\r\n---\r\n") {
        return (Some(fm), body);
    }
    if let Some(fm) = rest.strip_suffix("\n---") {
        return (Some(fm), "");
    }
    (None, raw)
}

fn extract_tags(fm: Option<&serde_yaml::Value>) -> String {
    let Some(tags_val) = fm.and_then(|v| v.get("tags")) else {
        return String::new();
    };
    let mut out = Vec::new();
    match tags_val {
        serde_yaml::Value::Sequence(seq) => {
            for item in seq {
                if let Some(s) = item.as_str() {
                    let clean = s.trim().trim_start_matches('#');
                    if !clean.is_empty() {
                        out.push(clean.to_owned());
                    }
                }
            }
        }
        serde_yaml::Value::String(s) => {
            for part in s.split(|c: char| c == ',' || c.is_whitespace()) {
                let clean = part.trim().trim_start_matches('#');
                if !clean.is_empty() {
                    out.push(clean.to_owned());
                }
            }
        }
        _ => {}
    }
    out.join(" ")
}

fn extract_headings(body: &str) -> (Option<String>, String) {
    let mut first_h1 = None;
    let mut headings = Vec::new();
    let mut in_fence = false;

    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let after = &trimmed[hashes..];
            if after.starts_with(' ') || after.starts_with('\t') {
                let text = after.trim().trim_end_matches('#').trim();
                if !text.is_empty() {
                    if hashes == 1 && first_h1.is_none() {
                        first_h1 = Some(text.to_owned());
                    }
                    headings.push(text.to_owned());
                }
            }
        }
    }

    (first_h1, headings.join("\n"))
}

fn title_from_path(rel_path: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = file_name.strip_suffix(".md").unwrap_or(file_name);
    stem.replace(['-', '_'], " ")
}

fn infer_layer(rel_path: &str) -> String {
    let first = rel_path
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if KNOWN_LAYERS.contains(&first.as_str()) {
        first
    } else {
        String::new()
    }
}

fn infer_area_from_path(rel_path: &str) -> String {
    let mut parts = rel_path.split('/');
    let Some(first) = parts.next() else {
        return String::new();
    };
    let first_lower = first.to_ascii_lowercase();
    if matches!(first_lower.as_str(), "state" | "log" | "knowledge") {
        if let Some(domain) = parts.next() {
            if !domain.ends_with(".md") {
                return normalize_area(domain);
            }
        }
    }
    String::new()
}

pub fn normalize_area(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "ai-agents" | "providers" | "tools" => "ai".to_owned(),
        "omarchy" | "services" | "hardware" | "network" | "storage" | "security" => {
            "homelab".to_owned()
        }
        "scribe-service" => "dev".to_owned(),
        "performance-management" => "life".to_owned(),
        other => other.to_owned(),
    }
}

fn make_excerpt(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(EXCERPT_CHARS)
        .collect()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
