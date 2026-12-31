use super::{finish_document, key, Fragment, Link};
use crate::callout::CalloutHeader;
use crate::document_links;
use comrak::html;
use comrak::nodes::{AstNode, NodeValue};
use comrak::Arena;
use std::collections::HashSet;
use std::fmt::{self, Write};

/// Render the supplied note alone, with no vault lookup or image requests.
pub fn render_shared_note(
    markdown: &str,
    fallback_title: &str,
    markdown_url: &str,
) -> Result<String, fmt::Error> {
    let mut out = String::new();
    Fragment::Share {
        fallback_title,
        markdown_url,
    }
    .render("", markdown, &mut out)?;
    Ok(finish_document(out))
}

pub(super) fn link(target: &str, wiki: bool) -> Link {
    if wiki {
        return Link::Inert("unsupported");
    }
    match url::Url::parse(target) {
        Ok(url) if matches!(url.scheme(), "http" | "https" | "mailto") => Link::Href(url.into()),
        _ => Link::Inert("unsupported"),
    }
}

pub(super) fn wiki_label(target: &str, alias: Option<&str>, embed: bool) -> String {
    let decoded = document_links::decode(target);
    let (path, _) = crate::render::split_fragment(&decoded);
    if let Some(alias) = alias.filter(|label| document_links::decode(label) != decoded) {
        if !embed || !image_dimensions(alias) || document_links::image_media_type(path).is_none() {
            return alias.to_owned();
        }
    }
    match address_scheme(&decoded).as_deref() {
        Some("http" | "https" | "ftp" | "ftps" | "sftp" | "mailto" | "tel" | "sms") => {
            target.to_owned()
        }
        Some(_) => "App link".to_owned(),
        None if path.is_empty() => decoded.trim_start_matches('#').to_owned(),
        None => path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned(),
    }
}

fn address_scheme(address: &str) -> Option<String> {
    let (scheme, tail) = address.split_once(':')?;
    let mut bytes = scheme.bytes();
    let first = bytes.next()?;
    (first.is_ascii_alphabetic()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        && !(scheme.len() == 1 && tail.starts_with(['/', '\\'])))
    .then(|| scheme.to_ascii_lowercase())
    // "ADR: storage" is a note's name.
    .filter(|scheme| {
        tail.starts_with("//")
            || matches!(
                scheme.as_str(),
                "mailto" | "tel" | "sms" | "data" | "javascript" | "file" | "obsidian" | "okilum"
            )
    })
}

fn image_dimensions(label: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let label = label.trim();
    label.split_once('x').map_or_else(
        || digits(label),
        |(width, height)| digits(width) && digits(height),
    )
}

pub(super) fn hide_target_label<'a>(
    arena: &'a Arena<AstNode<'a>>,
    node: &'a AstNode<'a>,
    target: &str,
) {
    let label = document_links::heading_text(node);
    if document_links::decode(&label) == document_links::decode(target) {
        for child in node.children().collect::<Vec<_>>() {
            child.detach();
        }
        node.append(arena.alloc(NodeValue::Text(wiki_label(target, None, false).into()).into()));
    }
}

/// Move the already parsed title inlines into their own paragraph so links,
/// marks, math and dropped HTML go through the same formatting as the body.
pub(super) fn callout_title<'a>(
    arena: &'a Arena<AstNode<'a>>,
    callout: &'a AstNode<'a>,
    line: usize,
    header: &CalloutHeader,
) -> &'a AstNode<'a> {
    let title = arena.alloc(NodeValue::Paragraph.into());
    if let Some(body) = callout
        .first_child()
        .filter(|node| matches!(node.data.borrow().value, NodeValue::Paragraph))
    {
        if let Some(marker) = body.first_child() {
            let mut data = marker.data.borrow_mut();
            if let NodeValue::Text(text) = &mut data.value {
                if let Some(end) = text.find(']') {
                    let rest = &text[end + 1..];
                    let rest = rest.strip_prefix(['-', '+']).unwrap_or(rest).trim_start();
                    *text = rest.to_owned().into();
                }
            } else {
                marker.detach();
            }
        }
        while let Some(child) = body.first_child() {
            let data = child.data.borrow();
            if matches!(data.value, NodeValue::SoftBreak | NodeValue::LineBreak) {
                child.detach();
                break;
            }
            if data.sourcepos.start.line != line {
                break;
            }
            if matches!(&data.value, NodeValue::Text(text) if text.is_empty()) {
                child.detach();
            } else {
                title.append(child);
            }
        }
        if body.first_child().is_none() {
            body.detach();
        }
    }
    if title.first_child().is_none() {
        // Use the default type title from the grammar when the header had no inlines.
        let default = crate::callout::parse_header(&format!("[!{}]", header.type_name));
        if let Some(default) = default {
            title.append(arena.alloc(NodeValue::Text(default.title.into()).into()));
        }
    }
    callout.prepend(title);
    title
}

#[derive(Default)]
pub(super) struct InlineMarkup {
    bare_tags: HashSet<usize>,
    separators: HashSet<usize>,
}

impl InlineMarkup {
    pub(super) fn output<'a>(&self, key: usize, tag: &'a str) -> &'a str {
        if is_bare_break(tag) {
            "<br>"
        } else if self.bare_tags.contains(&key) {
            tag
        } else if self.separators.contains(&key) {
            " "
        } else {
            ""
        }
    }
}

/// Keep balanced bare tags under the same parent and give footnote anchors a
/// numeric namespace. Comrak appends used definitions in reference order and
/// numbers them from one, including a distinct count for repeated references.
pub(super) fn prepare_markup<'a>(root: &'a AstNode<'a>) -> InlineMarkup {
    // A superseded definition stays where it was written, also in a quote or
    // a list, and would keep the author's name as its id.
    for node in root.descendants().collect::<Vec<_>>() {
        let superseded = matches!(&node.data.borrow().value,
            NodeValue::FootnoteDefinition(footnote) if footnote.total_references == 0);
        if superseded {
            node.detach();
        }
    }
    let mut definition_number = 0;
    for definition in root.children() {
        if let NodeValue::FootnoteDefinition(footnote) = &mut definition.data.borrow_mut().value {
            definition_number += 1;
            footnote.name = definition_number.to_string();
        }
    }

    let mut markup = InlineMarkup::default();
    let mut open_tags = Vec::new();
    for parent in root.descendants() {
        if let NodeValue::FootnoteReference(reference) = &mut parent.data.borrow_mut().value {
            reference.name = reference.ix.to_string();
        }
        open_tags.clear();
        for child in parent.children() {
            let data = child.data.borrow();
            let NodeValue::HtmlInline(tag) = &data.value else {
                continue;
            };
            let Some((name, closing, bare)) = safe_tag(tag) else {
                continue;
            };
            if !closing {
                open_tags.push((name, bare.then(|| key(child))));
            } else if let Some((opened, Some(open))) = open_tags.pop() {
                if opened == name && bare {
                    markup.bare_tags.extend([open, key(child)]);
                }
            }
        }
    }
    for root in root.descendants().filter(|node| {
        matches!(
            node.data.borrow().value,
            NodeValue::Paragraph | NodeValue::Heading(_) | NodeValue::TableCell
        )
    }) {
        markup.separate_dropped_tags(root);
    }
    markup
}

impl InlineMarkup {
    fn separate_dropped_tags<'a>(&mut self, root: &'a AstNode<'a>) {
        let mut before = None;
        let mut dropped = None;
        for node in root.descendants().skip(1) {
            let data = node.data.borrow();
            let text = match &data.value {
                NodeValue::Text(text) => text.as_ref(),
                NodeValue::Code(code) => &code.literal,
                NodeValue::Math(math) => &math.literal,
                NodeValue::HtmlInline(tag) if is_bare_break(tag) => " ",
                NodeValue::HtmlInline(_) if !self.bare_tags.contains(&key(node)) => {
                    if before.is_some_and(char::is_alphanumeric) && dropped.is_none() {
                        dropped = Some(key(node));
                    }
                    continue;
                }
                NodeValue::SoftBreak | NodeValue::LineBreak => " ",
                _ => continue,
            };
            if text.is_empty() {
                continue;
            }
            if let Some(tag) = dropped.take() {
                if reads_as_one(before, text) {
                    self.separators.insert(tag);
                }
            }
            before = text.chars().next_back();
        }
    }
}

/// Whether `text` right after `before` would read as one word or number.
fn reads_as_one(before: Option<char>, text: &str) -> bool {
    let mut chars = text.chars();
    let (Some(before), Some(first)) = (before, chars.next()) else {
        return false;
    };
    let digit_next = chars.next().is_some_and(|ch| ch.is_ascii_digit());
    first.is_alphanumeric()
        || (before.is_ascii_digit()
            && digit_next
            && matches!(
                first,
                '+' | '-' | '\u{2212}' | '.' | ',' | '$' | '€' | '£' | '₪'
            ))
}

/// Whether an HTML block holds nothing but comments.
pub(super) fn only_comments(block: &str) -> bool {
    let mut rest = block.trim();
    while let Some(tail) = rest.strip_prefix("<!--") {
        let Some((_, after)) = tail.split_once("-->") else {
            return true;
        };
        rest = after.trim_start();
    }
    rest.is_empty()
}

/// The text of a heading for the browser's title, with a space for a break.
fn title_text<'a>(heading: &'a AstNode<'a>) -> String {
    let mut title = String::new();
    for node in heading.descendants().skip(1) {
        match &node.data.borrow().value {
            NodeValue::Text(text) => title.push_str(text),
            NodeValue::Code(code) => title.push_str(&code.literal),
            NodeValue::Math(math) => title.push_str(&math.literal),
            NodeValue::SoftBreak | NodeValue::LineBreak => title.push(' '),
            NodeValue::HtmlInline(tag) if is_bare_break(tag) => title.push(' '),
            _ => {}
        }
    }
    title
}

fn is_bare_break(tag: &str) -> bool {
    matches!(tag, "<br>" | "<br/>" | "<br />")
}

fn safe_tag(tag: &str) -> Option<(&'static str, bool, bool)> {
    let tag = tag.strip_prefix('<')?;
    let closing = tag.starts_with('/');
    let tag = tag.strip_prefix('/').unwrap_or(tag);
    let delimiter = tag.find(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '>' | '/'))?;
    let (name, tail) = tag.split_at(delimiter);
    let allowed = ["mark", "sup", "sub", "del", "s", "ins", "u", "kbd"];
    let canonical = allowed
        .into_iter()
        .find(|candidate| name.eq_ignore_ascii_case(candidate))?;
    Some((canonical, closing, name == canonical && tail == ">"))
}

pub(super) fn start_document<'a>(
    out: &mut String,
    root: &'a AstNode<'a>,
    fallback_title: &str,
    markdown_url: &str,
) -> fmt::Result {
    let heading = root
        .children()
        .find(|node| matches!(&node.data.borrow().value, NodeValue::Heading(h) if h.level == 1))
        .map(title_text)
        .filter(|title| !title.trim().is_empty());
    let title = heading.as_deref().unwrap_or(fallback_title);
    out.push_str(concat!(
        "<!doctype html>\n<html>\n<head>\n",
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">\n",
        "<meta charset=\"utf-8\">\n",
        "<meta name=\"robots\" content=\"noindex\">\n",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
        "<title>"
    ));
    html::escape(out, title)?;
    write!(
        out,
        "</title>\n<style>\n{}li, th, td {{ unicode-bidi: plaintext; }}\n</style>\n</head>\n<body>\n<main>\n",
        include_str!("../html_profile.css")
    )?;
    let Link::Href(markdown_url) = link(markdown_url, false) else {
        return Err(fmt::Error);
    };
    out.push_str("<p><a href=\"");
    html::escape_href(out, &markdown_url, false)?;
    out.push_str("\">Original Markdown</a></p>\n");
    if heading.is_none() {
        out.push_str("<h1 dir=\"auto\">");
        html::escape(out, title)?;
        out.push_str("</h1>\n");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKDOWN_URL: &str = "https://files.example/f/123/Note.md";

    #[test]
    fn shared_note_uses_safe_markup_and_only_allowed_links() {
        let markdown = r#"---
title: Hidden metadata
---
# Sugar & <i>spice</i>

<script src="https://bad.example/script.js">alert(1)</script>

<img src="https://bad.example/image.png" onerror="alert(1)">

Safe <em onclick="alert(1)">text</em> and `a < b`.

[HTTPS](https://example.com/?a=1&b=2) [HTTP](http://example.com/) [Email](mailto:note@example.com)

[Click](javascript:alert%281%29) [Encoded](jav&#x61;script:alert%281%29) [Data](data:text/html,bad) [Network](//bad.example/path)

[Other note](LocalVault/Private/report.md "LocalVault/Private/report.md") [[LocalVault%2FPrivate/Outline.md]] ![[LocalVault/Private/photo.png|Photo]]
[LocalVault/Private/Memo.md](LocalVault/Private/Memo.md)

![Map](LocalVault/Private/map.png) ![Remote](https://bad.example/map.png)
"#;
        let html = render_shared_note(markdown, "Fallback", MARKDOWN_URL).unwrap();
        assert!(html.starts_with(concat!(
            "<!doctype html>\n<html>\n<head>\n",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">\n"
        )));
        assert!(html.contains("<meta name=\"robots\" content=\"noindex\">"));
        assert!(html.contains("<title>Sugar &amp; spice</title>"));
        assert!(html.contains("<code>a &lt; b</code>"));
        assert_eq!(
            html.match_indices("href=\"")
                .map(|(index, attr)| html[index + attr.len()..].split('"').next().unwrap())
                .collect::<Vec<_>>(),
            [
                MARKDOWN_URL,
                "https://example.com/?a=1&amp;b=2",
                "http://example.com/",
                "mailto:note@example.com"
            ]
        );
        for label in [
            "Other note",
            "Outline.md",
            "Memo.md",
            "Photo",
            "Map",
            "Remote",
            "Click",
            "Encoded",
            "Data",
            "Network",
        ] {
            assert!(html.contains(label), "missing {label}");
        }
        for prohibited in [
            "<script",
            "<img",
            " src=",
            " srcset=",
            "@import",
            "url(",
            "onclick=",
            "onerror=",
            "javascript:",
            "bad.example",
            "LocalVault",
            "Hidden metadata",
        ] {
            assert!(!html.contains(prohibited), "found {prohibited}");
        }
    }

    #[test]
    fn shared_note_escapes_its_fallback_title() {
        let html = render_shared_note("Hello", "Quotes \" and < &", MARKDOWN_URL).unwrap();
        assert!(html.contains("<title>Quotes &quot; and &lt; &amp;</title>"));
        assert!(html.contains("<h1 dir=\"auto\">Quotes &quot; and &lt; &amp;</h1>"));
    }

    #[test]
    fn highlights_require_balanced_bare_tags() {
        let markdown = concat!(
            "A ==bright **idea**== and a <mark>bare mark</mark>.\n\n",
            "One <mark>unclosed start.\n\n",
            "Then an unmatched end</mark>.\n\n",
            "A <mark onclick=\"alert(1)\">tag with attributes</mark>.\n\n",
            "Show `==syntax==` and leave ==unfinished alone.\n",
        );
        let html = render_shared_note(markdown, "Note", MARKDOWN_URL).unwrap();
        assert!(html.contains("<mark>bright <strong>idea</strong></mark>"));
        assert!(html.contains("<mark>bare mark</mark>"));
        assert_eq!(html.matches("<mark>").count(), 2);
        assert_eq!(html.matches("</mark>").count(), 2);
        assert!(!html.contains("onclick="));
        assert!(html.contains("<code>==syntax==</code>"));
        assert!(html.contains("==unfinished"));
    }

    #[test]
    fn footnote_jumps_use_unique_ids_independent_of_labels() {
        let markdown = concat!(
            "First[^a], again[^a], second[^a-2], and a quoted name[^evil\"onmouseover=oops].\n\n",
            "[^a]: First footnote.\n",
            "[^a-2]: Second footnote.\n",
            "[^evil\"onmouseover=oops]: Quoted name.\n",
        );
        let html = render_shared_note(markdown, "Note", MARKDOWN_URL).unwrap();
        assert!(html.contains("<section class=\"footnotes\""));
        assert!(html.contains("<p dir=\"auto\">First footnote."));
        assert!(html.contains("<p dir=\"auto\">Second footnote."));
        assert!(html.contains("<p dir=\"auto\">Quoted name."));
        assert!(!html.contains("onmouseover"));
        for id in [
            "fn-1",
            "fn-2",
            "fn-3",
            "fnref-1",
            "fnref-1-2",
            "fnref-2",
            "fnref-3",
        ] {
            assert_eq!(html.matches(&format!(" id=\"{id}\"")).count(), 1, "{id}");
            assert!(html.contains(&format!(" href=\"#{id}\"")), "{id}");
        }
    }

    #[test]
    fn a_superseded_footnote_in_a_quote_or_list_takes_no_jump() {
        for note in [
            "> Study.[^1]\n>\n> [^1]: 10 mg\n\nMy dose.[^1]\n\n[^1]: 20 mg\n",
            "- Study.[^1]\n\n  [^1]: 10 mg\n\nMy dose.[^1]\n\n[^1]: 20 mg\n",
        ] {
            let html = render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
            assert_eq!(html.matches(" id=\"fn-1\"").count(), 1, "{html}");
            assert_eq!(html.matches("class=\"footnotes\"").count(), 1, "{html}");
            assert!(html.contains("20 mg") && !html.contains("10 mg"), "{html}");
        }
    }

    #[test]
    fn values_names_and_comments_are_not_misread() {
        let page = |note: &str| render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
        assert!(page("10<sup class=\"x\">-3</sup> mg\n").contains("10 -3"));
        assert!(page("5<BR>+3\n").contains("5 +3"));
        assert!(page("In 2026<span>.</span>\n").contains("2026."));
        let named = page("See [[ADR: storage]].\n");
        assert!(named.contains("ADR: storage") && !named.contains("App link"));
        assert!(page("[[obsidian://open?vault=Work]]\n").contains("App link"));
        let comment = page("Before\n\n<!-- private remark -->\n\nAfter\n");
        assert!(!comment.contains("private remark") && !comment.contains("not shown"));
        assert!(page("<div>Do not use</div>\n").contains("HTML block not shown"));
        assert!(page("# Budget 10<br>20\n").contains("<title>Budget 10 20</title>"));
    }

    #[test]
    fn sample_page_keeps_the_notes_structure() {
        let markdown = "# Trip plan\n\n## Packing\n\n- [x] Tent\n- [ ] Water\n\n\
            > Meet at the trailhead.\n\nשלום לכולם.\n\n\
            > [!TIP] Maps\n> Bring a paper map.\n\n\
            ==Check the weather== using $x^2 + y$. ^forecast\n\n\
            - Navigation\n  - Compass\n\n\
            | Item | Count |\n| --- | ---: |\n| Tent | 1 |\n| Readings | 10<br>20 |\n\n\
            Dose A[^a], dose B[^b]. Power: 10<sup>6</sup>. Price: <del>$500</del>$300.\n\n\
            ```sh\ncheck < forecast\n```\n\n\
            %%This comment stays in the Markdown.%%\n\n\
            ![[Private/Route.md|Route notes]]\n\n\
            [Map](https://example.com/map)[^map]\n\n\
            [^a]: 10 mg\n[^a]: 20 mg\n[^b]: 500 mg\n[^map]: The map is a planning aid.\n";
        let html = render_shared_note(markdown, "Note", MARKDOWN_URL).unwrap();
        assert_eq!(
            html,
            include_str!("../../tests/fixtures/html-profile/shared-note.html")
        );
    }

    #[test]
    fn repeated_footnote_definitions_cannot_shift_other_targets() {
        let note = "Dose A[^a], dose B[^b].\n\n[^a]: 10 mg\n[^a]: 20 mg\n[^b]: 500 mg\n";
        let html = render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
        let target = html.split_once("<li id=\"fn-2\">").unwrap().1;
        assert!(target.split_once("</li>").unwrap().0.contains("500 mg"));
        assert_eq!(html.matches("<li id=\"fn-").count(), 2);
    }

    #[test]
    fn shared_html_preserves_value_boundaries() {
        let note = concat!(
            "| Line break | Exponent | Price | Unknown markup |\n| --- | --- | --- | --- |\n",
            "| 10<br>20<br/>30<br />40 | 10<sup>6</sup> | <del>$500</del>$300 | 10<span></span>20 |\n\n",
            "H<sub>2</sub>O, <s>old</s>, <ins>new</ins>, <u>line</u>, <kbd>Enter</kbd>.\n\n",
            "10<sup title=\"omit this attribute\">6</sup>8.\n\n",
            "<div>Original HTML block.</div>\n",
        );
        let html = render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
        for expected in [
            "10<br>20<br>30<br>40",
            "10<sup>6</sup>",
            "<del>$500</del>$300",
            "10 20",
            "H<sub>2</sub>O",
            "<s>old</s>",
            "<ins>new</ins>",
            "<u>line</u>",
            "<kbd>Enter</kbd>",
            "10 6 8",
            "HTML block not shown",
        ] {
            assert!(html.contains(expected), "missing {expected}");
        }
        assert!(!html.contains("omit this attribute"));
        assert!(!html.contains("Original HTML block."));
    }

    #[test]
    fn a_shared_callout_formats_the_title_like_other_inlines() {
        let note = "> [!info] See [[Clients/Acme/Contract|the contract]] ==Important== ^sum\n> Body.\n\n> [!tip]- **Read later**\n> Folded body.\n";
        let html = render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
        assert!(html.contains("<p class=\"callout-title\" dir=\"auto\">See <span data-link-status=\"unsupported\">the contract</span> <mark>Important</mark></p>"), "{html}");
        assert!(html.contains("<summary dir=\"auto\"><strong>Read later</strong></summary>"));
        assert!(html.contains("<p dir=\"auto\">Body.</p>"));
        assert!(!html.contains("Clients/Acme"));
        assert!(!html.contains("^sum"));
    }

    #[test]
    fn shared_labels_distinguish_image_sizes_paths_and_addresses() {
        let note = concat!(
            "![[Private/photo.png|300]] ![[Private/map.jpg|300x200]] ![[pin.png|Preview]]\n\n",
            "[obsidian://open?vault=Example](obsidian://open?vault=Example) [[okilum://open/path]]\n\n",
            "[ftp://example.com/a/b](ftp://example.com/a/b) [[ftp://example.com/c/d]]\n",
        );
        let html = render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
        for label in [
            "photo.png",
            "map.jpg",
            "Preview",
            "App link",
            "ftp://example.com/a/b",
            "ftp://example.com/c/d",
        ] {
            assert!(
                html.contains(&format!(">{label}</span>")),
                "missing {label}"
            );
        }
        assert!(!html.contains("obsidian://"));
        assert!(!html.contains("Private/"));
    }

    #[test]
    fn shared_csp_blocks_base_urls_and_forms() {
        let html = render_shared_note("Hello", "Note", MARKDOWN_URL).unwrap();
        let csp = html
            .lines()
            .find(|line| line.contains("Content-Security-Policy"))
            .unwrap();
        assert!(csp.contains("base-uri 'none'"));
        assert!(csp.contains("form-action 'none'"));
        assert!(!csp.contains("img-src data:"));
    }

    #[test]
    fn shared_code_math_and_table_cells_escape_authored_markup() {
        let note = "```sh\"onfocus=marker\n<value>\n```\n\n$x < y$\n\n| Input |\n| --- |\n| A <img src=\"https://example.com/a.png\"> B |\n";
        let html = render_shared_note(note, "Note", MARKDOWN_URL).unwrap();
        assert!(
            html.contains("class=\"language-sh&quot;onfocus=marker\""),
            "{html}"
        );
        assert!(html.contains("&lt;value&gt;"));
        assert!(html.contains("title=\"x &lt; y\""));
        assert!(!html.contains("<img"));
        assert!(!html.contains("\"onfocus="));
    }
}
