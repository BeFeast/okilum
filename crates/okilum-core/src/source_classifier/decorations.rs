//! Read-only paint metadata from the classifier's existing, guarded AST.
//! No projection regions, formatting acceptance or reveal scopes are modified.
use super::{Context, MAX_STYLES_AND_REASONS};
use comrak::nodes::{AstNode, ListType, NodeValue};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Unordered {
        depth: usize,
    },
    HeadingMark,
    OrderedMark,
    Quote {
        depth: usize,
    },
    ThematicBreak,
    /// A fenced code block (including containers), or top-level indented code.
    /// Its literal contents are never classified; Live Preview may render the
    /// exact whole-line source while its caret is outside.
    CodeBlock {
        fenced: bool,
    },
    /// A bullet task item's `- [ ]` / `- [x]`, painted as a checkbox (S5, #1034).
    /// Its scope is the marker alone: the checkbox stays while the caret is in
    /// the task text and reveals only with the caret inside the marker.
    Task {
        checked: bool,
    },
    /// A top-level GFM table, whole lines from its first row to its last:
    /// Live Preview draws it rendered while the caret is outside (S7, #936).
    /// Its bytes are never classified or rewritten.
    Table,
    /// A standalone $$ formula or single-dollar environment paragraph,
    /// rendered by the Reader while inactive.
    Math,
    /// A top-level paragraph that is only an image embed, `![[x.png]]` or
    /// `![alt](path)`: Live Preview draws the image while the caret is
    /// outside (S7b, #936).
    Image,
    /// A top-level Obsidian callout (`> [!type] Title` and its quoted body),
    /// whole lines: Live Preview draws it rendered while the caret is outside
    /// (S7c, #936). Markers inside it are dropped: it is one block.
    Callout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub range: Range<usize>,
    /// AST container bounds; the shared policy adapter decides reveal visibility.
    pub scope: Range<usize>,
    pub kind: Kind,
}

pub(super) fn extract<'a>(root: &'a AstNode<'a>, context: &Context<'_>) -> Option<Vec<Marker>> {
    let mut markers = Vec::new();
    let mut formatting = Vec::new();
    let mut add_formatting = |range: Range<usize>, kind| {
        if !range.is_empty() && context.boundary(range.start) && context.boundary(range.end) {
            formatting.push(Marker {
                scope: range.clone(),
                range,
                kind,
            });
        }
    };
    for node in root.descendants() {
        let value = &node.data.borrow().value;
        match value {
            NodeValue::Item(list) if list.list_type == ListType::Bullet => {
                let scope = context.range(node)?;
                let raw = context.source.get(scope.clone())?;
                if raw.as_bytes().first().copied() != Some(list.bullet_char)
                    || !matches!(list.bullet_char, b'-' | b'+' | b'*')
                    || raw
                        .as_bytes()
                        .get(1)
                        .is_some_and(|b| !b.is_ascii_whitespace())
                {
                    return None;
                }
                // Task items parse as `TaskItem` and never reach this arm; keep
                // the raw guard so checkbox paint cannot change if that differs.
                let body = raw.get(1..)?.trim_start_matches([' ', '\t']);
                if ["[ ]", "[x]", "[X]"]
                    .iter()
                    .any(|prefix| body.starts_with(prefix))
                {
                    continue;
                }
                let depth = node
                    .ancestors()
                    .filter(|ancestor| matches!(ancestor.data.borrow().value, NodeValue::List(_)))
                    .count();
                markers.push(Marker {
                    range: scope.start..scope.start + 1,
                    scope,
                    kind: Kind::Unordered { depth },
                });
            }
            NodeValue::Item(_) | NodeValue::TaskItem(_) => {
                if let Some(range) = context.range(node) {
                    let raw = &context.source[range.clone()];
                    if let Some(end) = ordered_mark_len(raw) {
                        add_formatting(range.start..range.start + end, Kind::OrderedMark);
                    }
                }
                // An unexpected shape leaves this task raw; it does not cost the
                // note its other decorations.
                markers.extend(match value {
                    NodeValue::TaskItem(symbol) => task_marker(node, context, symbol.is_some()),
                    _ => None,
                });
            }
            NodeValue::Heading(heading) if !heading.setext => {
                if let Some(range) = context.range(node) {
                    let raw = &context.source[range.clone()];
                    let start_len = raw.bytes().take_while(|&b| b == b'#').count();
                    if start_len == usize::from(heading.level) {
                        add_formatting(range.start..range.start + start_len, Kind::HeadingMark);
                    }
                    if heading.closed {
                        let trimmed = raw.trim_end_matches([' ', '\t']);
                        let end = range.start + trimmed.len();
                        let end_len = trimmed.bytes().rev().take_while(|&b| b == b'#').count();
                        if end - end_len >= range.start + start_len {
                            add_formatting(end - end_len..end, Kind::HeadingMark);
                        }
                    }
                }
            }
            NodeValue::BlockQuote => {
                // An unsupported quote prefix leaves that quote raw; it does not
                // cost the rest of the note its decorations.
                markers.extend(quote_markers(node, context).unwrap_or_default());
                let top_level = node
                    .parent()
                    .is_some_and(|p| matches!(p.data.borrow().value, NodeValue::Document));
                let first_line = context
                    .range(node)
                    .and_then(|range| context.source.get(range))
                    .and_then(|text| text.lines().next());
                let start = context.range(node).map_or(0, |range| range.start);
                if top_level
                    && first_line.is_some_and(|line| crate::callout::parse_header(line).is_some())
                    && !hidden_by_reader(context.source, start)
                {
                    if let Some(marker) = whole_line_block(node, context, Kind::Callout) {
                        markers.push(marker);
                    }
                }
            }
            NodeValue::CodeBlock(code)
                if code.fenced
                    || node.parent().is_some_and(|parent| {
                        matches!(parent.data.borrow().value, NodeValue::Document)
                    }) =>
            {
                // An odd block costs only its own background, not the note's
                // other decorations.
                let Some(range) = context.range(node) else {
                    continue;
                };
                let start = context.line_start(node.data.borrow().sourcepos.start.line - 1);
                let Some(text) = context.source.get(start..range.end) else {
                    continue;
                };
                // End on the last non-blank line: an indented block's AST range
                // also swallows trailing whitespace-only lines.
                let mut end = start;
                let mut offset = start;
                for line in text.split_inclusive('\n') {
                    if !line.trim().is_empty() {
                        end = offset + line.trim_end_matches(['\r', '\n']).len();
                    }
                    offset += line.len();
                }
                if end == start {
                    continue;
                }
                let range = start..end;
                markers.push(Marker {
                    range: range.clone(),
                    scope: range,
                    kind: Kind::CodeBlock {
                        fenced: code.fenced,
                    },
                });
            }
            NodeValue::Table(_)
                if node
                    .parent()
                    .is_some_and(|p| matches!(p.data.borrow().value, NodeValue::Document)) =>
            {
                // An odd table stays raw; it does not cost the rest of the note.
                if let Some(marker) = whole_line_block(node, context, Kind::Table) {
                    markers.push(marker);
                }
            }
            NodeValue::Paragraph
                if node
                    .parent()
                    .is_some_and(|p| matches!(p.data.borrow().value, NodeValue::Document)) =>
            {
                if let Some(range) = context.range(node) {
                    let start = context.line_start(node.data.borrow().sourcepos.start.line - 1);
                    if let Some(text) = context.source.get(start..range.end) {
                        // The block covers the whole line, trailing blanks too:
                        // a caret there is inside it and reveals the source.
                        let line = text.trim_end_matches(['\r', '\n']);
                        if crate::tex::single_dollar_environment(line).is_some() {
                            if let Some(marker) = whole_line_block(node, context, Kind::Math) {
                                markers.push(marker);
                            }
                            continue;
                        }
                        if image_embed(node, line.trim_end_matches([' ', '\t'])) {
                            let range = start..start + line.len();
                            markers.push(Marker {
                                range: range.clone(),
                                scope: range,
                                kind: Kind::Image,
                            });
                        }
                    }
                }
            }
            NodeValue::Math(math) if math.display_math && math.dollar_math => {
                // Only standalone whole-line formulas can replace editor rows.
                // In-prose $$ math keeps its existing literal representation.
                if let Some(range) = context.range(node) {
                    let start = context.line_start(node.data.borrow().sourcepos.start.line - 1);
                    let line_end = context.source[range.end..]
                        .find('\n')
                        .map_or(context.source.len(), |n| range.end + n);
                    if !context.source[start..range.start].trim().is_empty()
                        || !context.source[range.end..line_end].trim().is_empty()
                    {
                        continue;
                    }
                    if let Some(marker) = whole_line_block(node, context, Kind::Math) {
                        markers.push(marker);
                    }
                }
            }
            NodeValue::ThematicBreak => {
                let scope = context.range(node)?;
                let raw = context.source.get(scope.clone())?;
                let mut delimiters = raw.bytes().filter(|b| !matches!(b, b' ' | b'\t'));
                let delimiter = delimiters.next()?;
                if !matches!(delimiter, b'-' | b'_' | b'*') {
                    return None;
                }
                let mut count = 1;
                for byte in delimiters {
                    if byte != delimiter {
                        return None;
                    }
                    count += 1;
                }
                if count < 3 {
                    return None;
                }
                markers.push(Marker {
                    range: scope.clone(),
                    scope,
                    kind: Kind::ThematicBreak,
                });
            }
            _ => {}
        }
        if markers.len() > MAX_STYLES_AND_REASONS {
            return None;
        }
    }
    // A callout holding tasks stays a decorated quote: its checkboxes stay
    // clickable, which a rendered block cannot offer yet.
    let with_tasks: Vec<Range<usize>> = markers
        .iter()
        .filter(|m| m.kind == Kind::Callout)
        .filter(|c| {
            markers.iter().any(|m| {
                matches!(m.kind, Kind::Task { .. })
                    && c.range.start <= m.range.start
                    && m.range.end <= c.range.end
            })
        })
        .map(|m| m.range.clone())
        .collect();
    markers.retain(|m| !(m.kind == Kind::Callout && with_tasks.contains(&m.range)));
    // A code block's Reader fragment retains its authored quote/list prefix.
    // Its native prefix decorations would overlap that rendered fragment.
    let code: Vec<Range<usize>> = markers
        .iter()
        .filter(|m| matches!(m.kind, Kind::CodeBlock { .. }))
        .map(|m| m.range.clone())
        .collect();
    markers.retain(|m| {
        matches!(m.kind, Kind::CodeBlock { .. })
            || !code
                .iter()
                .any(|c| c.start <= m.range.start && m.range.end <= c.end)
    });
    // A callout is drawn whole; nested code blocks and prefix decorations
    // are not rendered separately (they would overlap it).
    let callouts: Vec<Range<usize>> = markers
        .iter()
        .filter(|m| m.kind == Kind::Callout)
        .map(|m| m.range.clone())
        .collect();
    markers.retain(|m| {
        m.kind == Kind::Callout
            || !callouts
                .iter()
                .any(|c| c.start <= m.range.start && m.range.end <= c.end)
    });
    validate_ranges(&markers, context)?;
    markers.sort_by_key(|marker| marker.range.start);
    if markers
        .windows(2)
        .any(|pair| pair[0].range.end > pair[1].range.start)
    {
        return None;
    }
    // Optional formatting colours never invalidate the structural markers.
    // In particular, a rendered code block or callout owns its whole range.
    formatting.retain(|mark| {
        let at = markers.partition_point(|m| m.range.end <= mark.range.start);
        markers
            .get(at)
            .is_none_or(|m| m.range.start >= mark.range.end)
    });
    markers.extend(formatting);
    markers.sort_by_key(|marker| marker.range.start);
    Some(markers)
}

fn ordered_mark_len(raw: &str) -> Option<usize> {
    let bytes = raw.as_bytes();
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    ((1..=9).contains(&digits)
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && bytes.get(digits + 1).is_none_or(u8::is_ascii_whitespace))
    .then_some(digits + 1)
}

/// One `>` marker per quote line. The first line's AST column fixes where this
/// quote's delimiter sits; later lines carry it at that column after only spaces
/// and parent delimiters, or are lazy continuations without one. Each marker
/// reveals as its own `> ` element, not the whole quote (#868).
fn quote_markers<'a>(node: &'a AstNode<'a>, context: &Context<'_>) -> Option<Vec<Marker>> {
    let scope = context.range(node)?;
    let source = context.source.as_bytes();
    if source.get(scope.start) != Some(&b'>') {
        return None;
    }
    let depth = node
        .ancestors()
        .filter(|ancestor| matches!(ancestor.data.borrow().value, NodeValue::BlockQuote))
        .count();
    let pos = node.data.borrow().sourcepos;
    let column = scope.start - context.index.line_start(pos.start.line - 1)?;
    let mut markers = Vec::new();
    for line in pos.start.line..=pos.end.line {
        let start = context.index.line_start(line - 1)?;
        // The first line's offset is AST-proven (its prefix may hold a list
        // marker). Later lines: this quote's delimiter is the depth-th `>`
        // after only spaces and parent delimiters, near the first column.
        let offset = if line == pos.start.line {
            Some(scope.start)
        } else {
            let prefix_end = source[start..]
                .iter()
                .position(|&b| b != b' ' && b != b'>')
                .map_or(source.len(), |i| start + i);
            (start..prefix_end)
                .filter(|&i| source[i] == b'>')
                .nth(depth - 1)
                .filter(|&i| (i - start).abs_diff(column) <= 3)
        };
        let Some(offset) = offset.filter(|&offset| offset < scope.end) else {
            continue;
        };
        let end = offset + 1 + usize::from(source.get(offset + 1) == Some(&b' '));
        // A delimiter joined to a combining mark cannot be replaced alone.
        if ![offset, offset + 1, end]
            .into_iter()
            .all(|i| context.boundary(i))
        {
            return None;
        }
        markers.push(Marker {
            range: offset..offset + 1,
            scope: offset..end.min(scope.end),
            kind: Kind::Quote { depth },
        });
    }
    Some(markers)
}

/// Marker/scopes must be grapheme-aligned and scopes must form a laminar family.
/// Equal scopes are expected for multiple explicit delimiters in one quote.
fn validate_ranges(markers: &[Marker], context: &Context<'_>) -> Option<()> {
    for marker in markers {
        if marker.range.start >= marker.range.end
            || marker.scope.start >= marker.scope.end
            || marker.range.start < marker.scope.start
            || marker.range.end > marker.scope.end
            || ![
                marker.range.start,
                marker.range.end,
                marker.scope.start,
                marker.scope.end,
            ]
            .into_iter()
            .all(|offset| context.boundary(offset))
        {
            return None;
        }
    }
    let mut scopes: Vec<_> = markers.iter().map(|m| m.scope.clone()).collect();
    scopes.sort_by_key(|scope| (scope.start, std::cmp::Reverse(scope.end)));
    scopes.dedup();
    let mut parents: Vec<Range<usize>> = Vec::new();
    for scope in scopes {
        while parents
            .last()
            .is_some_and(|parent| parent.end <= scope.start)
        {
            parents.pop();
        }
        if parents.last().is_some_and(|parent| scope.end > parent.end) {
            return None;
        }
        parents.push(scope);
    }
    Some(())
}

/// Image file extensions an embed is drawn for: the Reader's list
/// (`render::preprocess`).
/// One line that is exactly one image embed: `![[x.png]]`, `![[x.png|200]]`
/// or `![alt](path.png)` / `![alt](<path with spaces.png>)` / `![alt](https://…)`,
/// with no other text. Reuses Comrak's parsed `NodeValue::Image` for inline
/// images so angle-bracket destinations and titles match Read (#4538).
fn image_embed<'a>(node: &'a AstNode<'a>, line: &str) -> bool {
    let is_image = |target: &str| {
        let path = target.split(['|', '#', '?']).next().unwrap_or("").trim();
        path.rsplit_once('.').is_some_and(|(_, ext)| {
            !matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "excalidraw"
            )
        })
    };
    if let Some(inner) = line
        .strip_prefix("![[")
        .and_then(|rest| rest.strip_suffix("]]"))
    {
        return !inner.contains(['[', ']', '\n']) && is_image(inner);
    }
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.contains('\n') || !trimmed.starts_with("![") || !trimmed.ends_with(')') {
        return false;
    }
    let Some(child) = node.first_child() else {
        return false;
    };
    if child.next_sibling().is_some() {
        return false;
    }
    let data = child.data.borrow();
    let NodeValue::Image(image) = &data.value else {
        return false;
    };
    !image.url.is_empty()
        && !image.url.chars().any(char::is_control)
        && (is_image(&image.url)
            || image.url.starts_with("https://")
            || image.url.starts_with("http://"))
}

/// Whether the Reader hides text starting at `start`: inside a `%%` comment
/// or a `$$` math block (`render::before_links`). Counted from the note start;
/// a miss only leaves source raw.
fn hidden_by_reader(source: &str, start: usize) -> bool {
    let before = &source[..start];
    let comments = before.matches("%%").count();
    let math = before.lines().filter(|line| line.trim() == "$$").count();
    comments % 2 == 1 || math % 2 == 1
}

/// A block's whole lines (a table, a callout), ending on its last non-blank
/// line.
fn whole_line_block<'a>(
    node: &'a AstNode<'a>,
    context: &Context<'_>,
    kind: Kind,
) -> Option<Marker> {
    let range = context.range(node)?;
    let start = context.line_start(node.data.borrow().sourcepos.start.line - 1);
    let text = context.source.get(start..range.end)?;
    let mut end = start;
    let mut offset = start;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            end = offset + line.trim_end_matches(['\r', '\n']).len();
        }
        offset += line.len();
    }
    (end > start).then_some(Marker {
        range: start..end,
        scope: start..end,
        kind,
    })
}

/// A checked task's own paragraph, without the marker or any nested item.
pub(super) fn checked_task_paragraph<'a>(
    node: &'a AstNode<'a>,
    context: &Context<'_>,
) -> Option<Range<usize>> {
    if !matches!(node.data.borrow().value, NodeValue::Paragraph) {
        return None;
    }
    let item = node.parent()?;
    if !matches!(item.data.borrow().value, NodeValue::TaskItem(Some(_))) {
        return None;
    }
    let marker = task_marker(item, context, true)?;
    let text = context.range(node)?;
    let start = text.start.max(marker.range.end);
    (start < text.end).then_some(start..text.end)
}

/// A task item's marker, exactly as written: a bullet or an ordered number
/// (`1.`/`1)`), whitespace, `[`, one of ` xX`, `]`, then whitespace or the end
/// of the line. A bullet task covers `- [ ]` (the box replaces the bullet);
/// an ordered task covers only `[ ]`, so its number stays visible (#1051).
fn task_marker<'a>(node: &'a AstNode<'a>, context: &Context<'_>, checked: bool) -> Option<Marker> {
    let scope = context.range(node)?;
    let raw = context.source.get(scope.clone())?;
    let bytes = raw.as_bytes();
    let (lead, ordered) = match bytes.first() {
        Some(b'-' | b'+' | b'*') => (1, false),
        Some(b'0'..=b'9') => (ordered_mark_len(raw)?, true),
        _ => return None,
    };
    let gap = bytes[lead..]
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    let open = lead + gap;
    if gap == 0 || bytes.get(open) != Some(&b'[') || bytes.get(open + 2) != Some(&b']') {
        return None;
    }
    let mark = *bytes.get(open + 1)?;
    if !matches!(mark, b' ' | b'x' | b'X') || (mark != b' ') != checked {
        return None;
    }
    if bytes
        .get(open + 3)
        .is_some_and(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        return None;
    }
    let start = if ordered {
        scope.start + open
    } else {
        scope.start
    };
    let range = start..scope.start + open + 3;
    Some(Marker {
        range: range.clone(),
        scope: range,
        kind: Kind::Task { checked },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        source_classifier::classify,
        source_projection::{MapError, Snapshot},
    };

    fn snapshot(text: &str, revision: u64) -> Snapshot {
        Snapshot::new("decorations", revision, text)
    }

    #[test]
    fn ast_distinguishes_markers_from_frontmatter_setext_and_fences() {
        let source = snapshot("---\ntitle: test\n---\n\nHeading\n---\n\n```md\n* raw\n> raw\n---\n```\n\n* actual\n\ntext\n\n***\n", 1);
        let classified = classify(&source);
        let markers = classified.decorations_for(&source).unwrap();
        assert_eq!(markers.len(), 3, "{markers:?}");
        assert_eq!(markers[0].kind, Kind::CodeBlock { fenced: true });
        assert_eq!(
            &source.source()[markers[0].range.clone()],
            "```md\n* raw\n> raw\n---\n```"
        );
        assert!(matches!(markers[1].kind, Kind::Unordered { depth: 1 }));
        assert_eq!(markers[2].kind, Kind::ThematicBreak);
    }

    #[test]
    fn nested_lists_quotes_and_task_controls() {
        let source = snapshot(
            "- one\n  - two\n    - three\n\n> quote\n> continuation\n\n1. ordered\n\n- [ ] task\n",
            1,
        );
        let classified = classify(&source);
        let markers = classified.decorations_for(&source).unwrap();
        assert_eq!(
            markers.iter().map(|m| m.kind.clone()).collect::<Vec<_>>(),
            vec![
                Kind::Unordered { depth: 1 },
                Kind::Unordered { depth: 2 },
                Kind::Unordered { depth: 3 },
                Kind::Quote { depth: 1 },
                Kind::Quote { depth: 1 },
                Kind::OrderedMark,
                Kind::Task { checked: false },
            ]
        );
        for marker in markers {
            assert!(source.source().get(marker.range.clone()).is_some());
        }
    }

    #[test]
    fn formatting_marks_follow_ast_headings_and_ordered_items() {
        let text = "## Heading ##\n\n> 42. Ordered\n\n1) [ ] Task\n\nText\n---\n\n```md\n# Literal\n1. Literal\n```\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let marks: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter(|m| matches!(m.kind, Kind::HeadingMark | Kind::OrderedMark))
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(marks, ["##", "##", "42.", "1)"]);
    }

    #[test]
    fn task_markers_cover_bullet_and_box_and_reveal_only_inside() {
        let text = "- [ ] open\n* [x] done\n+\t[X] tab\n- [ ]\n1. [ ] ordered\n- [y] not a task\n\n10) [x] tenth\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let tasks: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter_map(|m| match m.kind {
                Kind::Task { checked } => {
                    Some((&text[m.range.clone()], checked, m.scope == m.range))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            tasks,
            [
                ("- [ ]", false, true),
                ("* [x]", true, true),
                ("+\t[X]", true, true),
                ("- [ ]", false, true),
                // Ordered tasks paint only the box; the number stays (#1051).
                ("[ ]", false, true),
                ("[x]", true, true)
            ]
        );
    }

    #[test]
    fn standalone_single_dollar_environment_is_a_source_bound_math_block() {
        let formula = "$\\begin{align}\r\na&=b\\\\\r\nc&=d\r\n\\end{align}$";
        let text = format!("{formula}\r\n\r\n$5\r\n$10\r\n\r\n```\r\n{formula}\r\n```\r\n");
        let source = snapshot(&text, 1);
        let classified = classify(&source);
        let math: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter(|m| m.kind == Kind::Math)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(math, [formula]);
    }

    #[test]
    fn image_only_paragraphs_are_image_blocks() {
        let text = "![[photo.png]]  \n\n![alt](img/a.JPG)\n\ntext ![[inline.png]] here\n\n![[Note]]\n\n![[b.webp|300]]\n\n- ![[in-list.png]]\n\n![x](https://example.com/p.png)\n\n![a\\](x.png)\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let images: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter(|m| m.kind == Kind::Image)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(
            images,
            [
                "![[photo.png]]  ",
                "![alt](img/a.JPG)",
                "![[b.webp|300]]",
                "![x](https://example.com/p.png)"
            ],
            "inline images, note embeds and list items stay text"
        );
    }

    #[test]
    fn issue4538_angle_bracket_image_embeds_are_image_blocks() {
        let text = concat!(
            "![space](<my image.png>)\n\n",
            "![parens](<X(Y).png>)\n\n",
            "![titled](<my image.png> \"Caption\")\n\n",
            "![web](<https://example.test/a b.png>)\n\n",
            "![a\\]b](escaped.png)\n\n",
            "![note](<note.md>)\n\n",
            "![bad-open](<a<b.png>)\n\n",
            "![bad-break](<a\nb.png>)\n\n",
            "\\[escaped](<my image.png>)\n\n",
            "`![code](<my image.png>)`\n",
        );
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let images: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter(|m| m.kind == Kind::Image)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(
            images,
            [
                "![space](<my image.png>)",
                "![parens](<X(Y).png>)",
                "![titled](<my image.png> \"Caption\")",
                "![web](<https://example.test/a b.png>)",
                "![a\\]b](escaped.png)",
            ]
        );
    }

    #[test]
    fn top_level_callouts_are_whole_line_blocks() {
        let text = "> [!note] Title\n> body **bold**\n\n> plain quote\n\n> [!tip]-\n> folded\n\n- > [!warning] in a list\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let markers = classified.decorations_for(&source).unwrap();
        let callouts: Vec<_> = markers
            .iter()
            .filter(|m| m.kind == Kind::Callout)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(
            callouts,
            ["> [!note] Title\n> body **bold**", "> [!tip]-\n> folded"]
        );
        let quotes: Vec<_> = markers
            .iter()
            .filter(|m| matches!(m.kind, Kind::Quote { .. }))
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(
            quotes,
            [">", ">"],
            "the plain quote and the quote in a list keep their bars; the callouts' are dropped"
        );
    }

    #[test]
    fn callouts_with_tasks_or_hidden_by_the_reader_stay_quotes() {
        let text = "> [!todo] Today\n> - [ ] task\n\n%%\n> [!note] draft\n%%\n\n$$\n> [!note] math\n$$\n\n> [!note] shown\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let markers = classified.decorations_for(&source).unwrap();
        let callouts: Vec<_> = markers
            .iter()
            .filter(|m| m.kind == Kind::Callout)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(callouts, ["> [!note] shown"]);
        assert!(
            markers.iter().any(|m| matches!(m.kind, Kind::Task { .. })),
            "the todo callout keeps its clickable task"
        );
    }

    #[test]
    fn top_level_tables_are_whole_line_blocks() {
        let text = "intro\n\n| a | b |\n|---|---|\n| 1 | שלום |\n\n> | q |\n> |---|\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let tables: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter(|m| m.kind == Kind::Table)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(
            tables,
            ["| a | b |\n|---|---|\n| 1 | שלום |"],
            "quoted tables stay raw"
        );
    }

    /// #3933: a long, wide table (9 columns, 300 rows, Cyrillic cells with
    /// `**bold**`) has more AST nodes than `MAX_NODES`. It stays one rendered
    /// block and the rest of the note keeps its Live Preview; the same rows
    /// inside a quote are not a rendered block and still hit the limit.
    #[test]
    fn a_table_longer_than_the_node_limit_stays_a_rendered_block() {
        use crate::source_classifier::{SourceReason, MAX_NODES};
        let mut table = String::from("| A | B | C | D | E | F | G | H | I |\n");
        table.push_str(&"| --- ".repeat(9));
        table.push('|');
        for row in 0..300 {
            table.push_str("\n|");
            for column in 0..9 {
                table.push_str(&format!(
                    " **{row}** ячейка {column} — $1.{row} ~0{column} |"
                ));
            }
        }
        let text = format!("# Wide table\n\nKilo **before**.\n\n{table}\n\nLima after.\n");
        let arena = comrak::Arena::new();
        let mut options = comrak::Options::default();
        options.extension.table = true;
        let nodes = comrak::parse_document(&arena, &text, &options)
            .descendants()
            .count();
        assert!(
            nodes > 2 * MAX_NODES,
            "the fixture exceeds the limit: {nodes}"
        );
        let source = snapshot(&text, 1);
        let classified = classify(&source);
        assert!(
            !classified.reasons().contains(&SourceReason::StructureLimit),
            "{:?}",
            classified.reasons()
        );
        let markers = classified.decorations_for(&source).unwrap();
        let tables: Vec<_> = markers
            .iter()
            .filter(|m| m.kind == Kind::Table)
            .map(|m| &text[m.range.clone()])
            .collect();
        assert_eq!(tables, [table.as_str()]);
        assert!(markers.iter().any(|m| m.kind == Kind::HeadingMark));

        let quoted = text.replace("\n|", "\n> |");
        let source = snapshot(&quoted, 1);
        assert_eq!(
            classify(&source).reasons(),
            &[SourceReason::StructureLimit],
            "a quoted table is classified content and keeps the limit"
        );
    }

    #[test]
    fn delayed_metadata_requires_exact_revision_and_bytes() {
        let source = snapshot("- проверка\r\n", 1);
        let classified = classify(&source);
        assert_eq!(classified.decorations_for(&source).unwrap().len(), 1);
        for stale in [snapshot("- проверка\r\n", 2), snapshot("- changed\r\n", 1)] {
            assert!(matches!(
                classified.decorations_for(&stale),
                Err(MapError::StaleSnapshot)
            ));
        }
    }
    #[test]
    fn metadata_on_off_preserves_projection_styles_reasons_and_source() {
        use crate::source_classifier::RetainedPresentation;
        use crate::source_projection::Active;
        let source = snapshot(
            "# Heading\n\n**bold** [[note|alias]]\n\n- list\n\n> quote\n\n***\n",
            1,
        );
        let on = classify(&source);
        assert!(!on.decorations_for(&source).unwrap().is_empty());
        let mut off = on.clone();
        off.decorations.clear();
        assert_eq!(format!("{:?}", on.plan()), format!("{:?}", off.plan()));
        assert_eq!(
            on.styles_for(&source).unwrap(),
            off.styles_for(&source).unwrap()
        );
        assert_eq!(on.reasons(), off.reasons());
        let a = RetainedPresentation::new(&on);
        let b = RetainedPresentation::new(&off);
        for offset in 0..=source.source().len() {
            let active = Active {
                selection: Some(offset..offset),
                composition: None,
            };
            let left = a.project(&active).unwrap();
            let right = b.project(&active).unwrap();
            assert_eq!(left.display(), right.display());
            for byte in 0..=source.source().len() {
                assert_eq!(
                    left.source_to_display(&source, byte),
                    right.source_to_display(&source, byte)
                );
            }
        }
        assert_eq!(
            source.copy_source(0..source.source().len()).unwrap(),
            source.source()
        );
    }

    #[test]
    fn ambiguity_and_existing_guards_return_empty_metadata() {
        for text in ["- x\0\n", "---\nunterminated\n- x\n"] {
            let source = snapshot(text, 1);
            assert!(classify(&source)
                .decorations_for(&source)
                .unwrap()
                .is_empty());
        }
        let text = "- x\n".repeat(super::super::MAX_BYTES / 4 + 1);
        let source = snapshot(&text, 1);
        assert!(classify(&source)
            .decorations_for(&source)
            .unwrap()
            .is_empty());
    }
    #[test]
    fn quotes_in_list_items_reveal_per_marker_and_unsupported_quotes_stay_raw() {
        let text = "- > quote\n- a\n  - b\n    > deep **q**\n    > more\n    lazy\n\n- >\u{301}joined\n\n> top\n>\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let markers = classified.decorations_for(&source).unwrap();
        let quotes: Vec<_> = markers
            .iter()
            .filter(|m| matches!(m.kind, Kind::Quote { .. }))
            .map(|m| (&text[..m.range.start], &text[m.scope.clone()]))
            .map(|(before, scope)| (before.rsplit('\n').next().unwrap(), scope))
            .collect();
        // The quote joined to a combining mark is skipped alone; its bullet and
        // the other quotes keep their decorations.
        assert_eq!(
            quotes,
            [
                ("- ", "> "),
                ("    ", "> "),
                ("    ", "> "),
                ("", "> "),
                ("", ">")
            ]
        );
        let bullets = markers
            .iter()
            .filter(|m| matches!(m.kind, Kind::Unordered { .. }))
            .count();
        assert_eq!(bullets, 4);
    }

    #[test]
    fn quote_continuations_find_their_own_delimiter_near_the_first_column() {
        // (text, expected (offset, depth) per quote marker)
        for (text, expected) in [
            ("> a\n > b\n", vec![(0, 1), (5, 1)]),
            (" > a\n> b\n", vec![(1, 1), (5, 1)]),
            (">  > a\n> > b\n", vec![(0, 1), (3, 2), (7, 1), (9, 2)]),
            ("> > a\n>  > b\n", vec![(0, 1), (2, 2), (6, 1), (9, 2)]),
            // Line 2's only `>` belongs to the outer quote.
            ("> > a\n  > c\n", vec![(0, 1), (2, 2), (8, 1)]),
            (">>a\n", vec![(0, 1), (1, 2)]),
        ] {
            let source = snapshot(text, 1);
            let classified = classify(&source);
            let got: Vec<_> = classified
                .decorations_for(&source)
                .unwrap()
                .iter()
                .filter_map(|m| match m.kind {
                    Kind::Quote { depth } => Some((m.range.start, depth)),
                    _ => None,
                })
                .collect();
            assert_eq!(got, expected, "{text:?}");
        }
    }

    #[test]
    fn top_level_indented_blocks_and_fences_preserve_literal_source() {
        let text = "para\n\n    indented\n    code\n    \n\n~~~\n**x**\n\n~~~\n\n- item\n\n      in list\n";
        let source = snapshot(text, 1);
        let classified = classify(&source);
        let blocks: Vec<_> = classified
            .decorations_for(&source)
            .unwrap()
            .iter()
            .filter(|m| matches!(m.kind, Kind::CodeBlock { .. }))
            .map(|m| &text[m.range.clone()])
            .collect();
        // Trailing whitespace-only lines of an indented block are not code;
        // blank lines inside a fence are.
        // Nested indented code needs its container to interpret indentation;
        // leave it raw rather than preparing a standalone fragment.
        assert_eq!(blocks, ["    indented\n    code", "~~~\n**x**\n\n~~~"]);
    }

    #[test]
    fn fenced_code_in_lists_and_quotes_has_disjoint_whole_line_markers() {
        for block in [
            "```c\nint x;\n```",
            "- ```c\n  int x;\n  ```",
            "> ```c\n> int x;\n> ```",
            "- item\n\n  ```c\n  int x;\n  ```",
            "> - ```c\n>   int x;\n>   ```",
            "- > ```c\n  > int x;\n  > ```",
        ] {
            let text = format!("{block}\n\ntail\n");
            let source = snapshot(&text, 1);
            let classified = classify(&source);
            let markers = classified.decorations_for(&source).unwrap();
            let code: Vec<_> = markers
                .iter()
                .filter(|m| matches!(m.kind, Kind::CodeBlock { .. }))
                .collect();
            assert_eq!(code.len(), 1, "{text:?}");
            let range = code[0].range.clone();
            assert_eq!(
                &text[range.clone()],
                if block.starts_with("- item") {
                    &block[8..]
                } else {
                    block
                },
                "{text:?}"
            );
            assert!(markers
                .iter()
                .filter(|m| !matches!(m.kind, Kind::CodeBlock { .. }))
                .all(|m| m.range.end <= range.start || m.range.start >= range.end));
        }
    }

    #[test]
    fn nested_quote_delimiters_use_ast_scopes_and_keep_lazy_content() {
        let source = snapshot(
            "> outer\r\n> > inner\r\n> >続き\r\n\r\n> lazy\ncontinuation\n",
            1,
        );
        let classified = classify(&source);
        let markers = classified.decorations_for(&source).unwrap();
        assert!(!markers.is_empty());
        assert_eq!(
            markers
                .iter()
                .filter(|m| m.kind == Kind::Quote { depth: 2 })
                .count(),
            2
        );
        for marker in markers {
            assert_eq!(&source.source()[marker.range.clone()], ">");
            assert!(
                marker.scope.start <= marker.range.start && marker.range.end <= marker.scope.end
            );
        }
    }
    #[test]
    fn marker_and_scope_endpoints_require_graphemes_and_containment() {
        let context = Context::new("a\u{301}bcdef");
        let valid = Marker {
            range: 3..4,
            scope: 0..8,
            kind: Kind::ThematicBreak,
        };
        assert!(validate_ranges(std::slice::from_ref(&valid), &context).is_some());
        for (range, scope) in [
            (1..3, 0..8),
            (0..1, 0..8),
            (3..4, 1..8),
            (3..4, 0..1),
            (3..4, 4..8),
            (3..9, 0..9),
            (4..4, 0..8),
        ] {
            let invalid = Marker {
                range,
                scope,
                ..valid.clone()
            };
            assert!(validate_ranges(&[invalid], &context).is_none());
        }
    }

    #[test]
    fn scopes_allow_nesting_equality_and_siblings_but_not_crossing() {
        let context = Context::new("0123456789");
        let marker = |range, scope| Marker {
            range,
            scope,
            kind: Kind::Quote { depth: 1 },
        };
        assert!(validate_ranges(
            &[
                marker(0..1, 0..10),
                marker(2..3, 2..5),
                marker(3..4, 2..5),
                marker(7..8, 7..9)
            ],
            &context
        )
        .is_some());
        assert!(validate_ranges(&[marker(0..1, 0..6), marker(4..5, 4..8)], &context).is_none());
    }
    #[test]
    fn quote_marker_joined_to_combining_mark_stays_raw() {
        let valid = snapshot("> quote\n", 1);
        assert_eq!(classify(&valid).decorations_for(&valid).unwrap().len(), 1);
        let joined = snapshot(">\u{301}quote\n", 1);
        // Only the joined quote stays raw.
        assert!(classify(&joined)
            .decorations_for(&joined)
            .unwrap()
            .is_empty());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn canonical_save_roundtrip_preserves_authored_markers_and_line_endings() {
        use crate::file_editor::FileEditor;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("markers.md");
        let source = "- проверка\r\n  - nested\r\n\r\n> quote\r\n\r\n***\r\n";
        std::fs::write(&path, source).unwrap();
        let current = snapshot(source, 1);
        assert!(!classify(&current)
            .decorations_for(&current)
            .unwrap()
            .is_empty());
        let mut editor = FileEditor::open(&path, &root.path().join("state")).unwrap();
        let edited = format!("{source}positive control\r\n");
        editor.set_text(edited.clone()).unwrap();
        editor.save().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), edited.as_bytes());
        editor
            .set_text(current.copy_source(0..source.len()).unwrap())
            .unwrap();
        editor.save().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
    }
}
