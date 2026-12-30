//! Document link syntax and navigation intent shared by all reader surfaces.
//! Comrak defines syntax; byte ranges refer to the untouched authored source.
mod indexed;
mod local_files;
pub use indexed::IndexedResolver;
mod paths;
pub mod prepared;
pub(crate) use paths::{fallback_after_strict, fallback_links};
pub use paths::{markdown_path, parse_in_vault};

use crate::{render, Resolution, Vault};
use comrak::{
    nodes::{AstNode, NodeValue},
    parse_document, Arena,
};
use std::{borrow::Cow, ops::Range};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLink {
    pub range: Range<usize>,
    /// False when the range Comrak reported could not be verified (#650).
    /// The link's target still counts, but its range must not be used to
    /// edit or mark the source.
    pub exact_range: bool,
    pub label: String,
    pub title: String,
    pub target: String,
    pub wiki: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Note {
        path: String,
        heading: Option<String>,
    },
    External(String),
    Unsupported(&'static str),
}

/// Decode exactly once, after splitting the authored fragment delimiter.
pub fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(a), Some(b)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push((a * 16 + b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_owned())
}

/// Escape transport delimiters too: a literal `%23` filename must round-trip.
pub fn encode(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || "/-._~".contains(ch) || !ch.is_ascii() {
            out.push(ch);
        } else {
            for byte in ch.to_string().bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

/// Image types supported by Reader and managed opaque-byte preview.
pub fn image_media_type(path: &str) -> Option<&'static str> {
    match std::path::Path::new(path)
        .extension()?
        .to_str()?
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

/// Protocols the desktop Reader can hand to the system URL handler.
pub fn is_external_url(target: &str) -> bool {
    target.split_once(':').is_some_and(|(scheme, _)| {
        ["http", "https", "mailto", "tel", "ftp"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    })
}

pub fn destination(target: &str, wiki: bool) -> Destination {
    if !wiki && is_external_url(target) {
        return Destination::External(target.into());
    }
    let (path, fragment) = target
        .split_once('#')
        .map_or((target, None), |(p, f)| (p, Some(f)));
    let path = if wiki {
        path.trim().to_owned()
    } else {
        decode(path)
    };
    let heading = fragment.map(|f| {
        if wiki {
            f.trim().to_owned()
        } else {
            decode(f).trim().to_owned()
        }
    });
    // `note#^id` lands on a block (#651); a `^` in the path is not Obsidian's.
    if path.contains('^') {
        return Destination::Unsupported("Block references are not supported.");
    }
    if heading.as_ref().is_some_and(String::is_empty) {
        return Destination::Unsupported("The heading target is empty.");
    }
    if heading.as_deref() == Some("^") {
        return Destination::Unsupported("The block target is empty.");
    }
    if !wiki && (path.contains(':') || path.contains('\\') || path.starts_with('!')) {
        return Destination::Unsupported("This URI or filesystem link is not supported.");
    }
    if !wiki && !path.is_empty() && !path.to_lowercase().ends_with(".md") {
        return Destination::Unsupported("Links open notes, existing folders, and files that have an extension. Files without an extension can’t be opened from a link.");
    }
    if path.is_empty() && heading.is_none() {
        return Destination::Unsupported("This link has no destination.");
    }
    Destination::Note { path, heading }
}

/// Obsidian permits the alias delimiter to be raw or table-escaped.
/// Only the backslash immediately protecting that delimiter is removed.
pub(crate) fn wiki_parts(inner: &str) -> (&str, Option<&str>) {
    match inner.split_once('|') {
        Some((target, alias)) => (
            target.strip_suffix('\\').unwrap_or(target).trim(),
            Some(alias.trim()),
        ),
        None => (inner.trim(), None),
    }
}

/// Comrak splits table cells before parsing wiki links. Hide alias delimiters
/// from that pass without moving a single byte offset: link ranges still refer
/// to canonical source, including Unicode and escaped delimiters. The original
/// target/label are recovered from the authored span below, never from the mask.
pub(crate) fn wiki_parse_source(source: &str) -> String {
    wiki_parse_source_cow(source).into_owned()
}

pub(crate) fn wiki_parse_source_cow(source: &str) -> Cow<'_, str> {
    if !source.contains("[[") || !source.contains('|') {
        return Cow::Borrowed(source);
    }
    let mut masked = None;
    static WIKI: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\[\[([^\[\]\r\n]+)\]\]").unwrap());
    for prose in crate::prose::prose_spans(source) {
        for found in WIKI.find_iter(&source[prose.clone()]) {
            let start = prose.start + found.start();
            let end = prose.start + found.end();
            for at in start..end {
                if source.as_bytes()[at] == b'|' {
                    let bytes = masked.get_or_insert_with(|| source.as_bytes().to_vec());
                    bytes[at] = b'_';
                    if at > start && bytes[at - 1] == b'\\' {
                        bytes[at - 1] = b'_';
                    }
                }
            }
        }
    }
    match masked {
        Some(bytes) => {
            Cow::Owned(String::from_utf8(bytes).expect("only ASCII separators replaced"))
        }
        None => Cow::Borrowed(source),
    }
}

pub fn parse(source: &str) -> Vec<ParsedLink> {
    crate::open_diagnostics::count("link_parse_bytes", source.len());
    let arena = Arena::new();
    let parse_source = wiki_parse_source_cow(source);
    let root = {
        let _phase = crate::open_diagnostics::phase("parse");
        parse_document(&arena, &parse_source, &render::comrak_options())
    };
    let lines = render::markdown_line_offsets(source);
    links_from_ast(root, source, &parse_source, &lines)
}

pub(crate) fn links_from_ast<'a>(
    root: &'a AstNode<'a>,
    source: &str,
    parse_source: &str,
    lines: &[usize],
) -> Vec<ParsedLink> {
    root.descendants()
        .filter_map(|node| {
            let data = node.data.borrow();
            let (target, title, wiki) = match &data.value {
                NodeValue::Link(link) => (link.url.clone(), link.title.clone(), false),
                NodeValue::WikiLink(link) => (link.url.clone(), String::new(), true),
                _ => return None,
            };
            if node
                .ancestors()
                .skip(1)
                .any(|n| matches!(n.data.borrow().value, NodeValue::Image(_)))
            {
                return None;
            }
            let pos = data.sourcepos;
            let start = lines
                .get(pos.start.line.checked_sub(1)?)?
                .checked_add(pos.start.column.checked_sub(1)?)?;
            let end = lines
                .get(pos.end.line.checked_sub(1)?)?
                .checked_add(pos.end.column)?;
            let checked =
                checked_link_end(node, parse_source, lines, start..end, wiki, &target, &title);
            let exact_range = checked.is_some();
            let end = checked.unwrap_or(end);
            let authored = source.get(start..end)?;
            // A normal Markdown URL/title can itself contain wiki-looking bytes.
            // Parse that isolated link without table splitting to retain its exact
            // normal Markdown semantics rather than leaking the mask into a URL.
            let (target, title) = if !wiki && authored.contains("[[") && authored.contains('|') {
                let link_arena = Arena::new();
                let original = {
                    let _phase = crate::open_diagnostics::phase("parse");
                    parse_document(&link_arena, authored, &render::comrak_options())
                };
                let original_link =
                    original
                        .descendants()
                        .find_map(|node| match &node.data.borrow().value {
                            NodeValue::Link(link) => Some((link.url.clone(), link.title.clone())),
                            _ => None,
                        });
                original_link.unwrap_or((target, title))
            } else {
                (target, title)
            };
            // Wiki paths are literal authored bytes (the existing vault grammar),
            // unlike CommonMark destinations which decode entities/escapes.
            let wiki_inner = if wiki {
                Some(authored.strip_prefix("[[")?.strip_suffix("]]")?)
            } else {
                None
            };
            let target = wiki_inner.map_or(target, |inner| wiki_parts(inner).0.to_owned());
            // Preserve inline formatting in labels. Wiki aliases come from the
            // authored span because table parsing uses a length-preserving mask.
            let label = if let Some(inner) = wiki_inner {
                wiki_parts(inner).1.unwrap_or(&target).to_owned()
            } else if authored.starts_with("[]") {
                String::new()
            } else if authored.starts_with('[') {
                let first = node.first_child()?;
                let last = node.last_child()?;
                let a = first.data.borrow().sourcepos.start;
                let b = last.data.borrow().sourcepos.end;
                let a = lines
                    .get(a.line.checked_sub(1)?)?
                    .checked_add(a.column.checked_sub(1)?)?;
                let b = lines.get(b.line.checked_sub(1)?)?.checked_add(b.column)?;
                source.get(a..b)?.to_owned()
            } else {
                target.clone()
            };
            Some(ParsedLink {
                range: start..end,
                exact_range,
                label,
                title,
                target,
                wiki,
            })
        })
        .collect()
}

/// Comrak's inline source positions are wrong in two places (seen in 0.47 and
/// 0.56, #650): a link whose title or closing parenthesis is on a later line
/// ends at its destination, and the inlines of a paragraph that opens with a
/// link reference definition are placed as if the definition were not there.
/// A rewrite spliced into such a range corrupts the note, so a range is
/// trusted only when it has the shape of the link. A short inline link is
/// extended to the first of the next few closing parentheses at which its
/// text parses on its own as the same link. `None` means the range is not
/// trustworthy.
fn checked_link_end<'a>(
    node: &'a AstNode<'a>,
    parse_source: &str,
    lines: &[usize],
    range: Range<usize>,
    wiki: bool,
    url: &str,
    title: &str,
) -> Option<usize> {
    let block = node.ancestors().find(|n| n.data.borrow().value.block())?;
    let block_pos = block.data.borrow().sourcepos;
    let block_line = *lines.get(block_pos.start.line.checked_sub(1)?)?;
    let block_start = block_line.checked_add(block_pos.start.column.checked_sub(1)?)?;
    let block_end = lines
        .get(block_pos.end.line.checked_sub(1)?)?
        .checked_add(block_pos.end.column)?
        .min(parse_source.len());
    let first_line = parse_source
        .get(block_start..)?
        .split(['\r', '\n'])
        .next()?;
    if first_line.starts_with('[') {
        // A first line that is nothing on its own is a reference definition
        // Comrak took out of this paragraph: no range in it can be trusted.
        let arena = Arena::new();
        {
            let _phase = crate::open_diagnostics::phase("parse");
            parse_document(&arena, first_line, &render::comrak_options())
        }
        .first_child()?;
    }
    let authored = parse_source.get(range.clone())?;
    let shaped = if wiki {
        authored.starts_with("[[") && authored.ends_with("]]")
    } else if authored.starts_with('[') {
        authored.ends_with(')') || authored.ends_with(']')
    } else if authored.starts_with('<') {
        authored.ends_with('>')
    } else {
        !authored.is_empty() && !authored.contains(char::is_whitespace)
    };
    if shaped {
        return Some(range.end);
    }
    if wiki || !authored.starts_with('[') {
        return None;
    }
    let tail = parse_source.get(range.end..block_end.max(range.end))?;
    tail.match_indices(')')
        .map(|(at, _)| range.end + at + 1)
        .take(8)
        .find(|&end| is_only_link(&parse_source[range.start..end], url, title))
}

/// Whether `text` parses on its own as exactly one link to `url`.
fn is_only_link(text: &str, url: &str, title: &str) -> bool {
    let arena = Arena::new();
    let root = {
        let _phase = crate::open_diagnostics::phase("parse");
        parse_document(&arena, text, &render::comrak_options())
    };
    let Some(paragraph) = root.first_child().filter(|p| p.next_sibling().is_none()) else {
        return false;
    };
    let Some(link) = paragraph
        .first_child()
        .filter(|l| l.next_sibling().is_none())
    else {
        return false;
    };
    let same =
        matches!(&link.data.borrow().value, NodeValue::Link(l) if l.url == url && l.title == title);
    same
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLink {
    pub url: String,
    pub status: &'static str,
    pub candidates: Vec<String>,
    pub heading: Option<String>,
    pub reason: Option<&'static str>,
}

/// Local file links open an in-app preview, never an external process.
fn attachment(target: &str, wiki: bool, vault: &Vault, from: &str) -> Option<ResolvedLink> {
    if target.contains(':') || target.contains('\\') {
        return None;
    }
    let raw = target.split('#').next().unwrap_or(target);
    let path = if wiki {
        raw.trim().to_owned()
    } else {
        decode(raw)
    };
    let path = if wiki {
        std::borrow::Cow::Borrowed(path.as_str())
    } else {
        markdown_path(vault, &path)?
    };
    let ext = std::path::Path::new(path.as_ref()).extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("md") {
        return None;
    }
    if (!vault.paths_complete() && !vault.single_file) || vault.graph_root.is_some() {
        return Some(ResolvedLink {
            url: format!("{}{}", render::UNRESOLVED_SCHEME, encode(target)),
            status: "unresolved",
            candidates: vec![],
            heading: None,
            reason: Some("File identity is pending background inventory verification."),
        });
    }
    let root = crate::open_diagnostics::fs(|| vault.root.canonicalize()).ok()?;
    let mut candidates = Vec::new();
    let explicit_relative = path.starts_with("./") || path.starts_with("../");
    let from_dir = std::path::Path::new(from)
        .parent()
        .unwrap_or(std::path::Path::new(""));
    let exact = root.join(path.trim_start_matches('/'));
    let relative = root.join(from_dir).join(path.as_ref());
    let lookups = if explicit_relative {
        vec![relative]
    } else if wiki || path.starts_with('/') {
        vec![exact]
    } else {
        vec![relative, exact]
    };
    let mut existing = false;
    for candidate in lookups {
        if candidate
            .strip_prefix(&root)
            .ok()
            .is_some_and(|relative| vault.crosses_nested_boundary(relative, from))
        {
            existing = true;
            break;
        }
        // Only lexical absence permits redirecting to a root/suffix namesake.
        // Dangling symlinks, denied paths and non-directory ancestors count as occupied.
        match crate::open_diagnostics::fs(|| std::fs::symlink_metadata(&candidate)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            _ => existing = true,
        }
        if let Ok(candidate) = crate::open_diagnostics::fs(|| candidate.canonicalize()) {
            if let Ok(relative) = candidate.strip_prefix(&root) {
                if !vault.crosses_nested_boundary(relative, from)
                    && crate::open_diagnostics::fs(|| candidate.is_file())
                {
                    candidates.push(
                        candidate
                            .strip_prefix(&root)
                            .ok()?
                            .to_string_lossy()
                            .replace(std::path::MAIN_SEPARATOR, "/"),
                    );
                }
            }
        }
        break;
    }
    if !existing && candidates.is_empty() && !explicit_relative && !path.starts_with('/') {
        candidates = vault
            .entries
            .iter()
            .filter(|e| {
                e.kind == crate::vault::EntryKind::Attachment
                    && (e.path == path.as_ref() || e.path.ends_with(&format!("/{path}")))
                    && crate::open_diagnostics::fs(|| root.join(&e.path).canonicalize()).is_ok_and(
                        |p| crate::open_diagnostics::fs(|| p.is_file()) && p.starts_with(&root),
                    )
            })
            .map(|e| e.path.clone())
            .collect();
        candidates.sort();
        candidates.dedup();
    }
    let (status, url) = match candidates.as_slice() {
        [path] => (
            "attachment",
            format!("okilum://attachment/{}", encode(path)),
        ),
        [] => (
            "unresolved",
            format!("{}{}", render::UNRESOLVED_SCHEME, encode(target)),
        ),
        _ => (
            "ambiguous",
            format!("{}{}", render::AMBIGUOUS_SCHEME, encode(target)),
        ),
    };
    Some(ResolvedLink {
        url,
        status,
        candidates,
        heading: None,
        reason: None,
    })
}

#[derive(Debug)]
enum FolderLookup {
    Found(String),
    Outside,
    Hidden,
    Missing,
    Unknown,
}

fn resolved_folder(path: String) -> ResolvedLink {
    ResolvedLink {
        url: format!("okilum://folder/{}", encode(&path)),
        status: "folder",
        candidates: vec![path],
        heading: None,
        reason: None,
    }
}

fn unsupported_folder(target: &str, reason: &'static str) -> ResolvedLink {
    ResolvedLink {
        url: format!(
            "okilum://unsupported/{}",
            encode(&format!("{reason} Target: {target}"))
        ),
        status: "unsupported",
        candidates: vec![],
        heading: None,
        reason: Some(reason),
    }
}

fn unresolved_folder(target: &str) -> ResolvedLink {
    ResolvedLink {
        url: format!("{}{}", render::UNRESOLVED_SCHEME, encode(target)),
        status: "unresolved",
        candidates: vec![],
        heading: None,
        reason: None,
    }
}

fn folder_has_file_extension(trimmed: &str) -> bool {
    std::path::Path::new(trimmed)
        .extension()
        .is_some_and(|e| !e.eq_ignore_ascii_case("md"))
}

fn probe_folder_disk(
    vault: &Vault,
    from: &str,
    rel_raw: &str,
    explicit_folder: bool,
) -> FolderLookup {
    let candidate = vault.root.join(rel_raw);
    if crate::open_diagnostics::fs(|| std::fs::symlink_metadata(&candidate)).is_err() {
        return FolderLookup::Missing;
    }
    match crate::open_diagnostics::fs(|| candidate.canonicalize()) {
        Ok(real) if crate::open_diagnostics::fs(|| real.is_dir()) => {
            let Ok(root) = crate::open_diagnostics::fs(|| vault.root.canonicalize()) else {
                return FolderLookup::Unknown;
            };
            match real.strip_prefix(&root) {
                Ok(real_rel) if vault.crosses_nested_boundary(real_rel, from) => {
                    FolderLookup::Outside
                }
                Ok(real_rel) if crate::vault::service_path(real_rel) => FolderLookup::Hidden,
                Ok(real_rel) => FolderLookup::Found(crate::vault::note_path(real_rel)),
                Err(_) => FolderLookup::Outside,
            }
        }
        _ if explicit_folder => FolderLookup::Missing,
        _ => FolderLookup::Missing,
    }
}

fn folder_inner(
    candidate_target: &str,
    original_target: &str,
    vault: &Vault,
    from: &str,
    indexed: bool,
) -> Option<ResolvedLink> {
    use crate::vault::LinkKey;
    use std::path::Path;

    let decoded = decode(candidate_target);
    if decoded.is_empty() || decoded.contains(['\0', ':', '\\']) || decoded.starts_with('!') {
        return None;
    }
    if decoded.starts_with("//") {
        return Some(unsupported_folder(
            original_target,
            "This folder is outside the vault.",
        ));
    }
    let explicit_folder = decoded.ends_with('/');

    let mut unmapped_absolute = false;
    let mut from_outer_root = false;
    let mapped: Cow<'_, str> = if decoded == "/" {
        Cow::Borrowed("/")
    } else if Path::new(&decoded).is_absolute() {
        let stripped = vault
            .graph_root
            .iter()
            .chain(std::iter::once(&vault.root))
            .filter(|root| !root.as_os_str().is_empty())
            .find_map(|root| {
                let rel = Path::new(&decoded).strip_prefix(root).ok()?;
                (!vault.graph_alias_path(rel)).then(|| {
                    let s = crate::vault::note_path(rel);
                    let suffix = if explicit_folder && !s.is_empty() {
                        "/"
                    } else {
                        ""
                    };
                    format!("/{s}{suffix}")
                })
            });
        if let Some(s) = stripped {
            from_outer_root = true;
            Cow::Owned(s)
        } else if !indexed {
            match markdown_path(vault, &decoded) {
                Some(mapped) => {
                    if mapped.as_ref() != decoded.as_str() {
                        from_outer_root = true;
                    }
                    mapped
                }
                None => {
                    if explicit_folder
                        || crate::open_diagnostics::fs(|| Path::new(&decoded).is_dir())
                    {
                        return Some(unsupported_folder(
                            original_target,
                            "This folder is outside the vault.",
                        ));
                    }
                    return None;
                }
            }
        } else {
            unmapped_absolute = true;
            Cow::Borrowed(decoded.as_str())
        }
    } else {
        Cow::Borrowed(decoded.as_str())
    };

    let path = mapped.as_ref();
    let trimmed = path.trim_end_matches('/');
    if !explicit_folder && trimmed.to_ascii_lowercase().ends_with(".md") {
        return None;
    }

    let rooted = path.starts_with('/');
    let explicit_relative = path.starts_with("./") || path.starts_with("../");
    let nested_from = vault.nested_boundary(from).map(|(root, _)| root);
    let mut parts: Vec<&str> = if rooted {
        if from_outer_root {
            Vec::new()
        } else {
            nested_from.map_or_else(Vec::new, |nr| {
                nr.split('/').filter(|s| !s.is_empty()).collect()
            })
        }
    } else {
        let mut p: Vec<&str> = from.split('/').filter(|s| !s.is_empty()).collect();
        p.pop();
        p
    };
    let walk_src = if rooted {
        trimmed.trim_start_matches('/')
    } else {
        trimmed
    };
    let mut escaped = false;
    for seg in walk_src.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    escaped = true;
                    break;
                }
            }
            other => parts.push(other),
        }
    }
    if escaped {
        return if explicit_folder
            || (!indexed
                && crate::open_diagnostics::fs(|| {
                    vault
                        .root
                        .join(Path::new(from).parent().unwrap_or(Path::new("")))
                        .join(&decoded)
                        .is_dir()
                }))
        {
            Some(unsupported_folder(
                original_target,
                "This folder is outside the vault.",
            ))
        } else {
            None
        };
    }

    // Link to the vault root itself (`../` from first-level folder, `./` in a
    // root note, `/`, or the absolute vault root path).
    if parts.is_empty() {
        return Some(resolved_folder(String::new()));
    }

    let relative_raw = parts.join("/");
    let relative_key = relative_raw.link_key();

    // `X` without a slash gives way only to a direct sibling note `X.md`.
    if !explicit_folder {
        let has_sibling_note = if nested_from.is_some() {
            !indexed
                && crate::open_diagnostics::fs(|| {
                    vault.root.join(format!("{relative_raw}.md")).is_file()
                })
        } else {
            vault.has_direct_note(&relative_key)
        };
        if has_sibling_note {
            return None;
        }
    }

    let lookup = |rel_raw: &str, rel_key: &str| -> FolderLookup {
        if vault.crosses_nested_boundary(Path::new(rel_raw), from) {
            return if explicit_folder {
                FolderLookup::Outside
            } else if indexed {
                FolderLookup::Unknown
            } else if crate::open_diagnostics::fs(|| vault.root.join(rel_raw).is_dir()) {
                FolderLookup::Outside
            } else {
                FolderLookup::Missing
            };
        }
        if nested_from.is_some() {
            return if indexed {
                FolderLookup::Unknown
            } else {
                probe_folder_disk(vault, from, rel_raw, explicit_folder)
            };
        }
        if crate::vault::service_path(Path::new(rel_raw)) {
            return if indexed {
                if explicit_folder {
                    FolderLookup::Unknown
                } else {
                    FolderLookup::Missing
                }
            } else {
                probe_folder_disk(vault, from, rel_raw, explicit_folder)
            };
        }
        if let Some(dir) = vault.find_directory(rel_key, rel_raw, from) {
            return FolderLookup::Found(dir);
        }
        if indexed {
            if vault.is_directory_symlink(rel_key) {
                return FolderLookup::Unknown;
            }
            if unmapped_absolute && explicit_folder && !folder_has_file_extension(trimmed) {
                return FolderLookup::Unknown;
            }
            return FolderLookup::Missing;
        }
        probe_folder_disk(vault, from, rel_raw, explicit_folder)
    };

    let mut outcome = lookup(&relative_raw, &relative_key);
    if matches!(outcome, FolderLookup::Missing)
        && !rooted
        && !explicit_relative
        && nested_from.is_none()
        && !vault.indexed_occupied(&relative_key)
    {
        let root_key = trimmed.link_key();
        if root_key != relative_key {
            if !explicit_folder && vault.has_direct_note(&root_key) {
                return None;
            }
            if let Some(dir) = vault.find_directory(&root_key, trimmed, from) {
                outcome = FolderLookup::Found(dir);
            }
        }
    }

    match outcome {
        FolderLookup::Found(dir) => Some(resolved_folder(dir)),
        FolderLookup::Outside => Some(unsupported_folder(
            original_target,
            "This folder is outside the vault.",
        )),
        FolderLookup::Hidden => Some(unsupported_folder(
            original_target,
            "This folder is hidden from the tree.",
        )),
        FolderLookup::Unknown => Some(unresolved_folder(original_target)),
        FolderLookup::Missing => {
            if explicit_folder && !folder_has_file_extension(trimmed) {
                Some(unsupported_folder(original_target, "Folder not found."))
            } else {
                None
            }
        }
    }
}

/// Resolve a Markdown link whose destination is a vault folder (#4534).
/// `?` is an ordinary character of a name (never stripped). For `#`, the
/// complete name is tried first (e.g. a folder named `C#`), then the part
/// before the first `#` (e.g. `Plain/#part`).
pub(crate) fn folder(
    target: &str,
    wiki: bool,
    vault: &Vault,
    from: &str,
    indexed: bool,
) -> Option<ResolvedLink> {
    if wiki || is_external_url(target) {
        return None;
    }
    let decoded_full = decode(target);
    if !decoded_full.ends_with('/') && decoded_full.to_ascii_lowercase().ends_with(".md") {
        return None;
    }
    let full = folder_inner(target, target, vault, from, indexed);
    if full.as_ref().is_some_and(|r| r.status == "folder") {
        return full;
    }
    if let Some((before_hash, _)) = target.split_once('#') {
        if !before_hash.is_empty() && decode(before_hash).ends_with('/') {
            let trimmed = folder_inner(before_hash, target, vault, from, indexed);
            if trimmed.is_some() {
                return trimmed;
            }
        }
    }
    full
}

pub(crate) fn has_trailing_folder_slash(target: &str) -> bool {
    let path = target.split('#').next().unwrap_or(target);
    !path.is_empty() && decode(path).ends_with('/')
}

pub fn resolve(target: &str, wiki: bool, vault: &Vault, from: &str) -> ResolvedLink {
    let _phase = crate::open_diagnostics::phase("resolve_links");
    crate::open_diagnostics::count(
        if wiki {
            "wiki_resolutions"
        } else {
            "markdown_resolutions"
        },
        1,
    );
    if !wiki {
        if has_trailing_folder_slash(target) {
            if let Some(dir) =
                folder(target, wiki, vault, from, false).filter(|r| r.status == "folder")
            {
                return dir;
            }
        }
        let path = decode(target.split('#').next().unwrap_or(target));
        if vault.paths_complete()
            && vault.graph_root.is_none()
            && markdown_path(vault, &path).is_none()
            && crate::open_diagnostics::fs(|| std::path::Path::new(&path).is_file())
        {
            return ResolvedLink {
                url: format!("okilum://outside-file/{}", encode(&path)),
                status: "outside_file",
                candidates: vec![],
                heading: None,
                reason: Some("This file is outside the vault. Choose Reveal to locate it."),
            };
        }
    }
    let att = attachment(target, wiki, vault, from);
    if let Some(file) = att.as_ref().filter(|f| f.status != "unresolved") {
        return file.clone();
    }
    let dest = destination(target, wiki);
    let (path, heading) = match dest {
        Destination::External(url) => {
            return ResolvedLink {
                url,
                status: "external",
                candidates: vec![],
                heading: None,
                reason: None,
            }
        }
        Destination::Unsupported(reason) => {
            if let Some(file) = att {
                if let Some(dir) =
                    folder(target, wiki, vault, from, false).filter(|r| r.status == "folder")
                {
                    return dir;
                }
                return file;
            }
            if let Some(dir) = folder(target, wiki, vault, from, false) {
                return dir;
            }
            return ResolvedLink {
                url: format!(
                    "okilum://unsupported/{}",
                    encode(&format!("{reason} Target: {target}"))
                ),
                status: "unsupported",
                candidates: vec![],
                heading: None,
                reason: Some(reason),
            };
        }
        Destination::Note { path, heading } => (path, heading),
    };
    if let Some(file) = att {
        return file;
    }
    let resolution = if path.is_empty() {
        Resolution::Resolved { path: from.into() }
    } else if wiki {
        vault.resolve_from(&path, from)
    } else {
        vault.resolve_markdown(&path, from)
    };
    resolved_note(resolution, target, wiki, heading)
}

/// Reader-only click destination. The ordinary resolver and preview
/// preparation continue to exclude unavailable links.
pub fn outside_note_action(
    vault: &Vault,
    snapshot: &crate::note_symlink::OutsideNoteLinks,
    link: &prepared::LinkIdentity,
) -> Option<String> {
    let Destination::Note { path, heading } = destination(&link.target, link.wiki) else {
        return None;
    };
    if path.is_empty() {
        return None;
    }
    let admits = |path: &str| snapshot.contains(&vault.root, path);
    let resolved = if link.wiki {
        vault.resolve_from_admitting(&path, &link.from, &admits)
    } else {
        let path = markdown_path(vault, &path)?;
        vault.resolve_markdown_admitting(path.as_ref(), &link.from, false, &admits)
    };
    match resolved {
        Resolution::Resolved { .. } => {
            Some(resolved_note(resolved, &link.target, link.wiki, heading).url)
        }
        _ => None,
    }
}

fn resolved_note(
    resolution: Resolution,
    target: &str,
    wiki: bool,
    heading: Option<String>,
) -> ResolvedLink {
    let (status, url, candidates) = match resolution {
        Resolution::Resolved { path } => {
            let suffix = heading
                .as_ref()
                .map(|h| format!("#{}", encode(h)))
                .unwrap_or_default();
            (
                "resolved",
                format!("{}{}{suffix}", render::WIKI_SCHEME, encode(&path)),
                vec![path],
            )
        }
        Resolution::Ambiguous { candidates } => (
            "ambiguous",
            format!(
                "{}{}",
                if wiki {
                    render::AMBIGUOUS_SCHEME
                } else {
                    "okilum://ambiguous-markdown/"
                },
                encode(target)
            ),
            candidates,
        ),
        Resolution::Unresolved => (
            "unresolved",
            format!("{}{}", render::UNRESOLVED_SCHEME, encode(target)),
            vec![],
        ),
    };
    ResolvedLink {
        url,
        status,
        candidates,
        heading,
        reason: None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadingTarget {
    pub block: usize,
    pub offset: usize,
    pub setext: bool,
}

/// A heading in the exact supplied source, including unsupported containers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadingEntry {
    pub text: String,
    pub level: u8,
    pub target: HeadingTarget,
    pub supported_container: bool,
}

/// A block ID (`^id`) and the top-level block a link to it lands on (#651).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockEntry {
    pub id: String,
    pub target: HeadingTarget,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeadingInventory {
    pub entries: Vec<HeadingEntry>,
    /// Block IDs, from the markers [`crate::obsidian::rewrite_block_ids`]
    /// leaves in the Reader source. Empty for a source without them.
    pub blocks: Vec<BlockEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadingFailure {
    Missing,
    Ambiguous,
    Unsupported,
    MissingBlock,
    AmbiguousBlock,
}

impl HeadingFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Missing => "No matching heading exists in the current document.",
            Self::Ambiguous => "Multiple headings have that name. Use a unique heading.",
            Self::Unsupported => "This heading is inside an unsupported container.",
            Self::MissingBlock => "No block with that ID exists in the current document.",
            Self::AmbiguousBlock => "Multiple blocks have that ID. Use a unique block ID.",
        }
    }
}

impl HeadingInventory {
    /// Parse once per target revision, then reuse for links and the TOC.
    pub fn new(source: &str) -> Self {
        let arena = Arena::new();
        let root = {
            let _phase = crate::open_diagnostics::phase("parse");
            parse_document(&arena, source, &render::comrak_options())
        };
        let offsets = render::markdown_line_offsets(source);
        let line_offset = |line: usize| offsets.get(line.checked_sub(1)?).copied();
        let mut entries = Vec::new();
        let mut blocks = Vec::new();
        let mut previous_offset = None;
        for (block, top) in root.children().enumerate() {
            let top_offset = line_offset(top.data.borrow().sourcepos.start.line);
            for node in top.descendants() {
                let data = node.data.borrow();
                let marker = match &data.value {
                    NodeValue::HtmlBlock(h) => crate::obsidian::marker_id(&h.literal),
                    NodeValue::HtmlInline(h) => crate::obsidian::marker_id(h),
                    _ => None,
                };
                if let Some(id) = marker {
                    // An ID alone on its line names the block before it.
                    let alone = std::ptr::eq(node, top) && block > 0;
                    let Some(offset) = (if alone { previous_offset } else { top_offset }) else {
                        continue;
                    };
                    blocks.push(BlockEntry {
                        id: id.to_owned(),
                        target: HeadingTarget {
                            block: if alone { block - 1 } else { block },
                            offset,
                            setext: false,
                        },
                    });
                    continue;
                }
                let NodeValue::Heading(h) = &data.value else {
                    continue;
                };
                let Some(offset) = line_offset(data.sourcepos.start.line) else {
                    continue;
                };
                entries.push(HeadingEntry {
                    text: heading_text(node),
                    level: h.level,
                    target: HeadingTarget {
                        block,
                        offset,
                        setext: h.setext,
                    },
                    supported_container: std::ptr::eq(node, top),
                });
            }
            previous_offset = top_offset;
        }
        Self { entries, blocks }
    }

    pub fn locate(&self, target: &str) -> Result<HeadingTarget, HeadingFailure> {
        if let Some(id) = target.strip_prefix('^') {
            let mut matches = self
                .blocks
                .iter()
                .filter(|b| b.id.eq_ignore_ascii_case(id.trim()));
            let first = matches.next().ok_or(HeadingFailure::MissingBlock)?;
            if matches.next().is_some() {
                return Err(HeadingFailure::AmbiguousBlock);
            }
            return Ok(first.target.clone());
        }
        let mut matches = self
            .entries
            .iter()
            .filter(|h| render::heading_matches(&h.text, target));
        let first = matches.next().ok_or(HeadingFailure::Missing)?;
        if matches.next().is_some() {
            return Err(HeadingFailure::Ambiguous);
        }
        if !first.supported_container {
            return Err(HeadingFailure::Unsupported);
        }
        Ok(first.target.clone())
    }
}

pub(crate) fn heading_text<'a>(node: &'a AstNode<'a>) -> String {
    let mut text = String::new();
    for child in node.descendants().skip(1) {
        match &child.data.borrow().value {
            NodeValue::Text(t) => text.push_str(t),
            NodeValue::Code(c) => text.push_str(&c.literal),
            NodeValue::SoftBreak | NodeValue::LineBreak => text.push(' '),
            _ => {}
        }
    }
    text
}

/// Inventory all real headings before selecting a surface-supported landing.
/// Duplicates, including headings in unsupported containers, never pick a winner.
pub fn heading(source: &str, target: &str) -> Result<HeadingTarget, &'static str> {
    HeadingInventory::new(source)
        .locate(target)
        .map_err(HeadingFailure::reason)
}

#[cfg(test)]
mod attachment_tests {
    use super::*;

    #[test]
    fn attachments_preserve_root_relative_and_ambiguous_intent() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("vault");
        std::fs::create_dir(&dir).unwrap();
        for sub in ["notes", "a", "b"] {
            std::fs::create_dir(dir.join(sub)).unwrap();
        }
        for file in [
            "note.md",
            "notes/start.md",
            "diagram.svg",
            "notes/diagram.svg",
            "a/shared.pdf",
            "b/shared.pdf",
            "a/Схема 1.svg",
        ] {
            std::fs::write(dir.join(file), "fixture").unwrap();
        }
        let vault = Vault::scan(&dir).unwrap();
        assert_eq!(
            resolve("diagram.svg", true, &vault, "notes/start.md").candidates,
            ["diagram.svg"]
        );
        assert_eq!(
            resolve("diagram.svg", false, &vault, "notes/start.md").candidates,
            ["notes/diagram.svg"]
        );
        assert_eq!(
            resolve("/diagram.svg", false, &vault, "notes/start.md").candidates,
            ["diagram.svg"]
        );
        assert_eq!(
            resolve("shared.pdf", true, &vault, "notes/start.md").status,
            "ambiguous"
        );
        assert_eq!(
            resolve("../a/Схема%201.svg", false, &vault, "notes/start.md").status,
            "attachment"
        );
        assert_eq!(
            resolve("./shared.pdf", true, &vault, "notes/start.md").status,
            "unresolved"
        );
        assert_eq!(
            resolve("https://example.com/x.pdf", false, &vault, "note.md").status,
            "external"
        );
        assert_eq!(
            crate::render::preprocess("![[diagram.svg]]"),
            "![](diagram.svg)"
        );
        assert_eq!(
            crate::render::preprocess("![](diagram.svg)"),
            "![](diagram.svg)"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("diagram.svg")).unwrap(),
            "fixture"
        );
    }
}

#[cfg(test)]
pub(crate) mod main_oracle;
