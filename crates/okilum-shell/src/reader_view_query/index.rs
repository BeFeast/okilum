use crate::sidebar_view_tree;
use anyhow::Context as _;
use okilum_core::{
    records::{area_home, note_header, FieldSchema, Projection},
    vault::warm::{incremental::Batch, Snapshot},
    Changes, Vault,
};
use std::{collections::BTreeMap, sync::Arc};

pub(crate) type Index = Arc<Published>;

#[derive(Clone)]
pub(crate) struct Published {
    pub projection: Result<Arc<Projection>, String>,
    pub areas: sidebar_view_tree::Published,
    pub headers: Option<Arc<BTreeMap<String, note_header::Header>>>,
    home_fallback: Option<Arc<Projection>>,
}

impl Published {
    pub(super) fn home_projection(&self) -> Result<&Projection, &str> {
        self.projection
            .as_deref()
            .or_else(|error| self.home_fallback.as_deref().ok_or(error.as_str()))
    }
}

/// The same accepted Markdown source bank used by the Reader and Now.
pub(crate) fn load(vault: &Vault, snapshot: &Snapshot) -> Index {
    let projection = FieldSchema::load_with_folders(&vault.root, vault.folders())
        .context("Could not load the view field contract in @Schema")
        .map(|schema| Arc::new(Projection::from_snapshot(Arc::new(schema), snapshot)))
        .map_err(|error| format!("{error:#}"));
    let areas = sidebar_view_tree::build(projection.as_deref(), vault, snapshot);
    let home_fallback = projection
        .is_err()
        .then(|| area_home::inferred_records(vault, snapshot))
        .flatten();
    Arc::new(Published {
        projection,
        areas,
        headers: headers(vault, snapshot),
        home_fallback,
    })
}

pub(crate) fn update(
    previous: Option<Index>,
    vault: &Vault,
    snapshot: &Snapshot,
    batch: &Batch,
    changes: &Changes,
) -> Index {
    let Some(mut index) = previous
        .filter(|_| !changes.directories.contains("@Schema") && !changes.directories.contains(""))
    else {
        return load(vault, snapshot);
    };
    let sources_changed = !batch.changed.is_empty() || !batch.removed.is_empty();
    if !sources_changed && !batch.topology_changed {
        return index;
    }
    let published = Arc::make_mut(&mut index);
    if sources_changed {
        if let Ok(projection) = &mut published.projection {
            Arc::make_mut(projection).apply_snapshot(snapshot, batch);
        } else if let Some(projection) = &mut published.home_fallback {
            Arc::make_mut(projection).apply_snapshot(snapshot, batch);
        }
    }
    published.areas = sidebar_view_tree::build(published.projection.as_deref(), vault, snapshot);
    published.headers = headers(vault, snapshot);
    index
}

fn headers(
    vault: &Vault,
    snapshot: &Snapshot,
) -> Option<Arc<BTreeMap<String, note_header::Header>>> {
    Some(Arc::new(note_header::build(
        vault.folders().layout()?,
        snapshot,
    )))
}
