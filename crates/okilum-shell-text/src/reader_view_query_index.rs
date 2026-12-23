//! Pure view-query projection index loading and incremental updates extracted
//! from `okilum-shell::reader_view_query::index` (epic #3241).
use anyhow::Context as _;
use okilum_core::{
    records::{area_home, areas::Areas, FieldSchema, Projection},
    vault::warm::{incremental::Batch, Snapshot},
    Changes, Vault,
};
use std::sync::Arc;

pub type Index = Arc<Published>;

#[derive(Clone)]
pub struct Published {
    pub projection: Result<Arc<Projection>, String>,
    home_fallback: Option<Arc<Projection>>,
    /// The sidebar's areas; none without a lifecycle layout.
    pub areas: Option<Arc<Areas>>,
}

impl Published {
    pub fn home_projection(&self) -> Result<&Projection, &str> {
        self.projection
            .as_deref()
            .or_else(|error| self.home_fallback.as_deref().ok_or(error.as_str()))
    }
}

fn areas(vault: &Vault, snapshot: &Snapshot) -> Option<Arc<Areas>> {
    Some(Arc::new(Areas::build(vault.folders().layout()?, snapshot)))
}

/// The same accepted Markdown source bank used by the Reader and Now.
pub fn load(vault: &Vault, snapshot: &Snapshot) -> Index {
    let projection = FieldSchema::load_with_folders(&vault.root, vault.folders())
        .context("Could not load the view field contract in @Schema")
        .map(|schema| Arc::new(Projection::from_snapshot(Arc::new(schema), snapshot)))
        .map_err(|error| format!("{error:#}"));
    let home_fallback = projection
        .is_err()
        .then(|| area_home::inferred_records(vault, snapshot))
        .flatten();
    Arc::new(Published {
        projection,
        home_fallback,
        areas: areas(vault, snapshot),
    })
}

pub fn update(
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
    if batch.changed.is_empty() && batch.removed.is_empty() {
        return index;
    }
    let published = Arc::make_mut(&mut index);
    if let Ok(projection) = &mut published.projection {
        Arc::make_mut(projection).apply_snapshot(snapshot, batch);
    } else if let Some(projection) = &mut published.home_fallback {
        Arc::make_mut(projection).apply_snapshot(snapshot, batch);
    }
    published.areas = areas(vault, snapshot);
    index
}
