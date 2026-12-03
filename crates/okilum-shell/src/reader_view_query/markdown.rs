use super::{actions, graph};
use okilum_core::{
    records::Projection,
    tasks::Index as TasksIndex,
    view::{Finding, Row, Section, Show, Status, ViewPart, ViewResult},
    Vault,
};
use serde_json::Value;
use std::{fmt::Write, sync::Arc};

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
    blocks: &mut actions::Blocks,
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
    blocks: &mut actions::Blocks,
) -> String {
    format!("[{label}]({})", blocks.open_url(row, tasks))
}

fn rows(
    out: &mut String,
    section: &Section,
    rows: &[Row],
    projection: &Projection,
    tasks: Option<&Arc<TasksIndex>>,
    blocks: &mut actions::Blocks,
) {
    if actions::has_actions(rows) {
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
    blocks: &mut actions::Blocks,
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
    if section.show == Show::Tree {
        out.push_str("> Tree shown as table\n\n");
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
            let index = blocks.push_graph(graph::Graph::build(section, projection, vault));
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
    }
}

pub(super) fn render(
    result: &ViewResult,
    projection: &Projection,
    vault: &Vault,
    tasks: Option<&Arc<TasksIndex>>,
) -> (String, actions::Blocks) {
    let mut markdown = String::new();
    let mut blocks = actions::Blocks::new();
    let data = DisplayData {
        projection,
        tasks,
        vault,
    };
    diagnostics(&mut markdown, &result.findings);
    for part in result.parts() {
        match part {
            ViewPart::Markdown(source) => writeln!(markdown, "{}\n", source.trim_end()).unwrap(),
            ViewPart::Section {
                heading,
                section: output,
            } => {
                section(&mut markdown, output, heading, &data, &mut blocks);
            }
        }
    }
    (markdown, blocks)
}

pub(super) fn unavailable(message: &str) -> String {
    format!("> View unavailable\n> {}\n", literal(message))
}
