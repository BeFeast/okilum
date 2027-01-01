//! Background state and cache checkpoints for a vault shared by Reader windows.
use okilum_core::{
    tasks,
    vault::warm::incremental::{Batch, State as Baseline},
    Searcher, Vault,
};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path, sync::Arc};

pub fn merge_changes(into: &mut okilum_core::Changes, changes: okilum_core::Changes) {
    into.metadata.extend(changes.metadata);
    into.changed.extend(changes.changed);
    into.removed.extend(changes.removed);
    into.directories.extend(changes.directories);
    into.rescan |= changes.rescan;
    into.language_policy |= changes.language_policy;
}

pub struct Source {
    pub raw: Arc<str>,
    digest: [u8; 32],
    verified: bool,
    pub version: u64,
}
impl Source {
    pub fn verified_digest(&self) -> Option<&[u8; 32]> {
        self.verified.then_some(&self.digest)
    }

    pub fn new(raw: String, verified: bool, version: u64) -> Arc<Self> {
        Arc::new(Self {
            digest: Sha256::digest(raw.as_bytes()).into(),
            raw: raw.into(),
            verified,
            version,
        })
    }
}
pub type Sources = HashMap<String, Arc<Source>>;

pub fn snapshot_sources(state: &Baseline) -> Arc<Sources> {
    let unavailable: std::collections::HashSet<_> = state
        .vault
        .unreadable
        .iter()
        .map(|entry| entry.path.clone())
        .chain(state.vault.cloud_placeholders.iter().cloned())
        .collect();
    Arc::new(
        state
            .snapshot
            .markdown_source_paths()
            .filter_map(|path| {
                state.snapshot.source(path).map(|raw| {
                    (
                        path.to_owned(),
                        Source::new(
                            raw,
                            !state.vault.note_encoding(path).read_only()
                                && !unavailable.contains(&state.vault.root.join(path)),
                            0,
                        ),
                    )
                })
            })
            .collect(),
    )
}

/// The note data published together after a shared worker batch.
#[derive(Clone)]
pub struct PublishedNotes {
    pub vault: Arc<Vault>,
    pub searcher: Arc<Searcher>,
    pub tasks: Arc<tasks::Index>,
    pub titles: Arc<HashMap<String, String>>,
    pub sources: Arc<Sources>,
}

impl PublishedNotes {
    /// Update the task and search indexes from the applied baseline.
    pub fn update_indexes(
        &mut self,
        state: &Baseline,
        batch: &Batch,
        index: Option<&Path>,
    ) -> anyhow::Result<()> {
        let mut tasks = (*self.tasks).clone();
        for path in &batch.removed {
            tasks.remove(path);
            Arc::make_mut(&mut self.titles).remove(path);
        }
        for path in &batch.changed {
            if let Some(raw) = state.snapshot.source(path) {
                tasks.replace(path, &raw);
            } else {
                tasks.remove(path);
            }
        }
        let mut documents = Vec::new();
        let mut removed: Vec<_> = batch.removed.iter().cloned().collect();
        for path in &batch.affected {
            if let Some(raw) = state.snapshot.source(path) {
                let title = state.vault.note_title(path);
                Arc::make_mut(&mut self.titles).insert(
                    path.clone(),
                    okilum_core::note_title::from_bytes(raw.as_bytes())
                        .unwrap_or_else(|| title.clone()),
                );
                documents.push(okilum_core::search::SearchDocument {
                    path: path.clone(),
                    title,
                    text: raw,
                });
            } else {
                removed.push(path.clone());
            }
        }
        if !batch.affected.is_empty() {
            if !self.searcher.is_session() {
                // Under the cache, not the system temp folder (#933).
                let forked = match index {
                    Some(index) => self.searcher.fork_session_in(&index.join("sessions")),
                    None => self.searcher.fork_session(),
                };
                self.searcher =
                    Arc::new(forked.map_err(|error| error.context("Fork the search session"))?);
            }
            self.searcher
                .update_snapshot_batch(&state.vault, &documents, &removed)?;
        }
        self.tasks = Arc::new(tasks);
        Ok(())
    }

    /// Publish the applied graph and sources with the next shared version.
    pub fn publish_sources(&mut self, state: &Baseline, batch: &Batch, version: u64) {
        if !self.vault.publish_semantics(&state.vault) {
            self.vault = Arc::new(state.vault.clone());
        }
        let sources = Arc::make_mut(&mut self.sources);
        for path in &batch.removed {
            sources.remove(path);
        }
        for path in &batch.affected {
            if let Some(raw) = state.snapshot.source(path) {
                let verified = !state.vault.note_encoding(path).read_only()
                    && !state
                        .vault
                        .unreadable
                        .iter()
                        .any(|entry| entry.path == state.vault.root.join(path))
                    && !state
                        .vault
                        .cloud_placeholders
                        .iter()
                        .any(|entry| *entry == state.vault.root.join(path));
                sources.insert(path.clone(), Source::new(raw, verified, version));
            }
        }
    }
}

/// Save the shared baseline and any changed search generation in a validated
/// external cache directory.
pub fn persist_checkpoint(
    state: &mut Baseline,
    searcher: &Searcher,
    index: &Path,
    search_changed: bool,
) -> anyhow::Result<()> {
    if search_changed {
        let generation = format!("{:x}", Sha256::digest(uuid::Uuid::new_v4().as_bytes()));
        let repairs = index
            .join("generations")
            .join(format!("{generation}.repairs"));
        std::fs::create_dir_all(&repairs)?;
        let owned = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(&repairs)?;
        searcher.copy_committed_to(owned.path())?;
        std::fs::write(owned.path().join("complete"), b"1")?;
        let _ = owned.keep();
        state.set_search_generation(Some(generation));
    }
    state.persist_delta(index)
}
