//! Document link syntax and navigation intent shared by all reader surfaces.
//! Comrak defines syntax; byte ranges refer to the untouched authored source.
mod indexed;
mod local_files;
pub use indexed::IndexedResolver;
mod paths;
pub mod prepared;
pub(crate) use paths::fallback_links;
pub use paths::{markdown_path, parse_in_vault};

use crate::{render, Resolution, Vault};
use comrak::{
    nodes::{AstNode, NodeValue},
    parse_document, Arena,
};
use std::borrow::Cow;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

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
        return Destination::Unsupported("Links open notes and files that have an extension. Folders and files without an extension can’t be opened from a link.");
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

/// Parsed image span from Comrak, used by the fused image+link source rewriter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedImage {
    pub range: Range<usize>,
    pub url: String,
    pub label: String,
    pub title: String,
}

/// Minimum source size per chunk for parallel Comrak passes.
const COMRAK_CHUNK_BYTES: usize = 32 * 1024;

fn has_spanning_html_tag(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut at = 0;
    while let Some(rel) = bytes[at..].iter().position(|&b| b == b'<') {
        let i = at + rel;
        let rest = &bytes[i + 1..];
        if matches!(rest.first(), Some(b'!' | b'?'))
            || rest
                .get(..6)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"script"))
            || rest
                .get(..3)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"pre"))
            || rest
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"style"))
            || rest
                .get(..8)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"textarea"))
        {
            return true;
        }
        at = i + 1;
    }
    false
}

fn fence_marker_col0(line: &str) -> Option<(u8, usize, &str)> {
    let ch = *line.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = line.bytes().take_while(|&b| b == ch).count();
    (len >= 3).then(|| (ch, len, &line[len..]))
}

fn strip_container_prefix(line: &str) -> &str {
    let mut rest = line;
    loop {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        let after_marker = trimmed
            .strip_prefix('>')
            .or_else(|| trimmed.strip_prefix(['-', '*', '+']))
            .or_else(|| {
                let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
                (digits > 0)
                    .then(|| trimmed[digits..].strip_prefix(['.', ')']))
                    .flatten()
            });
        match after_marker {
            Some(after) => rest = after,
            None => return trimmed,
        }
    }
}

fn is_atx_heading_col0(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && matches!(line.as_bytes().get(hashes), None | Some(b' ') | Some(b'\t'))
}

/// Safe byte offsets where a long document can be parsed independently by Comrak.
/// Cuts only before column-0 ATX headings after blank lines, outside fences, and
/// declines documents with link/footnote reference definitions (`]:`), leading `---`
/// frontmatter ambiguity, indented/container fences, or spanning HTML blocks.
pub(crate) fn comrak_chunk_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    if source.len() < 2 * COMRAK_CHUNK_BYTES {
        return starts;
    }
    let trimmed_bom = source.strip_prefix('\u{feff}').unwrap_or(source);
    if trimmed_bom.starts_with("---") || source.contains("]:") || has_spanning_html_tag(source) {
        return starts;
    }
    let mut fence: Option<(u8, usize)> = None;
    let mut previous_blank = true;
    let mut line_start = 0;
    let bytes = source.as_bytes();
    while line_start < bytes.len() {
        let mut line_end = line_start;
        while line_end < bytes.len() && bytes[line_end] != b'\n' && bytes[line_end] != b'\r' {
            line_end += 1;
        }
        let line = &source[line_start..line_end];
        let blank = line.bytes().all(|b| b == b' ' || b == b'\t');
        let marker = fence_marker_col0(line);
        if marker.is_none() && fence_marker_col0(strip_container_prefix(line)).is_some() {
            return vec![0];
        }
        match (fence, marker) {
            (Some((ch, len)), Some((mch, mlen, info)))
                if mch == ch && mlen >= len && info.bytes().all(|b| b == b' ' || b == b'\t') =>
            {
                fence = None;
            }
            (None, Some((mch, mlen, info))) if mch == b'~' || !info.contains('`') => {
                fence = Some((mch, mlen));
            }
            _ => {}
        }
        if fence.is_none()
            && previous_blank
            && is_atx_heading_col0(line)
            && line_start - starts.last().copied().unwrap_or(0) >= COMRAK_CHUNK_BYTES
            && source.len() - line_start >= COMRAK_CHUNK_BYTES / 2
        {
            starts.push(line_start);
        }
        previous_blank = blank;
        line_start = line_end;
        if bytes.get(line_start) == Some(&b'\r') {
            line_start += 1;
        }
        if bytes.get(line_start) == Some(&b'\n') {
            line_start += 1;
        }
    }
    starts
}

/// Run `work` over chunks defined by `starts` in parallel using LPT scheduling
/// (largest chunks dispatched first to prevent tail stragglers on large tables),
/// returning results in document order.
fn map_chunks_parallel<T: Send>(
    total_len: usize,
    starts: &[usize],
    work: impl Fn(usize, Range<usize>) -> T + Sync,
) -> Vec<T> {
    let count = starts.len();
    let ranges: Vec<Range<usize>> = (0..count)
        .map(|ix| {
            let start = starts[ix];
            let end = starts.get(ix + 1).copied().unwrap_or(total_len);
            start..end
        })
        .collect();
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| {
        ranges[b]
            .len()
            .cmp(&ranges[a].len())
            .then_with(|| a.cmp(&b))
    });

    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 8)
        .min(count);
    let next = AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<T>>> =
        (0..count).map(|_| std::sync::Mutex::new(None)).collect();
    let work_ref = &work;
    let ranges_ref = &ranges;
    let order_ref = &order;
    let next_ref = &next;
    let results_ref = &results;

    let run_worker = move || loop {
        let slot = next_ref.fetch_add(1, Ordering::Relaxed);
        if slot >= count {
            break;
        }
        let ix = order_ref[slot];
        let value = work_ref(ix, ranges_ref[ix].clone());
        *results_ref[ix].lock().unwrap() = Some(value);
    };

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads.saturating_sub(1));
        for _ in 1..threads {
            handles.push(scope.spawn(run_worker));
        }
        run_worker();
        for handle in handles {
            handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        }
    });

    results
        .into_iter()
        .map(|slot| slot.into_inner().unwrap().expect("chunk completed"))
        .collect()
}

fn has_wiki_pipe_candidate(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut at = 0;
    while let Some(found) = source[at..].find("[[") {
        let start = at + found + 2;
        let mut i = start;
        let mut saw_pipe = false;
        while i < bytes.len() {
            match bytes[i] {
                b'|' => saw_pipe = true,
                b'[' | b'\r' | b'\n' => break,
                b']' => {
                    if saw_pipe && bytes.get(i + 1) == Some(&b']') && i > start {
                        return true;
                    }
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        at = if bytes.get(i) == Some(&b'[') {
            if i == start {
                at + found + 1
            } else {
                i
            }
        } else {
            (i + 1).min(bytes.len())
        };
    }
    false
}

/// Comrak splits table cells before parsing wiki links. Hide alias delimiters
/// from that pass without moving a single byte offset: link ranges still refer
/// to canonical source, including Unicode and escaped delimiters. The original
/// target/label are recovered from the authored span below, never from the mask.
pub(crate) fn wiki_parse_source_cow(source: &str) -> Cow<'_, str> {
    if !source.contains('|') || !has_wiki_pipe_candidate(source) {
        return Cow::Borrowed(source);
    }
    static WIKI: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\[\[([^\[\]\r\n]+)\]\]").unwrap());
    let mut bytes: Option<Vec<u8>> = None;
    for prose in crate::prose::prose_spans(source) {
        for found in WIKI.find_iter(&source[prose.clone()]) {
            let start = prose.start + found.start();
            let end = prose.start + found.end();
            if !source.as_bytes()[start..end].contains(&b'|') {
                continue;
            }
            let buf = bytes.get_or_insert_with(|| source.as_bytes().to_vec());
            for at in start..end {
                if buf[at] == b'|' {
                    buf[at] = b'_';
                    if at > start && buf[at - 1] == b'\\' {
                        buf[at - 1] = b'_';
                    }
                }
            }
        }
    }
    match bytes {
        None => Cow::Borrowed(source),
        Some(buf) => Cow::Owned(String::from_utf8(buf).expect("only ASCII separators replaced")),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn wiki_parse_source(source: &str) -> String {
    wiki_parse_source_cow(source).into_owned()
}

pub(crate) type ParsedLinkWithLabel = (ParsedLink, Option<Range<usize>>);
pub(crate) type ParsedImagesAndLinks = (Vec<ParsedImage>, Vec<ParsedLinkWithLabel>);

/// Parse strict images (when `include_images`) and links from one chunk in a
/// single Comrak pass. Byte ranges in the returned items are shifted by `base`.
fn parse_chunk_images_and_links(
    chunk_orig: &str,
    chunk_parse: &str,
    wiki_masked: bool,
    base: usize,
    include_images: bool,
) -> ParsedImagesAndLinks {
    let arena = Arena::new();
    let opts = render::comrak_options();
    let root = parse_document(&arena, chunk_parse, &opts);
    let lines = render::markdown_line_offsets(chunk_orig);
    let mut images = Vec::new();
    let mut links = Vec::new();
    for node in root.descendants() {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::Image(image) if include_images => {
                if node
                    .ancestors()
                    .skip(1)
                    .any(|parent| matches!(parent.data.borrow().value, NodeValue::Image(_)))
                {
                    continue;
                }
                let Some(range) = render::html_source_range(&lines, data.sourcepos) else {
                    continue;
                };
                let Some(authored) = chunk_orig.get(range.clone()) else {
                    continue;
                };
                let (url, title) =
                    if wiki_masked && authored.contains("[[") && authored.contains('|') {
                        let img_arena = Arena::new();
                        let original = parse_document(&img_arena, authored, &opts);
                        original
                            .descendants()
                            .find_map(|n| match &n.data.borrow().value {
                                NodeValue::Image(img) => Some((img.url.clone(), img.title.clone())),
                                _ => None,
                            })
                            .unwrap_or_else(|| (image.url.clone(), image.title.clone()))
                    } else {
                        (image.url.clone(), image.title.clone())
                    };
                let label = node
                    .first_child()
                    .zip(node.last_child())
                    .and_then(|(first, last)| {
                        let a = first.data.borrow().sourcepos.start;
                        let b = last.data.borrow().sourcepos.end;
                        chunk_orig.get(render::html_source_range(
                            &lines,
                            comrak::nodes::Sourcepos { start: a, end: b },
                        )?)
                    })
                    .unwrap_or("")
                    .to_owned();
                images.push(ParsedImage {
                    range: (base + range.start)..(base + range.end),
                    url,
                    label,
                    title,
                });
            }
            NodeValue::Link(link) => {
                if node
                    .ancestors()
                    .skip(1)
                    .any(|n| matches!(n.data.borrow().value, NodeValue::Image(_)))
                {
                    continue;
                }
                if let Some(parsed) = extract_parsed_link(
                    node,
                    data.sourcepos,
                    chunk_orig,
                    chunk_parse,
                    &lines,
                    base,
                    link.url.clone(),
                    link.title.clone(),
                    false,
                    &opts,
                ) {
                    links.push(parsed);
                }
            }
            NodeValue::WikiLink(link) => {
                if node
                    .ancestors()
                    .skip(1)
                    .any(|n| matches!(n.data.borrow().value, NodeValue::Image(_)))
                {
                    continue;
                }
                if let Some(parsed) = extract_parsed_link(
                    node,
                    data.sourcepos,
                    chunk_orig,
                    chunk_parse,
                    &lines,
                    base,
                    link.url.clone(),
                    String::new(),
                    true,
                    &opts,
                ) {
                    links.push(parsed);
                }
            }
            _ => {}
        }
    }
    (images, links)
}

#[allow(clippy::too_many_arguments)]
fn extract_parsed_link<'a>(
    node: &'a AstNode<'a>,
    pos: comrak::nodes::Sourcepos,
    source: &str,
    parse_source: &str,
    lines: &[usize],
    base: usize,
    target: String,
    title: String,
    wiki: bool,
    opts: &comrak::Options<'_>,
) -> Option<(ParsedLink, Option<Range<usize>>)> {
    let start = lines
        .get(pos.start.line.checked_sub(1)?)?
        .checked_add(pos.start.column.checked_sub(1)?)?;
    let end = lines
        .get(pos.end.line.checked_sub(1)?)?
        .checked_add(pos.end.column)?;
    let checked = checked_link_end(node, parse_source, lines, start..end, wiki, &target, &title);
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
            parse_document(&link_arena, authored, opts)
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
    let (label, label_range) = if let Some(inner) = wiki_inner {
        (wiki_parts(inner).1.unwrap_or(&target).to_owned(), None)
    } else if authored.starts_with("[]") {
        (String::new(), None)
    } else if authored.starts_with('[') {
        let first = node.first_child()?;
        let last = node.last_child()?;
        let a = first.data.borrow().sourcepos.start;
        let b = last.data.borrow().sourcepos.end;
        let a = lines
            .get(a.line.checked_sub(1)?)?
            .checked_add(a.column.checked_sub(1)?)?;
        let b = lines.get(b.line.checked_sub(1)?)?.checked_add(b.column)?;
        (source.get(a..b)?.to_owned(), Some((base + a)..(base + b)))
    } else {
        (target.clone(), None)
    };
    Some((
        ParsedLink {
            range: (base + start)..(base + end),
            exact_range,
            label,
            title,
            target,
            wiki,
        },
        label_range,
    ))
}

/// Fused single-Comrak-parse extraction of images and links (strict + fallback).
pub(crate) fn parse_images_and_links_with(
    source: &str,
    include_images: bool,
    resolve_target: impl FnMut(&str) -> ResolvedLink,
    allow_verified_outside: bool,
) -> ParsedImagesAndLinks {
    crate::open_diagnostics::count("link_parse_bytes", source.len());
    let parse_source = wiki_parse_source_cow(source);
    let wiki_masked = matches!(parse_source, Cow::Owned(_));
    let starts = comrak_chunk_starts(source);
    // When wiki pipe masking modified the parse source, table cell boundaries
    // can differ from unmasked CommonMark/GFM (e.g. `| ![p](pic.png "[[A|B]]") |`).
    // Parse images against the untouched source in that case so image discovery
    // matches the original unmasked pass exactly.
    let separate_unmasked_images = include_images && wiki_masked && source.contains("![");
    let fused_images = include_images && !separate_unmasked_images;
    let (mut images, mut links) = {
        let _phase = crate::open_diagnostics::phase("parse");
        if starts.len() < 2 {
            parse_chunk_images_and_links(source, &parse_source, wiki_masked, 0, fused_images)
        } else {
            let parse_ref: &str = &parse_source;
            let chunk_results = map_chunks_parallel(source.len(), &starts, |_, range| {
                parse_chunk_images_and_links(
                    &source[range.clone()],
                    &parse_ref[range.clone()],
                    wiki_masked,
                    range.start,
                    fused_images,
                )
            });
            let mut all_images = Vec::new();
            let mut all_links = Vec::new();
            for (chunk_images, chunk_links) in chunk_results {
                all_images.extend(chunk_images);
                all_links.extend(chunk_links);
            }
            (all_images, all_links)
        }
    };
    if separate_unmasked_images {
        let _phase = crate::open_diagnostics::phase("parse");
        if starts.len() < 2 {
            images = parse_chunk_images_and_links(source, source, false, 0, true).0;
        } else {
            let chunk_images = map_chunks_parallel(source.len(), &starts, |_, range| {
                parse_chunk_images_and_links(
                    &source[range.clone()],
                    &source[range.clone()],
                    false,
                    range.start,
                    true,
                )
                .0
            });
            for chunk in chunk_images {
                images.extend(chunk);
            }
        }
    }
    let strict_links: Vec<ParsedLink> = links.iter().map(|(l, _)| l.clone()).collect();
    let fallback = paths::fallback_after_strict(
        source,
        &strict_links,
        resolve_target,
        allow_verified_outside,
    );
    if !fallback.is_empty() {
        for (link, dest_range) in fallback {
            // For fallback links `[label](dest)`, label sits between `[` and `](`.
            let label_start = link.range.start + 1;
            let label_end = dest_range.start.saturating_sub(2);
            let label_range = (label_start <= label_end
                && source.get(label_start..label_end).is_some())
            .then_some(label_start..label_end);
            links.push((link, label_range));
        }
        links.sort_by_key(|(link, _)| link.range.start);
    }
    crate::open_diagnostics::count("parsed_links", links.len());
    (images, links)
}

/// Whole-document unchunked single-Comrak-parse oracle for differential tests.
#[cfg(test)]
pub(crate) fn parse_images_and_links_whole_serial(
    source: &str,
    include_images: bool,
    resolve_target: impl FnMut(&str) -> ResolvedLink,
    allow_verified_outside: bool,
) -> ParsedImagesAndLinks {
    let parse_source = wiki_parse_source_cow(source);
    let wiki_masked = matches!(parse_source, Cow::Owned(_));
    let images = if include_images {
        parse_chunk_images_and_links(source, source, false, 0, true).0
    } else {
        Vec::new()
    };
    let (_, mut links) = parse_chunk_images_and_links(source, &parse_source, wiki_masked, 0, false);
    let strict_links: Vec<ParsedLink> = links.iter().map(|(l, _)| l.clone()).collect();
    let fallback = paths::fallback_after_strict(
        source,
        &strict_links,
        resolve_target,
        allow_verified_outside,
    );
    if !fallback.is_empty() {
        for (link, dest_range) in fallback {
            let label_start = link.range.start + 1;
            let label_end = dest_range.start.saturating_sub(2);
            let label_range = (label_start <= label_end
                && source.get(label_start..label_end).is_some())
            .then_some(label_start..label_end);
            links.push((link, label_range));
        }
        links.sort_by_key(|(link, _)| link.range.start);
    }
    (images, links)
}

pub fn parse(source: &str) -> Vec<ParsedLink> {
    crate::open_diagnostics::count("link_parse_bytes", source.len());
    let parse_source = wiki_parse_source_cow(source);
    let wiki_masked = matches!(parse_source, Cow::Owned(_));
    let starts = comrak_chunk_starts(source);
    let _phase = crate::open_diagnostics::phase("parse");
    if starts.len() < 2 {
        parse_chunk_images_and_links(source, &parse_source, wiki_masked, 0, false)
            .1
            .into_iter()
            .map(|(link, _)| link)
            .collect()
    } else {
        let parse_ref: &str = &parse_source;
        let chunk_results = map_chunks_parallel(source.len(), &starts, |_, range| {
            parse_chunk_images_and_links(
                &source[range.clone()],
                &parse_ref[range.clone()],
                wiki_masked,
                range.start,
                false,
            )
            .1
        });
        chunk_results
            .into_iter()
            .flatten()
            .map(|(link, _)| link)
            .collect()
    }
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
    if let Some(file) = attachment(target, wiki, vault, from) {
        return file;
    }
    let (path, heading) = match destination(target, wiki) {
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
            return ResolvedLink {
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
        Destination::Note { path, heading } => (path, heading),
    };
    let resolution = if path.is_empty() {
        Resolution::Resolved { path: from.into() }
    } else if wiki {
        vault.resolve_from(&path, from)
    } else {
        vault.resolve_markdown(&path, from)
    };
    resolved_note(resolution, target, wiki, heading)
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
    fn from_chunk(source: &str, base_offset: usize) -> (usize, Vec<HeadingEntry>, Vec<BlockEntry>) {
        let arena = Arena::new();
        let root = parse_document(&arena, source, &render::comrak_options());
        let offsets = render::markdown_line_offsets(source);
        let line_offset = |line: usize| offsets.get(line.checked_sub(1)?).copied();
        let mut entries = Vec::new();
        let mut blocks = Vec::new();
        let mut previous_offset = None;
        let mut block_count = 0usize;
        for (block, top) in root.children().enumerate() {
            block_count = block + 1;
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
                            offset: base_offset + offset,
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
                        offset: base_offset + offset,
                        setext: h.setext,
                    },
                    supported_container: std::ptr::eq(node, top),
                });
            }
            previous_offset = top_offset;
        }
        (block_count, entries, blocks)
    }

    /// Parse once per target revision, then reuse for links and the TOC.
    pub fn new(source: &str) -> Self {
        let starts = comrak_chunk_starts(source);
        let _phase = crate::open_diagnostics::phase("parse");
        if starts.len() < 2 {
            let (_, entries, blocks) = Self::from_chunk(source, 0);
            return Self { entries, blocks };
        }
        let chunks = map_chunks_parallel(source.len(), &starts, |_, range| {
            Self::from_chunk(&source[range.clone()], range.start)
        });
        let mut entries = Vec::new();
        let mut blocks = Vec::new();
        let mut block_base = 0usize;
        for (block_count, mut chunk_entries, mut chunk_blocks) in chunks {
            for entry in &mut chunk_entries {
                entry.target.block += block_base;
            }
            for block in &mut chunk_blocks {
                block.target.block += block_base;
            }
            entries.extend(chunk_entries);
            blocks.extend(chunk_blocks);
            block_base += block_count;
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
