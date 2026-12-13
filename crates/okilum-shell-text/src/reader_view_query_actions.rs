//! Pure declarative-view row, timeline date, and thread helpers below the
//! okilum app crate (epic #3241).
use crate::reader_view_query_set::has_set_action;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};
use okilum_core::{
    records::{Projection, Value as RecordValue},
    tasks::{Index as TasksIndex, Task as IndexedTask},
    view::Row,
};
use serde_json::Value as Json;
use std::sync::Arc;

pub struct TimelineDate {
    pub instant: NaiveDateTime,
    pub label: String,
}

impl TimelineDate {
    pub fn from_value(value: &Json) -> Option<Self> {
        let value = value.as_str()?;
        if let Ok(stamp) = DateTime::parse_from_rfc3339(value) {
            return Some(Self {
                instant: stamp.naive_utc(),
                label: stamp.format("%F\n%T %:z").to_string(),
            });
        }
        let day = NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?;
        Some(Self {
            instant: day.and_time(NaiveTime::MIN),
            label: day.to_string(),
        })
    }
}

pub fn has_actions(rows: &[Row]) -> bool {
    rows.iter().any(|row| {
        row.actions
            .iter()
            .any(|a| a == "check" || a == "open:thread" || has_set_action(a))
    })
}

pub fn plain_value(value: &Json) -> String {
    match value {
        Json::Null => String::new(),
        Json::String(text) => text.replace(['\r', '\n', '\t'], " "),
        Json::Array(items) => items
            .iter()
            .map(plain_value)
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Json::Object(object) if object.get("link").and_then(Json::as_str).is_some() => {
            let mut label = object["link"]
                .as_str()
                .unwrap_or_default()
                .replace(['\r', '\n', '\t'], " ");
            if let Some(paths) = object.get("ambiguous").and_then(Json::as_array) {
                let candidates = paths.iter().map(plain_value).collect::<Vec<_>>().join(", ");
                label.push_str(&format!(" (ambiguous: {candidates})"));
            }
            label
        }
        other => other.to_string(),
    }
}

pub fn row_source(path: &str, line: Option<usize>) -> String {
    match line {
        Some(line) => format!("{path}:{line}"),
        None => path.to_owned(),
    }
}

pub fn find_indexed_task(
    tasks: Option<&Arc<TasksIndex>>,
    path: &str,
    line: Option<usize>,
    expected_rev: Option<&str>,
) -> Option<IndexedTask> {
    let index = tasks?;
    let line = line?;
    if let Some(rev) = expected_rev {
        if index.note_revision(path) != Some(rev) {
            return None;
        }
    }
    index
        .note_tasks(path)
        .into_iter()
        .find(|task| task.line == line)
}

pub fn row_checked(projection: &Projection, row: &Row, task: Option<&IndexedTask>) -> bool {
    if let Some(checked) = row.line.and_then(|line| {
        projection
            .note(&row.path)?
            .tasks
            .iter()
            .find(|t| t.line == line)
            .and_then(|t| match t.fields.get("checked") {
                Some(RecordValue::Bool(checked)) => Some(*checked),
                _ => None,
            })
    }) {
        return checked;
    }
    task.is_some_and(|task| task.checked)
}

pub fn row_thread(projection: &Projection, row: &Row) -> Option<String> {
    if !row.actions.iter().any(|action| action == "open:thread") {
        return None;
    }
    let note = projection.note(&row.path)?;
    let value = row
        .line
        .and_then(|line| {
            note.tasks
                .iter()
                .find(|task| task.line == line)
                .and_then(|task| task.fields.get("thread"))
        })
        .or_else(|| note.fields.get("thread"));
    match value {
        Some(RecordValue::String(url)) if !url.is_empty() => Some(url.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const FIXTURE_VIEWS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../okilum-core/tests/fixtures/views"
    );

    #[test]
    fn row_thread_prefers_task_thread_and_falls_back_to_note_thread() {
        use okilum_core::{
            records::{FieldSchema, Source},
            view::{self, RunContext},
            Vault,
        };
        let schema = Arc::new(FieldSchema::load(Path::new(FIXTURE_VIEWS)).unwrap());
        let note = concat!(
            "---\n",
            "type: questions\n",
            "area: Dev\n",
            "updated: 2026-11-24\n",
            "thread: t3code://threads/env-note/thread-parent\n",
            "---\n",
            "# Questions\n",
            "- [ ] Own thread [owner:: oleg] [thread:: t3code://threads/env-row/thread-child]\n",
            "- [ ] Inherited thread [owner:: oleg]\n",
        );
        let plain_note = concat!(
            "---\n",
            "type: questions\n",
            "area: Dev\n",
            "updated: 2026-11-24\n",
            "---\n",
            "# Plain\n",
            "- [ ] No thread [owner:: oleg]\n",
        );
        let projection = Projection::build(
            schema,
            [
                Source {
                    path: "state/dev/okilum/a.md",
                    bytes: note.as_bytes(),
                    mtime: None,
                },
                Source {
                    path: "state/dev/okilum/b.md",
                    bytes: plain_note.as_bytes(),
                    mtime: None,
                },
            ],
        );
        let vault = Vault::from_note_paths([
            "state/dev/okilum/a.md".into(),
            "state/dev/okilum/b.md".into(),
        ]);
        let view_doc = view::parse(
            "@views/t.md",
            "---\ntype: view\n---\n```view\nfrom: tasks\nsort: [path, line]\nshow: list\nactions: [check, {open: thread}]\n```\n",
        )
        .unwrap();
        let ctx = RunContext::new(
            &projection,
            &vault,
            chrono::DateTime::parse_from_rfc3339("2026-11-24T10:00:00+02:00").unwrap(),
        );
        let result = view::run(&view_doc, &ctx);
        let rows = &result.sections[0].rows;
        assert_eq!(rows.len(), 3);
        assert_eq!(
            row_thread(&projection, &rows[0]).as_deref(),
            Some("t3code://threads/env-row/thread-child")
        );
        assert_eq!(
            row_thread(&projection, &rows[1]).as_deref(),
            Some("t3code://threads/env-note/thread-parent")
        );
        assert_eq!(row_thread(&projection, &rows[2]), None);
    }
}
