//! Pure Markdown rendering for declarative view query results below the
//! okilum app crate (epic #3241).
use crate::{reader_view_query_actions::has_actions, reader_view_query_graph::Graph};
use okilum_core::{
    records::Projection,
    tasks::Index as TasksIndex,
    view::{Finding, Row, Section, Show, Status, TreeNode, ViewPart, ViewResult},
    Vault,
};
use serde_json::Value;
use std::{fmt::Write, sync::Arc};

pub trait BlockSink {
    fn open_url(&mut self, row: &Row, tasks: Option<&Arc<TasksIndex>>) -> String;
    fn push(
        &mut self,
        section: &Section,
        rows: &[Row],
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize;
    fn push_graph(&mut self, graph: Graph) -> usize;
    fn push_tree(
        &mut self,
        section: &Section,
        nodes: &[TreeNode],
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize;
    fn push_display(
        &mut self,
        section: &Section,
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize;
    fn fence(&self, index: usize) -> String;
}

/// Values are data, even when they contain Markdown syntax or a table delimiter.
fn literal(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            escaped.push(' ');
        } else {
            if ch.is_ascii_punctuation() {
                escaped.push('\\');
            }
            escaped.push(ch);
        }
    }
    escaped
}

fn value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => literal(text),
        Value::Array(items) => items.iter().map(self::value).collect::<Vec<_>>().join(", "),
        Value::Object(object) if object.get("link").and_then(Value::as_str).is_some() => {
            let mut label = literal(object["link"].as_str().unwrap_or_default());
            if let Some(paths) = object.get("ambiguous").and_then(Value::as_array) {
                write!(
                    label,
                    " (ambiguous: {})",
                    paths.iter().map(self::value).collect::<Vec<_>>().join(", ")
                )
                .unwrap();
            }
            label
        }
        other => literal(&other.to_string()),
    }
}

fn columns(row: &Row, keys: &[String]) -> Vec<String> {
    keys.iter()
        .filter_map(|key| row.fields.get(key))
        .map(value)
        .filter(|cell| !cell.is_empty())
        .collect()
}

fn source(row: &Row) -> String {
    match row.line {
        Some(line) => format!("{}:{line}", literal(&row.path)),
        None => literal(&row.path),
    }
}

fn table(
    out: &mut String,
    keys: &[String],
    rows: &[Row],
    tasks: Option<&Arc<TasksIndex>>,
    blocks: &mut impl BlockSink,
) {
    for key in keys {
        write!(out, "| {} ", literal(key)).unwrap();
    }
    out.push_str("| Source |\n");
    for _ in 0..=keys.len() {
        out.push_str("| --- ");
    }
    out.push_str("|\n");
    for row in rows {
        for key in keys {
            let cell = row.fields.get(key).map_or_else(String::new, value);
            write!(out, "| {cell} ").unwrap();
        }
        writeln!(out, "| {} |", link(&source(row), row, tasks, blocks)).unwrap();
    }
}

/// A row label that opens the row's note (spec §5 `open`).
fn link(
    label: &str,
    row: &Row,
    tasks: Option<&Arc<TasksIndex>>,
    blocks: &mut impl BlockSink,
) -> String {
    format!("[{label}]({})", blocks.open_url(row, tasks))
}

fn rows(
    out: &mut String,
    section: &Section,
    rows: &[Row],
    projection: &Projection,
    tasks: Option<&Arc<TasksIndex>>,
    blocks: &mut impl BlockSink,
) {
    if has_actions(rows) {
        let index = blocks.push(section, rows, projection, tasks);
        out.push_str(&blocks.fence(index));
        out.push('\n');
        return;
    }
    match section.show {
        Show::List => {
            for row in rows {
                let values = columns(row, &section.cols);
                let label = if values.is_empty() {
                    source(row)
                } else {
                    values.join(" · ")
                };
                writeln!(out, "- {}", link(&label, row, tasks, blocks)).unwrap();
            }
        }
        Show::Sections => {
            for row in rows {
                let values = columns(row, &section.cols);
                let label = if values.is_empty() {
                    source(row)
                } else {
                    values.join(" · ")
                };
                writeln!(out, "### {}\n", link(&label, row, tasks, blocks)).unwrap();
                if let Some(markdown) = &row.markdown {
                    let body = markdown
                        .split_once('\n')
                        .and_then(|(first, body)| {
                            let title = first.strip_prefix("# ")?;
                            (row.line.is_none() && literal(title.trim()) == label).then_some(body)
                        })
                        .unwrap_or(markdown);
                    writeln!(out, "{body}\n").unwrap();
                }
            }
        }
        Show::Log => {
            // Place the event message before supplemental fields so it stays
            // readable in the same column as the surrounding note.
            let mut keys = section.cols.clone();
            keys.sort_by_key(|key| match key.as_str() {
                "ts" | "@time" => 0,
                "level" => 1,
                "msg" | "message" => 2,
                _ => 3,
            });
            for row in rows {
                let values = columns(row, &keys);
                let label = if values.is_empty() {
                    source(row)
                } else {
                    values.join(" · ")
                };
                writeln!(out, "{}\n", link(&label, row, tasks, blocks)).unwrap();
            }
        }
        _ => table(out, &section.cols, rows, tasks, blocks),
    }
    out.push('\n');
}

fn diagnostics(out: &mut String, findings: &[Finding]) {
    for finding in findings {
        writeln!(
            out,
            "> Line {} · {}\n",
            finding.line,
            literal(&finding.message)
        )
        .unwrap();
    }
}

struct DisplayData<'a> {
    projection: &'a Projection,
    tasks: Option<&'a Arc<TasksIndex>>,
    vault: &'a Vault,
}

fn section(
    out: &mut String,
    section: &Section,
    heading: &str,
    data: &DisplayData<'_>,
    blocks: &mut impl BlockSink,
) {
    if !heading.is_empty() {
        writeln!(out, "{}\n", heading.trim_end()).unwrap();
    }
    match section.status {
        Status::Error => out.push_str("> Section error\n\n"),
        Status::Degraded => out.push_str("> Unavailable\n\n"),
        Status::Ok => {}
    }
    diagnostics(out, &section.diagnostics);
    if section.status != Status::Ok {
        return;
    }
    if let Some(time) = section.snapshot_clock() {
        writeln!(out, "> snapshot {time}\n").unwrap();
    }
    if section.rows.is_empty() && section.groups.is_empty() && !section.truncated {
        out.push_str("No results.\n\n");
    }
    let DisplayData {
        projection,
        tasks,
        vault,
    } = *data;
    if section.show == Show::Graph {
        if !section.rows.is_empty() {
            let index = blocks.push_graph(Graph::build(section, projection, vault));
            out.push_str(&blocks.fence(index));
            out.push('\n');
        }
    } else if section.show == Show::Tree {
        if let Some(nodes) = section.nodes.as_deref().filter(|nodes| !nodes.is_empty()) {
            let index = blocks.push_tree(section, nodes, tasks);
            out.push_str(&blocks.fence(index));
            out.push('\n');
        }
    } else if matches!(section.show, Show::Board | Show::Timeline | Show::Cards) {
        if !section.rows.is_empty() || !section.groups.is_empty() {
            let index = blocks.push_display(section, projection, tasks);
            out.push_str(&blocks.fence(index));
            out.push('\n');
        }
    } else if section.groups.is_empty() {
        if !section.rows.is_empty() {
            rows(out, section, &section.rows, projection, tasks, blocks);
        }
    } else {
        let mut offset = 0;
        for group in &section.groups {
            if !group.key.is_empty() {
                let heading = group
                    .key
                    .iter()
                    .map(|key| {
                        if key.is_null() {
                            "(none)".into()
                        } else {
                            value(key)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" / ");
                writeln!(out, "### {heading}\n").unwrap();
            }
            if !group.agg.is_empty() {
                let summary = group
                    .agg
                    .iter()
                    .map(|(name, item)| format!("{} {}", literal(name), value(item)))
                    .collect::<Vec<_>>()
                    .join(" · ");
                writeln!(out, "{summary}\n").unwrap();
            }
            let end = offset + group.count.min(section.rows.len() - offset);
            if end > offset {
                rows(
                    out,
                    section,
                    &section.rows[offset..end],
                    projection,
                    tasks,
                    blocks,
                );
                offset = end;
            }
        }
    }
    if section.truncated {
        out.push_str("> Output budget reached.\n\n");
    } else if section.rows.len() < section.total {
        writeln!(
            out,
            "> Showing {} of {}\n",
            section.rows.len(),
            section.total
        )
        .unwrap();
    }
}

pub fn render_into(
    result: &ViewResult,
    projection: &Projection,
    vault: &Vault,
    tasks: Option<&Arc<TasksIndex>>,
    blocks: &mut impl BlockSink,
) -> String {
    let mut markdown = String::new();
    let data = DisplayData {
        projection,
        tasks,
        vault,
    };
    diagnostics(&mut markdown, &result.findings);
    for part in result.parts() {
        match part {
            ViewPart::Markdown(source) => {
                let rewritten = okilum_core::render::rewrite_source_links(
                    source.trim_end(),
                    vault,
                    &result.view.path,
                );
                writeln!(markdown, "{rewritten}\n").unwrap();
            }
            ViewPart::Section {
                heading,
                section: output,
            } => {
                section(&mut markdown, output, heading, &data, blocks);
            }
        }
    }
    markdown
}

pub fn unavailable(message: &str) -> String {
    format!("> View unavailable\n> {}\n", literal(message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use okilum_core::{
        records::{FieldSchema, Source},
        view::{self, RunContext},
    };
    use std::path::Path;

    const FIXTURE_VIEWS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../okilum-core/tests/fixtures/views"
    );

    #[derive(Default)]
    struct TestBlocks {
        opens: usize,
        items: usize,
    }

    impl BlockSink for TestBlocks {
        fn open_url(&mut self, _row: &Row, _tasks: Option<&Arc<TasksIndex>>) -> String {
            let index = self.opens;
            self.opens += 1;
            format!("okilum-view-open:test/{index}")
        }

        fn push(
            &mut self,
            _section: &Section,
            _rows: &[Row],
            _projection: &Projection,
            _tasks: Option<&Arc<TasksIndex>>,
        ) -> usize {
            let index = self.items;
            self.items += 1;
            index
        }

        fn push_graph(&mut self, _graph: Graph) -> usize {
            let index = self.items;
            self.items += 1;
            index
        }

        fn push_tree(
            &mut self,
            _section: &Section,
            _nodes: &[TreeNode],
            _tasks: Option<&Arc<TasksIndex>>,
        ) -> usize {
            let index = self.items;
            self.items += 1;
            index
        }

        fn push_display(
            &mut self,
            _section: &Section,
            _projection: &Projection,
            _tasks: Option<&Arc<TasksIndex>>,
        ) -> usize {
            let index = self.items;
            self.items += 1;
            index
        }

        fn fence(&self, index: usize) -> String {
            format!("```okilum-view-actions-test\n{index}\n```\n")
        }
    }

    #[test]
    fn limit_notice_and_prose_links_render_with_reader_rules() {
        let schema = Arc::new(FieldSchema::load(Path::new(FIXTURE_VIEWS)).unwrap());
        let a = "---\ntype: practice\narea: Dev\n---\n# Alpha\n";
        let b = "---\ntype: practice\narea: Dev\n---\n# Beta\n";
        let c = "---\ntype: practice\narea: Dev\n---\n# Gamma\n";
        let projection = Projection::build(
            schema,
            [
                Source {
                    path: "knowledge/a.md",
                    bytes: a.as_bytes(),
                    mtime: None,
                },
                Source {
                    path: "knowledge/b.md",
                    bytes: b.as_bytes(),
                    mtime: None,
                },
                Source {
                    path: "knowledge/c.md",
                    bytes: c.as_bytes(),
                    mtime: None,
                },
            ],
        );
        let vault = Vault::from_note_paths([
            "knowledge/a.md".into(),
            "knowledge/b.md".into(),
            "knowledge/c.md".into(),
            "@views/test.md".into(),
        ]);
        let view_src = concat!(
            "---\ntype: view\n---\n",
            "See [[knowledge/a|AlphaLink]], [Beta](../knowledge/b.md), and [Web](https://example.com).\n\n",
            "## Limited\n```view\nfrom: notes\nwhere: layer = knowledge\nsort: title\nlimit: 2\ncols: [title]\nshow: list\n```\n\n",
            "## All\n```view\nfrom: notes\nwhere: layer = knowledge\nsort: title\ncols: [title]\nshow: list\n```\n",
        );
        let doc = view::parse("@views/test.md", view_src).unwrap();
        let ctx = RunContext::new(
            &projection,
            &vault,
            chrono::DateTime::parse_from_rfc3339("2026-11-24T10:00:00+02:00").unwrap(),
        );
        let result = view::run(&doc, &ctx);
        let md = render_into(
            &result,
            &projection,
            &vault,
            None,
            &mut TestBlocks::default(),
        );
        assert!(
            md.contains("[AlphaLink](okilum://open/knowledge/a.md)"),
            "prose wikilink should rewrite: {md}"
        );
        assert!(
            md.contains("[Beta](okilum://open/knowledge/b.md)"),
            "relative markdown link should rewrite: {md}"
        );
        assert!(
            md.contains("[Web](https://example.com)"),
            "external link should stay intact: {md}"
        );
        assert!(
            md.contains("> Showing 2 of 3"),
            "limited section should show count notice: {md}"
        );
        assert!(
            !md.contains("Showing 3 of 3"),
            "unlimited section must not show count notice: {md}"
        );

        let mut truncated_result = result;
        truncated_result.sections[0].truncated = true;
        let truncated_md = render_into(
            &truncated_result,
            &projection,
            &vault,
            None,
            &mut TestBlocks::default(),
        );
        assert!(
            truncated_md.contains("> Output budget reached."),
            "budget truncation keeps its existing notice: {truncated_md}"
        );
        assert!(
            !truncated_md.contains("> Showing 2 of 3"),
            "budget truncation should not also print the limit notice: {truncated_md}"
        );
    }
}
