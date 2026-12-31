//! Read-only diagnostics for a Markdown source snapshot.
use crate::{
    document_links::{
        self,
        prepared::{LinkState, LinkStatus},
        ResolvedLink,
    },
    properties, render,
};
use comrak::{nodes::NodeValue, options::BrokenLinkReference, parse_document, Arena};
use std::{borrow::Cow, collections::HashSet, ops::Range};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub range: Range<usize>,
    pub line: usize,
    pub message: String,
}

/// Check the authored bytes with Reader syntax. The caller supplies local link
/// evidence for this snapshot. Unknown and ambiguous targets do not prove absence.
pub fn check(
    source: &str,
    mut resolve: impl FnMut(&str, bool) -> (ResolvedLink, LinkState),
) -> Vec<Finding> {
    let mut report = Report {
        lines: render::markdown_line_offsets(source),
        findings: Vec::new(),
    };
    let without_bom = source.strip_prefix('\u{feff}').unwrap_or(source);
    let body = if let Some((yaml, body)) = render::split_frontmatter(source) {
        if let Err(reason) = properties::parse(yaml) {
            let start = source.len() - without_bom.len();
            report.push(
                start..start + 3,
                format!("Cannot read frontmatter: {reason}"),
            );
        }
        body
    } else {
        without_bom
    };
    let base = source.len() - body.len();
    let body = &*mask_comments(body);
    let lines = render::markdown_line_offsets(body);
    let parsed = document_links::wiki_parse_source_cow(body);
    let mut options = render::comrak_options();
    options.extension.front_matter_delimiter = None;
    let arena = Arena::new();
    let root = parse_document(&arena, &parsed, &options);
    let mut footnotes = HashSet::new();
    let mut literal = Vec::new();
    let has_embeds = body.contains("![[");
    let links = document_links::links_from_ast(root, body, &parsed, &lines);
    for node in root.descendants() {
        let data = node.data.borrow();
        let pos = data.sourcepos;
        if has_embeds
            && matches!(
                data.value,
                NodeValue::Code(_)
                    | NodeValue::CodeBlock(_)
                    | NodeValue::HtmlInline(_)
                    | NodeValue::HtmlBlock(_)
            )
        {
            if let Some(range) = render::html_source_range(&lines, pos) {
                literal.push(range);
            }
        }
        if !matches!(
            data.value,
            NodeValue::CodeBlock(_)
                | NodeValue::TableRow(false)
                | NodeValue::FootnoteReference(_)
                | NodeValue::Image(_)
        ) {
            continue;
        }
        let Some(start) = lines.get(pos.start.line.saturating_sub(1)).copied() else {
            continue;
        };
        let line = body[start..].split(['\r', '\n']).next().unwrap_or_default();
        let line_range = start..start + line.len();
        let range = render::html_source_range(&lines, pos)
            .filter(|range| body.get(range.clone()).is_some())
            .unwrap_or_else(|| line_range.clone());

        match &data.value {
            NodeValue::CodeBlock(block) if block.fenced && !block.closed => {
                let marker = pos.start.column.saturating_sub(1);
                let fence = start + marker..start + marker + block.fence_length;
                let range = if body
                    .get(fence.clone())
                    .is_some_and(|text| text.bytes().all(|byte| byte == block.fence_char))
                {
                    fence
                } else {
                    line_range
                };
                report.push(shift(range, base), "Unclosed code fence".into());
            }
            NodeValue::TableRow(false) => {
                let Some(parent) = node.parent() else {
                    continue;
                };
                let table = parent.data.borrow();
                let NodeValue::Table(table) = &table.value else {
                    continue;
                };
                let line = &parsed[line_range.clone()];
                let columns = table_cells(line);
                if columns != table.num_columns {
                    let unit = if columns == 1 { "cell" } else { "cells" };
                    report.push(
                        shift(line_range, base),
                        format!(
                            "Table row has {columns} {unit}; expected {}",
                            table.num_columns
                        ),
                    );
                }
            }
            NodeValue::FootnoteReference(_) => {
                footnotes.insert(range);
            }
            NodeValue::Image(image) if !in_image_label(node) => {
                report.link(shift(range, base), &image.url, false, true, &mut resolve);
            }
            _ => {}
        }
    }
    // Comrak treats raw wiki embeds separately from ordinary wikilinks.
    if has_embeds {
        literal.sort_unstable_by_key(|range| range.start);
        let mut before = 0;
        for span in crate::prose::prose_spans(body) {
            for captures in render::embed_regex().captures_iter(&body[span.clone()]) {
                let found = captures.get(0).expect("whole embed");
                let start = span.start + found.start();
                while literal.get(before).is_some_and(|range| range.end <= start) {
                    before += 1;
                }
                if literal
                    .get(before)
                    .is_some_and(|range| range.start <= start)
                {
                    continue;
                }
                let escapes = body.as_bytes()[..start]
                    .iter()
                    .rev()
                    .take_while(|&&byte| byte == b'\\')
                    .count();
                if escapes.is_multiple_of(2) {
                    let target = document_links::wiki_parts(&captures[1]).0;
                    report.link(
                        start + base..span.start + found.end() + base,
                        target,
                        true,
                        false,
                        &mut resolve,
                    );
                }
            }
        }
    }
    let fallback = document_links::fallback_after_strict(
        body,
        &links,
        |target| {
            if is_external(target) {
                return ResolvedLink {
                    url: String::new(),
                    status: "external",
                    candidates: Vec::new(),
                    heading: None,
                    reason: None,
                };
            }
            resolve(target, false).0
        },
        true,
    );
    for link in links
        .into_iter()
        .chain(fallback.into_iter().map(|(link, _)| link))
    {
        report.link(
            shift(link.range, base),
            &link.target,
            link.wiki,
            false,
            &mut resolve,
        );
    }
    if body.contains("][") || body.contains("[^") {
        check_references(&parsed, &lines, base, options, &footnotes, &mut report);
    }
    report.findings.sort_by_key(|finding| finding.range.start);
    report.findings.dedup();
    report.findings
}

/// The Reader hides `%%…%%`, so nothing in it is reported. The text keeps its
/// length and lines. A comment on lines of its own becomes blank; inside a line
/// spaces could make an indented code block, so letters stand there.
fn mask_comments(body: &str) -> Cow<'_, str> {
    let spans = crate::obsidian::comment_spans(body);
    if spans.is_empty() {
        return Cow::Borrowed(body);
    }
    let mut bytes = body.as_bytes().to_vec();
    for span in spans {
        let before = body[..span.start].rsplit('\n').next().unwrap_or_default();
        let after = body[span.end..].split('\n').next().unwrap_or_default();
        let alone = before.trim().is_empty() && after.trim().is_empty();
        for byte in &mut bytes[span] {
            if !matches!(byte, b'\r' | b'\n') {
                *byte = if alone { b' ' } else { b'x' };
            }
        }
    }
    Cow::Owned(String::from_utf8(bytes).expect("whole characters are replaced"))
}

struct Report {
    lines: Vec<usize>,
    findings: Vec<Finding>,
}

impl Report {
    fn push(&mut self, range: Range<usize>, message: String) {
        let line = self.lines.partition_point(|start| *start <= range.start);
        self.findings.push(Finding {
            range,
            line,
            message,
        });
    }

    fn link(
        &mut self,
        range: Range<usize>,
        target: &str,
        wiki: bool,
        image: bool,
        resolve: &mut impl FnMut(&str, bool) -> (ResolvedLink, LinkState),
    ) {
        if !wiki && is_external(target) {
            return;
        }
        let (_, state) = resolve(target, wiki);
        if state.status.is_missing() {
            let message = if image {
                format!("Image not found: {target}")
            } else if state.status == LinkStatus::MissingFile {
                format!("File not found: {target}")
            } else {
                state.reason
            };
            self.push(range, message);
        }
    }
}

fn is_external(target: &str) -> bool {
    document_links::is_external_url(target) || target.starts_with("//")
}

fn shift(range: Range<usize>, base: usize) -> Range<usize> {
    range.start + base..range.end + base
}

fn in_image_label<'a>(node: &'a comrak::nodes::AstNode<'a>) -> bool {
    node.ancestors()
        .skip(1)
        .any(|parent| matches!(parent.data.borrow().value, NodeValue::Image(_)))
}

fn table_cells(line: &str) -> usize {
    // Count the original columns before the parser pads/truncates the row.
    // Quotes can prefix a table row; the wiki alias mask has already been applied.
    let line = line.trim_start_matches([' ', '\t', '>']).trim_end();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut escaped = false;
    let mut separators = 0;
    let mut trailing = false;
    for byte in line.bytes() {
        trailing = byte == b'|' && !escaped;
        separators += usize::from(trailing);
        escaped = byte == b'\\' && !escaped;
    }
    separators + usize::from(!trailing)
}

fn check_references(
    source: &str,
    lines: &[usize],
    base: usize,
    mut options: comrak::Options<'_>,
    footnotes: &HashSet<Range<usize>>,
    report: &mut Report,
) {
    // The ordinary parse turns undefined references into text. A second parse
    // exposes their parser-proven ranges, keeping code and escapes out.
    const MISSING: &str = "\0";
    let mark = |reference: BrokenLinkReference<'_>| {
        (!reference.normalized.is_empty()).then(|| comrak::ResolvedReference {
            url: MISSING.into(),
            title: reference.original.to_owned(),
        })
    };
    options.parse.broken_link_callback = Some(std::sync::Arc::new(mark));
    let arena = Arena::new();
    let root = parse_document(&arena, source, &options);
    for node in root.descendants() {
        let data = node.data.borrow();
        let (NodeValue::Link(link) | NodeValue::Image(link)) = &data.value else {
            continue;
        };
        if link.url != MISSING || in_image_label(node) {
            continue;
        }
        let Some(range) = render::html_source_range(lines, data.sourcepos) else {
            continue;
        };
        let Some(authored) = source.get(range.clone()) else {
            continue;
        };
        let message = if authored.strip_prefix("[^").is_some_and(|text| {
            text.strip_suffix(']')
                .is_some_and(|name| !name.contains(']'))
        }) {
            if footnotes.contains(&range) {
                continue;
            }
            format!(
                "Footnote definition not found: {}",
                &authored[2..authored.len() - 1]
            )
        } else if authored.contains("][") && authored.ends_with(']') {
            format!("Reference definition not found: {}", link.title)
        } else {
            // A shortcut reference is indistinguishable from bracketed prose.
            continue;
        };
        report.push(shift(range, base), message);
    }
}

#[cfg(test)]
mod tests;
