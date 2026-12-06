//! In-process ranked search for layout vaults. The palette never waits for
//! a sync: it reads the last committed index while the next sync runs.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
    time::Duration,
};

use brain_search::{SearchIndex, SearchOptions};
use gpui::{Context, Task};
use okilum_core::{quick_open::FileFilter, search_snippet::PlainSnippet, SearchHit, Vault};

use crate::quick_open::QUERY_LIMIT;

const INDEX_DIRECTORY: &str = "brain-search";
const DEBOUNCE: Duration = Duration::from_millis(300);

static INDEXES: LazyLock<Mutex<HashMap<PathBuf, Weak<VaultIndex>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Default)]
pub struct LayoutSearch {
    index: Option<Arc<VaultIndex>>,
    sync_task: Option<Task<()>>,
}

impl LayoutSearch {
    pub fn enabled(single_file: bool, vault: &Vault) -> bool {
        !single_file && vault.folders().layout().is_some()
    }

    pub fn index(&self, root: &Path) -> Option<Arc<VaultIndex>> {
        self.index
            .as_ref()
            .filter(|index| index.root == root)
            .cloned()
    }

    pub fn schedule<T: 'static>(
        &mut self,
        root: &Path,
        cache: &Path,
        validate: fn(&Path, &Path) -> anyhow::Result<()>,
        refresh: fn(&mut T, &mut Context<T>),
        cx: &mut Context<T>,
    ) {
        let directory = cache.join(INDEX_DIRECTORY);
        if self
            .index
            .as_ref()
            .is_some_and(|index| index.root != root || index.directory != directory)
        {
            *self = Self::default();
        }
        self.index = VaultIndex::shared(root, directory);
        let Some(index) = self.index.clone() else {
            return;
        };
        self.sync_task = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            executor.timer(DEBOUNCE).await;
            executor
                .spawn(async move {
                    let _guard = index.sync_lock.lock().await;
                    if let Err(error) = index.sync(validate) {
                        index.failure.lock().unwrap().replace(error.to_string());
                    } else {
                        index.failure.lock().unwrap().take();
                    }
                })
                .await;
            let _ = this.update(cx, refresh);
        }));
    }
}

pub struct VaultIndex {
    root: PathBuf,
    directory: PathBuf,
    sync_lock: async_lock::Mutex<()>,
    ready: OnceLock<SearchIndex>,
    failure: Mutex<Option<String>>,
}

impl VaultIndex {
    fn shared(root: &Path, directory: PathBuf) -> Option<Arc<Self>> {
        let mut indexes = INDEXES.lock().unwrap();
        indexes.retain(|_, index| index.strong_count() > 0);
        if let Some(index) = indexes.get(&directory).and_then(Weak::upgrade) {
            return (index.root == root).then_some(index);
        }
        let index = Arc::new(Self {
            root: root.to_owned(),
            directory: directory.clone(),
            sync_lock: async_lock::Mutex::new(()),
            ready: OnceLock::new(),
            failure: Mutex::new(None),
        });
        indexes.insert(directory, Arc::downgrade(&index));
        Some(index)
    }

    fn sync(&self, validate: fn(&Path, &Path) -> anyhow::Result<()>) -> anyhow::Result<()> {
        validate(&self.directory, &self.root)?;
        if let Some(index) = self.ready.get() {
            index.sync(&self.root)?;
        } else {
            let index = SearchIndex::open(&self.directory)?;
            index.sync(&self.root)?;
            // The sync lock serializes initial opens for all windows on this cache.
            let _ = self.ready.set(index);
        }
        Ok(())
    }
}

/// Exact path/fragment navigation and short queries keep file-name priority.
/// Ranked hits otherwise come first, with file-name hits also available for
/// attachments and files outside the engine's Markdown inventory.
pub fn palette_results(
    index: Option<&VaultIndex>,
    vault: &Vault,
    filter: FileFilter,
    query: &str,
    mut names: Vec<SearchHit>,
) -> anyhow::Result<(Vec<SearchHit>, String)> {
    let Some(index) = index else {
        return Ok((names, "Indexing…".into()));
    };
    let Some(search) = index.ready.get() else {
        let message = if index.failure.lock().unwrap().is_some() {
            "Search index unavailable"
        } else {
            "Indexing…"
        };
        return Ok((names, message.into()));
    };
    if crate::quick_open::exact_note_fragment(query).is_some() {
        return Ok((names, String::new()));
    }

    // The engine scans the vault independently. Intersect with the visible
    // inventory so an obsolete, ignored, or differently scoped hit cannot open.
    let eligible: HashSet<_> = vault
        .notes
        .iter()
        .map(|note| note.path.as_str())
        .filter(|path| filter.admits(path))
        .collect();
    if eligible.is_empty() {
        return Ok((names, "No confident match".into()));
    }
    // The pinned API has no path filter. Grow the candidate window only if
    // filtering removed enough hits to underfill this page.
    let mut limit = QUERY_LIMIT;
    let (mut rows, abstained) = loop {
        let response = search.search(
            query,
            &SearchOptions {
                limit,
                ..Default::default()
            },
        )?;
        let exhausted = response.hits.len() < limit || limit as u64 >= response.total_docs;
        let rows: Vec<_> = response
            .hits
            .into_iter()
            .filter(|hit| eligible.contains(hit.path.as_str()))
            .take(QUERY_LIMIT)
            .map(|hit| SearchHit {
                path: hit.path,
                title: hit.title,
                score: hit.score,
                snippet_html: String::new(),
                display_snippet: Some(PlainSnippet {
                    text: hit.excerpt,
                    ..Default::default()
                }),
            })
            .collect();
        if exhausted || rows.len() == QUERY_LIMIT {
            break (rows, response.abstained);
        }
        limit = limit.saturating_mul(2);
    };
    let message = if (abstained || rows.is_empty()) && names.is_empty() {
        "No confident match".into()
    } else {
        String::new()
    };
    if query.chars().take(4).count() < 4 {
        let named: HashSet<_> = names.iter().map(|hit| hit.path.as_str()).collect();
        rows.retain(|hit| !named.contains(hit.path.as_str()));
        names.extend(rows);
        rows = names;
    } else {
        let ranked: HashSet<_> = rows.iter().map(|hit| hit.path.as_str()).collect();
        names.retain(|hit| !ranked.contains(hit.path.as_str()));
        rows.extend(names);
    }
    rows.truncate(QUERY_LIMIT);
    Ok((rows, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn opens_syncs_reopens_and_replaces_ranked_hits() -> anyhow::Result<()> {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("vault");
        fs::create_dir(&root)?;
        fs::write(
            root.join("guide.md"),
            "# Field Guide\n\n## Network\n\nSignal routing reference.",
        )?;
        fs::write(root.join("other.md"), "# Other\n\nUnrelated prose.")?;
        let directory = fixture.path().join("cache").join(INDEX_DIRECTORY);
        let validate = |_: &Path, _: &Path| Ok(());
        let query = |index: &VaultIndex, query| {
            palette_results(
                Some(index),
                &Vault::scan_metadata(&root)?,
                FileFilter::Default,
                query,
                Vec::new(),
            )
        };
        let index = VaultIndex::shared(&root, directory.clone()).unwrap();
        assert!(!directory.exists());
        assert_eq!(query(&index, "networks")?.1, "Indexing…");
        index.sync(validate)?;
        let (rows, message) = query(&index, "networks")?;
        assert_eq!(rows[0].path, "guide.md");
        assert!(rows[0].display_snippet.is_some());
        assert!(message.is_empty());
        assert_eq!(query(&index, "сетями")?.0[0].path, "guide.md");
        assert_eq!(query(&index, "quasar xylophone")?.1, "No confident match");

        drop(index);
        let index = VaultIndex::shared(&root, directory).unwrap();
        index.sync(validate)?;
        assert_eq!(query(&index, "networks")?.0[0].path, "guide.md");
        fs::remove_file(root.join("guide.md"))?;
        fs::write(
            root.join("other.md"),
            "# Other\n\n## Network\n\nA new routing reference.",
        )?;
        index.sync(validate)?;
        let (rows, _) = query(&index, "networks")?;
        assert_eq!(
            rows.iter().map(|hit| hit.path.as_str()).collect::<Vec<_>>(),
            ["other.md"]
        );
        Ok(())
    }
}
