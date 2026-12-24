//! Rebuildable typed records over canonical Markdown source publications.
pub mod area_home;
pub mod areas;
mod layout;
mod note;
pub mod origin;
mod schema;
pub(crate) mod value;

pub use schema::{Field, FieldSchema, FieldType};
pub use value::{Link, Value};

use crate::vault::warm::{incremental::Batch, Snapshot};
use crate::Vault;
use chrono::{DateTime, FixedOffset};
use rayon::prelude::*;
use std::{borrow::Cow, collections::BTreeMap, sync::Arc};
use time::Date;

pub type Fields = BTreeMap<String, Value>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub code: &'static str,
    pub field: String,
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRecord {
    pub line: usize,
    pub fields: Fields,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SectionRecord {
    pub line: usize,
    pub anchor: String,
    pub fields: Fields,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteRecord {
    pub path: String,
    pub fields: Fields,
    pub tasks: Vec<TaskRecord>,
    pub sections: Vec<SectionRecord>,
    pub findings: Vec<Finding>,
}

impl NoteRecord {
    /// Time- and graph-dependent built-ins use the current publication.
    pub fn value(&self, key: &str, vault: &Vault, today: Date) -> Option<Cow<'_, Value>> {
        match key {
            "backlinks" => Some(Cow::Owned(Value::Number(
                vault.resolved_backlink_count(&self.path).into(),
            ))),
            "stale" => Some(Cow::Owned(Value::Bool(
                self.fields.get("stale_after")?.as_date()? < today,
            ))),
            _ => self.fields.get(key).map(Cow::Borrowed),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
    pub mtime: Option<DateTime<FixedOffset>>,
}

#[derive(Clone, Debug)]
pub struct Projection {
    schema: Arc<FieldSchema>,
    notes: BTreeMap<String, Arc<NoteRecord>>,
    /// The typed `related_to` links of notes that only `scope.exclude` keeps
    /// out of `notes`; those without such links are absent.
    hidden_related: BTreeMap<String, Vec<Link>>,
}

impl Projection {
    pub fn build<'a>(
        schema: Arc<FieldSchema>,
        sources: impl IntoIterator<Item = Source<'a>>,
    ) -> Self {
        let mut projection = Self {
            schema,
            notes: BTreeMap::new(),
            hidden_related: BTreeMap::new(),
        };
        projection.apply(sources, []);
        projection
    }

    pub fn from_snapshot(schema: Arc<FieldSchema>, snapshot: &Snapshot) -> Self {
        let paths: Vec<_> = snapshot
            .source_paths()
            .filter(|path| schema.includes(path))
            .collect();
        let rows = project_sources(&paths, |path| snapshot_record(&schema, snapshot, path));
        let mut projection = Self {
            schema,
            notes: rows.into_iter().flatten().collect(),
            hidden_related: BTreeMap::new(),
        };
        projection.update_hidden_from(snapshot, snapshot.source_paths());
        projection
    }

    pub fn schema(&self) -> &FieldSchema {
        &self.schema
    }

    pub fn schema_arc(&self) -> Arc<FieldSchema> {
        Arc::clone(&self.schema)
    }

    pub fn notes(&self) -> impl Iterator<Item = &NoteRecord> {
        self.notes.values().map(Arc::as_ref)
    }

    pub fn note(&self, path: &str) -> Option<&NoteRecord> {
        self.notes.get(path).map(Arc::as_ref)
    }

    /// The `related_to` links of a note that only `scope.exclude` hides, typed
    /// as its record would have them.
    pub(crate) fn hidden_related(&self, path: &str) -> &[Link] {
        self.hidden_related.get(path).map_or(&[], Vec::as_slice)
    }

    fn update_hidden(&mut self, rows: Vec<(String, Vec<Link>)>) {
        for (path, links) in rows {
            if links.is_empty() {
                self.hidden_related.remove(&path);
            } else {
                self.hidden_related.insert(path, links);
            }
        }
    }

    fn update_hidden_from<'a>(
        &mut self,
        snapshot: &Snapshot,
        paths: impl IntoIterator<Item = &'a str>,
    ) {
        let paths: Vec<_> = paths
            .into_iter()
            .filter(|path| self.schema.hidden_by_scope_exclude(path))
            .collect();
        let rows = project_sources(&paths, |&path| {
            let links = snapshot
                .source_slice(path)
                .filter(|_| snapshot.is_note_source(path))
                .map(|bytes| note::related_links(&self.schema, path, bytes));
            (path.to_owned(), links.unwrap_or_default())
        });
        self.update_hidden(rows);
    }

    /// Consume the upserts and removals from a completed vault publication.
    /// Renames are a removal and an upsert. Upserts take precedence on overlap.
    pub fn apply<'a>(
        &mut self,
        changed: impl IntoIterator<Item = Source<'a>>,
        removed: impl IntoIterator<Item = &'a str>,
    ) {
        for path in removed {
            self.notes.remove(path);
            self.hidden_related.remove(path);
        }
        let (changed, mut hidden): (Vec<_>, Vec<_>) = changed
            .into_iter()
            .partition(|source| self.schema.includes(source.path));
        hidden.retain(|source| self.schema.hidden_by_scope_exclude(source.path));
        let rows = project_sources(&changed, |source| record(&self.schema, *source));
        self.notes.extend(rows);
        let rows = project_sources(&hidden, |source| {
            let links = note::related_links(&self.schema, source.path, source.bytes);
            (source.path.to_owned(), links)
        });
        self.update_hidden(rows);
    }

    /// Update from the exact source bank accepted by the incremental worker.
    /// Reload the schema and rebuild when a contract document changes.
    pub fn apply_snapshot(&mut self, snapshot: &Snapshot, batch: &Batch) {
        let paths: Vec<_> = batch
            .changed
            .iter()
            .filter(|path| self.schema.includes(path))
            .collect();
        let rows = project_sources(&paths, |path| snapshot_record(&self.schema, snapshot, path));
        for path in &batch.removed {
            self.notes.remove(path);
            self.hidden_related.remove(path);
        }
        self.update_hidden_from(snapshot, batch.changed.iter().map(String::as_str));
        for (path, row) in paths.into_iter().zip(rows) {
            if let Some((path, row)) = row {
                self.notes.insert(path, row);
            } else {
                self.notes.remove(path);
            }
        }
    }

    /// Test field presence over the rows already narrowed to a view's scope.
    pub fn missing<'a>(rows: impl IntoIterator<Item = &'a NoteRecord>, key: &str) -> Vec<&'a str> {
        rows.into_iter()
            .filter(|row| match key {
                "backlinks" => false,
                "stale" => !row.fields.contains_key("stale_after"),
                _ => !row.fields.contains_key(key),
            })
            .map(|row| row.path.as_str())
            .collect()
    }

    pub fn legacy_paths(&self) -> impl Iterator<Item = &str> {
        self.notes()
            .filter(|note| note.findings.iter().any(|f| f.code == "fields/legacy-path"))
            .map(|note| note.path.as_str())
    }
}

fn project_sources<T: Sync, R: Send>(
    sources: &[T],
    project: impl Fn(&T) -> R + Sync + Send,
) -> Vec<R> {
    // Small edits usually finish faster than a worker handoff. Larger batches
    // preserve the input order while scheduling expensive files independently.
    if sources.len() < 16 {
        sources.iter().map(project).collect()
    } else {
        sources.par_iter().map(project).collect()
    }
}

fn record(schema: &FieldSchema, source: Source<'_>) -> (String, Arc<NoteRecord>) {
    (
        source.path.to_owned(),
        Arc::new(note::project(schema, source)),
    )
}

fn snapshot_record(
    schema: &FieldSchema,
    snapshot: &Snapshot,
    path: &str,
) -> Option<(String, Arc<NoteRecord>)> {
    if !snapshot.is_note_source(path) {
        return None;
    }
    let bytes = snapshot.source_bytes(path)?;
    let mtime = snapshot
        .source_revision(path)
        .and_then(|stamp| stamp.modified_nanoseconds().try_into().ok())
        .map(DateTime::from_timestamp_nanos)
        .map(|t| t.fixed_offset());
    Some(record(
        schema,
        Source {
            path,
            bytes: &bytes,
            mtime,
        },
    ))
}

pub(crate) fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
