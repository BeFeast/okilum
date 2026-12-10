use crate::vault::{Resolution, Vault};
use comrak::nodes::{AstNode, NodeValue};
use comrak::options::Plugins;
use comrak::plugins::syntect::SyntectAdapter;
use comrak::{format_html_with_plugins, parse_document, Arena, Options};
use regex::Regex;
use std::borrow::Cow;
use std::sync::LazyLock;

pub mod block_embed;
pub mod clipboard;
mod extra_blank_lines;
pub use extra_blank_lines::extra_blank_lines;
pub mod image_reference;

pub const WIKI_SCHEME: &str = "okilum://open/";
pub const UNRESOLVED_SCHEME: &str = "okilum://unresolved/";
/// A link that names several notes. The target is carried verbatim so a client
/// can ask the vault for the candidates and let the reader choose; encoding one
/// of them into the URL here would be the guess this scheme exists to avoid.
pub const AMBIGUOUS_SCHEME: &str = "okilum://ambiguous/";

pub fn comrak_options() -> Options<'static> {
    let mut o = Options::default();
    o.extension.strikethrough = true;
    o.extension.table = true;
    o.extension.tasklist = true;
    o.extension.autolink = true;
    o.extension.footnotes = true;
    o.extension.front_matter_delimiter = Some("---".into());
    o.extension.wikilinks_title_after_pipe = true;
    o.extension.alerts = true;
    o.render.r#unsafe = true;
    o.render.hardbreaks = false;
    o
}

pub(crate) fn embed_regex() -> &'static Regex {
    static EMBED: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"!\[\[([^\]\[]+?)\]\]").unwrap());
    &EMBED
}

/// Attachments retain a visible file surface instead of becoming ordinary links.
/// Extensionless wiki targets keep note transclusion semantics.
pub fn file_embed_target(target: &str) -> bool {
    target
        .rsplit('/')
        .next()
        .unwrap_or(target)
        .rsplit_once('.')
        .is_some_and(|(_, ext)| !matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown"))
}

pub fn unavailable_file(target: &str) -> String {
    format!(
        "{UNAVAILABLE_IMAGE}?target={}",
        crate::document_links::encode(target)
    )
}

pub fn unavailable_target(url: &str) -> Option<String> {
    url.strip_prefix(&format!("{UNAVAILABLE_IMAGE}?target="))
        .map(crate::document_links::decode)
}

/// Obsidian embeds `![[x]]` are not comrak wikilinks; turn image embeds into
/// standard images and other embeds into plain wikilinks before parsing.
///
/// Code spans and blocks are left alone: an embed written inside one is an
/// example, not an embed (#20).
pub fn preprocess(text: &str) -> String {
    preprocess_with_files_cow(text, |_| false).into_owned()
}

fn preprocess_with_files(text: &str, is_file: impl Fn(&str) -> bool) -> String {
    preprocess_with_files_cow(text, is_file).into_owned()
}

fn preprocess_with_files_cow<'a>(text: &'a str, is_file: impl Fn(&str) -> bool) -> Cow<'a, str> {
    if !text.contains("![[") {
        return Cow::Borrowed(text);
    }
    crate::obsidian::replace_in_prose_cow(text, |prose| {
        if !prose.contains("![[") {
            return Cow::Borrowed(prose);
        }
        embed_regex().replace_all(prose, |cap: &regex::Captures| {
            let inner = cap[1].trim();
            let base = crate::document_links::wiki_parts(inner)
                .0
                .split('#')
                .next()
                .unwrap_or("")
                .trim();
            if crate::excalidraw::is_drawing(base) {
                let alias = crate::document_links::wiki_parts(inner).1.unwrap_or("");
                let title = alias.replace('"', "&quot;");
                return format!(
                    "![]({} \"okilum-drawing-size:{}\")",
                    crate::document_links::encode(base),
                    title
                );
            }
            if file_embed_target(base) || is_file(base) {
                format!("![]({})", base.replace(' ', "%20"))
            } else {
                format!("[[{inner}]]")
            }
        })
    })
}

/// Rewrite wikilink + local image URLs in the AST in place.
pub fn rewrite_links<'a>(root: &'a AstNode<'a>, vault: &Vault, note_rel: &str, source: &str) {
    let resolver = crate::document_links::IndexedResolver::new(vault);
    let lines = markdown_line_offsets(source);
    for node in root.descendants() {
        let mut data = node.data.borrow_mut();
        let pos = data.sourcepos;
        match &mut data.value {
            NodeValue::WikiLink(w) => {
                w.url = html_wiki_source(source, &lines, pos)
                    .map(|(target, _)| resolver.resolve(target, true, note_rel).url)
                    .unwrap_or_else(|| format!("{UNRESOLVED_SCHEME}invalid-source-range"));
            }
            NodeValue::Image(img) => {
                if !img.url.contains("://") {
                    img.url = image_file_url(&img.url, vault, &resolver, note_rel)
                        .unwrap_or_else(|| unavailable_file(&img.url));
                }
            }
            NodeValue::Link(link) => {
                link.url = resolver.resolve(&link.url, false, note_rel).url;
            }
            _ => {}
        }
    }
}

/// Comrak counts LF, CRLF and bare CR as line endings. Keep offsets in the
/// original bytes so source ranges still address the authored note.
pub(crate) fn markdown_line_offsets(source: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    std::iter::once(0)
        .chain(
            source
                .match_indices(['\r', '\n'])
                .filter_map(|(i, ending)| {
                    (ending == "\n" || bytes.get(i + 1) != Some(&b'\n')).then_some(i + 1)
                }),
        )
        .collect()
}

pub(crate) fn html_source_range(
    lines: &[usize],
    pos: comrak::nodes::Sourcepos,
) -> Option<std::ops::Range<usize>> {
    let start = lines
        .get(pos.start.line.checked_sub(1)?)?
        .checked_add(pos.start.column.checked_sub(1)?)?;
    let end = lines
        .get(pos.end.line.checked_sub(1)?)?
        .checked_add(pos.end.column)?;
    Some(start..end)
}

pub(crate) fn html_wiki_source<'a>(
    source: &'a str,
    lines: &[usize],
    pos: comrak::nodes::Sourcepos,
) -> Option<(&'a str, Option<&'a str>)> {
    let inner = source
        .get(html_source_range(lines, pos)?)?
        .strip_prefix("[[")?
        .strip_suffix("]]")?;
    Some(crate::document_links::wiki_parts(inner))
}

pub(crate) fn percent_decode(s: &str) -> String {
    crate::document_links::decode(s)
}

/// Split a wikilink target into `(note, heading)`: `a#h` -> `("a", "h")`,
/// `a` -> `("a", "")`, `#h` -> `("", "h")`. A block reference (`a#^id`) has no
/// heading to scroll to and comes back with an empty fragment (#49).
pub fn split_fragment(target: &str) -> (&str, &str) {
    match target.split_once('#') {
        Some((base, frag)) => {
            let frag = frag.trim();
            if frag.starts_with('^') {
                (base.trim(), "")
            } else {
                (base.trim(), frag)
            }
        }
        None => (target.trim(), ""),
    }
}

/// `#heading` for a `okilum://open/` URL, or nothing for an empty fragment.
fn fragment_suffix(fragment: &str) -> String {
    if fragment.is_empty() {
        String::new()
    } else {
        format!("#{}", fragment.replace(' ', "%20"))
    }
}

/// Index of the top-level block that is the heading `[[note#target]]` names,
/// in the Markdown `source` a reader renders — the same index the reader's
/// block list uses, so the shell can scroll straight to it (#49). Only real
/// headings count: a `#` inside a code span or a fence is text.
pub fn heading_block_index(source: &str, target: &str) -> Option<usize> {
    crate::document_links::heading(source, target)
        .ok()
        .map(|h| h.block)
}

/// Split a `okilum://open/` payload (scheme already stripped) into
/// `(rel, heading)`, percent decoded once. The inverse of the emitted URL.
pub fn split_open_url(rest: &str) -> (String, Option<String>) {
    match rest.split_once('#') {
        Some((rel, frag)) if !frag.is_empty() => (percent_decode(rel), Some(percent_decode(frag))),
        Some((rel, _)) => (percent_decode(rel), None),
        None => (percent_decode(rest), None),
    }
}

/// Whether a heading's text is the one a `[[note#Heading]]` link names.
/// Obsidian's rule, not GitHub's slug: the texts match case-insensitively
/// after trimming, and runs of whitespace count as one space (#49).
pub fn heading_matches(heading_text: &str, target: &str) -> bool {
    let target = normalized_heading(target);
    !target.is_empty() && normalized_heading(heading_text) == target
}

pub(crate) fn normalized_heading(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Full HTML pipeline for a note read from disk: the `okilum-cored` JSON-lines
/// `render` op and the MCP `render_note` tool. The shell renders an already
/// captured source through [`render_html_from_source`].
pub fn render_html(vault: &Vault, note_rel: &str, theme: &str) -> anyhow::Result<String> {
    render_html_from_source(vault, note_rel, &vault.read_note(note_rel)?, theme)
}

/// Render an already captured primary source without reopening the note.
pub fn render_html_from_source(
    vault: &Vault,
    note_rel: &str,
    raw: &str,
    theme: &str,
) -> anyhow::Result<String> {
    let text = preprocess(without_frontmatter(raw));
    let text = html_link_source(&text, vault, note_rel);
    let arena = Arena::new();
    let opts = comrak_options();
    let root = parse_html_source(&arena, &text, &opts);
    rewrite_links(root, vault, note_rel, &text);

    let adapter = SyntectAdapter::new(Some(theme));
    let mut plugins = Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(&adapter);

    let mut out = String::new();
    format_html_with_plugins(root, &opts, &mut out, &plugins)?;
    Ok(out)
}

pub(crate) fn parse_html_source<'a>(
    arena: &'a Arena<AstNode<'a>>,
    text: &str,
    options: &Options<'_>,
) -> &'a AstNode<'a> {
    let _phase = crate::open_diagnostics::phase("parse");
    parse_document(arena, text, options)
}

pub(crate) fn html_link_source(text: &str, vault: &Vault, note_rel: &str) -> String {
    let mut edits = Vec::new();
    for (link, destination) in crate::document_links::fallback_links(text, vault, note_rel) {
        let (path, heading) = link
            .target
            .split_once('#')
            .map_or((link.target.as_str(), None), |(p, h)| (p, Some(h)));
        let mut encoded = crate::document_links::encode(&crate::document_links::decode(path));
        if let Some(heading) = heading {
            encoded.push('#');
            encoded.push_str(&crate::document_links::encode(
                &crate::document_links::decode(heading),
            ));
        }
        edits.push((destination, encoded));
    }
    splice(text, edits)
}

/// Rewrite `[[wikilinks]]` and relative `[text](note.md)` links in Markdown
/// *source* into `okilum://` links, for a renderer that consumes Markdown
/// rather than an AST (the GPUI shell does). `from_note` is the vault-relative
/// path of the note being rendered, or `""` for a file outside the vault: bare
/// and qualified links still resolve against the vault, and a `../` link —
/// meaningless without a source location — comes back unresolved.
///
/// Kept in core, next to the AST-based [`rewrite_links`], so both renderers
/// share one resolver and one set of schemes. The shell used to carry its own
/// copy, and its absolute-path branch skipped it entirely (#15).
///
/// Only prose is rewritten. A `[[link]]` inside inline code, a fence or an
/// indented block is text about a link and comes through byte-for-byte; the
/// boundary and link ranges come from Comrak's parsed document.
pub fn rewrite_source_links(text: &str, vault: &Vault, from_note: &str) -> String {
    rewrite_source_links_collect(text, vault, from_note, &mut Vec::new())
}

fn rewrite_source_links_collect(
    text: &str,
    vault: &Vault,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> String {
    let resolver = crate::document_links::IndexedResolver::new(vault);
    rewrite_source_links_indexed(text, &resolver, from_note, identities)
}

fn rewrite_source_links_indexed(
    text: &str,
    resolver: &crate::document_links::IndexedResolver<'_>,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> String {
    let mut edits = Vec::new();
    let mut resolutions = std::collections::BTreeMap::new();
    let mut known: std::collections::HashSet<_> = identities.iter().cloned().collect();
    for link in resolver.parse(text, from_note).into_iter().rev() {
        let resolved = resolutions
            .entry((link.wiki, link.target.clone()))
            .or_insert_with(|| resolver.resolve(&link.target, link.wiki, from_note));
        let identity = crate::document_links::prepared::LinkIdentity {
            from: from_note.into(),
            target: link.target.clone(),
            wiki: link.wiki,
            url: resolved.url.clone(),
        };
        if known.insert(identity.clone()) {
            identities.push(identity);
        }
        // An unverified range keeps the link as authored rather than splice
        // the rewrite into the wrong bytes (#650).
        if resolved.status == "external" || !link.exact_range {
            continue;
        }
        let label = if link.wiki {
            link.label.replace("\\|", "|").replace('|', "\\|")
        } else {
            link.label
        };
        let title = if link.title.is_empty() {
            String::new()
        } else {
            format!(
                " \"{}\"",
                link.title.replace('\\', "\\\\").replace('"', "\\\"")
            )
        };
        edits.push((link.range, format!("[{label}]({}{title})", resolved.url)));
    }
    // Collected last link first, the order the identities record.
    edits.reverse();
    splice(text, edits)
}

/// `text` with each `(range, replacement)` applied, ranges in `text`'s own
/// coordinates and listed in document order. Ascending, disjoint ranges are
/// copied in one pass: splicing them one at a time from the end moves the
/// whole tail per edit, O(bytes × edits), which took most of a second for the
/// links of a 10 MiB note (#3073). Any other order keeps the right-to-left
/// splice result exactly.
pub(crate) fn splice(text: &str, edits: Vec<(std::ops::Range<usize>, String)>) -> String {
    splice_cow(text, edits).into_owned()
}

pub(crate) fn splice_cow<'a>(
    text: &'a str,
    edits: Vec<(std::ops::Range<usize>, String)>,
) -> Cow<'a, str> {
    if edits.is_empty() {
        return Cow::Borrowed(text);
    }
    let ordered = edits
        .windows(2)
        .all(|pair| pair[0].0.end <= pair[1].0.start);
    if !ordered {
        let mut output = text.to_owned();
        for (range, replacement) in edits.into_iter().rev() {
            output.replace_range(range, &replacement);
        }
        return Cow::Owned(output);
    }
    let extra: usize = edits.iter().map(|(_, replacement)| replacement.len()).sum();
    let mut output = String::with_capacity(text.len() + extra);
    let mut copied = 0;
    for (range, replacement) in edits {
        output.push_str(&text[copied..range.start]);
        output.push_str(&replacement);
        copied = range.end;
    }
    output.push_str(&text[copied..]);
    Cow::Owned(output)
}

/// Rewrite relative `![alt](image.png)` references in Markdown source to
/// absolute `file://` URLs resolved against the vault. Remote URLs are left
/// alone; an asset that cannot be found stays as written. Code spans and
/// blocks are not touched (#20).
pub fn rewrite_source_images(text: &str, vault: &Vault, note_rel: &str) -> String {
    let resolver = crate::document_links::IndexedResolver::new(vault);
    rewrite_source_images_indexed(text, vault, &resolver, note_rel)
}

fn resolve_source_image_url(
    url: &str,
    vault: &Vault,
    resolver: &crate::document_links::IndexedResolver<'_>,
    note_rel: &str,
) -> Option<String> {
    if url.contains("://") {
        return None;
    }
    let raw = percent_decode(url);
    if crate::excalidraw::is_drawing(&raw) {
        let link = resolver.resolve(&raw, true, note_rel);
        let mut candidates = if link.status == "ambiguous" {
            link.candidates.clone()
        } else {
            Vec::new()
        };
        let candidate = match link {
            link if link.status == "attachment" && link.candidates.len() == 1 => {
                Some(vault.root.join(&link.candidates[0]))
            }
            _ => match vault.resolve_from(&raw, note_rel) {
                crate::Resolution::Resolved { path } => Some(vault.root.join(path)),
                crate::Resolution::Ambiguous {
                    candidates: matches,
                } => {
                    candidates = matches;
                    None
                }
                _ => None,
            },
        };
        return Some(
            candidate
                .and_then(|p| url::Url::from_file_path(p).ok().map(String::from))
                .unwrap_or_else(|| {
                    format!(
                        "okilum-drawing-unavailable:{}",
                        crate::document_links::encode(
                            &serde_json::to_string(&crate::excalidraw::UnavailableDrawing {
                                target: raw.clone(),
                                candidates,
                            })
                            .expect("serializable drawing failure")
                        )
                    )
                }),
        );
    }
    Some(image_file_url(url, vault, resolver, note_rel).unwrap_or_else(|| unavailable_file(url)))
}

fn format_image_replacement(label: &str, url: String, title: &str) -> String {
    let title = if title.is_empty() {
        String::new()
    } else {
        format!(" \"{}\"", title.replace('\\', "\\\\").replace('"', "\\\""))
    };
    let destination = if url.contains(['(', ')', ' ', '\t', '\n']) {
        format!("<{url}>")
    } else {
        url
    };
    format!("![{}]({}{})", label, destination, title)
}

fn rewrite_source_images_indexed(
    text: &str,
    vault: &Vault,
    resolver: &crate::document_links::IndexedResolver<'_>,
    note_rel: &str,
) -> String {
    rewrite_source_images_with(text, |url| {
        resolve_source_image_url(url, vault, resolver, note_rel)
    })
}

/// Fused image + link rewrite in a single Comrak parse (chunk-parallel for long notes).
/// Produces byte-identical output and link identity order to running
/// `rewrite_source_images_indexed` followed by `rewrite_source_links_indexed`.
fn rewrite_source_images_and_links_indexed<'a>(
    text: &'a str,
    vault: &Vault,
    resolver: &crate::document_links::IndexedResolver<'_>,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> Cow<'a, str> {
    let include_images = text.contains("![");
    let (parsed_images, parsed_links) = crate::document_links::parse_images_and_links_with(
        text,
        include_images,
        |target| resolver.resolve(target, false, from_note),
        false,
    );
    let mut image_edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for img in parsed_images {
        if let Some(url) = resolve_source_image_url(&img.url, vault, resolver, from_note) {
            let replacement = format_image_replacement(&img.label, url, &img.title);
            image_edits.push((img.range, replacement));
        }
    }
    let mut consumed_images = vec![false; image_edits.len()];
    let mut link_edits = Vec::new();
    let mut resolutions = std::collections::BTreeMap::new();
    let mut known: std::collections::HashSet<_> = identities.iter().cloned().collect();
    for (link, label_range) in parsed_links.into_iter().rev() {
        let resolved = resolutions
            .entry((link.wiki, link.target.clone()))
            .or_insert_with(|| resolver.resolve(&link.target, link.wiki, from_note));
        let identity = crate::document_links::prepared::LinkIdentity {
            from: from_note.into(),
            target: link.target.clone(),
            wiki: link.wiki,
            url: resolved.url.clone(),
        };
        if known.insert(identity.clone()) {
            identities.push(identity);
        }
        if resolved.status == "external" || !link.exact_range {
            continue;
        }
        let mut label = if link.wiki {
            link.label.replace("\\|", "|").replace('|', "\\|")
        } else {
            link.label
        };
        // If this link's label contains any rewritten image, splice those inner
        // image edits into the link's label instead of emitting overlapping edits.
        if let Some(lr) = label_range {
            if !image_edits.is_empty() {
                let first = image_edits.partition_point(|(r, _)| r.start < lr.start);
                let mut inner = Vec::new();
                for (ix, (r, rep)) in image_edits.iter().enumerate().skip(first) {
                    if r.start >= lr.end {
                        break;
                    }
                    if r.end <= lr.end {
                        consumed_images[ix] = true;
                        inner.push(((r.start - lr.start)..(r.end - lr.start), rep.clone()));
                    }
                }
                if !inner.is_empty() {
                    label = splice(&label, inner);
                }
            }
        }
        let title = if link.title.is_empty() {
            String::new()
        } else {
            format!(
                " \"{}\"",
                link.title.replace('\\', "\\\\").replace('"', "\\\"")
            )
        };
        link_edits.push((link.range, format!("[{label}]({}{title})", resolved.url)));
    }
    link_edits.reverse();
    let mut all_edits: Vec<(std::ops::Range<usize>, String)> = image_edits
        .into_iter()
        .zip(consumed_images)
        .filter_map(|(edit, consumed)| (!consumed).then_some(edit))
        .collect();
    if all_edits.is_empty() {
        return splice_cow(text, link_edits);
    }
    if link_edits.is_empty() {
        return splice_cow(text, all_edits);
    }
    all_edits.extend(link_edits);
    all_edits.sort_by_key(|(range, _)| range.start);
    splice_cow(text, all_edits)
}

fn image_file_url(
    target: &str,
    vault: &Vault,
    resolver: &crate::document_links::IndexedResolver<'_>,
    from: &str,
) -> Option<String> {
    // This branch reads only captured entries/asset_map. Preserve the accepted
    // cached first-paint image identity until reconciliation completes.
    if !vault.paths_complete() && !vault.single_file {
        return vault
            .resolve_asset(&crate::document_links::decode(target), from)
            .and_then(|path| url::Url::from_file_path(path).ok())
            .map(String::from);
    }
    let resolved = resolver.resolve(target, false, from);
    (resolved.status == "attachment")
        .then(|| resolved.candidates.first())
        .flatten()
        .and_then(|path| url::Url::from_file_path(resolver.vault_root().join(path)).ok())
        .map(String::from)
}

/// Apply a caller-owned image URL resolver while keeping the reader's prose/code
/// boundary. None preserves the original URL; services can return opaque asset
/// references after reading bytes through their own bounded source store.
pub fn rewrite_source_images_with(
    text: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> String {
    if !text.contains("![") {
        return text.to_owned();
    }
    let arena = Arena::new();
    let root = {
        let _phase = crate::open_diagnostics::phase("parse");
        parse_document(&arena, text, &comrak_options())
    };
    let lines = markdown_line_offsets(text);
    let mut replacements = Vec::new();
    for node in root.descendants() {
        // Image labels are alt text. Avoid overlapping replacement ranges for
        // nested image syntax inside a label.
        if node
            .ancestors()
            .skip(1)
            .any(|parent| matches!(parent.data.borrow().value, NodeValue::Image(_)))
        {
            continue;
        }
        let data = node.data.borrow();
        let NodeValue::Image(image) = &data.value else {
            continue;
        };
        let Some(range) = html_source_range(&lines, data.sourcepos) else {
            continue;
        };
        if text.get(range.clone()).is_none() {
            continue;
        }
        let Some(url) = resolve(&image.url) else {
            continue;
        };
        // Preserve authored alt formatting, including brackets in code spans.
        let label = node
            .first_child()
            .zip(node.last_child())
            .and_then(|(first, last)| {
                let a = first.data.borrow().sourcepos.start;
                let b = last.data.borrow().sourcepos.end;
                text.get(html_source_range(
                    &lines,
                    comrak::nodes::Sourcepos { start: a, end: b },
                )?)
            })
            .unwrap_or("");
        replacements.push((range, format_image_replacement(label, url, &image.title)));
    }
    splice(text, replacements)
}

/// Rewrite Obsidian `==highlight==` spans in Markdown *source* into inline
/// `<mark>highlight</mark>` (#47). markdown-rs has no highlight extension, and
/// `<mark>` is what the shell's HTML renderer already understands.
///
/// Only balanced spans on one line are rewritten, and the text inside may not
/// start or end with whitespace: `==x==` and `==two words==` are highlights,
/// `== x ==`, `==x` and a bare `==` are literal. Code spans and blocks are
/// never touched, so `` `==x==` `` documents the syntax instead of using it
/// (the same boundary as links, drawn by [`crate::prose::prose_spans`]).
pub fn rewrite_highlights(text: &str) -> String {
    rewrite_highlights_cow(text).into_owned()
}

pub(crate) fn rewrite_highlights_cow(text: &str) -> Cow<'_, str> {
    if !text.contains("==") {
        return Cow::Borrowed(text);
    }
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"==([^\s=](?:[^=\n]*[^\s=])?)==").unwrap());
    crate::obsidian::replace_in_prose_cow(text, |prose| {
        if !prose.contains("==") {
            return Cow::Borrowed(prose);
        }
        RE.replace_all(prose, "<mark>$1</mark>")
    })
}

/// Render one paragraph or heading of (already rewritten) Markdown source to
/// a single line of HTML, for a reader that shows highlighted blocks through
/// its HTML path (#47).
///
/// `source` is the block's byte range as the parser reports it, so its
/// continuation lines still carry the container prefixes of the surrounding
/// quote or list (`> `, indentation). Those are stripped: inside one paragraph
/// a leading `>` or run of spaces can only be a prefix, never block structure.
/// Soft line breaks are collapsed to spaces so a hard-wrapped paragraph reflows
/// instead of rendering one visual line per source line.
pub fn block_html(source: &str) -> String {
    let mut markdown = String::with_capacity(source.len());
    for (i, line) in source.lines().enumerate() {
        if i > 0 {
            markdown.push('\n');
            markdown.push_str(line.trim_start_matches([' ', '\t', '>']));
        } else {
            markdown.push_str(line);
        }
    }
    let arena = Arena::new();
    let opts = comrak_options();
    let root = {
        let _phase = crate::open_diagnostics::phase("parse");
        parse_document(&arena, &markdown, &opts)
    };
    let mut out = String::new();
    if comrak::format_html(root, &opts, &mut out).is_err() {
        return String::new();
    }
    out.trim_end().replace('\n', " ")
}

/// Split leading YAML frontmatter at its first document boundary. Both `---`
/// and YAML's explicit `...` end are accepted; later Markdown fences cannot
/// extend the envelope. Slices retain the authored LF/CRLF and BOM bytes.
pub(crate) fn split_frontmatter(s: &str) -> Option<(&str, &str)> {
    let candidate = s.strip_prefix('\u{feff}').unwrap_or(s);
    let rest = candidate
        .strip_prefix("---\r\n")
        .or_else(|| candidate.strip_prefix("---\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if matches!(line, "---\n" | "---\r\n" | "...\n" | "...\r\n") {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// Strip leading YAML frontmatter for rendering without normalizing source bytes.
/// Accept LF/CRLF and a UTF-8 BOM. An unterminated block remains visible.
pub fn without_frontmatter(s: &str) -> &str {
    split_frontmatter(s).map_or(s, |(_, body)| body)
}

#[cfg(test)]
mod frontmatter_tests {
    use super::without_frontmatter;
    #[test]
    fn render_frontmatter_accepts_crlf_bom_and_preserves_body_bytes() {
        for opening in ["---\n", "---\r\n", "\u{feff}---\r\n"] {
            for closing in ["---\n", "---\r\n"] {
                let source = format!("{opening}type: Note\r\n{closing}# Body\r\n[[Link]]\n");
                assert_eq!(without_frontmatter(&source), "# Body\r\n[[Link]]\n");
            }
        }
        for source in [
            "---\r\nunfinished",
            "# Note\n---\nbody",
            "---\nmetadata\n---",
        ] {
            assert_eq!(without_frontmatter(source), source);
        }
    }
}

/// Produce the Markdown source a reader should render for `rel`, with links and
/// images already rewritten to `okilum://` and `file://`, and `==highlights==`
/// rewritten to `<mark>` (#47).
///
/// `rel` may be **vault-relative** or an **absolute path to a file outside the
/// vault** (a fixture, a scratch note). The only thing an absolute path changes
/// is where the bytes come from — it does not change how links are rewritten.
/// That distinction is the whole of #15: the shell used to branch on
/// `is_absolute()` and skip link rewriting entirely on that path, so one file
/// rendered two different ways depending on how it was addressed.
///
/// A file outside the vault has no vault-relative identity, so relative `../`
/// links in it resolve to nothing rather than being guessed at by suffix.
pub fn note_source(vault: &Vault, rel: &str) -> anyhow::Result<String> {
    let (raw, from, _) = read_source(vault, rel)?;
    Ok(process_source(
        without_frontmatter(&raw),
        vault,
        from,
        false,
    ))
}

/// [`note_source`] with `![[note]]` and `![[note#Heading]]` embeds expanded
/// inline for the desktop reader (#49). The MCP `read_note` keeps returning
/// [`note_source`]: an agent asking for a note's source wants the embed as
/// written, not the other note's body spliced in.
pub fn reader_source(vault: &Vault, rel: &str) -> anyhow::Result<String> {
    Ok(reader_document(vault, rel)?.rendered)
}

/// One primary-file snapshot for rendering and exact select-all Source copy.
/// Embedded notes contribute only to `rendered`; `original_body` retains their
/// authored embed syntax. Both values exclude the same leading frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderDocument {
    /// Display source; exact UTF-8 only when `encoding_damaged` is false.
    pub canonical_source: std::sync::Arc<str>,
    /// A lossy display is never eligible as canonical editor input.
    pub encoding_damaged: bool,
    pub rendered: String,
    pub original_body: String,
    pub links: Vec<crate::document_links::prepared::LinkIdentity>,
    /// The leading YAML frontmatter text, for read-only properties (#386).
    pub frontmatter: Option<String>,
}

/// Read the primary note once and derive both Reader representations from it.
/// This avoids pairing displayed input with a later external edit when copying.
/// As with [`reader_source`], `rel` accepts vault-relative and absolute paths.
pub fn reader_document(vault: &Vault, rel: &str) -> anyhow::Result<ReaderDocument> {
    let (raw, from, encoding_damaged) = {
        let _phase = crate::open_diagnostics::phase("read_source");
        read_source(vault, rel)?
    };
    let mut document = reader_document_from_source(vault, from, &raw);
    document.encoding_damaged = encoding_damaged;
    Ok(document)
}

/// Fast display title matching [`crate::note_title::from_bytes`], avoiding a
/// full-document Comrak parse on multi-megabyte notes when the first non-blank
/// body line is an unambiguous ATX H1 or when the body contains no H1 markers.
pub fn display_title(raw: &str) -> Option<String> {
    let body = without_frontmatter(raw);
    let body_bytes = body.as_bytes();
    // Comrak handles UTF-8 BOM at the start of body and bare CR line breaks,
    // which `str::lines()` does not split; defer those rare inputs to the
    // canonical whole-document title parser.
    let has_bare_cr = body_bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && body_bytes.get(i + 1) != Some(&b'\n'));
    if has_bare_cr || body.starts_with('\u{feff}') {
        return crate::note_title::from_bytes(raw.as_bytes());
    }
    if let Some(first_line) = body
        .lines()
        .find(|line| !line.trim_matches([' ', '\t', '\r']).is_empty())
    {
        let stripped = first_line.trim_end_matches('\r');
        let indent = stripped.bytes().take(4).take_while(|&b| b == b' ').count();
        let rest = &stripped[indent..];
        if indent <= 3
            && rest.starts_with('#')
            && matches!(rest.as_bytes().get(1), Some(b' ' | b'\t'))
            && !rest.contains(['[', '<'])
        {
            let arena = Arena::new();
            let doc = parse_document(&arena, stripped, &Options::default());
            if let Some(node) = doc.first_child() {
                if matches!(&node.data.borrow().value, NodeValue::Heading(h) if h.level == 1) {
                    let mut title = String::new();
                    for part in node.descendants() {
                        match &part.data.borrow().value {
                            NodeValue::Text(text) => title.push_str(text),
                            NodeValue::Code(code) => title.push_str(&code.literal),
                            NodeValue::SoftBreak | NodeValue::LineBreak => title.push(' '),
                            _ => {}
                        }
                    }
                    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !title.is_empty() {
                        return Some(title);
                    }
                }
            }
        }
    }
    if body.len() > 16 * 1024 {
        let maybe_h1 = body.lines().any(|line| {
            let line = line.trim_end_matches('\r');
            let indent = line.bytes().take(4).take_while(|&b| b == b' ').count();
            if indent > 3 {
                return false;
            }
            let rest = &line[indent..];
            (rest.starts_with('#') && matches!(rest.as_bytes().get(1), None | Some(b' ' | b'\t')))
                || (rest.starts_with('=') && rest.trim_start_matches('=').trim().is_empty())
        });
        if !maybe_h1 {
            let yaml = crate::properties::frontmatter_block(raw)?;
            let metadata: serde_yaml::Value = serde_yaml::from_str(yaml).ok()?;
            let title = metadata.get("title")?.as_str()?;
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            return (!title.is_empty()).then_some(title);
        }
    }
    crate::note_title::from_bytes(raw.as_bytes())
}

/// Derive Reader input from a captured source. A provisional vault keeps embeds
/// pending until reconciliation, so a warm first publication need not hydrate them.
pub fn reader_document_from_source(vault: &Vault, from: &str, raw: &str) -> ReaderDocument {
    let body = without_frontmatter(raw);
    let mut links = Vec::new();
    let rendered = process_source_collect(body, vault, from, true, true, &mut links);
    ReaderDocument {
        canonical_source: raw.into(),
        encoding_damaged: vault.note_encoding_damaged(from),
        rendered,
        original_body: body.to_string(),
        links,
        frontmatter: crate::properties::frontmatter_block(raw).map(str::to_owned),
    }
}

#[cfg(test)]
mod reader_document_tests {
    use super::*;

    #[test]
    fn yaml_document_end_retains_reader_body_properties_and_contents() {
        let fixture = tempfile::tempdir().unwrap();
        let mut vault = Vault::from_note_paths(["note.md".into()]);
        vault.root = fixture.path().to_owned();
        let body = "\n# Introduction\n\nEarly body.\n\nWhat is Markdown?\n=================\n\n```markdown\n---\n# Fenced example\n```\n\n# Later section\n";
        for newline in ["\n", "\r\n"] {
            for bom in ["", "\u{feff}"] {
                // The ordinary delimiter is a positive control for the YAML end.
                for closing in ["---", "..."] {
                    let yaml = format!("title: CommonMark{newline}");
                    let source = format!("{bom}---{newline}{yaml}{closing}{newline}{body}");
                    std::fs::write(fixture.path().join("note.md"), &source).unwrap();
                    let document = reader_document(&vault, "note.md").unwrap();
                    assert_eq!(document.canonical_source.as_ref(), source);
                    assert_eq!(document.original_body, body);
                    assert_eq!(document.rendered, body);
                    assert_eq!(document.frontmatter.as_deref(), Some(yaml.as_str()));
                    let properties =
                        crate::properties::parse(document.frontmatter.as_deref().unwrap()).unwrap();
                    assert_eq!(properties.len(), 1);
                    assert_eq!(properties[0].key, "title");
                    let facets = crate::facets::extract(&source);
                    assert_eq!(
                        facets.frontmatter.get("title").map(String::as_str),
                        Some("CommonMark")
                    );
                    assert_eq!(facets.headings, ["Introduction", "Later section"]);
                    let headings = crate::document_links::HeadingInventory::new(&document.rendered);
                    assert_eq!(
                        headings
                            .entries
                            .iter()
                            .map(|h| h.text.as_str())
                            .collect::<Vec<_>>(),
                        ["Introduction", "What is Markdown?", "Later section"]
                    );
                    let html =
                        render_html_from_source(&vault, "note.md", &source, "InspiredGitHub")
                            .unwrap();
                    assert!(html.contains("<h1>Introduction</h1>"), "{html}");
                    assert!(html.contains("Early body."), "{html}");
                    assert!(html.contains("<h1>What is Markdown?</h1>"), "{html}");
                    assert_eq!(
                        std::fs::read(fixture.path().join("note.md")).unwrap(),
                        source.as_bytes()
                    );
                }
            }
        }
    }

    #[test]
    fn yaml_document_end_reports_invalid_properties_without_hiding_the_body() {
        let vault = Vault::from_note_paths(["note.md".into()]);
        let body = "# Introduction\n\nEarly body.\n\n```markdown\n---\n```\n";
        for yaml in ["broken: [\n", "- unsupported sequence\n"] {
            for closing in ["---", "..."] {
                let source = format!("---\n{yaml}{closing}\n{body}");
                let document = reader_document_from_source(&vault, "note.md", &source);
                assert_eq!(document.canonical_source.as_ref(), source);
                assert_eq!(document.original_body, body);
                assert_eq!(document.rendered, body);
                assert!(
                    crate::properties::parse(document.frontmatter.as_deref().unwrap()).is_err()
                );
                assert_eq!(
                    crate::document_links::HeadingInventory::new(&document.rendered).entries[0]
                        .text,
                    "Introduction"
                );
            }
        }
        let source = "---\nbroken: [\n\n# Introduction\n\nEarly body.\n";
        let document = reader_document_from_source(&vault, "note.md", source);
        assert_eq!(document.canonical_source.as_ref(), source);
        assert_eq!(document.original_body, source);
        assert_eq!(document.rendered, source);
        assert!(document.frontmatter.is_none());
        assert!(
            render_html_from_source(&vault, "note.md", source, "InspiredGitHub")
                .unwrap()
                .contains("Introduction")
        );
    }

    #[test]
    fn a_block_resolves_reference_links_defined_elsewhere_in_the_note() {
        let note = "Intro [docs][ref].\n\n| a |\n|---|\n| [t][ref] |\n\n```\n[fake]: https://no.test\n```\n\n[ref]: https://x.test\n[^1]: footnote\n";
        assert_eq!(reference_definitions(note), "[ref]: https://x.test\n");
        let vault = Vault::from_note_paths(["note.md".into()]);
        let block = "| a |\n|---|\n| [t][ref] |\n";
        // Alone, the block cannot resolve the reference: positive control.
        let alone = reader_document_from_source(&vault, "note.md", block).rendered;
        assert!(!alone.contains("https://x.test"), "{alone}");
        let with = format!("{block}\n{}", reference_definitions(note));
        let rendered = reader_document_from_source(&vault, "note.md", &with).rendered;
        assert!(rendered.contains("https://x.test"), "{rendered}");
    }

    #[test]
    fn captured_primary_source_renders_without_reopening_the_file() {
        let fixture = tempfile::tempdir().unwrap();
        let mut vault = Vault::from_note_paths(["note.md".into(), "Target.md".into()]);
        vault.root = fixture.path().to_owned();
        // The selected note is currently absent: only the persisted input exists.
        let source = "---\ntitle: Saved\n---\n# Saved\n\n[[Target]]\n\n![[Target]]\n";
        let document = reader_document_from_source(&vault, "note.md", source);
        assert_eq!(document.canonical_source.as_ref(), source);
        assert_eq!(document.original_body, without_frontmatter(source));
        assert_eq!(document.frontmatter.as_deref(), Some("title: Saved\n"));
        assert!(document.rendered.contains("Saved"));
        assert!(document.rendered.contains(EMBED_PENDING));
        assert!(
            render_html_from_source(&vault, "note.md", source, "InspiredGitHub")
                .unwrap()
                .contains("Saved")
        );
        assert!(reader_document(&vault, "note.md").is_err());
    }

    #[test]
    fn pending_note_and_block_embeds_are_both_detected() {
        let vault = Vault::from_note_paths(["note.md".into(), "Target.md".into()]);
        for source in [
            "![[Target]]\n",
            "![[Target#^blk]]\n",
            "Text\n\n![[Target#^blk]]\n",
        ] {
            let document = reader_document_from_source(&vault, "note.md", source);
            assert!(has_pending_embeds(&document.rendered), "{source}");
        }
        // Positive controls: a resolved block embed, code and prose are not pending.
        let ready = block_embed::Info {
            path: Some("Target.md".into()),
            title: "Target".into(),
            id: "blk".into(),
            status: block_embed::Status::Ready,
        };
        let pending = block_embed::Info {
            status: block_embed::Status::Pending,
            ..ready.clone()
        };
        let fence =
            |info: &block_embed::Info| format!("~~~~{EMBED_LANG} {}\n~~~~\n", info.fence_meta());
        assert!(!has_pending_embeds(&fence(&ready)));
        assert!(has_pending_embeds(&fence(&pending)));
        assert!(!has_pending_embeds(
            "```rust\nlet pending = 1;\n```\nembed pending x\n"
        ));
        assert!(!has_pending_embeds(&format!(
            "~~~~{EMBED_LANG} {EMBED_MISSING} Target\n~~~~\n"
        )));
    }

    #[test]
    fn preserves_authored_body_across_reader_rewrites_and_path_forms() {
        let root = tempfile::Builder::new()
            .prefix("okilum-reader-source-")
            .tempdir()
            .unwrap();
        std::fs::write(root.path().join("target.md"), "# Target\n\nEmbedded text\n").unwrap();
        std::fs::write(root.path().join("image.png"), b"fixture").unwrap();
        let body = "\n  \n# Body\n\n==highlight== <mark>authored</mark> שלום café\n\n> [!note] Callout\n> [[target]]\n\n![image](image.png)\n\n![[target]]\n\n`==literal==`\n\n```md\n==code==\n```\n\n  \n";
        let path = root.path().join("note.md");
        for ending in ["\n", "\r\n"] {
            let body = body.replace('\n', ending);
            let raw = format!("\u{feff}---{ending}type: Note{ending}---{ending}{body}");
            std::fs::write(&path, &raw).unwrap();
            let vault = Vault::scan(root.path()).unwrap();
            for rel in ["note.md", path.to_str().unwrap()] {
                let document = reader_document(&vault, rel).unwrap();
                assert_eq!(document.canonical_source.as_bytes(), raw.as_bytes());
                assert_eq!(document.original_body.as_bytes(), body.as_bytes());
                assert!(document.rendered.contains("<mark>highlight</mark>"));
                assert!(document.rendered.contains("<mark>authored</mark>"));
                if ending == "\n" {
                    assert!(
                        document.rendered.contains("Embedded text"),
                        "{}",
                        document.rendered
                    );
                    assert!(!document.rendered.contains("![[target]]"));
                }
                assert!(document
                    .rendered
                    .contains(&format!("{WIKI_SCHEME}target.md")));
                assert!(document.rendered.contains("file://"));
                assert_eq!(reader_source(&vault, rel).unwrap(), document.rendered);
            }
        }
    }

    #[test]
    fn reload_keeps_equal_rendered_spellings_distinct_and_read_errors_explicit() {
        let root = tempfile::Builder::new()
            .prefix("okilum-reader-source-")
            .tempdir()
            .unwrap();
        let path = root.path().join("note.md");
        std::fs::write(&path, "==same==\n").unwrap();
        let vault = Vault::scan(root.path()).unwrap();
        let first = reader_document(&vault, "note.md").unwrap();
        std::fs::write(&path, "<mark>same</mark>\n").unwrap();
        let second = reader_document(&vault, "note.md").unwrap();
        assert_eq!(first.rendered, second.rendered);
        assert_eq!(first.original_body, "==same==\n");
        assert_eq!(second.original_body, "<mark>same</mark>\n");
        std::fs::remove_file(path).unwrap();
        assert!(reader_document(&vault, "note.md").is_err());
        assert_eq!(first.original_body, "==same==\n");
    }

    #[test]
    fn preserves_whitespace_only_body_and_unterminated_frontmatter() {
        let root = tempfile::Builder::new()
            .prefix("okilum-reader-source-")
            .tempdir()
            .unwrap();
        let path = root.path().join("note.md");
        std::fs::write(&path, "").unwrap();
        let vault = Vault::scan(root.path()).unwrap();
        for raw in [
            "",
            " \r\n\t\r\n",
            "---\nkey: unfinished\n",
            "---\r\nkey: value\r\n---\r\n \r\n\t",
        ] {
            std::fs::write(&path, raw).unwrap();
            assert_eq!(
                reader_document(&vault, "note.md").unwrap().original_body,
                without_frontmatter(raw)
            );
        }
    }
}

fn read_source<'a>(vault: &Vault, rel: &'a str) -> anyhow::Result<(String, &'a str, bool)> {
    let path = std::path::Path::new(rel);
    if path.is_absolute() {
        let source = crate::open_diagnostics::fs(|| crate::vault::read_display_source(path))?;
        Ok((source.text, "", source.encoding_damaged))
    } else {
        let source = vault.read_note_display(rel)?;
        Ok((source.text, rel, source.encoding_damaged))
    }
}

/// The rewrite pipeline for one note body, frontmatter already stripped.
/// `expand` runs the embed pass first, while `![[x]]` is still an embed:
/// [`preprocess`] turns whatever is left into a plain link, which is also
/// how an embed inside an embedded body becomes a link (depth 1).
fn process_source(body: &str, vault: &Vault, from: &str, expand: bool) -> String {
    process_source_collect(body, vault, from, expand, false, &mut Vec::new())
}

fn chain_cow<'a>(current: Cow<'a, str>, next: impl FnOnce(&str) -> Cow<'_, str>) -> Cow<'a, str> {
    match current {
        Cow::Borrowed(s) => match next(s) {
            Cow::Borrowed(_) => Cow::Borrowed(s),
            Cow::Owned(out) => Cow::Owned(out),
        },
        Cow::Owned(s) => match next(&s) {
            Cow::Borrowed(_) => Cow::Owned(s),
            Cow::Owned(out) => Cow::Owned(out),
        },
    }
}

/// `reader` adds the Obsidian presentation passes (#651): comments hidden,
/// math tagged for native rendering, footnotes numbered, block IDs marked. The MCP source keeps
/// the note as written.
fn process_source_collect(
    body: &str,
    vault: &Vault,
    from: &str,
    expand: bool,
    reader: bool,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> String {
    let s = if reader {
        let _phase = crate::open_diagnostics::phase("obsidian_before_links");
        crate::obsidian::before_links_cow(body)
    } else {
        Cow::Borrowed(body)
    };
    let resolver = crate::document_links::IndexedResolver::new(vault);
    // Resolve wiki file identity before lowering to Markdown image syntax:
    // wiki root-exact lookup must not acquire Markdown's source-relative bias.
    let s = chain_cow(s, |text| {
        if !text.contains("![[") {
            return Cow::Borrowed(text);
        }
        crate::obsidian::replace_in_prose_cow(text, |prose| {
            if !prose.contains("![[") {
                return Cow::Borrowed(prose);
            }
            embed_regex().replace_all(prose, |cap: &regex::Captures| {
                let base = crate::document_links::wiki_parts(cap[1].trim())
                    .0
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .trim();
                if crate::excalidraw::is_drawing(base) {
                    return cap[0].to_owned();
                }
                let resolved = resolver.resolve(base, true, from);
                if resolved.status == "attachment" {
                    if let Some(url) = resolved
                        .candidates
                        .first()
                        .and_then(|path| url::Url::from_file_path(vault.root.join(path)).ok())
                    {
                        return format!("![]({url})");
                    }
                }
                if file_embed_target(base) && vault.paths_complete() {
                    return format!("![]({})", unavailable_file(base));
                }
                cap[0].to_owned()
            })
        })
    });
    let s = if expand {
        let _phase = crate::open_diagnostics::phase("embeds");
        chain_cow(s, |text| {
            expand_embeds_structure_cow(text, vault, from, identities, true)
        })
    } else {
        s
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("preprocess");
        chain_cow(s, |text| preprocess_with_files_cow(text, |_| false))
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("links");
        chain_cow(s, |text| {
            rewrite_source_images_and_links_indexed(text, vault, &resolver, from, identities)
        })
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("highlights");
        chain_cow(s, rewrite_highlights_cow)
    };
    let s = if reader {
        let _phase = crate::open_diagnostics::phase("obsidian_after_links");
        chain_cow(s, crate::obsidian::after_links_cow)
    } else {
        s
    };
    s.into_owned()
}

/// Heading-relevant Reader transforms over an already-read source snapshot.
/// Standalone embeds retain the same fenced block boundaries as rendering, but
/// their bodies are not read: fenced contents contribute no document anchors.
pub fn reader_heading_source(vault: &Vault, rel: &str, raw: &str) -> String {
    let body = crate::obsidian::before_links(without_frontmatter(raw));
    let structural = expand_embeds_structure(&body, vault, rel, &mut Vec::new(), false);
    let s = process_source(&structural, vault, rel, false);
    crate::obsidian::after_links(&s)
}

/// Info-string tag of the fence an expanded embed is wrapped in. The shell's
/// block parser matches a code node with this language and renders it as an
/// embed; every other renderer shows the body as a code block, which is
/// legible if not pretty.
pub const EMBED_LANG: &str = "embed";
/// Info-string marker for an embed whose target is not in the vault; the rest
/// of the line is the target as written.
pub const EMBED_MISSING: &str = "missing";
/// Inventory is still loading; absence has not been established.
pub const EMBED_PENDING: &str = "pending";

/// Whether rendered source still holds an embed waiting for the inventory:
/// a note embed (`embed pending …`) or a block embed (`embed block {…}` with
/// status `Pending`). Both resolve only when the document is rendered again.
/// The note's link reference definitions (`[id]: url`), one per line, outside
/// fenced code. A Live Preview block is prepared from its own Markdown; these
/// keep its reference links resolving against the whole note (#1067).
/// Footnote definitions are left out: appended to a block they would render a
/// footnote list under it.
pub fn reference_definitions(source: &str) -> String {
    let mut out = String::new();
    let mut fence: Option<(u8, usize)> = None;
    for line in source.lines() {
        let trimmed = line.trim_start_matches(' ');
        let marker = trimmed.bytes().next().filter(|b| *b == b'`' || *b == b'~');
        if let Some(byte) = marker {
            let run = trimmed.bytes().take_while(|b| *b == byte).count();
            if run >= 3 && line.len() - trimmed.len() <= 3 {
                match fence {
                    None => fence = Some((byte, run)),
                    Some((open, len)) if open == byte && run >= len => fence = None,
                    _ => {}
                }
                continue;
            }
        }
        if fence.is_none()
            && crate::source_classifier::definition_row(line)
            && !trimmed.starts_with("[^")
        {
            out.push_str(line.trim_end_matches('\r'));
            out.push('\n');
        }
    }
    out
}

/// The URL of an image that did not resolve to a vault file.
pub const UNAVAILABLE_IMAGE: &str = "okilum-asset://unavailable";

/// Whether `rendered` shows an image or drawing that did not resolve. Before
/// the vault inventory is complete a local file can be missing from it, so the
/// note is rendered again once it completes (#1126).
pub fn has_unavailable_images(rendered: &str) -> bool {
    rendered.contains(UNAVAILABLE_IMAGE) || rendered.contains("okilum-drawing-unavailable:")
}

pub fn has_pending_embeds(rendered: &str) -> bool {
    rendered.lines().any(|line| {
        let Some(meta) = line
            .trim_start_matches('~')
            .strip_prefix(EMBED_LANG)
            .and_then(|rest| rest.strip_prefix(' '))
            .filter(|_| line.starts_with("~~~"))
        else {
            return false;
        };
        meta.strip_prefix(EMBED_PENDING)
            .is_some_and(|rest| rest.starts_with(' '))
            || block_embed::Info::parse(meta)
                .is_some_and(|info| info.status == block_embed::Status::Pending)
    })
}

/// Expand `![[note]]` and `![[note#Heading]]` embeds that stand alone on a
/// line into the target note's body (or that heading's section), each already
/// rewritten against *its own* note and wrapped in a tilde fence tagged
/// [`EMBED_LANG`] with the `okilum://open/` payload (`path#heading`) as the
/// info string (#49).
///
/// - Only targets that resolve to a note are expanded; an image embed, an
///   ambiguous target, or an embed inside code is left for [`preprocess`] as
///   before. An unresolved target, a resolved note that cannot be read, or a
///   heading the note does not have, renders as an `embed missing` fence.
/// - Depth is 1: embeds inside the embedded body are not expanded, so they
///   come out as plain links. A note embedding itself is the one cycle depth
///   cannot break and is reported as missing.
/// - The fence is longer than any run of tildes starting a line of the body,
///   so the body cannot close it early.
pub fn expand_embeds(text: &str, vault: &Vault, from_note: &str) -> String {
    expand_embeds_collect(text, vault, from_note, &mut Vec::new())
}

fn expand_embeds_collect(
    text: &str,
    vault: &Vault,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> String {
    expand_embeds_structure(text, vault, from_note, identities, true)
}

fn expand_embeds_structure(
    text: &str,
    vault: &Vault,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
    read_bodies: bool,
) -> String {
    expand_embeds_structure_cow(text, vault, from_note, identities, read_bodies).into_owned()
}

fn expand_embeds_structure_cow<'a>(
    text: &'a str,
    vault: &Vault,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
    read_bodies: bool,
) -> Cow<'a, str> {
    if !text.contains("![[") {
        return Cow::Borrowed(text);
    }
    static EMBED_LINE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[ \t]*!\[\[([^\]\[]+?)\]\][ \t]*$").unwrap());
    crate::obsidian::replace_in_prose_cow(text, |prose| {
        if !prose.contains("![[") {
            return Cow::Borrowed(prose);
        }
        let mut out = String::with_capacity(prose.len());
        let mut changed = false;
        for line in prose.split_inclusive('\n') {
            let Some(cap) = EMBED_LINE_RE.captures(line.trim_end_matches('\n')) else {
                out.push_str(line);
                continue;
            };
            crate::open_diagnostics::count("embeds", 1);
            let inner = cap[1].trim();
            let target = inner.split('|').next().unwrap_or("").trim();
            let (base, heading) = split_fragment(target);
            // `![[note#^id]]` embeds one block (#651); split_fragment drops it.
            let block = target
                .split_once('#')
                .and_then(|(_, f)| f.trim().strip_prefix('^'))
                .filter(|id| !id.is_empty());
            let heading = block.map_or(heading, |_| "");
            let ext = base.rsplit('.').next().unwrap_or("").to_lowercase();
            if crate::excalidraw::is_drawing(base)
                || (!base.is_empty() && base.contains('.') && ext != "md")
            {
                // An image or other asset: not ours.
                out.push_str(line);
                continue;
            }
            if !(vault.paths_complete() || vault.single_file && vault.inventory_scanned) {
                changed = true;
                if let Some(id) = block {
                    let info = block_embed::Info {
                        path: None,
                        title: Vault::title_of(base),
                        id: id.into(),
                        status: block_embed::Status::Pending,
                    };
                    out.push_str(&format!(
                        "\n~~~~{EMBED_LANG} {}\n~~~~\n\n",
                        info.fence_meta()
                    ));
                    continue;
                }
                out.push_str(&format!(
                    "\n~~~~{EMBED_LANG} {EMBED_PENDING} {target}\n~~~~\n\n"
                ));
                continue;
            }
            let path = if base.is_empty() {
                from_note.to_string()
            } else {
                match vault.resolve_from(base, from_note) {
                    Resolution::Resolved { path } => path,
                    // Several notes answer: leave the ambiguous link for the
                    // reader to pick from, as with a plain wikilink.
                    Resolution::Ambiguous { .. } => {
                        out.push_str(line);
                        continue;
                    }
                    Resolution::Unresolved => String::new(),
                }
            };
            changed = true;
            if !read_bodies {
                // Match the rendering branch's prose boundaries without reading
                // embedded notes (resolved, missing, self, and unreadable alike).
                out.push_str(&format!("\n~~~~{EMBED_LANG}\n~~~~\n\n"));
                continue;
            }
            if let Some(id) = block {
                use block_embed::{Info, Status};
                let mut info = Info {
                    path: (!path.is_empty()).then(|| path.clone()),
                    title: Vault::title_of(if path.is_empty() { base } else { &path }),
                    id: id.into(),
                    status: Status::MissingNote,
                };
                let body = if path.is_empty() {
                    None
                } else if path == from_note {
                    info.status = Status::SelfReference;
                    None
                } else {
                    match vault.read_note(&path) {
                        Ok(raw) => {
                            info.title = crate::note_title::from_bytes(
                                &raw.as_bytes()[..raw.len().min(16 * 1024)],
                            )
                            .unwrap_or(info.title);
                            match crate::obsidian::block_section_result(
                                without_frontmatter(&raw),
                                id,
                            ) {
                                Ok(body) => {
                                    info.status = Status::Ready;
                                    Some(body)
                                }
                                Err(crate::obsidian::BlockSectionFailure::Missing) => {
                                    info.status = Status::MissingBlock;
                                    None
                                }
                                Err(crate::obsidian::BlockSectionFailure::Ambiguous) => {
                                    info.status = Status::DuplicateBlock;
                                    None
                                }
                            }
                        }
                        Err(_) => {
                            info.status = Status::UnreadableNote;
                            None
                        }
                    }
                };
                let body = body
                    .map(|body| {
                        process_source_collect(&body, vault, &path, false, true, identities)
                    })
                    .unwrap_or_default();
                let fence = "~".repeat(tilde_fence_len(&body));
                out.push_str(&format!(
                    "\n{fence}{EMBED_LANG} {}\n{}{fence}\n\n",
                    info.fence_meta(),
                    if body.is_empty() {
                        String::new()
                    } else {
                        format!("{}\n", body.trim_end_matches('\n'))
                    }
                ));
                continue;
            }
            let body = if path.is_empty() || path == from_note {
                None
            } else {
                vault
                    .read_note(&path)
                    .ok()
                    .and_then(|raw| embed_section(&raw, block, heading))
            };
            match body {
                Some(body) => {
                    let body = process_source_collect(&body, vault, &path, false, true, identities);
                    let fence = "~".repeat(tilde_fence_len(&body));
                    let fragment = match block {
                        Some(id) => format!("#^{id}"),
                        None => fragment_suffix(heading),
                    };
                    out.push_str(&format!(
                        "\n{fence}{EMBED_LANG} {}{}\n{}\n{fence}\n\n",
                        path.replace(' ', "%20"),
                        fragment,
                        body.trim_end_matches('\n')
                    ));
                }
                None => {
                    out.push_str(&format!(
                        "\n~~~~{EMBED_LANG} {EMBED_MISSING} {target}\n~~~~\n\n"
                    ));
                }
            }
        }
        if changed {
            Cow::Owned(out)
        } else {
            Cow::Borrowed(prose)
        }
    })
}

pub(crate) fn embed_section(raw: &str, block: Option<&str>, heading: &str) -> Option<String> {
    let body = without_frontmatter(raw);
    if let Some(id) = block {
        crate::obsidian::block_section(body, id)
    } else if heading.is_empty() {
        Some(body.to_owned())
    } else {
        heading_section(body, heading)
    }
}

/// A tilde run one longer than any that starts a line of `body`, and at
/// least four, so it cannot be closed from inside.
fn tilde_fence_len(body: &str) -> usize {
    body.lines()
        .map(|l| l.trim_start().chars().take_while(|&c| c == '~').count())
        .max()
        .unwrap_or(0)
        .max(3)
        + 1
}

/// The section of `body` under the heading `[[note#target]]` names: the
/// heading line through the line before the next heading of the same or a
/// higher level. Headings inside code are text. `None` when no heading
/// matches.
pub fn heading_section(body: &str, target: &str) -> Option<String> {
    let prose = crate::prose::prose_spans(body);
    let is_prose = |off: usize| prose.iter().any(|r| r.contains(&off));
    let mut start = None;
    let mut level = 0;
    let mut off = 0;
    for line in body.split_inclusive('\n') {
        let at = off;
        off += line.len();
        let Some((lvl, text)) = atx_heading(line) else {
            continue;
        };
        if !is_prose(at) {
            continue;
        }
        match start {
            None if heading_matches(text, target) => {
                start = Some(at);
                level = lvl;
            }
            Some(s) if lvl <= level => return Some(body[s..at].to_string()),
            _ => {}
        }
    }
    start.map(|s| body[s..].to_string())
}

/// `(level, text)` of an ATX heading line, or `None`.
pub(crate) fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let t = line.trim_start_matches(' ');
    let level = t.chars().take_while(|&c| c == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &t[level..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    Some((level, text))
}

/// Strip inline Markdown from one line for plain display (backlink context,
/// #22). Emphasis markers go (`**x**`, `__x__`, `*x*`, `_x_` -> `x`), wikilinks
/// keep their alias or target (`[[a|b]]` -> `b`, `[[a#h]]` -> `a`), Markdown
/// links keep their text (`[t](url)` -> `t`), and leading block markers
/// (`>`, `-`, `*`, `+`, `1.`, `#`, task boxes) are trimmed. Code spans are
/// copied verbatim, backticks included: code stays code.
///
/// Hand-rolled rather than a Markdown parse because the input is a single
/// source line that may start mid-construct, and the goal is readable text,
/// not a faithful AST.
pub fn strip_inline_markdown(line: &str) -> String {
    strip_inline_markdown_tracking(line, None).0
}

/// `strip_inline_markdown`, also reporting where one wikilink landed.
///
/// `want` is a raw wikilink target as written (`[[target]]`, `[[target#h]]`,
/// `[[target|alias]]` all have target `target`). The returned range is the byte
/// span, inside the returned string, of the display text of the first wikilink
/// on the line whose target equals `want`; `None` when no such link is on the
/// line. Exists so the backlinks panel can mark the link that produced the
/// backlink inside its context line (#38) without a second pass that would
/// have to re-derive what this function stripped.
pub fn strip_inline_markdown_tracking(
    line: &str,
    want: Option<&str>,
) -> (String, Option<std::ops::Range<usize>>) {
    let body = strip_block_markers(line.trim());
    let mut found = None;
    let chars: Vec<char> = body.chars().collect();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '`' => {
                // Code span: copy through the matching closing run, or to the
                // end of the line if it never closes.
                let run = chars[i..].iter().take_while(|&&x| x == '`').count();
                let mut j = i + run;
                let mut close = None;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let r = chars[j..].iter().take_while(|&&x| x == '`').count();
                        if r == run {
                            close = Some(j + r);
                            break;
                        }
                        j += r;
                    } else {
                        j += 1;
                    }
                }
                let end = close.unwrap_or(chars.len());
                out.extend(&chars[i..end]);
                i = end;
            }
            '[' if chars.get(i + 1) == Some(&'[') => {
                // Wikilink. `![[...]]` embeds arrive here with the `!` already
                // emitted; that is fine for a context line.
                match find_seq(&chars, i + 2, &[']', ']']) {
                    Some(end) => {
                        let inner: String = chars[i + 2..end].iter().collect();
                        let shown = match inner.split_once('|') {
                            Some((_, alias)) => alias.to_string(),
                            None => inner.split(['#', '^']).next().unwrap_or(&inner).to_string(),
                        };
                        let target = inner.split(['#', '^', '|']).next().unwrap_or("").trim();
                        let start = out.len();
                        out.push_str(shown.trim());
                        if found.is_none() && want == Some(target) {
                            found = Some(start..out.len());
                        }
                        i = end + 2;
                    }
                    None => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            '[' => {
                // `[text](url)`: keep the text. Anything else with a bracket
                // is left alone.
                match find_seq(&chars, i + 1, &[']', '(']) {
                    Some(mid) => match chars[mid + 2..].iter().position(|&x| x == ')') {
                        Some(off) => {
                            let text: String = chars[i + 1..mid].iter().collect();
                            let base = out.len();
                            let (inner, range) = strip_inline_markdown_tracking(&text, want);
                            out.push_str(&inner);
                            if found.is_none() {
                                found = range.map(|r| base + r.start..base + r.end);
                            }
                            i = mid + 2 + off + 1;
                        }
                        None => {
                            out.push(c);
                            i += 1;
                        }
                    },
                    None => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            '*' => i += 1,
            '_' => {
                // Emphasis, unless it sits inside a word (`snake_case`).
                let prev_word = i > 0 && chars[i - 1].is_alphanumeric();
                let next_word = chars.get(i + 1).is_some_and(|x| x.is_alphanumeric());
                if prev_word && next_word {
                    out.push(c);
                }
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    (out, found)
}

/// Leading block markers of a source line: quotes, headings, list bullets,
/// ordered-list numbers, task boxes — any of them, nested, in any order.
fn strip_block_markers(mut s: &str) -> &str {
    loop {
        let t = s.trim_start();
        let next = if let Some(r) = t.strip_prefix('>') {
            r
        } else if t.starts_with('#') {
            let r = t.trim_start_matches('#');
            match r.strip_prefix(' ') {
                Some(r) => r,
                None => return t,
            }
        } else if let Some(r) = t
            .strip_prefix("- [ ] ")
            .or_else(|| t.strip_prefix("- [x] "))
        {
            r
        } else if let Some(r) = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
        {
            r
        } else if let Some(r) = t.strip_prefix(|c: char| c.is_ascii_digit()) {
            let r = r.trim_start_matches(|c: char| c.is_ascii_digit());
            match r.strip_prefix(". ").or_else(|| r.strip_prefix(") ")) {
                Some(r) => r,
                None => return t,
            }
        } else {
            return t;
        };
        if next.len() == t.len() {
            return t;
        }
        s = next;
    }
}

fn find_seq(chars: &[char], from: usize, seq: &[char]) -> Option<usize> {
    if from >= chars.len() {
        return None;
    }
    chars[from..]
        .windows(seq.len())
        .position(|w| w == seq)
        .map(|p| from + p)
}

#[cfg(test)]
mod callout_passthrough_tests {
    //! A callout is a blockquote to this module, and must come through
    //! `note_source` byte-for-byte so the shell's block parser sees the
    //! `[!type]` marker it matches on (#46).
    use super::*;

    const CALLOUTS: &str = "\
# T

> [!warning] Careful
> Body with `code` and a [[missing]] link.
>
> - one
> - two

> [!tip]-
> folded [text](https://x.y/z)
";

    #[test]
    fn callouts_survive_source_rewriting() {
        let root = std::env::temp_dir().join(format!("okilum-callout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("n.md"), CALLOUTS).unwrap();
        let vault = Vault::scan(&root).unwrap();
        let out = note_source(&vault, "n.md").unwrap();
        assert!(
            out.contains(
                "> [!warning] Careful
> Body with `code` and a [missing](okilum://unresolved/missing) link.
>
> - one
> - two
"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "> [!tip]-
> folded [text](https://x.y/z)
"
            ),
            "{out}"
        );
        assert_eq!(preprocess(CALLOUTS), CALLOUTS);
        assert_eq!(rewrite_source_images(CALLOUTS, &vault, "n.md"), CALLOUTS);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_callout_marker_is_prose_not_code() {
        let spans = crate::prose::prose_spans(CALLOUTS);
        let marker = CALLOUTS.find("[!warning]").unwrap();
        assert!(spans.iter().any(|s| s.contains(&marker)), "{spans:?}");
    }
}

#[cfg(test)]
mod highlight_tests {
    //! `==x==` becomes `<mark>x</mark>` in prose, and nowhere else (#47).
    use super::*;

    #[test]
    fn balanced_spans_are_rewritten() {
        assert_eq!(rewrite_highlights("a ==b== c"), "a <mark>b</mark> c");
        assert_eq!(
            rewrite_highlights("==two words== and ==more==."),
            "<mark>two words</mark> and <mark>more</mark>."
        );
        assert_eq!(rewrite_highlights("==x=="), "<mark>x</mark>");
        assert_eq!(
            rewrite_highlights("- [ ] task with ==hl== inside"),
            "- [ ] task with <mark>hl</mark> inside"
        );
        assert_eq!(
            rewrite_highlights("**bold ==in== bold**"),
            "**bold <mark>in</mark> bold**"
        );
    }

    #[test]
    fn unbalanced_spaced_and_bare_markers_stay_literal() {
        for s in [
            "==x",
            "x==",
            "a == b",
            "== x ==",
            "==",
            "====",
            "== ==",
            "a ==\nb==",
        ] {
            assert_eq!(rewrite_highlights(s), s, "{s:?}");
        }
    }

    #[test]
    fn code_is_skipped() {
        assert_eq!(rewrite_highlights("use `==x==` here"), "use `==x==` here");
        assert_eq!(
            rewrite_highlights("```\n==x==\n```\n==y==\n"),
            "```\n==x==\n```\n<mark>y</mark>\n"
        );
        assert_eq!(
            rewrite_highlights("    ==indented code==\n"),
            "    ==indented code==\n"
        );
        assert_eq!(
            rewrite_highlights("mixed `==a==` and ==b=="),
            "mixed `==a==` and <mark>b</mark>"
        );
    }

    #[test]
    fn callout_body_is_prose() {
        assert_eq!(
            rewrite_highlights("> [!note] Title\n> body with ==hl== here\n"),
            "> [!note] Title\n> body with <mark>hl</mark> here\n"
        );
    }

    #[test]
    fn note_source_rewrites_highlights_after_links() {
        let root = std::env::temp_dir().join(format!("okilum-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("target.md"), "# T\n").unwrap();
        std::fs::write(
            root.join("n.md"),
            "==see== [[target]] and `==code==`\n\n- [ ] open\n- [x] done\n- [X] DONE\n  - [ ] nested\n",
        )
        .unwrap();
        let vault = Vault::scan(&root).unwrap();
        let out = note_source(&vault, "n.md").unwrap();
        assert_eq!(
            out,
            format!(
                "<mark>see</mark> [target]({WIKI_SCHEME}target.md) and `==code==`\n\n- [ ] open\n- [x] done\n- [X] DONE\n  - [ ] nested\n"
            )
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn block_html_strips_container_prefixes_on_continuation_lines() {
        assert_eq!(
            block_html("a <mark>b</mark>\n> c\n>   d"),
            "<p>a <mark>b</mark> c d</p>"
        );
        assert_eq!(
            block_html("item <mark>b</mark>\n  wrapped"),
            "<p>item <mark>b</mark> wrapped</p>"
        );
    }

    #[test]
    fn block_html_renders_headings() {
        assert_eq!(
            block_html("## Title <mark>hl</mark>"),
            "<h2>Title <mark>hl</mark></h2>"
        );
    }

    #[test]
    fn block_html_keeps_marks_links_and_code() {
        let html = block_html("a <mark>b</mark> [t](okilum://open/x.md) `c`\nwrapped **d**");
        assert_eq!(
            html,
            "<p>a <mark>b</mark> <a href=\"okilum://open/x.md\">t</a> <code>c</code> wrapped <strong>d</strong></p>"
        );
    }
}

#[cfg(test)]
mod strip_tests {
    use super::strip_inline_markdown as strip;

    #[test]
    fn strong_and_emphasis() {
        assert_eq!(strip("**Read this file first**"), "Read this file first");
        assert_eq!(strip("__x__ and _y_"), "x and y");
        assert_eq!(strip("*x* is *not* __y__"), "x is not y");
    }

    #[test]
    fn underscores_inside_words_survive() {
        assert_eq!(
            strip("see snake_case_name here"),
            "see snake_case_name here"
        );
    }

    #[test]
    fn code_spans_are_kept_verbatim() {
        assert_eq!(strip("run `**not bold**` now"), "run `**not bold**` now");
        assert_eq!(strip("``a ` b`` and *x*"), "``a ` b`` and x");
        assert_eq!(strip("unclosed `[[a|b]] *x*"), "unclosed `[[a|b]] *x*");
    }

    #[test]
    fn wikilinks() {
        assert_eq!(strip("[[AGENTS|AGENTS.md]] first"), "AGENTS.md first");
        assert_eq!(strip("see [[_AgentContract]]"), "see _AgentContract");
        assert_eq!(
            strip("[[note#Heading]] and [[note^block|alias]]"),
            "note and alias"
        );
        assert_eq!(strip("[[broken"), "[[broken");
    }

    #[test]
    fn markdown_links() {
        assert_eq!(
            strip("open [the runbook](https://x.y/z) now"),
            "open the runbook now"
        );
        assert_eq!(strip("[**bold** text](u)"), "bold text");
        assert_eq!(strip("[not a link] (x)"), "[not a link] (x)");
    }

    #[test]
    fn leading_markers() {
        assert_eq!(strip("> quoted"), "quoted");
        assert_eq!(strip("- bullet"), "bullet");
        assert_eq!(strip("* bullet"), "bullet");
        assert_eq!(strip("1. first"), "first");
        assert_eq!(strip("## Heading"), "Heading");
        assert_eq!(strip("> - [ ] nested task"), "nested task");
        assert_eq!(strip("#tag stays"), "#tag stays");
        assert_eq!(strip("2024 was a year"), "2024 was a year");
    }

    #[test]
    fn issue_example() {
        assert_eq!(
            strip("- **Read this file first**: [[AGENTS|AGENTS.md]] and `rg`"),
            "Read this file first: AGENTS.md and `rg`"
        );
    }
}

#[cfg(test)]
mod drawing_path_tests {
    #[test]
    fn drawing_embed_punctuation_survives_markdown_parsing() {
        let source = super::preprocess("![[folder/a (v2)%\\draft.excalidraw|300]]");
        let arena = comrak::Arena::new();
        let root = comrak::parse_document(&arena, &source, &super::comrak_options());
        let urls = root
            .descendants()
            .filter_map(|node| match &node.data.borrow().value {
                comrak::nodes::NodeValue::Image(link) => Some(link.url.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(urls, ["folder/a%20%28v2%29%25%5Cdraft.excalidraw"]);
    }
}

#[cfg(test)]
mod splice_tests {
    use super::splice;

    fn right_to_left(text: &str, edits: &[(std::ops::Range<usize>, &str)]) -> String {
        let mut output = text.to_owned();
        for (range, replacement) in edits.iter().rev() {
            output.replace_range(range.clone(), replacement);
        }
        output
    }

    fn owned(edits: &[(std::ops::Range<usize>, &str)]) -> Vec<(std::ops::Range<usize>, String)> {
        edits
            .iter()
            .map(|(range, replacement)| (range.clone(), replacement.to_string()))
            .collect()
    }

    #[test]
    fn matches_right_to_left_splicing() {
        let text = "[[a]] and [[bé]] then [[c]]";
        let cases: &[&[(std::ops::Range<usize>, &str)]] = &[
            &[],
            &[(0..5, "[a](x)")],
            // Adjacent, empty and growing/shrinking edits in document order.
            &[
                (0..5, "[a](okilum://a)"),
                (5..5, "!"),
                (10..17, ""),
                (23..28, "[[C]]"),
            ],
            &[(0..0, "start "), (28..28, " end")],
            // Nested and overlapping: not ascending, so the old right-to-left result.
            &[(0..5, "AAAA"), (2..3, "x")],
            &[(0..10, "X"), (5..17, "Y")],
        ];
        for edits in cases {
            assert_eq!(
                splice(text, owned(edits)),
                right_to_left(text, edits),
                "{edits:?}"
            );
        }
    }

    #[test]
    fn many_edits_in_a_long_note_are_one_pass() {
        // 4 MiB with 40,000 links: splicing from the end moves ~80 GB here
        // (seconds even with memmove); one pass copies the note once (#3073).
        let link = "[[target]]";
        let line = format!("{link} {}\n", "x".repeat(94));
        let text = line.repeat(40_000);
        let edits: Vec<_> = (0..40_000)
            .map(|ix| {
                (
                    ix * line.len()..ix * line.len() + link.len(),
                    "[target](okilum://open/target.md)".to_string(),
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let output = splice(&text, edits);
        let elapsed = started.elapsed();
        assert_eq!(output.matches("](okilum://open/target.md)").count(), 40_000);
        assert!(!output.contains(link));
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    }
}

#[cfg(test)]
mod perf_differential_tests {
    use super::*;

    fn sequential_images_then_links(
        text: &str,
        vault: &Vault,
        from: &str,
    ) -> (String, Vec<crate::document_links::prepared::LinkIdentity>) {
        let resolver = crate::document_links::IndexedResolver::new(vault);
        let after_images = rewrite_source_images_indexed(text, vault, &resolver, from);
        let mut identities = Vec::new();
        let after_links =
            rewrite_source_links_indexed(&after_images, &resolver, from, &mut identities);
        (after_links, identities)
    }

    fn fused_images_and_links(
        text: &str,
        vault: &Vault,
        from: &str,
    ) -> (String, Vec<crate::document_links::prepared::LinkIdentity>) {
        let resolver = crate::document_links::IndexedResolver::new(vault);
        let mut identities = Vec::new();
        let out =
            rewrite_source_images_and_links_indexed(text, vault, &resolver, from, &mut identities)
                .into_owned();
        (out, identities)
    }

    #[test]
    fn fused_images_and_links_matches_sequential_on_edge_cases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("attachments")).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n").unwrap();
        std::fs::write(root.join("target.md"), "# Target\n").unwrap();
        std::fs::write(root.join("Space Note.md"), "# Space\n").unwrap();
        std::fs::write(root.join("attachments/pic.png"), b"png").unwrap();
        std::fs::write(root.join("attachments/other.png"), b"png").unwrap();
        std::fs::write(root.join("diagram.excalidraw"), b"{}").unwrap();
        let vault = Vault::scan(root).unwrap();

        let cases = [
            "Plain prose with no links or images.\n",
            "![pic](attachments/pic.png \"A \\\"quoted\\\" title\") and [[target|alias]].\n",
            "[![linked img](attachments/pic.png)](target.md \"Link title\")\n",
            "[![external linked img](attachments/pic.png)](https://example.com/x)\n",
            "[![two](attachments/pic.png) and ![second](attachments/other.png)](target.md)\n",
            "![outer ![inner](attachments/other.png)](attachments/pic.png)\n",
            "![missing](missing.png) and [[missing]] and [space](Space Note.md)\n",
            "[![img in space link](attachments/pic.png)](Space Note.md)\n",
            "| col | link |\n| --- | --- |\n| a | [[target\\|pipe alias]] |\n| b | ![t](attachments/pic.png) |\n",
            "| col |\n| --- |\n| ![p](attachments/pic.png \"[[A|B]]\") |\n",
            "| col |\n| --- |\n| ![alt [[A|B]]](attachments/pic.png) |\n",
            "[ok](target.md) [unfinished\\",
            "[ok](target.md) [label](target.md\\",
            "![alt [[a|b]]](attachments/pic.png) and `![code](attachments/pic.png)` and `[[target]]`\n",
            "```md\n![fenced](attachments/pic.png)\n[[target]]\n```\n\n![real](attachments/pic.png)\n",
            "![](diagram.excalidraw \"okilum-drawing-size:300\")\n",
        ];
        for source in cases {
            let (expected_out, expected_ids) =
                sequential_images_then_links(source, &vault, "note.md");
            let (actual_out, actual_ids) = fused_images_and_links(source, &vault, "note.md");
            assert_eq!(actual_out, expected_out, "output mismatch for {source:?}");
            assert_eq!(
                actual_ids, expected_ids,
                "identities mismatch for {source:?}"
            );
        }
    }

    /// Main (`1696c79c9`) reference fallback scanner copied verbatim as an independent oracle.
    fn main_oracle_fallback_links(
        source: &str,
        strict: &[crate::document_links::ParsedLink],
        mut resolve_target: impl FnMut(&str) -> crate::document_links::ResolvedLink,
        allow_verified_outside: bool,
    ) -> Vec<(crate::document_links::ParsedLink, std::ops::Range<usize>)> {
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
            at += 1;
            let mut depth = 1usize;
            while at < bytes.len() && depth > 0 && !matches!(bytes[at], b'\n' | b'\r') {
                match bytes[at] {
                    b'\\' => {
                        at = (at + 2).min(bytes.len());
                        continue;
                    }
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
                at += 1;
            }
            if depth != 0 || bytes.get(at) != Some(&b'(') {
                continue;
            }
            at += 1;
            let target_start = at;
            let mut parens = 0usize;
            while at < bytes.len() && !matches!(bytes[at], b'\n' | b'\r') {
                match bytes[at] {
                    b'\\' => {
                        at = (at + 2).min(bytes.len());
                        continue;
                    }
                    b'(' => parens += 1,
                    b')' if parens == 0 => break,
                    b')' => parens -= 1,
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
            masked[range.clone()].fill(b'x');
            candidates.push((start..end, range));
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let masked = String::from_utf8(masked).expect("whole destinations replaced with ASCII");
        crate::document_links::parse(&masked)
            .into_iter()
            .filter_map(|mut link| {
                let (_, range) = candidates.iter().find(|(whole, _)| *whole == link.range)?;
                link.target = source[range.clone()].into();
                Some((link, range.clone()))
            })
            .collect()
    }

    /// Main (`1696c79c9`) reference two-pass `rewrite_source_images` + `rewrite_source_links`
    /// using separate unmasked image Comrak parse and original non-lazy fallback scanner.
    fn main_oracle_images_then_links(
        text: &str,
        vault: &Vault,
        from: &str,
    ) -> (String, Vec<crate::document_links::prepared::LinkIdentity>) {
        let resolver = crate::document_links::IndexedResolver::new(vault);
        let after_images = rewrite_source_images_indexed(text, vault, &resolver, from);
        let strict = crate::document_links::parse(&after_images);
        let fallback = main_oracle_fallback_links(
            &after_images,
            &strict,
            |t| resolver.resolve(t, false, from),
            true,
        );
        let mut all: Vec<crate::document_links::ParsedLink> = strict;
        all.extend(fallback.into_iter().map(|(l, _)| l));
        all.sort_by_key(|l| l.range.start);
        let mut ids = Vec::new();
        let mut edits = Vec::new();
        let mut resolutions = std::collections::BTreeMap::new();
        let mut known = std::collections::HashSet::new();
        for link in all.into_iter().rev() {
            let resolved = resolutions
                .entry((link.wiki, link.target.clone()))
                .or_insert_with(|| resolver.resolve(&link.target, link.wiki, from));
            let identity = crate::document_links::prepared::LinkIdentity {
                from: from.into(),
                target: link.target.clone(),
                wiki: link.wiki,
                url: resolved.url.clone(),
            };
            if known.insert(identity.clone()) {
                ids.push(identity);
            }
            if resolved.status == "external" || !link.exact_range {
                continue;
            }
            let label = if link.wiki {
                link.label.replace("\\|", "|").replace('|', "\\|")
            } else {
                link.label
            };
            let title = if link.title.is_empty() {
                String::new()
            } else {
                format!(
                    " \"{}\"",
                    link.title.replace('\\', "\\\\").replace('"', "\\\"")
                )
            };
            edits.push((link.range, format!("[{label}]({}{title})", resolved.url)));
        }
        edits.reverse();
        (splice(&after_images, edits), ids)
    }

    #[test]
    fn narrowed_fused_pipeline_matches_main_oracle_across_large_and_reviewer_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("attachments")).unwrap();
        std::fs::create_dir_all(root.join("Targets")).unwrap();
        for i in 0..5 {
            std::fs::write(root.join(format!("attachments/fig-{i}.png")), b"png").unwrap();
            std::fs::write(
                root.join(format!("Targets/Target {i:03}.md")),
                format!("# Target {i:03}\n\n## Part\n"),
            )
            .unwrap();
        }
        std::fs::write(root.join("Large.md"), "# Large\n").unwrap();
        let vault = Vault::scan(root).unwrap();

        let mut doc = String::new();
        for h in 0..1200 {
            let level = 1 + (h % 4);
            doc.push_str(&format!(
                "{} Section {h:04} heading with *emphasis*\n\n",
                "#".repeat(level)
            ));
            doc.push_str(&format!(
                "Paragraph {h} with **bold**, `code`, and Unicode текст. See [[Target {:03}#Part]], [t](Targets/Target%20{:03}.md), and [u](Targets/Target {:03}.md).\n\n",
                h % 5,
                h % 5,
                h % 5
            ));
            if h % 12 == 0 {
                doc.push_str(&format!("![Figure {h}](attachments/fig-{}.png)\n\n", h % 5));
            }
            if h == 300 || h == 700 {
                doc.push_str("| C0 | C1 | C2 | C3 |\n|---|---|---|---|\n");
                for r in 0..120 {
                    doc.push_str(&format!("| r{r}c0 | r{r}c1 | r{r}c2 | r{r}c3 |\n"));
                }
                doc.push('\n');
            }
        }
        assert!(
            doc.len() > 200 * 1024,
            "large fixture exceeds all thresholds"
        );

        let pad_before = "Code line inside unclosed tilde fence.\n".repeat(1200);
        let pad_after = "More fenced code lines after candidate.\n".repeat(1000);
        let html_then_fence = format!(
            "<div>\n~~~\n\n~~~\n{pad_before}\n# Still code\n\n[target](Targets/Target%20000.md)\n\n{pad_after}"
        );
        let bom_then_fence = format!(
            "\u{feff}~~~\n{pad_before}\n# Still code\n\n[target](Targets/Target%20000.md)\n\n{pad_after}"
        );
        let nbsp_false_close = format!(
            "~~~\n{pad_before}~~~\u{00a0}\n\n# Still code\n\n[target](Targets/Target%20000.md)\n\n{pad_after}"
        );
        let bom_frontmatter = format!(
            "\u{feff}---\ntitle: BOM\n---\n\n{pad_before}\n# Heading After BOM\n\n[[Target 000]]\n\n{pad_after}"
        );
        let table_wiki_image =
            "| ![p](attachments/fig-0.png \"[[Target 000|Alias]]\") | [[Target 001|B]] |\n| --- | --- |\n| [space](Targets/Target 000.md) | ok |\n";
        let eof_escapes = ["[label\\", "[label](dest\\", "[label](a b\\", "[unclosed\\"];

        for (name, input) in [
            ("large_md_shape", doc.as_str()),
            ("html_then_fence", html_then_fence.as_str()),
            ("bom_then_fence", bom_then_fence.as_str()),
            ("nbsp_false_close", nbsp_false_close.as_str()),
            ("bom_frontmatter", bom_frontmatter.as_str()),
            ("table_wiki_image", table_wiki_image),
        ]
        .into_iter()
        .chain(eof_escapes.into_iter().map(|s| ("eof_escape", s)))
        {
            let (expected_out, expected_ids) =
                main_oracle_images_then_links(input, &vault, "Large.md");
            let (actual_out, actual_ids) = fused_images_and_links(input, &vault, "Large.md");
            assert_eq!(actual_out, expected_out, "{name}: rendered mismatch");
            assert_eq!(actual_ids, expected_ids, "{name}: identities mismatch");
            // Also verify HeadingInventory keeps fenced headings excluded.
            if matches!(
                name,
                "html_then_fence" | "bom_then_fence" | "nbsp_false_close"
            ) {
                assert!(
                    crate::document_links::HeadingInventory::new(input)
                        .entries
                        .is_empty(),
                    "{name}: heading inside fenced code must not be indexed"
                );
            }
        }
    }

    #[test]
    fn display_title_matches_note_title_across_edge_cases() {
        let long_no_h1 = format!(
            "---\ntitle: Frontmatter Winner\n---\n\n{}",
            "## Subheading\n\nOrdinary paragraph line.\n\n".repeat(600)
        );
        let long_late_h1 = format!(
            "---\ntitle: Frontmatter Fallback\n---\n\n{}# Late H1 Title\n",
            "## Subheading\n\nOrdinary paragraph line.\n\n".repeat(600)
        );
        let long_setext = format!(
            "{}Setext H1 Title\n=========\n",
            "## Subheading\n\nOrdinary paragraph line.\n\n".repeat(600)
        );
        let long_bom_h1 = format!(
            "\u{feff}# Real BOM Title\n\n{}",
            "Ordinary prose paragraph.\n\n".repeat(800)
        );
        let long_bare_cr_h1 = format!(
            "{}\r# Late Bare CR Title\r",
            "## Subheading\n\nOrdinary paragraph line.\n\n".repeat(600)
        );
        let cases: &[&str] = &[
            "# Simple Title\n\nBody.\n",
            "---\ntitle: Ignored\n---\n\n# Section 0000 with *emphasis* and `code` &amp; text\n",
            "   # Indented 3 spaces\n",
            "    # Indented 4 spaces code\n",
            "# [Link][ref]\n\n[ref]: https://example.com\n",
            "#    \n\n# Second Real H1\n",
            "---\ntitle: Frontmatter Only\n---\n\n## Just H2\n",
            "---\ntitle: 'Quoted: title'\n---\n~~~md\n# Fenced\n~~~\n> # Quoted\n",
            "\u{feff}---\r\ntitle: CRLF Front\r\n---\r\n\r\n# CRLF Heading\r\n",
            "Setext Title\n===\n",
            &long_no_h1,
            &long_late_h1,
            &long_setext,
            &long_bom_h1,
            &long_bare_cr_h1,
        ];
        for raw in cases {
            assert_eq!(
                display_title(raw),
                crate::note_title::from_bytes(raw.as_bytes()),
                "mismatch for prefix {:?}",
                &raw[..raw.len().min(80)]
            );
        }
    }
}
