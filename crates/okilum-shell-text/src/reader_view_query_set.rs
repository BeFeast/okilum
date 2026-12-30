//! Pure declarative-view `set` action planning (`status`, `owner`, `due`) below
//! the okilum app crate (epic #3241).
use okilum_core::{
    records::{FieldSchema, FieldType, Projection, Value as RecordValue},
    view::Row,
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetField {
    Status,
    Owner,
    Due,
}

impl SetField {
    pub fn from_action(action: &str) -> Option<Self> {
        match action {
            "set:status" => Some(Self::Status),
            "set:owner" => Some(Self::Owner),
            "set:due" => Some(Self::Due),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Owner => "owner",
            Self::Due => "due",
        }
    }
}

#[derive(Clone)]
pub struct SetAction {
    pub field: SetField,
    pub current: Option<String>,
    pub options: Vec<String>,
    pub schema: Arc<FieldSchema>,
}

pub fn has_set_action(action: &str) -> bool {
    SetField::from_action(action).is_some()
}

pub fn build_actions(row: &Row, projection: &Projection) -> Vec<SetAction> {
    // Binding rule: `set` only operates on NOTE rows (never tasks, sections, or JSONL).
    if row.line.is_some() {
        return Vec::new();
    }
    let Some(note) = projection.note(&row.path) else {
        return Vec::new();
    };
    let schema = projection.schema_arc();
    let mut actions = Vec::new();
    for raw_action in &row.actions {
        let Some(field) = SetField::from_action(raw_action) else {
            continue;
        };
        if actions
            .iter()
            .any(|existing: &SetAction| existing.field == field)
        {
            continue;
        }
        let Some(def) = schema.fields.get(field.name()) else {
            continue;
        };
        if !def.writable_by_actions
            || matches!(def.field_type, FieldType::List(_))
            || def.field_type.is_opaque()
        {
            continue;
        }
        let current = match note.fields.get(field.name()) {
            Some(RecordValue::String(text)) if !text.is_empty() => Some(text.clone()),
            Some(RecordValue::Date(day)) | Some(RecordValue::LegacyDate { day, .. }) => {
                Some(format!(
                    "{:04}-{:02}-{:02}",
                    day.year(),
                    u8::from(day.month()),
                    day.day()
                ))
            }
            _ => None,
        };
        let options = if field == SetField::Status {
            let layer = match note.fields.get("layer") {
                Some(RecordValue::String(layer)) => layer.as_str(),
                _ => "legacy",
            };
            def.values_by_layer
                .get(layer)
                .or_else(|| def.values_by_layer.get("state"))
                .cloned()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| def.values.clone())
        } else {
            Vec::new()
        };
        actions.push(SetAction {
            field,
            current,
            options,
            schema: Arc::clone(&schema),
        });
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    const FIXTURE_VIEWS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../okilum-core/tests/fixtures/views"
    );

    #[test]
    fn build_actions_ignores_non_note_rows_and_disallowed_fields() {
        use okilum_core::records::Source;
        let schema = Arc::new(FieldSchema::load(Path::new(FIXTURE_VIEWS)).unwrap());
        let note = "---\ntype: project\nkind: project\narea: Dev\nstatus: active\n---\n# Okilum\n- [ ] Task\n";
        let projection = Projection::build(
            schema,
            [Source {
                path: "state/dev/okilum/index.md",
                bytes: note.as_bytes(),
                mtime: None,
            }],
        );
        let task_row = Row {
            path: "state/dev/okilum/index.md".into(),
            line: Some(8),
            anchor: None,
            rev: okilum_core::frontmatter_edit::revision(note),
            group: Vec::new(),
            fields: BTreeMap::new(),
            actions: vec!["open".into(), "set:status".into()],
            markdown: None,
        };
        assert!(
            build_actions(&task_row, &projection).is_empty(),
            "task/section/JSONL rows (line.is_some()) must never get set controls"
        );

        let note_row = Row {
            path: "state/dev/okilum/index.md".into(),
            line: None,
            anchor: None,
            rev: okilum_core::frontmatter_edit::revision(note),
            group: Vec::new(),
            fields: BTreeMap::new(),
            actions: vec![
                "open".into(),
                "set:status".into(),
                "set:area".into(),
                "set:title".into(),
            ],
            markdown: None,
        };
        let built = build_actions(&note_row, &projection);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].field, SetField::Status);
        assert_eq!(built[0].current.as_deref(), Some("active"));
        assert_eq!(built[0].options, vec!["active", "parked", "done"]);
    }

    #[test]
    fn build_actions_skips_opaque_fields_even_when_marked_writable() {
        use okilum_core::records::Source;

        let original_owner = concat!(
            "  owner:\n",
            "    type: string\n",
            "    format: slug\n",
            "    origin: stored\n",
            "    rule: identifies the person or assistant expected to act\n",
            "    writeback: none\n",
            "    writers: [people, agents]\n",
            "    required: {}\n",
            "    index: {indexed: true, facet: true, sort: true}\n",
            "    writable_by_actions: true",
        );
        let note = "---\ntype: project\nkind: project\narea: Dev\nstatus: active\n---\n# Okilum\n";

        for owner_def in [
            "  owner:\n    type: custom_blob\n    index: {indexed: false}\n    writable_by_actions: true",
            "  owner:\n    type: object\n    writable_by_actions: true",
        ] {
            let schema = Arc::new(
                FieldSchema::from_documents(|name| {
                    let mut text = std::fs::read_to_string(
                        Path::new(FIXTURE_VIEWS).join("@Schema").join(name),
                    )?;
                    if name == "fields.yaml" {
                        assert!(text.contains(original_owner));
                        text = text.replace(original_owner, owner_def);
                    }
                    Ok(text)
                })
                .unwrap(),
            );
            let projection = Projection::build(
                schema,
                [Source {
                    path: "state/dev/okilum/index.md",
                    bytes: note.as_bytes(),
                    mtime: None,
                }],
            );
            let row = Row {
                path: "state/dev/okilum/index.md".into(),
                line: None,
                anchor: None,
                rev: okilum_core::frontmatter_edit::revision(note),
                group: Vec::new(),
                fields: BTreeMap::new(),
                actions: vec!["open".into(), "set:owner".into(), "set:status".into()],
                markdown: None,
            };
            let built = build_actions(&row, &projection);
            assert_eq!(built.len(), 1);
            assert_eq!(built[0].field, SetField::Status);
        }
    }
}
