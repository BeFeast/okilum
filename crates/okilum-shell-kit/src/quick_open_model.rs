use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use okilum_core::quick_open::{self, FileFilter};
use okilum_core::search_snippet::PlainSnippet;
use okilum_core::vault::Note;
use okilum_core::{SearchHit, Searcher, Vault};

use crate::layout_search::{self, VaultIndex};
use crate::quick_open::{
    eligible_paths, exact_note_fragment, filtered_entries, matching, result_snippet, result_title,
    NavEntry, Sections, PINNED_SHOWN, QUERY_LIMIT,
};
use crate::reader_agent_search::AgentSearch;
use crate::reader_sidebar::RECENT_SHOWN;

#[derive(Default)]
pub struct PaletteModel {
    pub full_text: bool,
    pub scope: AgentSearch,
    pub result_query: String,
    pub result_root: Option<PathBuf>,
    pub rows: Vec<SearchHit>,
    pub snippets: Vec<PlainSnippet>,
    pub sections: Sections,
    pub query: String,
    pub selected: usize,
    pub message: String,
    pub recent: Vec<String>,
    generation: u64,
    running: bool,
    pending: bool,
}

#[derive(Clone)]
pub struct QueryIdentity {
    query: String,
    root: PathBuf,
    full_text: bool,
    scope: AgentSearch,
}

pub struct QueryTicket {
    pub identity: QueryIdentity,
    generation: u64,
    inventory_generation: u64,
}

pub struct QuerySources<'a> {
    pub vault: &'a Vault,
    pub names: Option<&'a [Note]>,
    pub searcher: Option<&'a Searcher>,
    pub layout: bool,
    pub layout_index: Option<&'a VaultIndex>,
    pub prepared: bool,
    pub titles: &'a HashMap<String, String>,
    pub recent: &'a [String],
    pub first: &'a str,
}

pub struct QueryResults {
    rows: Vec<SearchHit>,
    snippets: Vec<PlainSnippet>,
    message: String,
}

impl PaletteModel {
    /// Drops the rows with the query that produced them: the palette closed, was
    /// reopened, or the vault changed underneath it.
    pub fn invalidate(&mut self) {
        self.supersede();
        self.clear_results();
        self.sections = Sections::default();
    }

    fn clear_results(&mut self) {
        self.rows.clear();
        self.snippets.clear();
        self.result_query.clear();
        self.result_root = None;
    }

    /// A newer query replaces the running one. Its rows stay on screen until the
    /// answer arrives, so a keystroke never flashes an empty list (#1006).
    fn supersede(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.selected = 0;
        self.pending = false;
    }

    pub fn queue_query(&mut self, query: String, root: &Path) {
        if query.is_empty() || self.result_root.as_deref().is_some_and(|old| old != root) {
            self.invalidate();
        }
        self.supersede();
        self.pending = true;
        self.message = "Searching…".into();
        self.query = query;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn is_busy(&self) -> bool {
        self.running || self.pending
    }

    pub fn identity(&self, query: String, root: &Path) -> QueryIdentity {
        QueryIdentity {
            query,
            root: root.to_path_buf(),
            full_text: self.full_text,
            scope: self.scope,
        }
    }

    pub fn matches(&self, identity: &QueryIdentity, query: &str, root: &Path) -> bool {
        identity.query == query
            && identity.root == root
            && identity.full_text == self.full_text
            && identity.scope == self.scope
    }

    pub fn begin_query(&mut self, root: &Path, inventory_generation: u64) -> Option<QueryTicket> {
        if self.running || !self.pending {
            return None;
        }
        self.running = true;
        self.pending = false;
        Some(QueryTicket {
            identity: self.identity(self.query.clone(), root),
            generation: self.generation,
            inventory_generation,
        })
    }

    pub fn finish_query(
        &mut self,
        ticket: QueryTicket,
        live_query: &str,
        root: &Path,
        inventory_generation: u64,
        open: bool,
        result: Result<QueryResults, String>,
    ) -> bool {
        self.running = false;
        if !open
            || self.generation != ticket.generation
            || inventory_generation != ticket.inventory_generation
            || !self.matches(&ticket.identity, live_query, root)
        {
            return false;
        }
        match result {
            Ok(results) => {
                self.message =
                    if results.rows.is_empty() && results.message.is_empty() && self.full_text {
                        match self.scope.filter() {
                            FileFilter::Default => "No matches".into(),
                            FileFilter::AgentFiles => "No matching agent files".into(),
                        }
                    } else {
                        results.message
                    };
                self.result_query = ticket.identity.query;
                self.result_root = Some(ticket.identity.root);
                self.rows = results.rows;
                self.snippets = results.snippets;
            }
            Err(error) => {
                self.clear_results();
                self.message = error;
            }
        }
        self.selected = 0;
        true
    }

    pub fn remember(&mut self, path: &str) {
        self.recent.retain(|old| old != path);
        self.recent.push(path.to_string());
        if self.recent.len() > 100 {
            self.recent.remove(0);
        }
    }

    pub fn prioritize_files(&self, layout: bool) -> bool {
        layout && !self.query.is_empty() && !self.rows.is_empty()
    }

    pub fn navigation_sections(
        &self,
        pinned: Vec<NavEntry>,
        mut recent: Vec<NavEntry>,
        current: &str,
        aliases: &BTreeMap<String, Vec<String>>,
    ) -> Sections {
        let filter = self.scope.filter();
        recent.retain(|entry| entry.path != current);
        let mut pinned = matching(filtered_entries(pinned, filter), &self.query, aliases);
        let mut recent = matching(filtered_entries(recent, filter), &self.query, aliases);
        pinned.truncate(PINNED_SHOWN);
        recent.truncate(RECENT_SHOWN);
        Sections {
            pinned,
            recent,
            ..Sections::default()
        }
    }
}

impl QueryIdentity {
    pub fn search(&self, sources: QuerySources<'_>) -> Result<QueryResults, String> {
        let query = &self.query;
        let filter = self.scope.filter();
        let (mut rows, message) = if self.full_text && query.is_empty() {
            (Vec::new(), "Type to search note contents".into())
        } else if self.full_text && !sources.layout {
            match sources.searcher {
                Some(searcher) => {
                    let paths = eligible_paths(sources.vault);
                    let rows = self
                        .scope
                        .search(
                            searcher,
                            paths.iter().map(String::as_str),
                            query,
                            QUERY_LIMIT,
                        )
                        .map_err(|error| error.to_string())?;
                    (rows, String::new())
                }
                None => (
                    Vec::new(),
                    if sources.prepared {
                        "Content search is unavailable; see unreadable paths and Retry".into()
                    } else {
                        "Search index is not ready yet".into()
                    },
                ),
            }
        } else if query.is_empty() {
            (Vec::new(), String::new())
        } else {
            let rows = self.named_rows(&sources);
            if sources.layout {
                layout_search::palette_results(
                    sources.layout_index,
                    sources.vault,
                    filter,
                    query,
                    rows,
                )
                .map_err(|error| error.to_string())?
            } else {
                (rows, String::new())
            }
        };
        for hit in &mut rows {
            hit.title = result_title(&self.root, sources.titles, hit);
        }
        let snippets = rows
            .iter()
            .map(|hit| result_snippet(&self.root, sources.titles, sources.vault, hit, query))
            .collect();
        Ok(QueryResults {
            rows,
            snippets,
            message,
        })
    }

    fn named_rows(&self, sources: &QuerySources<'_>) -> Vec<SearchHit> {
        let vault = sources.vault;
        let query = &self.query;
        let filter = self.scope.filter();
        let fallback;
        let files = match sources.names {
            Some(names) => names,
            None => {
                fallback = quick_open::inventory(vault.notes.iter().cloned(), &vault.entries);
                &fallback
            }
        };
        let found = if let Some((path, _)) = vault
            .folders()
            .layout()
            .and_then(|_| exact_note_fragment(query))
        {
            let exact = files
                .iter()
                .find(|note| filter.admits(&note.path) && note.path == *query)
                .or_else(|| {
                    files
                        .iter()
                        .find(|note| filter.admits(&note.path) && note.path == path)
                });
            exact.cloned().into_iter().collect()
        } else {
            quick_open::search_named_first_where(
                files,
                sources.titles,
                &vault.aliases(),
                query,
                sources.recent,
                |path| filter.admits(path),
                |path| vault.folders().project_contains(sources.first, path),
                QUERY_LIMIT,
            )
        };
        found
            .into_iter()
            .map(|note| SearchHit {
                path: note.path,
                title: note.title,
                score: 0.,
                snippet_html: String::new(),
                display_snippet: None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str) -> SearchHit {
        SearchHit {
            path: path.into(),
            title: path.into(),
            score: 0.,
            snippet_html: String::new(),
            display_snippet: None,
        }
    }

    fn results(path: &str) -> Result<QueryResults, String> {
        Ok(QueryResults {
            rows: vec![hit(path)],
            snippets: Vec::new(),
            message: String::new(),
        })
    }

    #[test]
    fn latest_query_waits_for_worker_and_replaces_visible_snapshot() {
        let root = Path::new("vault");
        let mut model = PaletteModel::default();
        model.queue_query("alpha".into(), root);
        let alpha = model.begin_query(root, 1).unwrap();
        assert!(model.finish_query(alpha, "alpha", root, 1, true, results("Alpha.md")));

        model.queue_query("beta".into(), root);
        let beta = model.begin_query(root, 1).unwrap();
        model.queue_query("gamma".into(), root);
        assert!(model.begin_query(root, 1).is_none());
        assert!(!model.finish_query(beta, "gamma", root, 1, true, results("Beta.md")));
        assert_eq!(model.result_query, "alpha");
        assert_eq!(model.rows[0].path, "Alpha.md");

        let gamma = model.begin_query(root, 1).unwrap();
        model.selected = 3;
        assert!(model.finish_query(gamma, "gamma", root, 1, true, results("Gamma.md")));
        assert_eq!(model.result_query, "gamma");
        assert_eq!(model.rows[0].path, "Gamma.md");
        assert_eq!(model.selected, 0);
        assert!(!model.is_busy());

        model.queue_query(String::new(), root);
        assert!(model.result_root.is_none());
        assert!(model.rows.is_empty());
    }

    #[test]
    fn live_identity_and_inventory_guard_publication() {
        let root = Path::new("vault");
        let other_root = Path::new("other-vault");
        for (live_query, live_root, inventory_generation, open) in [
            ("different", root, 1, true),
            ("alpha", other_root, 1, true),
            ("alpha", root, 2, true),
            ("alpha", root, 1, false),
        ] {
            let mut model = PaletteModel::default();
            model.queue_query("alpha".into(), root);
            let ticket = model.begin_query(root, 1).unwrap();
            assert!(!model.finish_query(
                ticket,
                live_query,
                live_root,
                inventory_generation,
                open,
                results("Alpha.md")
            ));
            assert!(model.rows.is_empty());
            assert!(!model.is_busy());
        }

        let mut model = PaletteModel::default();
        let held = model.identity("alpha".into(), root);
        assert!(model.matches(&held, "alpha", root));
        model.full_text = true;
        assert!(!model.matches(&held, "alpha", root));
        model.full_text = false;
        model.scope.set_filter(FileFilter::AgentFiles);
        assert!(!model.matches(&held, "alpha", root));
    }

    #[test]
    fn navigation_filters_before_capping_and_excludes_current_from_recent() {
        let mut model = PaletteModel::default();
        model.scope.set_filter(FileFilter::AgentFiles);
        let mut entries: Vec<_> = (0..PINNED_SHOWN)
            .map(|index| NavEntry::file(&format!("Note {index}.md"), "Note".into()))
            .collect();
        entries.extend(
            (0..=PINNED_SHOWN)
                .map(|index| NavEntry::file(&format!("Area {index}/AGENTS.md"), "Agent".into())),
        );
        let sections = model.navigation_sections(
            entries.clone(),
            entries,
            "Area 0/AGENTS.md",
            &BTreeMap::new(),
        );
        assert_eq!(sections.pinned.len(), PINNED_SHOWN);
        assert_eq!(sections.pinned[0].path, "Area 0/AGENTS.md");
        assert_eq!(sections.recent.len(), RECENT_SHOWN);
        assert_eq!(sections.recent[0].path, "Area 1/AGENTS.md");
    }

    #[test]
    fn name_search_prioritizes_project_and_filters_before_limit() {
        let directory = tempfile::tempdir().unwrap();
        let vault = Vault::scan(directory.path()).unwrap();
        let mut notes: Vec<_> = (0..QUERY_LIMIT)
            .map(|index| Note {
                path: format!("Area {index}/AGENTS.md"),
                title: "Match".into(),
            })
            .collect();
        notes.extend(
            [
                ("Elsewhere/Match.md", "Match"),
                ("Project/Match.md", "Match"),
            ]
            .map(|(path, title)| Note {
                path: path.into(),
                title: title.into(),
            }),
        );
        let model = PaletteModel::default();
        let identity = model.identity("Match".into(), directory.path());
        let rows = identity.named_rows(&QuerySources {
            vault: &vault,
            names: Some(&notes),
            searcher: None,
            layout: false,
            layout_index: None,
            prepared: false,
            titles: &HashMap::new(),
            recent: &["Elsewhere/Match.md".into()],
            first: "Project",
        });
        assert_eq!(
            rows.iter().map(|hit| hit.path.as_str()).collect::<Vec<_>>(),
            ["Project/Match.md", "Elsewhere/Match.md"]
        );
    }
}
