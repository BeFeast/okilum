//! Tantivy BM25 search index over a Brain/Grove Markdown vault.
//!
//! Features:
//! - Indexed fields: `path`, `title`, `headings`, `body`, `tags`, `layer`, `area`
//! - Russian + English stemming with `ё` -> `е` normalization and RU/EN stopwords
//! - Incremental rebuild keyed by file `(mtime, size)` stored in the user state dir
//!   (note: edits that preserve both mtime and byte size are not reindexed unless the
//!   file is touched or the index is rebuilt)
//! - Query-relative lexical evidence for abstention, with an optional explicit BM25 override

mod analyzer;
#[cfg(unix)]
mod hybrid;
mod markdown;
mod ranking;

#[cfg(unix)]
pub use hybrid::export_embedding_notes;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tantivy::collector::TopDocs;
use tantivy::directory::error::LockError;
use tantivy::directory::MmapDirectory;
use tantivy::postings::Postings;
use tantivy::query::{
    BooleanQuery, BoostQuery, ConstScoreQuery, DisjunctionMaxQuery, Occur, PhraseQuery, Query,
    TermQuery,
};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value as _, STORED, STRING,
};
use tantivy::{
    doc, DocAddress, DocSet, Index, IndexReader, ReloadPolicy, Searcher, TantivyDocument, Term,
};

use crate::analyzer::{analyze_query_terms, build_analyzer, ANALYZER_NAME};
use crate::markdown::{normalize_area, parse_markdown, scan_vault, FileStamp};

/// Bump when the Tantivy schema, analyzer, or note filter changes to trigger a clean rebuild.
const SCHEMA_VERSION: u32 = 6;

const MIN_WEIGHTED_COVERAGE: f32 = 0.62;
const STRONG_WEIGHTED_COVERAGE: f32 = 0.75;
const CANDIDATE_WEIGHTED_COVERAGE: f32 = 0.36;
const BM25_EVIDENCE_SCALE: f32 = 2.55;
const RERANK_DEPTH: usize = 48;
const EVIDENCE_CANDIDATE_DEPTH: usize = 144;
const MAX_PARTIAL_TITLE_HITS: usize = 2;
const PASSAGE_WINDOW: u32 = 32;
const MAX_PASSAGE_GROUPS: usize = 8;
const MIN_PASSAGE_NOTE_TERMS: u32 = 4096;

const LOCK_RETRY_ATTEMPTS: usize = 3;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(50);

const WRITER_HEAP_BYTES: usize = 50_000_000;
const DISMAX_TIE_BREAKER: f32 = 0.2;

const BOOST_TITLE: f32 = 3.0;
const BOOST_PATH: f32 = 2.5;
const BOOST_HEADINGS: f32 = 2.0;
const BOOST_TAGS: f32 = 2.0;
const BOOST_BODY: f32 = 1.0;

#[derive(Debug)]
pub enum SearchError {
    Io(io::Error),
    Tantivy(tantivy::TantivyError),
    Json(serde_json::Error),
    Invalid(String),
}

impl SearchError {
    /// Returns true if the error is Tantivy's `LockBusy` (another writer holds the index lock).
    pub fn is_lock_busy(&self) -> bool {
        matches!(
            self,
            Self::Tantivy(tantivy::TantivyError::LockFailure(LockError::LockBusy, _))
        )
    }
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Tantivy(e) => write!(f, "search index error: {e}"),
            Self::Json(e) => write!(f, "index metadata error: {e}"),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<io::Error> for SearchError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<tantivy::TantivyError> for SearchError {
    fn from(e: tantivy::TantivyError) -> Self {
        Self::Tantivy(e)
    }
}

impl From<serde_json::Error> for SearchError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexMeta {
    schema_version: u32,
    files: BTreeMap<String, FileStamp>,
}

#[derive(Deserialize)]
struct SchemaStamp {
    schema_version: u32,
}

impl Default for IndexMeta {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            files: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncStats {
    pub indexed: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub total_docs: usize,
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub limit: usize,
    pub layer: Option<String>,
    pub area: Option<String>,
    /// Override lexical evidence with a raw BM25 floor. `Some(0.0)` accepts any match.
    pub min_score: Option<f32>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 10,
            layer: None,
            area: None,
            min_score: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub title: String,
    pub layer: String,
    pub area: String,
    pub excerpt: String,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    pub query: String,
    pub total_docs: u64,
    pub abstained: bool,
    pub top_score: f32,
    pub threshold: f32,
    pub evidence: Option<f32>,
    pub evidence_threshold: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_score: Option<f32>,
    pub hits: Vec<SearchHit>,
}

#[derive(Clone, Copy)]
struct Fields {
    path: Field,
    path_text: Field,
    title: Field,
    headings: Field,
    body: Field,
    tags: Field,
    layer: Field,
    area: Field,
    excerpt: Field,
    evidence: Field,
    fingerprint: Field,
    kind: Field,
    citations: Field,
    superseded: Field,
}

pub struct SearchIndex {
    index: Index,
    reader: IndexReader,
    fields: Fields,
    index_dir: PathBuf,
    meta_path: PathBuf,
}

/// Compute the default user-state index directory for a vault:
/// `$XDG_STATE_HOME/brain-search/<vault-hash>` or `$HOME/.local/state/brain-search/<vault-hash>`.
/// Never places files inside the vault.
pub fn default_index_dir(vault_root: &Path) -> io::Result<PathBuf> {
    let state_base = match env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let home = env::var_os("HOME").ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "neither XDG_STATE_HOME nor HOME is set",
                )
            })?;
            PathBuf::from(home).join(".local/state")
        }
    };

    let canonical = fs::canonicalize(vault_root).unwrap_or_else(|_| vault_root.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }

    Ok(state_base.join("brain-search").join(hex))
}

impl SearchIndex {
    /// Open an existing search index or create a fresh one in `index_dir`.
    /// If the on-disk index or any segment is corrupt, logs a warning, deletes `tantivy/`
    /// and `meta.json`, and rebuilds a clean empty index.
    pub fn open(index_dir: &Path) -> Result<Self, SearchError> {
        fs::create_dir_all(index_dir)?;
        let meta_path = index_dir.join("meta.json");
        let tantivy_dir = index_dir.join("tantivy");
        let (schema, fields) = build_schema();

        let schema_ok = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<SchemaStamp>(&raw).ok())
            .is_some_and(|m| m.schema_version == SCHEMA_VERSION);

        if schema_ok && tantivy_dir.exists() {
            match open_existing(&tantivy_dir) {
                Ok((index, reader)) => {
                    return Ok(Self {
                        index,
                        reader,
                        fields,
                        index_dir: index_dir.to_path_buf(),
                        meta_path,
                    });
                }
                Err(err) => {
                    eprintln!(
                        "brain-search: corrupt index in {}, rebuilding from scratch: {err}",
                        index_dir.display()
                    );
                }
            }
        }

        let (index, reader) = create_fresh(&tantivy_dir, &meta_path, schema)?;
        Ok(Self {
            index,
            reader,
            fields,
            index_dir: index_dir.to_path_buf(),
            meta_path,
        })
    }

    /// Wipe `tantivy/` and `meta.json` and reinitialize an empty index in place.
    pub fn reset(&mut self) -> Result<(), SearchError> {
        let tantivy_dir = self.index_dir.join("tantivy");
        let (schema, fields) = build_schema();
        let (index, reader) = create_fresh(&tantivy_dir, &self.meta_path, schema)?;
        self.index = index;
        self.reader = reader;
        self.fields = fields;
        Ok(())
    }

    /// Reload the reader to pick up commits from another process.
    pub fn reload(&self) -> Result<(), SearchError> {
        self.reader.reload()?;
        Ok(())
    }

    /// Incrementally synchronize the index against Markdown files under `vault_root`
    /// using `(mtime, size)` comparison. Content-only edits that preserve both mtime
    /// and byte size are not detected automatically.
    pub fn sync(&self, vault_root: &Path) -> Result<SyncStats, SearchError> {
        if !vault_root.is_dir() {
            return Err(SearchError::Invalid(format!(
                "vault directory does not exist: {}",
                vault_root.display()
            )));
        }

        let current_files = scan_vault(vault_root)?;
        let previous = self.load_meta();

        let mut to_delete = Vec::new();
        for old_path in previous.files.keys() {
            if !current_files.contains_key(old_path) {
                to_delete.push(old_path.clone());
            }
        }

        let mut to_index = Vec::new();
        let mut unchanged = 0usize;
        for (path, stamp) in &current_files {
            if previous.files.get(path) == Some(stamp) {
                unchanged += 1;
            } else {
                to_index.push(path.clone());
            }
        }

        if to_delete.is_empty() && to_index.is_empty() && self.meta_path.exists() {
            // Another handle may have indexed these files since this reader opened.
            let searcher = self.reader.searcher();
            let opened_segments = searcher.generation().segments();
            let current_segments = self.index.searchable_segment_metas()?;
            if opened_segments.len() != current_segments.len()
                || current_segments.iter().any(|segment| {
                    opened_segments.get(&segment.id()) != Some(&segment.delete_opstamp())
                })
            {
                self.reload()?;
            }
            return Ok(SyncStats {
                indexed: 0,
                deleted: 0,
                unchanged,
                total_docs: current_files.len(),
            });
        }

        let mut writer = self.acquire_writer()?;
        let mut updated_files = previous.files;

        for path in &to_delete {
            writer.delete_term(Term::from_field_text(self.fields.path, path));
            updated_files.remove(path);
        }

        let mut indexed = 0usize;
        for path in &to_index {
            writer.delete_term(Term::from_field_text(self.fields.path, path));
            let full_path = vault_root.join(path);
            let bytes = match fs::read(&full_path) {
                Ok(b) => b,
                Err(_) => {
                    updated_files.remove(path);
                    continue;
                }
            };
            let text = String::from_utf8_lossy(&bytes);
            let note = parse_markdown(path, &text);
            let mut document = doc!(
                self.fields.path => note.path,
                self.fields.path_text => path.as_str(),
                self.fields.evidence => note.title.as_str(),
                self.fields.evidence => note.headings.as_str(),
                self.fields.evidence => note.body.as_str(),
                self.fields.evidence => note.tags.as_str(),
                self.fields.evidence => path.as_str(),
                self.fields.title => note.title.as_str(),
                self.fields.headings => note.headings.as_str(),
                self.fields.body => note.body.as_str(),
                self.fields.tags => note.tags.as_str(),
                self.fields.layer => note.layer,
                self.fields.area => note.area,
                self.fields.excerpt => note.excerpt,
                self.fields.fingerprint => format!("{:x}", Sha256::digest(&bytes)),
                self.fields.kind => note.kind,
                self.fields.superseded => note.superseded,
            );
            for citation in note.citations {
                document.add_text(self.fields.citations, citation);
            }
            writer.add_document(document)?;
            if let Some(stamp) = current_files.get(path) {
                updated_files.insert(path.clone(), stamp.clone());
            }
            indexed += 1;
        }

        writer.commit()?;
        self.reader.reload()?;

        let new_meta = IndexMeta {
            schema_version: SCHEMA_VERSION,
            files: updated_files,
        };
        self.save_meta(&new_meta)?;

        Ok(SyncStats {
            indexed,
            deleted: to_delete.len(),
            unchanged,
            total_docs: new_meta.files.len(),
        })
    }

    /// Run a BM25 search with optional `layer` and `area` filters and abstain threshold.
    pub fn search(
        &self,
        query_text: &str,
        options: &SearchOptions,
    ) -> Result<SearchResponse, SearchError> {
        let trimmed = query_text.trim();
        let searcher = self.reader.searcher();
        let total_docs = searcher.num_docs();
        let mut analyzer = build_analyzer();
        let default_ranking = options.min_score.is_none();
        let terms = analyze_query_terms(&mut analyzer, trimmed);
        let alternatives = ranking::term_groups(&terms, default_ranking);
        let use_evidence = alternatives.len() > 2 && default_ranking;
        let prefer_curated = default_ranking && options.layer.is_none();
        let coverage_discount = 0.2 * 20.0 / (total_docs as f32 + 20.0);
        let evidence_threshold = MIN_WEIGHTED_COVERAGE - coverage_discount;
        let mut response = SearchResponse {
            query: trimmed.to_owned(),
            total_docs,
            abstained: true,
            top_score: 0.0,
            threshold: options.min_score.unwrap_or(0.0),
            evidence: None,
            evidence_threshold: use_evidence.then_some(evidence_threshold),
            semantic_score: None,
            hits: Vec::new(),
        };

        if terms.is_empty() || options.limit == 0 || total_docs == 0 {
            return Ok(response);
        }

        let mut term_queries: Vec<(Occur, Box<dyn Query>)> = Vec::with_capacity(terms.len());
        let mut weighted_fields = vec![
            (self.fields.title, BOOST_TITLE),
            (self.fields.path_text, BOOST_PATH),
            (self.fields.headings, BOOST_HEADINGS),
            (self.fields.tags, BOOST_TAGS),
            (self.fields.body, BOOST_BODY),
        ];
        if default_ranking {
            weighted_fields.push((self.fields.kind, BOOST_BODY));
        }
        for group in &alternatives {
            let clauses = group
                .iter()
                .enumerate()
                .map(|(offset, term)| {
                    let discount = if offset == 0 { 1.0 } else { 0.8 };
                    let field_clauses = weighted_fields
                        .iter()
                        .map(|&(field, weight)| {
                            Box::new(BoostQuery::new(
                                Box::new(TermQuery::new(
                                    Term::from_field_text(field, term),
                                    IndexRecordOption::WithFreqs,
                                )),
                                weight * discount,
                            )) as Box<dyn Query>
                        })
                        .collect();
                    Box::new(DisjunctionMaxQuery::with_tie_breaker(
                        field_clauses,
                        DISMAX_TIE_BREAKER,
                    )) as Box<dyn Query>
                })
                .collect();
            term_queries.push((Occur::Should, Box::new(DisjunctionMaxQuery::new(clauses))));
        }

        let text_query: Box<dyn Query> = Box::new(BooleanQuery::new(term_queries));
        let mut root_clauses: Vec<(Occur, Box<dyn Query>)> = vec![(Occur::Must, text_query)];
        for pair in terms.windows(2) {
            let phrase = |field| {
                PhraseQuery::new_with_offset_and_slop(
                    vec![
                        (0, Term::from_field_text(field, &pair[0])),
                        (1, Term::from_field_text(field, &pair[1])),
                    ],
                    3,
                )
            };
            let adjacent: Vec<Box<dyn Query>> = vec![
                Box::new(BoostQuery::new(Box::new(phrase(self.fields.title)), 0.85)),
                Box::new(BoostQuery::new(
                    Box::new(phrase(self.fields.headings)),
                    0.55,
                )),
                Box::new(BoostQuery::new(Box::new(phrase(self.fields.body)), 0.35)),
            ];
            root_clauses.push((Occur::Should, Box::new(DisjunctionMaxQuery::new(adjacent))));
        }

        if let Some(layer) = options
            .layer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let layer_val = layer.to_ascii_lowercase();
            root_clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.fields.layer, &layer_val),
                        IndexRecordOption::Basic,
                    )),
                    0.0,
                )),
            ));
        }

        if let Some(area) = options
            .area
            .as_deref()
            .map(normalize_area)
            .filter(|s| !s.is_empty())
        {
            root_clauses.push((
                Occur::Must,
                Box::new(ConstScoreQuery::new(
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.fields.area, &area),
                        IndexRecordOption::Basic,
                    )),
                    0.0,
                )),
            ));
        }

        let final_query = BooleanQuery::new(root_clauses);
        let rerank_depth = options.limit.max(RERANK_DEPTH);
        let candidate_depth = if use_evidence {
            options.limit.max(EVIDENCE_CANDIDATE_DEPTH)
        } else if default_ranking {
            rerank_depth
        } else {
            options.limit
        };
        let mut top_docs = searcher.search(
            &final_query,
            &TopDocs::with_limit(candidate_depth).order_by_score(),
        )?;

        response.top_score = top_docs.first().map_or(0.0, |(score, _)| *score);
        if response.top_score < response.threshold {
            return Ok(response);
        }
        let mut partial_titles = Vec::new();
        if use_evidence {
            let evidence = term_evidence(
                &searcher,
                &[self.fields.evidence, self.fields.kind],
                &alternatives,
                &top_docs,
            )?;
            response.evidence = evidence
                .iter()
                .take(RERANK_DEPTH)
                .map(|entry| entry.coverage)
                .max_by(f32::total_cmp);
            let supporting_bm25 = BM25_EVIDENCE_SCALE * (total_docs as f32).ln_1p();
            let has_support =
                top_docs
                    .iter()
                    .zip(&evidence)
                    .take(RERANK_DEPTH)
                    .any(|((score, _), entry)| {
                        entry.matches >= 2
                            && (entry.coverage >= STRONG_WEIGHTED_COVERAGE - coverage_discount
                                || (entry.coverage >= evidence_threshold
                                    && *score >= supporting_bm25))
                    });
            if !has_support {
                return Ok(response);
            }
            let mut supported = Vec::with_capacity(top_docs.len());
            for ((score, address), entry) in top_docs.into_iter().zip(evidence) {
                if entry.matches >= 2 && entry.coverage >= CANDIDATE_WEIGHTED_COVERAGE {
                    supported.push((score * (0.25 + 0.75 * entry.coverage), address));
                } else if entry.matches == 1
                    && entry.coverage >= 0.25
                    && score >= 0.65 * response.top_score
                {
                    // Once the query has independent support, keep a strong
                    // exact-name match when its title names the subject.
                    let doc: TantivyDocument = searcher.doc(address)?;
                    let title = doc
                        .get_first(self.fields.title)
                        .and_then(|value| value.as_str())
                        .unwrap_or("");
                    if ranking::has_title_lead(&mut analyzer, title, &alternatives) {
                        supported.push((0.85 * score, address));
                        partial_titles.push(address);
                    }
                }
            }
            top_docs = supported;
            top_docs.sort_by(|left, right| right.0.total_cmp(&left.0));
        }

        top_docs.truncate(if default_ranking {
            rerank_depth
        } else {
            options.limit
        });
        let intent = default_ranking
            .then(|| ranking::document_intent(trimmed))
            .flatten();
        let topic_evidence = if default_ranking && alternatives.len() >= 2 {
            term_evidence(
                &searcher,
                &[
                    self.fields.title,
                    self.fields.path_text,
                    self.fields.headings,
                ],
                &alternatives,
                &top_docs,
            )?
        } else {
            Vec::new()
        };
        let passage_support = if default_ranking
            && options.limit > 3
            && (4..=MAX_PASSAGE_GROUPS).contains(&alternatives.len())
        {
            passage_evidence(&searcher, self.fields.body, &alternatives, &top_docs)?
        } else {
            Vec::new()
        };
        let mut passage_paths = BTreeSet::new();
        let mut citation_scores = BTreeMap::<String, f32>::new();
        let mut partial_hits = Vec::new();
        for (position, (score, doc_addr)) in top_docs.into_iter().enumerate() {
            let doc: TantivyDocument = searcher.doc(doc_addr)?;
            let partial = partial_titles.contains(&doc_addr);
            let mut hit = self.to_hit(&doc, score);
            if prefer_curated {
                hit.score *= match hit.layer.as_str() {
                    "state" => 1.22,
                    "knowledge" | "log" => 1.12,
                    "sources" => 0.93,
                    _ => 1.0,
                };
            }
            if default_ranking {
                let kind = doc
                    .get_first(self.fields.kind)
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let focused = topic_evidence
                    .get(position)
                    .is_some_and(|entry| entry.matches >= 2 && entry.coverage >= 0.55);
                hit.score *= ranking::document_factor(&hit.path, &hit.layer, kind, intent, focused);
                // A leading title term is useful for entity lookups when the
                // rest of the note uses different names for the same subject.
                hit.score *= ranking::title_factor(&mut analyzer, &hit.title, &alternatives);
                let superseded = doc
                    .get_first(self.fields.superseded)
                    .and_then(|value| value.as_bool())
                    == Some(true);
                if !partial {
                    if !superseded && passage_support.get(position) == Some(&true) {
                        passage_paths.insert(hit.path.clone());
                    }
                    let source_count = doc.get_all(self.fields.citations).count();
                    let support = hit.score / (source_count.max(1) as f32).sqrt();
                    for citation in doc
                        .get_all(self.fields.citations)
                        .filter_map(|v| v.as_str())
                    {
                        let best = citation_scores.entry(citation.to_owned()).or_default();
                        *best = best.max(support);
                    }
                }
            }
            if partial {
                partial_hits.push(hit);
            } else {
                response.hits.push(hit);
            }
        }
        if default_ranking {
            for hit in &mut response.hits {
                if let Some(&support) = citation_scores.get(&hit.path) {
                    // Credit the best matching citation once, inside the
                    // lexical candidate pool after query admission.
                    hit.score = hit.score.max(0.85 * support + 0.2 * hit.score);
                }
            }
            let compare_hits = |left: &SearchHit, right: &SearchHit| {
                right
                    .score
                    .total_cmp(&left.score)
                    .then_with(|| left.path.cmp(&right.path))
            };
            response.hits.sort_by(compare_hits);
            let leading_hits = response.hits.len().min(3);
            if let Some(last_leader) = response.hits.get(leading_hits.saturating_sub(1)) {
                let score_ceiling = last_leader.score;
                // Bring concentrated body matches closer to the leading hits
                // when document-level BM25 ranked the passage lower.
                for hit in &mut response.hits[leading_hits..] {
                    if passage_paths.contains(&hit.path) {
                        hit.score += 0.85 * (score_ceiling - hit.score).max(0.0);
                    }
                }
                for hit in &mut partial_hits {
                    hit.score = hit.score.min(score_ceiling);
                }
            }
            partial_hits.sort_by(compare_hits);
            response
                .hits
                .extend(partial_hits.into_iter().take(MAX_PARTIAL_TITLE_HITS));
            response.hits[leading_hits..].sort_by(compare_hits);
            response.hits.truncate(options.limit);
        }

        response.abstained = response.hits.is_empty();
        Ok(response)
    }

    fn to_hit(&self, doc: &TantivyDocument, score: f32) -> SearchHit {
        let get = |field: Field| -> String {
            doc.get_first(field)
                .and_then(|value| value.as_str())
                .unwrap_or("")
                .to_owned()
        };
        SearchHit {
            path: get(self.fields.path),
            title: get(self.fields.title),
            layer: get(self.fields.layer),
            area: get(self.fields.area),
            excerpt: get(self.fields.excerpt),
            score,
        }
    }

    pub fn index_dir(&self) -> &Path {
        &self.index_dir
    }

    fn acquire_writer(&self) -> Result<tantivy::IndexWriter, SearchError> {
        let mut last_err = None;
        for attempt in 0..LOCK_RETRY_ATTEMPTS {
            match self.index.writer(WRITER_HEAP_BYTES) {
                Ok(writer) => return Ok(writer),
                Err(err) => {
                    let wrapped = SearchError::from(err);
                    if wrapped.is_lock_busy() && attempt + 1 < LOCK_RETRY_ATTEMPTS {
                        last_err = Some(wrapped);
                        thread::sleep(LOCK_RETRY_DELAY);
                        continue;
                    }
                    return Err(wrapped);
                }
            }
        }
        Err(last_err.expect("at least one attempt"))
    }

    fn load_meta(&self) -> IndexMeta {
        fs::read_to_string(&self.meta_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<IndexMeta>(&raw).ok())
            .filter(|m| m.schema_version == SCHEMA_VERSION)
            .unwrap_or_default()
    }

    fn save_meta(&self, meta: &IndexMeta) -> Result<(), SearchError> {
        let tmp = self.index_dir.join(".meta.json.tmp");
        let bytes = serde_json::to_vec(meta)?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &self.meta_path)?;
        Ok(())
    }
}

#[derive(Clone, Default)]
struct TermEvidence {
    matches: usize,
    coverage: f32,
}

fn candidates_by_segment(candidates: &[(f32, DocAddress)]) -> BTreeMap<u32, Vec<(u32, usize)>> {
    let mut segments = BTreeMap::<_, Vec<_>>::new();
    for (index, (_, address)) in candidates.iter().enumerate() {
        segments
            .entry(address.segment_ord)
            .or_default()
            .push((address.doc_id, index));
    }
    for addresses in segments.values_mut() {
        addresses.sort_unstable();
    }
    segments
}

fn term_evidence(
    searcher: &Searcher,
    fields: &[Field],
    terms: &[Vec<&str>],
    candidates: &[(f32, DocAddress)],
) -> Result<Vec<TermEvidence>, SearchError> {
    let mut evidence = vec![TermEvidence::default(); candidates.len()];
    if candidates.is_empty() {
        return Ok(evidence);
    }
    let by_segment = candidates_by_segment(candidates);
    let mut total = 0.0;
    for group in terms {
        let mut matched = vec![false; candidates.len()];
        let mut count = 0;
        for &field in fields {
            for term in group {
                let term = Term::from_field_text(field, term);
                count += searcher.doc_freq(&term)?;
                for (&segment, addresses) in &by_segment {
                    let inverted = searcher.segment_reader(segment).inverted_index(field)?;
                    if let Some(mut postings) =
                        inverted.read_postings(&term, IndexRecordOption::Basic)?
                    {
                        for &(doc_id, index) in addresses {
                            if postings.doc() <= doc_id && postings.seek(doc_id) == doc_id {
                                matched[index] = true;
                            }
                        }
                    }
                }
            }
        }
        let count = count.min(searcher.num_docs()) as f32;
        let weight = ((searcher.num_docs() as f32 + 1.0) / (count + 0.5))
            .ln()
            .clamp(0.25, 5.0);
        total += weight;
        for (entry, matched) in evidence.iter_mut().zip(matched) {
            if matched {
                entry.coverage += weight;
                entry.matches += 1;
            }
        }
    }
    for entry in &mut evidence {
        entry.coverage /= total;
    }
    Ok(evidence)
}

fn passage_evidence(
    searcher: &Searcher,
    field: Field,
    groups: &[Vec<&str>],
    candidates: &[(f32, DocAddress)],
) -> Result<Vec<bool>, SearchError> {
    let mut positions_by_candidate = vec![Vec::new(); candidates.len()];
    let mut positions = Vec::new();
    for (segment, addresses) in candidates_by_segment(candidates) {
        let reader = searcher.segment_reader(segment);
        let lengths = reader.get_fieldnorms_reader(field)?;
        let long_notes: Vec<_> = addresses
            .into_iter()
            .filter(|&(doc_id, _)| lengths.fieldnorm(doc_id) >= MIN_PASSAGE_NOTE_TERMS)
            .collect();
        if long_notes.is_empty() {
            continue;
        }
        let inverted = reader.inverted_index(field)?;
        for (group_index, group) in groups.iter().enumerate() {
            for term in group {
                let term = Term::from_field_text(field, term);
                let Some(mut postings) =
                    inverted.read_postings(&term, IndexRecordOption::WithFreqsAndPositions)?
                else {
                    continue;
                };
                for &(doc_id, index) in &long_notes {
                    if postings.doc() <= doc_id && postings.seek(doc_id) == doc_id {
                        postings.positions(&mut positions);
                        positions_by_candidate[index]
                            .extend(positions.iter().map(|&position| (position, group_index)));
                    }
                }
            }
        }
    }
    let required_groups = (groups.len() * 4).div_ceil(5);
    Ok(positions_by_candidate
        .into_iter()
        .map(|mut positions| has_supported_passage(&mut positions, required_groups))
        .collect())
}

fn has_supported_passage(positions: &mut [(u32, usize)], required_groups: usize) -> bool {
    positions.sort_unstable();
    let mut counts = [0; MAX_PASSAGE_GROUPS];
    let mut distinct_groups = 0;
    let mut start = 0;
    for &(position, group) in positions.iter() {
        while position - positions[start].0 >= PASSAGE_WINDOW {
            let previous_group = positions[start].1;
            counts[previous_group] -= 1;
            distinct_groups -= usize::from(counts[previous_group] == 0);
            start += 1;
        }
        distinct_groups += usize::from(counts[group] == 0);
        counts[group] += 1;
        if distinct_groups >= required_groups {
            return true;
        }
    }
    false
}

fn open_existing(tantivy_dir: &Path) -> Result<(Index, IndexReader), SearchError> {
    let dir = MmapDirectory::open(tantivy_dir)
        .map_err(|e| SearchError::Invalid(format!("cannot open index dir: {e}")))?;
    if !Index::exists(&dir).unwrap_or(false) {
        return Err(SearchError::Invalid("missing tantivy index".into()));
    }
    let index = Index::open(dir)?;
    index.tokenizers().register(ANALYZER_NAME, build_analyzer());
    let reader = index
        .reader_builder()
        .reload_policy(ReloadPolicy::Manual)
        .try_into()?;
    // Force segment reader verification so corrupt segment files are caught during open().
    let _ = reader.searcher();
    Ok((index, reader))
}

fn create_fresh(
    tantivy_dir: &Path,
    meta_path: &Path,
    schema: Schema,
) -> Result<(Index, IndexReader), SearchError> {
    if tantivy_dir.is_dir() {
        fs::remove_dir_all(tantivy_dir)?;
    } else if tantivy_dir.exists() {
        fs::remove_file(tantivy_dir)?;
    }
    if meta_path.exists() {
        let _ = fs::remove_file(meta_path);
    }
    fs::create_dir_all(tantivy_dir)?;
    let dir = MmapDirectory::open(tantivy_dir)
        .map_err(|e| SearchError::Invalid(format!("cannot open fresh index dir: {e}")))?;
    let index = Index::create(dir, schema, tantivy::IndexSettings::default())?;
    index.tokenizers().register(ANALYZER_NAME, build_analyzer());
    let reader = index
        .reader_builder()
        .reload_policy(ReloadPolicy::Manual)
        .try_into()?;
    Ok((index, reader))
}

fn build_schema() -> (Schema, Fields) {
    let mut builder = Schema::builder();
    let text_indexing = TextFieldIndexing::default()
        .set_tokenizer(ANALYZER_NAME)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    let indexed_text = TextOptions::default().set_indexing_options(text_indexing.clone());
    let stored_indexed_text = indexed_text.clone().set_stored();

    let path = builder.add_text_field("path", STRING | STORED);
    let path_text = builder.add_text_field("path_text", indexed_text.clone());
    let title = builder.add_text_field("title", stored_indexed_text.clone());
    let headings = builder.add_text_field("headings", indexed_text.clone());
    let body = builder.add_text_field("body", indexed_text.clone());
    let tags = builder.add_text_field("tags", indexed_text);
    let kind = builder.add_text_field("kind", stored_indexed_text);
    let layer = builder.add_text_field("layer", STRING | STORED);
    let area = builder.add_text_field("area", STRING | STORED);
    let excerpt = builder.add_text_field("excerpt", STORED);
    let fingerprint = builder.add_text_field("fingerprint", STORED);
    let citations = builder.add_text_field("citations", STORED);
    let superseded = builder.add_bool_field("superseded", STORED);
    let evidence = builder.add_text_field(
        "evidence",
        TextOptions::default()
            .set_indexing_options(text_indexing.set_index_option(IndexRecordOption::Basic)),
    );

    let fields = Fields {
        path,
        path_text,
        title,
        headings,
        body,
        tags,
        layer,
        area,
        excerpt,
        evidence,
        fingerprint,
        kind,
        citations,
        superseded,
    };
    (builder.build(), fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;
    use tempfile::TempDir;

    fn write_note(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    #[test]
    fn translations_and_document_type_do_not_change_raw_override() {
        let vault = TempDir::new().unwrap();
        let index_dir = TempDir::new().unwrap();
        let report = "log/finance/home/reports/repayment.md";
        write_note(
            vault.path(),
            report,
            "---\ntype: report\n---\n# Mortgage repayment\n\nSchedule and balance.",
        );
        write_note(
            vault.path(),
            "log/finance/home/research/repayment.md",
            "---\ntype: research\n---\n# Mortgage repayment\n\nSchedule and balance.",
        );
        let index = SearchIndex::open(index_dir.path()).unwrap();
        index.sync(vault.path()).unwrap();

        let query = "Отчёт по выплатам ипотеки";
        let result = index.search(query, &SearchOptions::default()).unwrap();
        assert_eq!(result.hits[0].path, report);
        assert!(result.evidence.is_some());

        let raw = index
            .search(
                query,
                &SearchOptions {
                    min_score: Some(0.0),
                    ..SearchOptions::default()
                },
            )
            .unwrap();
        assert!(raw.abstained);
        assert!(raw.evidence.is_none());
    }

    #[test]
    fn compiled_theses_rank_their_lexical_sources_without_changing_raw_scores() {
        let vault = TempDir::new().unwrap();
        let index_dir = TempDir::new().unwrap();
        let source = "log/music/studio/reports/calibration.md";
        let alternate = "log/music/studio/reports/maintenance.md";
        let unrelated = "log/music/studio/reports/cabling.md";
        for path in [source, alternate] {
            write_note(vault.path(), path, "# Maintenance\n\nPiano tuning.");
        }
        write_note(vault.path(), unrelated, "# Cabling\n\nReplacing a jack.");
        write_note(
            vault.path(),
            "knowledge/music/piano.md",
            "# Piano tuning\n\nPiano tuning details and references.",
        );

        let index = SearchIndex::open(index_dir.path()).unwrap();
        index.sync(vault.path()).unwrap();
        let raw_options = SearchOptions {
            min_score: Some(0.0),
            ..SearchOptions::default()
        };

        write_note(
            vault.path(),
            "knowledge/music/piano.md",
            &format!(
                "---\ntype: practice\n---\n# Piano tuning\n\n<!-- knowledge-compiler:practice -->\n\n\
                ## Тезисы\n\n- Notes — [[{source}#Evidence|source]]\n- Background — [[{unrelated}]]\n\n\
                ## Изменилось\n\n- Later link — [[{alternate}]]\n"
            ),
        );
        index.sync(vault.path()).unwrap();

        let query = "piano tuning";
        let ranked = index.search(query, &SearchOptions::default()).unwrap();
        let score = |path| {
            ranked
                .hits
                .iter()
                .find(|hit| hit.path == path)
                .unwrap()
                .score
        };
        assert!(score(source) > score(alternate));
        assert!(ranked.hits.iter().all(|hit| hit.path != unrelated));
        let raw = index.search(query, &raw_options).unwrap();
        let score = |path| raw.hits.iter().find(|hit| hit.path == path).unwrap().score;
        assert_eq!(score(source), score(alternate));
    }

    #[test]
    fn passage_evidence_counts_distinct_groups_in_one_window() {
        let mut scattered = [(52, 3), (1, 0), (10, 1), (12, 1), (20, 2)];
        assert!(!has_supported_passage(&mut scattered, 4));
        let mut clustered = [(60, 3), (1, 0), (32, 0), (40, 1), (43, 2)];
        assert!(has_supported_passage(&mut clustered, 4));
    }

    #[test]
    fn indexes_ru_en_stemming_and_filters() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();

        write_note(
            vault.path(),
            "state/homelab/network/inventory.md",
            "---\ntitle: Сетевая инфраструктура\narea: HomeLab\ntags: [network, proxmox]\n---\n\n# Сетевая инфраструктура\n\n## Контейнеры\n\nКонтейнеры запущены на Proxmox и настроены через Tailscale.\n",
        );
        write_note(
            vault.path(),
            "knowledge/ai/models.md",
            "---\ntitle: Model Benchmarks\narea: AI\ntags: [llm, benchmarks]\n---\n\n# Model Benchmarks\n\nEvaluating local inference and embedding models.\n",
        );
        write_note(
            vault.path(),
            "log/dev/app/daily/2026-11-29-notes.md",
            "---\ntitle: Daily Log\narea: Dev\n---\n\nЁлка в лесу и running tests.\n",
        );

        let index = SearchIndex::open(idx_dir.path()).unwrap();
        let stats = index.sync(vault.path()).unwrap();
        assert_eq!(stats.indexed, 3);
        assert_eq!(stats.deleted, 0);

        // Russian morphological stemming: "контейнерах" -> stem matches "Контейнеры"
        let res = index
            .search("настройка контейнерах proxmox", &SearchOptions::default())
            .unwrap();
        assert!(!res.abstained);
        assert_eq!(res.hits[0].path, "state/homelab/network/inventory.md");
        assert_eq!(res.hits[0].layer, "state");
        assert_eq!(res.hits[0].area, "homelab");

        // Yo normalization + English stemming: "елка" matches "Ёлка", "run" matches "running"
        let res = index.search("елка run", &SearchOptions::default()).unwrap();
        assert_eq!(res.hits[0].path, "log/dev/app/daily/2026-11-29-notes.md");

        // Layer + area filters
        let res = index
            .search(
                "models",
                &SearchOptions {
                    limit: 5,
                    layer: Some("knowledge".into()),
                    area: Some("AI".into()),
                    min_score: Some(0.0),
                },
            )
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].path, "knowledge/ai/models.md");

        let empty = index
            .search(
                "models",
                &SearchOptions {
                    limit: 5,
                    layer: Some("state".into()),
                    area: None,
                    min_score: Some(0.0),
                },
            )
            .unwrap();
        assert!(empty.hits.is_empty());
        assert!(empty.abstained);
    }

    #[test]
    fn short_russian_inflections_are_not_dropped_on_large_indexes() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();
        for id in 0..25 {
            write_note(
                vault.path(),
                &format!("inbox/{id}.md"),
                "# Daily journal\nStock counts.",
            );
        }
        write_note(
            vault.path(),
            "knowledge/containers.md",
            "# Контейнеры\nПроцедура развертывания.",
        );
        let index = SearchIndex::open(idx_dir.path()).unwrap();
        index.sync(vault.path()).unwrap();
        for query in ["контейнерах", "развёртыванием контейнеров"]
        {
            let response = index.search(query, &SearchOptions::default()).unwrap();
            assert!(!response.abstained, "{query}: {response:?}");
            assert_eq!(response.hits[0].path, "knowledge/containers.md");
            assert!(
                response.top_score < 36.0,
                "report would not reproduce old cutoff"
            );
        }
    }

    #[test]
    fn default_abstention_rejects_incidental_overlap() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();
        write_note(
            vault.path(),
            "knowledge/containers.md",
            "# Контейнеры\nРезервное копирование каталогов.",
        );
        write_note(
            vault.path(),
            "inbox/plant.md",
            "# Crops\nPlanting and caring for seedlings.",
        );
        let index = SearchIndex::open(idx_dir.path()).unwrap();
        index.sync(vault.path()).unwrap();
        let response = index
            .search(
                "контейнеры для миграции пингвинов",
                &SearchOptions::default(),
            )
            .unwrap();
        assert!(response.abstained);
        assert!(response.top_score > 0.0);
        assert!(response.hits.is_empty());
        let response = index
            .search(
                "резервным копированием контейнеров",
                &SearchOptions::default(),
            )
            .unwrap();
        assert_eq!(response.hits[0].path, "knowledge/containers.md");
        assert_eq!(response.evidence, Some(1.0));
    }

    #[test]
    fn increasing_the_result_limit_preserves_the_abstention_gate() {
        let vault = TempDir::new().unwrap();
        let index_dir = TempDir::new().unwrap();
        for word in ["artichoke", "bassoon", "harpsichord"] {
            for id in 0..24 {
                write_note(
                    vault.path(),
                    &format!("inbox/{word}-{id}.md"),
                    &format!("# {word}\n\n## {word} reference\n\n{word}."),
                );
            }
        }
        write_note(
            vault.path(),
            "inbox/catalog.md",
            "# Catalog\n\nEntries include an artichoke, a bassoon and a harpsichord.",
        );
        let index = SearchIndex::open(index_dir.path()).unwrap();
        index.sync(vault.path()).unwrap();

        for limit in [10, 100] {
            let result = index
                .search(
                    "artichoke bassoon harpsichord",
                    &SearchOptions {
                        limit,
                        ..SearchOptions::default()
                    },
                )
                .unwrap();
            assert!(result.abstained, "limit {limit}: {result:?}");
        }
    }

    #[test]
    fn incremental_sync_by_mtime_and_delete() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();

        write_note(vault.path(), "inbox/first.md", "# First\nalpha beta\n");
        write_note(vault.path(), "inbox/second.md", "# Second\ngamma delta\n");

        let index = SearchIndex::open(idx_dir.path()).unwrap();
        let s1 = index.sync(vault.path()).unwrap();
        assert_eq!(s1.indexed, 2);

        // Second sync with no changes should be a no-op.
        let s2 = index.sync(vault.path()).unwrap();
        assert_eq!(s2.indexed, 0);
        assert_eq!(s2.deleted, 0);
        assert_eq!(s2.unchanged, 2);

        // Modify first note and delete second note.
        thread::sleep(Duration::from_millis(20));
        write_note(vault.path(), "inbox/first.md", "# First\nepsilon zeta\n");
        fs::remove_file(vault.path().join("inbox/second.md")).unwrap();

        let s3 = index.sync(vault.path()).unwrap();
        assert_eq!(s3.indexed, 1);
        assert_eq!(s3.deleted, 1);
        assert_eq!(s3.total_docs, 1);

        let res = index.search("epsilon", &SearchOptions::default()).unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].path, "inbox/first.md");

        let gone = index.search("gamma", &SearchOptions::default()).unwrap();
        assert!(gone.hits.is_empty());
    }

    #[test]
    fn sync_finds_a_new_note_in_an_existing_directory() {
        for reopen in [false, true] {
            let vault = TempDir::new().unwrap();
            let index_dir = TempDir::new().unwrap();
            let mut index = SearchIndex::open(index_dir.path()).unwrap();
            write_note(vault.path(), "inbox/existing.md", "# Existing\n");
            assert_eq!(index.sync(vault.path()).unwrap().indexed, 1);
            assert_eq!(index.sync(vault.path()).unwrap().indexed, 0);

            write_note(vault.path(), "inbox/new.md", "# New\nquizzacious\n");
            if reopen {
                index = SearchIndex::open(index_dir.path()).unwrap();
            }
            let stats = index.sync(vault.path()).unwrap();
            assert_eq!((stats.indexed, stats.unchanged, stats.deleted), (1, 1, 0));
            let result = index
                .search("quizzacious", &SearchOptions::default())
                .unwrap();
            assert_eq!(result.hits[0].path, "inbox/new.md");
        }
    }

    #[test]
    fn noop_sync_observes_a_new_note_indexed_by_another_handle() {
        let vault = TempDir::new().unwrap();
        let index_dir = TempDir::new().unwrap();
        let index = SearchIndex::open(index_dir.path()).unwrap();
        write_note(vault.path(), "inbox/existing.md", "# Existing\n");
        index.sync(vault.path()).unwrap();
        let other = SearchIndex::open(index_dir.path()).unwrap();

        write_note(vault.path(), "inbox/new.md", "# New\nquizzacious\n");
        assert_eq!(other.sync(vault.path()).unwrap().indexed, 1);
        assert_eq!(index.sync(vault.path()).unwrap().indexed, 0);
        let result = index
            .search("quizzacious", &SearchOptions::default())
            .unwrap();
        assert_eq!(result.hits[0].path, "inbox/new.md");
    }

    #[test]
    fn sync_detects_in_place_edits_with_unchanged_directory_mtime() {
        let vault = TempDir::new().unwrap();
        let index_dir = TempDir::new().unwrap();
        let path = "inbox/existing.md";
        write_note(vault.path(), path, "# Existing\narachnid\n");
        let index = SearchIndex::open(index_dir.path()).unwrap();
        assert_eq!(index.sync(vault.path()).unwrap().indexed, 1);

        let directory = vault.path().join("inbox");
        let directory_mtime = fs::metadata(&directory).unwrap().modified().unwrap();
        let previous_mtime = fs::metadata(vault.path().join(path))
            .unwrap()
            .modified()
            .unwrap();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(vault.path().join(path))
            .unwrap();
        use std::io::Write;
        file.write_all(b"# Existing\nfernleaf\n").unwrap();
        file.set_modified(previous_mtime + Duration::from_secs(2))
            .unwrap();
        assert_eq!(
            fs::metadata(directory).unwrap().modified().unwrap(),
            directory_mtime
        );

        assert_eq!(index.sync(vault.path()).unwrap().indexed, 1);
        let edited = index.search("fernleaf", &SearchOptions::default()).unwrap();
        assert_eq!(edited.hits[0].path, path);
        let old = index.search("arachnid", &SearchOptions::default()).unwrap();
        assert!(old.hits.is_empty());
    }

    #[test]
    fn abstain_threshold_rejects_low_scores() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();

        write_note(vault.path(), "inbox/note.md", "# Note\nhello world\n");
        let index = SearchIndex::open(idx_dir.path()).unwrap();
        index.sync(vault.path()).unwrap();

        let hit = index
            .search(
                "hello",
                &SearchOptions {
                    limit: 5,
                    min_score: Some(0.0),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!hit.abstained);
        assert_eq!(hit.hits.len(), 1);

        let abstained = index
            .search(
                "hello",
                &SearchOptions {
                    limit: 5,
                    min_score: Some(hit.top_score + 1.0),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(abstained.abstained);
        assert!(abstained.hits.is_empty());
    }

    #[test]
    fn default_index_dir_stays_outside_vault() {
        let vault = TempDir::new().unwrap();
        let dir = default_index_dir(vault.path()).unwrap();
        assert!(!dir.starts_with(vault.path()));
    }

    #[test]
    fn corrupt_segment_is_wiped_and_rebuilt_on_open() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();

        write_note(
            vault.path(),
            "inbox/recovery.md",
            "# Recovery\nalpha omega\n",
        );
        {
            let index = SearchIndex::open(idx_dir.path()).unwrap();
            assert_eq!(index.sync(vault.path()).unwrap().indexed, 1);
        }

        // Corrupt every non-meta segment file inside tantivy/ so Index::open may pass
        // while segment reader initialization fails.
        let tantivy_dir = idx_dir.path().join("tantivy");
        let mut corrupted = 0usize;
        for entry in fs::read_dir(&tantivy_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() && path.file_name().and_then(|n| n.to_str()) != Some("meta.json") {
                fs::write(&path, b"corrupted-garbage-bytes").unwrap();
                corrupted += 1;
            }
        }
        assert!(corrupted > 0);

        // Opening must recover by wiping tantivy/ + meta.json instead of returning Err.
        let recovered = SearchIndex::open(idx_dir.path()).unwrap();
        let stats = recovered.sync(vault.path()).unwrap();
        assert_eq!(stats.indexed, 1);
        let res = recovered
            .search("alpha", &SearchOptions::default())
            .unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].path, "inbox/recovery.md");
    }

    #[test]
    fn lock_busy_is_reported_while_writer_holds_lock() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();

        write_note(vault.path(), "inbox/one.md", "# One\nhello world\n");
        let index_a = SearchIndex::open(idx_dir.path()).unwrap();
        index_a.sync(vault.path()).unwrap();

        // Hold an active IndexWriter lock on index_a while index_b tries to sync a new file.
        let _writer = index_a.index.writer::<TantivyDocument>(15_000_000).unwrap();
        write_note(vault.path(), "inbox/two.md", "# Two\nsecond note\n");

        let index_b = SearchIndex::open(idx_dir.path()).unwrap();
        let err = index_b.sync(vault.path()).unwrap_err();
        assert!(err.is_lock_busy(), "expected LockBusy, got: {err}");

        // Searching the existing index still succeeds while the lock is held.
        let res = index_b.search("hello", &SearchOptions::default()).unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].path, "inbox/one.md");
    }

    #[test]
    fn indexes_skills_and_schema_while_excluding_internal_and_opaque_dirs() {
        let vault = TempDir::new().unwrap();
        let idx_dir = TempDir::new().unwrap();

        write_note(
            vault.path(),
            "inbox/allowed.md",
            "# Allowed\nunique_token\n",
        );
        write_note(
            vault.path(),
            ".claude/skills/foo/SKILL.md",
            "# Skill\nunique_token\n",
        );
        write_note(
            vault.path(),
            "@Schema/README.md",
            "# Schema\nunique_token\n",
        );
        write_note(
            vault.path(),
            "@Schema/opaque-roots.json",
            r#"["state/opaque-tree"]"#,
        );
        write_note(
            vault.path(),
            "state/opaque-tree/hidden.md",
            "# Opaque\nunique_token\n",
        );
        write_note(
            vault.path(),
            "state/opaque-tree-guide.md",
            "# Guide\nunique_token\n",
        );
        write_note(vault.path(), ".git/info.md", "# Git\nunique_token\n");
        write_note(
            vault.path(),
            ".obsidian/workspace.md",
            "# Obsidian\nunique_token\n",
        );
        write_note(vault.path(), ".okilum/state.md", "# Okilum\nunique_token\n");
        write_note(
            vault.path(),
            ".claude/worktrees/wt/note.md",
            "# Worktree\nunique_token\n",
        );

        let index = SearchIndex::open(idx_dir.path()).unwrap();
        let stats = index.sync(vault.path()).unwrap();
        assert_eq!(stats.indexed, 4);

        let res = index
            .search(
                "unique_token",
                &SearchOptions {
                    limit: 10,
                    min_score: Some(0.0),
                    ..Default::default()
                },
            )
            .unwrap();
        let paths: Vec<&str> = res.hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths.len(), 4);
        assert!(paths.contains(&"inbox/allowed.md"));
        assert!(paths.contains(&".claude/skills/foo/SKILL.md"));
        assert!(paths.contains(&"@Schema/README.md"));
        assert!(paths.contains(&"state/opaque-tree-guide.md"));

        write_note(vault.path(), "@Schema/opaque-roots.json", "[]");
        assert_eq!(index.sync(vault.path()).unwrap().indexed, 1);
        write_note(
            vault.path(),
            "@Schema/opaque-roots.json",
            r#"["state/opaque-tree"]"#,
        );
        let stats = index.sync(vault.path()).unwrap();
        assert_eq!((stats.indexed, stats.deleted), (0, 1));
        assert!(index
            .search("opaque", &SearchOptions::default())
            .unwrap()
            .hits
            .iter()
            .all(|hit| hit.path != "state/opaque-tree/hidden.md"));
    }
}
