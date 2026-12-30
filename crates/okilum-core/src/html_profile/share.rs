use super::{finish_document, key, Fragment, Link};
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

pub(super) fn wiki_label(target: &str, alias: Option<&str>) -> String {
    let alias =
        alias.filter(|label| document_links::decode(label) != document_links::decode(target));
    alias.map_or_else(
        || {
            let decoded = document_links::decode(target);
            let (path, _) = crate::render::split_fragment(&decoded);
            if path.is_empty() {
                return decoded.trim_start_matches('#').to_owned();
            }
            path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
        },
        str::to_owned,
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
        node.append(arena.alloc(NodeValue::Text(wiki_label(target, None).into()).into()));
    }
}

/// Keep balanced bare marks under the same parent and give footnote anchors a
/// numeric namespace. Comrak appends used definitions in reference order and
/// numbers them from one, including a distinct count for repeated references.
pub(super) fn prepare_markup<'a>(root: &'a AstNode<'a>) -> HashSet<usize> {
    let mut definition_number = 0;
    for definition in root.children() {
        if let NodeValue::FootnoteDefinition(footnote) = &mut definition.data.borrow_mut().value {
            definition_number += 1;
            footnote.name = definition_number.to_string();
        }
    }

    let mut marks = HashSet::new();
    let mut open_marks = Vec::new();
    for parent in root.descendants() {
        if let NodeValue::FootnoteReference(reference) = &mut parent.data.borrow_mut().value {
            reference.name = reference.ix.to_string();
        }
        open_marks.clear();
        for child in parent.children() {
            let data = child.data.borrow();
            let NodeValue::HtmlInline(tag) = &data.value else {
                continue;
            };
            if mark_tag(tag, "<mark") {
                // An attributed opener may consume its closing tag, but
                // neither tag is emitted for this pair.
                open_marks.push((tag == "<mark>").then(|| key(child)));
            } else if mark_tag(tag, "</mark") {
                if let Some(open) = open_marks.pop().flatten().filter(|_| tag == "</mark>") {
                    marks.extend([open, key(child)]);
                }
            }
        }
    }
    marks
}

fn mark_tag(tag: &str, prefix: &str) -> bool {
    let (name, following) = tag
        .as_bytes()
        .split_at_checked(prefix.len())
        .unwrap_or_default();
    name.eq_ignore_ascii_case(prefix.as_bytes())
        && following
            .first()
            .is_some_and(|byte| byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/'))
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
        .map(document_links::heading_text)
        .filter(|title| !title.trim().is_empty());
    let title = heading.as_deref().unwrap_or(fallback_title);
    out.push_str(concat!(
        "<!doctype html>\n<html>\n<head>\n",
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:\">\n",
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
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:\">\n"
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
    fn sample_page_keeps_the_notes_structure() {
        let markdown = "# Trip plan\n\n## Packing\n\n- [x] Tent\n- [ ] Water\n\n\
            > Meet at the trailhead.\n\nשלום לכולם.\n\n\
            > [!TIP] Maps\n> Bring a paper map.\n\n\
            ==Check the weather== using $x^2 + y$. ^forecast\n\n\
            - Navigation\n  - Compass\n\n\
            | Item | Count |\n| --- | ---: |\n| Tent | 1 |\n\n\
            ```sh\ncheck < forecast\n```\n\n\
            %%This comment stays in the Markdown.%%\n\n\
            ![[Private/Route.md|Route notes]]\n\n\
            [Map](https://example.com/map)[^map]\n\n\
            [^map]: The map is a planning aid.\n";
        let html = render_shared_note(markdown, "Note", MARKDOWN_URL).unwrap();
        assert_eq!(
            html,
            include_str!("../../tests/fixtures/html-profile/shared-note.html")
        );
    }
}
