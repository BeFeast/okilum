//! Reference code from main (a3200ccf1) for output parity.

use super::*;

pub(crate) fn wiki_parse_source(source: &str) -> String {
    let mut bytes = source.as_bytes().to_vec();
    static WIKI: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\[\[([^\[\]\r\n]+)\]\]").unwrap());
    for prose in crate::prose::prose_spans(source) {
        for found in WIKI.find_iter(&source[prose.clone()]) {
            let start = prose.start + found.start();
            let end = prose.start + found.end();
            for at in start..end {
                if bytes[at] == b'|' {
                    bytes[at] = b'_';
                    if at > start && bytes[at - 1] == b'\\' {
                        bytes[at - 1] = b'_';
                    }
                }
            }
        }
    }
    String::from_utf8(bytes).expect("only ASCII separators replaced")
}

pub fn parse(source: &str) -> Vec<ParsedLink> {
    crate::open_diagnostics::count("link_parse_bytes", source.len());
    let arena = Arena::new();
    let parse_source = wiki_parse_source(source);
    let root = {
        let _phase = crate::open_diagnostics::phase("parse");
        parse_document(&arena, &parse_source, &render::comrak_options())
    };
    let lines = render::markdown_line_offsets(source);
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
            let checked = checked_link_end(
                node,
                &parse_source,
                &lines,
                start..end,
                wiki,
                &target,
                &title,
            );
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

fn fallback_after_strict(
    source: &str,
    strict: &[ParsedLink],
    mut resolve_target: impl FnMut(&str) -> ResolvedLink,
    allow_verified_outside: bool,
) -> Vec<(ParsedLink, Range<usize>)> {
    if !source.contains("](") || !source.contains(' ') {
        return Vec::new();
    }
    let prose = crate::prose::prose_spans(source);
    let bytes = source.as_bytes();
    let mut candidates = Vec::new();
    let mut masked = bytes.to_vec();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'[' || (at > 0 && matches!(bytes[at - 1], b'!' | b'[')) {
            at += 1;
            continue;
        }
        let start = at;
        let mut depth = 1;
        at += 1;
        while at < bytes.len() && depth > 0 && !matches!(bytes[at], b'\n' | b'\r') {
            match bytes[at] {
                b'\\' => {
                    at += 2;
                    continue;
                }
                b'[' => depth += 1,
                b']' => depth -= 1,
                _ => {}
            }
            at += 1;
        }
        if bytes.get(at) != Some(&b'(') || depth != 0 {
            continue;
        }
        at += 1;
        let target_start = at;
        depth = 0;
        while at < bytes.len() && !matches!(bytes[at], b'\n' | b'\r') {
            match bytes[at] {
                b'\\' => {
                    at += 2;
                    continue;
                }
                b'(' => depth += 1,
                b')' if depth == 0 => break,
                b')' => depth -= 1,
                _ => {}
            }
            at += 1;
        }
        if bytes.get(at) != Some(&b')') {
            continue;
        }
        let end = at + 1;
        let range = target_start..at;
        at = end;
        if !prose
            .iter()
            .any(|span| span.start <= start && end <= span.end)
        {
            continue;
        }
        if strict
            .iter()
            .any(|link| link.range.start < end && link.range.end > start)
        {
            continue;
        }
        let target = &source[range.clone()];
        if !target.contains(' ') || target.trim() != target || target.starts_with('<') {
            continue;
        }
        let resolved = resolve_target(target);
        if !matches!(resolved.status, "resolved" | "attachment")
            && !(allow_verified_outside && resolved.status == "outside_file")
        {
            continue;
        }
        // A second strict parse proves the candidate is a link in this context:
        // fenced/inline code, HTML, escapes and image labels remain excluded.
        masked[range.clone()].fill(b'x');
        candidates.push((start..end, range));
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let masked = String::from_utf8(masked).expect("whole destinations replaced with ASCII");
    parse(&masked)
        .into_iter()
        .filter_map(|mut link| {
            let (_, range) = candidates.iter().find(|(whole, _)| *whole == link.range)?;
            link.target = source[range.clone()].into();
            Some((link, range.clone()))
        })
        .collect()
}

pub(crate) fn parse_with(
    source: &str,
    resolve_target: impl FnMut(&str) -> ResolvedLink,
    allow_verified_outside: bool,
) -> Vec<ParsedLink> {
    let mut links = parse(source);
    let fallback = fallback_after_strict(source, &links, resolve_target, allow_verified_outside);
    links.extend(fallback.into_iter().map(|(link, _)| link));
    crate::open_diagnostics::count("parsed_links", links.len());
    links.sort_by_key(|link| link.range.start);
    links
}
