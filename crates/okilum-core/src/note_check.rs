//! Read-only diagnostics for a Markdown source snapshot.
use crate::{
    document_links::{
        self,
        prepared::{LinkState, LinkStatus},
        ResolvedLink,
    },
    obsidian, properties, render,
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
        source,
        lines: render::markdown_line_offsets(source),
        offsets: Vec::new(),
        titles: Vec::new(),
        findings: Vec::new(),
    };
    let without_bom = source.strip_prefix('\u{feff}').unwrap_or(source);
    let body = if let Some((yaml, body)) = render::split_frontmatter(source) {
        if let Err(reason) = properties::parse(yaml) {
            let start = source.len() - without_bom.len();
            report.record(
                start..start + 3,
                format!("Cannot read frontmatter: {reason}"),
            );
        }
        body
    } else {
        without_bom
    };
    let base = source.len() - body.len();
    report.offsets.push((0, base));
    let body = &*obsidian::strip_comments_tracked(body, |visible, authored| {
        report.offsets.push((visible, base + authored - visible));
    });
    let body = &*obsidian::mask_math(body);
    let lines = render::markdown_line_offsets(body);
    let parsed = document_links::wiki_parse_source_cow(body);
    let mut options = render::comrak_options();
    options.extension.front_matter_delimiter = None;
    let arena = Arena::new();
    let root = parse_document(&arena, &parsed, &options);
    let mut footnotes = HashSet::new();
    let mut literal = Vec::new();
    let has_embeds = body.contains("![[");
    let mut inline_lines = Cow::Borrowed(lines.as_slice());
    let mut table_ended = false;
    for node in root.descendants() {
        let data = node.data.borrow();
        let pos = data.sourcepos;
        if matches!(data.value, NodeValue::Table(_)) {
            table_ended = false;
        }
        if has_embeds
            && matches!(
                data.value,
                NodeValue::Code(_)
                    | NodeValue::CodeBlock(_)
                    | NodeValue::Image(_)
                    | NodeValue::HtmlInline(_)
                    | NodeValue::HtmlBlock(_)
            )
        {
            if let Some(range) = render::html_source_range(&inline_lines, pos) {
                literal.push(range);
            }
        }
        if !matches!(
            data.value,
            NodeValue::CodeBlock(_)
                | NodeValue::BlockQuote
                | NodeValue::Alert(_)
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
        let range = render::html_source_range(&inline_lines, pos)
            .filter(|range| body.get(range.clone()).is_some())
            .unwrap_or_else(|| line_range.clone());

        match &data.value {
            // Reader renders the title as plain text and parses the body
            // separately. Only the opening line of a quote can be its title.
            NodeValue::BlockQuote | NodeValue::Alert(_) => {
                let marker = pos.start.column.saturating_sub(1);
                if line
                    .get(marker..)
                    .and_then(crate::callout::parse_header)
                    .is_some()
                {
                    report.titles.push(start + marker..line_range.end);
                }
            }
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
                report.push(range, "Unclosed code fence".into());
            }
            NodeValue::TableRow(false) if !table_ended => {
                let Some(parent) = node.parent() else {
                    continue;
                };
                let table = parent.data.borrow();
                let NodeValue::Table(table) = &table.value else {
                    continue;
                };
                let raw = &parsed[line_range];
                let row = raw.trim_start_matches([' ', '\t', '>']);
                // Comrak 0.47 anchors every cell at the header's column,
                // even when the row has a different quote/indent prefix.
                let origin = (start + raw.len() - row.len())
                    .saturating_sub(pos.start.column.saturating_sub(1));
                if origin != start {
                    inline_lines.to_mut()[pos.start.line - 1] = origin;
                }
                let Some(columns) = table_cells(row) else {
                    table_ended = true;
                    continue;
                };
                if columns != table.num_columns {
                    let unit = if columns == 1 { "cell" } else { "cells" };
                    report.table_row(
                        start,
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
                report.link(range, &image.url, false, true, &mut resolve);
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
                        start..span.start + found.end(),
                        target,
                        true,
                        false,
                        &mut resolve,
                    );
                }
            }
        }
    }
    let links = document_links::links_from_ast(root, body, &parsed, &inline_lines);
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
        report.link(link.range, &link.target, link.wiki, false, &mut resolve);
    }
    if body.contains("][") || body.contains("[^") {
        check_references(&parsed, &inline_lines, options, &footnotes, &mut report);
    }
    report.findings.sort_by_key(|finding| finding.range.start);
    report.findings.dedup();
    report.findings
}

struct Report<'a> {
    source: &'a str,
    lines: Vec<usize>,
    // (first visible byte after a deletion, cumulative bytes skipped).
    offsets: Vec<(usize, usize)>,
    titles: Vec<Range<usize>>,
    findings: Vec<Finding>,
}

impl Report<'_> {
    fn authored(&self, byte: usize) -> usize {
        let i = self.offsets.partition_point(|&(at, _)| at <= byte);
        byte + self.offsets[i - 1].1
    }

    fn push(&mut self, range: Range<usize>, message: String) {
        let i = self
            .titles
            .partition_point(|title| title.start <= range.start);
        if self.titles[..i]
            .last()
            .is_some_and(|title| title.contains(&range.start))
        {
            return;
        }
        // Map the last included byte, so a comment immediately following
        // a finding does not become part of its selection.
        let start = self.authored(range.start);
        let end = if range.is_empty() {
            start
        } else {
            self.authored(range.end - 1) + 1
        };
        self.record(start..end, message);
    }

    fn table_row(&mut self, start: usize, message: String) {
        // A row finding selects the whole authored line, including comments.
        let at = self.authored(start);
        let start = self.lines[self.lines.partition_point(|&line| line <= at) - 1];
        let len = self.source[start..]
            .find(['\r', '\n'])
            .unwrap_or(self.source.len() - start);
        self.record(start..start + len, message);
    }

    fn record(&mut self, range: Range<usize>, message: String) {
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

fn in_image_label<'a>(node: &'a comrak::nodes::AstNode<'a>) -> bool {
    node.ancestors()
        .skip(1)
        .any(|parent| matches!(parent.data.borrow().value, NodeValue::Image(_)))
}

fn table_cells(line: &str) -> Option<usize> {
    // Count the original columns before the parser pads/truncates the row.
    let line = line.trim_end();
    // Reader turns a standalone or trailing block ID into an invisible
    // HTML marker. An ID alone ends the table, even without a blank line.
    if line.strip_prefix('^').is_some_and(obsidian::is_block_id) {
        return None;
    }
    let mut line = match line.rsplit_once([' ', '\t']) {
        Some((before, suffix)) if suffix.strip_prefix('^').is_some_and(obsidian::is_block_id) => {
            before.trim_end()
        }
        _ => line,
    };
    // An otherwise empty suffix after the closing pipe can contain comments.
    // Keep any visible text there, including escaped comment openers.
    while let Some((before, comment)) = line.strip_suffix("-->").and_then(|s| s.rsplit_once("<!--"))
    {
        if comment.contains("-->") || before.ends_with('\\') {
            break;
        }
        line = before.trim_end();
    }
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut escaped = false;
    let mut separators = 0;
    let mut trailing = false;
    for byte in line.bytes() {
        trailing = byte == b'|' && !escaped;
        separators += usize::from(trailing);
        escaped = byte == b'\\' && !escaped;
    }
    Some(separators + usize::from(!trailing))
}

fn check_references(
    source: &str,
    lines: &[usize],
    mut options: comrak::Options<'_>,
    footnotes: &HashSet<Range<usize>>,
    report: &mut Report<'_>,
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
        // The callback can combine [draft][^a] or [^a][^b] into a
        // single reference link. Reader numbers each footnote separately.
        if authored.ends_with(']')
            && (authored.contains("][^")
                || (authored.starts_with("[^") && !authored[..authored.len() - 1].contains(']')))
        {
            let mut start = range.start;
            for part in authored.split_inclusive(']') {
                let end = start + part.len();
                if let Some(name) = part.strip_prefix("[^").and_then(|s| s.strip_suffix(']')) {
                    if !footnotes.contains(&(start..end)) {
                        report.push(start..end, format!("Footnote definition not found: {name}"));
                    }
                }
                start = end;
            }
        } else if authored.contains("][") && authored.ends_with(']') {
            report.push(
                range,
                format!("Reference definition not found: {}", link.title),
            );
        }
        // A shortcut reference is indistinguishable from bracketed prose.
    }
}

#[cfg(test)]
mod tests;
