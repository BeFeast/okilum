use anyhow::{Context as _, Result};
use serde::Serialize;
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeSet, BinaryHeap, HashMap};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, RwLock};
use tantivy::collector::{Collector, Count, SegmentCollector, TopDocs};
use tantivy::query::{
    AllQuery, BooleanQuery, ConstScoreQuery, Occur, Query, QueryParser, QueryParserError,
    RangeQuery, Weight,
};
use tantivy::schema::{
    Field, FieldType, IndexRecordOption, JsonObjectOptions, Schema, TextFieldIndexing, TextOptions,
    Value, FAST, INDEXED, STORED, STRING, TEXT,
};
use tantivy::tokenizer::{TextAnalyzer, TokenStream};
use tantivy::Directory;
use tantivy::DocSet;
use tantivy::{
    doc, DocAddress, DocId, Index, Score, SegmentOrdinal, SegmentReader, TantivyDocument,
};

use crate::analyzer;
use crate::facets;
use crate::vault::{Resolution, Vault};

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub path: String,
    pub title: String,
    pub score: f32,
    /// Snippet with <b>..</b> around matched terms.
    pub snippet_html: String,
    /// Source-confirmed display context for the desktop palette. The existing
    /// reader/MCP response and jump-to-match HTML remain unchanged.
    #[serde(skip)]
    pub display_snippet: Option<crate::search_snippet::PlainSnippet>,
}

/// A caller-read, revision-checked document. Brain retrieval indexes bounded
/// source excerpts through the same schema/analyzer as the read-only Reader.
#[derive(Debug, Clone)]
pub struct SearchDocument {
    pub path: String,
    pub title: String,
    pub text: String,
}

/// A query the engine could not make sense of.
///
/// Separate from "no results" on purpose. The old code caught a parse failure,
/// stripped every non-alphanumeric character and retried, so `tag:widget`
/// against a schema with no tag field quietly became the words `tag` and
/// `widget` and returned confident nonsense — the reader could not tell a
/// filter that matched from a filter that had been thrown away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryError {
    /// What could not be understood, in the reader's own words.
    pub message: String,
    /// Present when the query named a field that does not exist.
    pub unknown_field: Option<String>,
    /// Every field this index actually has, so the caller can say so.
    pub known_fields: Vec<String>,
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for QueryError {}

/// Fields a reader is never meant to name directly: internal machinery.
const INTERNAL_FIELDS: [&str; 1] = ["path_id"];

/// Every schema field, so one place builds a document whether the index is
/// being created or a single note is being replaced.
#[derive(Clone, Copy)]
struct Fields {
    path: Field,
    /// The exact, untokenized path — what a hit reports and what a single-note
    /// delete keys on.
    path_id: Field,
    title: Field,
    body: Field,
    tag: Field,
    heading: Field,
    links: Field,
    fm: Field,
    date: Field,
}

impl Fields {
    fn from_schema(schema: &Schema) -> Result<Fields> {
        Ok(Fields {
            path: schema.get_field("path")?,
            path_id: schema.get_field("path_id")?,
            title: schema.get_field("title")?,
            body: schema.get_field("body")?,
            tag: schema.get_field("tag")?,
            heading: schema.get_field("heading")?,
            links: schema.get_field("links_to")?,
            fm: schema.get_field("frontmatter")?,
            date: schema.get_field("date")?,
        })
    }
}

const SESSION_PREFIX: &str = "okilum-search-session-";
const SESSION_LOCK: &str = ".in-use";

/// A private copy of a committed index for one Reader session. On Unix the
/// directory holds an advisory lock for its owner's whole lifetime, so a later
/// launch can tell an abandoned copy from one still in use.
struct SessionDir {
    #[allow(dead_code)] // Owned for its Drop, which removes the directory.
    dir: tempfile::TempDir,
    _lock: Option<std::fs::File>,
}

/// A copy younger than this is never reclaimed: between creating its lock file
/// and locking it, another Reader could otherwise take the lock and delete a
/// copy that is just being made.
#[cfg(unix)]
const SESSION_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(unix)]
fn hold_session(dir: &Path) -> Result<Option<std::fs::File>> {
    let path = dir.join(SESSION_LOCK);
    let file = std::fs::File::create(&path)
        .with_context(|| format!("Create search session lock {}", path.display()))?;
    if rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        // The lock only protects the copy from a later reclaim. Where locks are
        // unavailable (some FUSE or network folders), work without that
        // protection rather than failing the update. Never leave an unlocked
        // marker behind: a reclaimer would take it for an abandoned copy.
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    }
    Ok(Some(file))
}

#[cfg(not(unix))]
fn hold_session(_dir: &Path) -> Result<Option<std::fs::File>> {
    Ok(None)
}

struct CommittedSearcher {
    searcher: tantivy::Searcher,
    snapshot: Option<Arc<SnapshotCache>>,
    generation: u64,
    meta: Vec<u8>,
}

struct CachedReader {
    reader: tantivy::IndexReader,
    loaded_generation: u64,
    meta_bytes: Vec<u8>,
    snapshot: Option<Arc<SnapshotCache>>,
}

struct SegmentMeta {
    /// Encoded `name_date` per `DocId` (`u32::MAX` for undated, `YYYYMMDD` for dated).
    name_dates: Vec<u32>,
    /// True when every document in this segment is undated (`u32::MAX`).
    all_undated: bool,
    /// Position of each document's path among all live paths in this snapshot.
    path_ranks: Vec<u32>,
}

/// Per-reader-snapshot metadata derived once from the `path_id` inverted index
/// (no docstore decompression). Dropped automatically whenever the reader reloads.
struct SnapshotCache {
    segments: Vec<SegmentMeta>,
    seg_max_docs: Vec<u32>,
    /// All live `(path_id, DocAddress)` entries sorted by `(path_id, DocAddress)`.
    sorted_paths: Vec<(Box<str>, DocAddress)>,
    total_live_docs: usize,
    all_live_docs_have_path: bool,
    unique_paths: bool,
}

impl SnapshotCache {
    fn build(searcher: &tantivy::Searcher, f: Fields) -> Result<Self> {
        let seg_readers = searcher.segment_readers();
        let mut segments = Vec::with_capacity(seg_readers.len());
        let mut seg_max_docs = Vec::with_capacity(seg_readers.len());
        let mut sorted_paths: Vec<(Box<str>, DocAddress)> =
            Vec::with_capacity(searcher.num_docs() as usize);
        let mut total_live_with_path = 0usize;

        for (seg_ord, reader) in seg_readers.iter().enumerate() {
            let max_doc = reader.max_doc();
            seg_max_docs.push(max_doc);
            let mut name_dates = vec![u32::MAX; max_doc as usize];
            let mut seen = vec![false; max_doc as usize];
            let mut all_undated = true;
            let alive = reader.alive_bitset();
            let inv_idx = reader.inverted_index(f.path_id)?;
            let mut stream = inv_idx.terms().stream()?;
            let mut block_postings: Option<tantivy::postings::BlockSegmentPostings> = None;

            while let Some((term_bytes, term_info)) = stream.next() {
                let Ok(path) = std::str::from_utf8(term_bytes) else {
                    continue;
                };
                let postings = match &mut block_postings {
                    Some(bp) => {
                        inv_idx.reset_block_postings_from_terminfo(term_info, bp)?;
                        bp
                    }
                    None => {
                        block_postings = Some(inv_idx.read_block_postings_from_terminfo(
                            term_info,
                            IndexRecordOption::Basic,
                        )?);
                        block_postings.as_mut().unwrap()
                    }
                };
                let date_rank = crate::quick_open::name_date_rank(path);
                let mut boxed_path: Option<Box<str>> = None;
                let mut remaining = postings.doc_freq() as usize;
                while remaining > 0 {
                    let docs = postings.docs();
                    let count = docs.len().min(remaining);
                    if count == 0 {
                        break;
                    }
                    for &doc_id in &docs[..count] {
                        if doc_id == tantivy::TERMINATED {
                            remaining = 0;
                            break;
                        }
                        if alive.is_some_and(|bits| bits.is_deleted(doc_id)) {
                            continue;
                        }
                        let idx = doc_id as usize;
                        if idx < max_doc as usize {
                            if !seen[idx] {
                                seen[idx] = true;
                                total_live_with_path += 1;
                            }
                            name_dates[idx] = date_rank;
                            if date_rank != u32::MAX {
                                all_undated = false;
                            }
                        }
                        let key = boxed_path
                            .get_or_insert_with(|| Box::<str>::from(path))
                            .clone();
                        sorted_paths.push((key, DocAddress::new(seg_ord as u32, doc_id)));
                    }
                    remaining = remaining.saturating_sub(count);
                    if remaining > 0 {
                        postings.advance();
                    }
                }
            }

            segments.push(SegmentMeta {
                name_dates,
                all_undated,
                path_ranks: vec![u32::MAX; max_doc as usize],
            });
        }

        if seg_readers.len() > 1 {
            sorted_paths.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        }
        for (rank, (_, addr)) in sorted_paths.iter().enumerate() {
            segments[addr.segment_ord as usize].path_ranks[addr.doc_id as usize] = rank as u32;
        }
        let unique_paths = sorted_paths.windows(2).all(|w| w[0].0 != w[1].0);
        let all_live_docs_have_path = total_live_with_path == searcher.num_docs() as usize;
        Ok(Self {
            segments,
            seg_max_docs,
            sorted_paths,
            total_live_docs: total_live_with_path,
            all_live_docs_have_path,
            unique_paths,
        })
    }

    /// `(date_rank, path_rank)` of one document: the order of exact score ties.
    fn tie_rank(&self, addr: DocAddress) -> (u32, u32) {
        let doc = addr.doc_id as usize;
        self.segments
            .get(addr.segment_ord as usize)
            .map_or((u32::MAX, u32::MAX), |meta| {
                (
                    meta.name_dates.get(doc).copied().unwrap_or(u32::MAX),
                    meta.path_ranks.get(doc).copied().unwrap_or(u32::MAX),
                )
            })
    }

    fn resolve_path_filter(&self, paths: &[String]) -> PathFilter {
        if self.total_live_docs == 0 || paths.is_empty() {
            return PathFilter::None;
        }
        // Fast path: incoming `paths` is already sorted and matches every live
        // indexed document 1-for-1 (the common full-vault Search case).
        if self.unique_paths
            && self.all_live_docs_have_path
            && paths.len() == self.sorted_paths.len()
            && paths
                .iter()
                .zip(self.sorted_paths.iter())
                .all(|(p, (indexed, _))| p.as_str() == indexed.as_ref())
        {
            return PathFilter::All;
        }

        let mut bitsets: Vec<Vec<u64>> = self
            .seg_max_docs
            .iter()
            .map(|&max_doc| vec![0u64; (max_doc as usize).div_ceil(64)])
            .collect();
        let mut matched_docs = 0usize;
        let mut set_addr = |addr: DocAddress| {
            let word = &mut bitsets[addr.segment_ord as usize][(addr.doc_id as usize) >> 6];
            let mask = 1u64 << (addr.doc_id & 63);
            if (*word & mask) == 0 {
                *word |= mask;
                matched_docs += 1;
            }
        };

        // Small subset (e.g. Agent files or single-path scope): binary search
        // directly instead of scanning all indexed paths.
        if paths.len() <= 256 || paths.len().saturating_mul(16) < self.sorted_paths.len() {
            for path in paths {
                let target = path.as_str();
                let mut idx = self
                    .sorted_paths
                    .partition_point(|(indexed, _)| indexed.as_ref() < target);
                while idx < self.sorted_paths.len() && self.sorted_paths[idx].0.as_ref() == target {
                    set_addr(self.sorted_paths[idx].1);
                    idx += 1;
                }
            }
        } else if paths.windows(2).all(|w| w[0] <= w[1]) {
            let mut i = 0usize;
            let mut p = 0usize;
            while i < self.sorted_paths.len() && p < paths.len() {
                match self.sorted_paths[i].0.as_ref().cmp(paths[p].as_str()) {
                    Ordering::Less => i += 1,
                    Ordering::Greater => p += 1,
                    Ordering::Equal => {
                        set_addr(self.sorted_paths[i].1);
                        i += 1;
                    }
                }
            }
        } else {
            let mut sorted: Vec<&str> = paths.iter().map(String::as_str).collect();
            sorted.sort_unstable();
            let mut i = 0usize;
            let mut p = 0usize;
            while i < self.sorted_paths.len() && p < sorted.len() {
                match self.sorted_paths[i].0.as_ref().cmp(sorted[p]) {
                    Ordering::Less => i += 1,
                    Ordering::Greater => p += 1,
                    Ordering::Equal => {
                        set_addr(self.sorted_paths[i].1);
                        i += 1;
                    }
                }
            }
        }

        if matched_docs == 0 {
            PathFilter::None
        } else if self.all_live_docs_have_path && matched_docs == self.total_live_docs {
            PathFilter::All
        } else {
            PathFilter::Allowed(bitsets)
        }
    }
}

enum PathFilter {
    All,
    None,
    Allowed(Vec<Vec<u64>>),
}

#[derive(Clone, Copy, Debug)]
struct RankedDoc {
    score: f32,
    date_rank: u32,
    path_rank: u32,
    addr: DocAddress,
}

impl RankedDoc {
    /// Best-first total order: higher score first; on exact score ties, higher
    /// `date_rank` first (undated `u32::MAX` before dated, newer `YYYYMMDD`
    /// before older); then ascending path, as in Quick open. `DocAddress`
    /// depends on which indexing thread took a note and on later edits (#4387),
    /// so it only separates two documents with one path.
    #[inline]
    fn cmp_best_first(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| other.date_rank.cmp(&self.date_rank))
            .then_with(|| self.path_rank.cmp(&other.path_rank))
            .then_with(|| self.addr.cmp(&other.addr))
    }
}

impl PartialEq for RankedDoc {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_best_first(other).is_eq()
    }
}

impl Eq for RankedDoc {}

impl PartialOrd for RankedDoc {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedDoc {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_best_first(other)
    }
}

#[inline]
fn pruning_threshold(worst: &RankedDoc, max_boost: f32) -> Score {
    if !worst.score.is_finite() || worst.score <= 0.0 {
        return Score::MIN;
    }
    if max_boost == 1.0 {
        // Keep exact score ties alive: a later doc with a newer name date, an
        // undated name or an earlier path can displace `worst`.
        worst.score.next_down()
    } else {
        let mut t = (worst.score / max_boost).next_down();
        while t > 0.0 && (t * max_boost).total_cmp(&worst.score).is_ge() {
            t = t.next_down();
        }
        if t.is_finite() && t > 0.0 {
            t
        } else {
            Score::MIN
        }
    }
}

struct RankedCollector {
    limit: usize,
    plain_text: bool,
    now: i64,
    snapshot: Arc<SnapshotCache>,
    path_filter: Arc<PathFilter>,
}

struct RankedSegmentCollector {
    limit: usize,
    segment_ord: SegmentOrdinal,
    now: i64,
    dates_col: Option<tantivy::columnar::Column<tantivy::DateTime>>,
    snapshot: Arc<SnapshotCache>,
    path_filter: Arc<PathFilter>,
    heap: BinaryHeap<RankedDoc>,
}

impl SegmentCollector for RankedSegmentCollector {
    type Fruit = Vec<RankedDoc>;

    fn collect(&mut self, doc: DocId, raw_score: Score) {
        if self.limit == 0 {
            return;
        }
        let seg_idx = self.segment_ord as usize;
        if let PathFilter::Allowed(bits) = self.path_filter.as_ref() {
            let seg_bits = bits.get(seg_idx).map(Vec::as_slice).unwrap_or(&[]);
            if seg_bits.get((doc as usize) >> 6).copied().unwrap_or(0) & (1u64 << (doc & 63)) == 0 {
                return;
            }
        } else if matches!(self.path_filter.as_ref(), PathFilter::None) {
            return;
        }
        let score = if let Some(col) = &self.dates_col {
            let age_days = col
                .first(doc)
                .map(|date| (self.now - date.into_timestamp_secs()) as f32 / 86_400.0);
            raw_score * recency_factor(age_days)
        } else {
            raw_score
        };
        let addr = DocAddress::new(self.segment_ord, doc);
        let (date_rank, path_rank) = self.snapshot.tie_rank(addr);
        let cand = RankedDoc {
            score,
            date_rank,
            path_rank,
            addr,
        };
        if self.heap.len() < self.limit {
            self.heap.push(cand);
        } else if let Some(mut worst) = self.heap.peek_mut() {
            if cand.cmp_best_first(&worst).is_lt() {
                *worst = cand;
            }
        }
    }

    fn harvest(self) -> Self::Fruit {
        self.heap.into_vec()
    }
}

impl Collector for RankedCollector {
    type Fruit = Vec<RankedDoc>;
    type Child = RankedSegmentCollector;

    fn for_segment(
        &self,
        segment_local_id: SegmentOrdinal,
        segment: &SegmentReader,
    ) -> tantivy::Result<Self::Child> {
        let dates_col = self.segment_dates(segment);
        let cap = self.limit.min(segment.num_docs() as usize).min(1024);
        Ok(RankedSegmentCollector {
            limit: self.limit,
            segment_ord: segment_local_id,
            now: self.now,
            dates_col,
            snapshot: Arc::clone(&self.snapshot),
            path_filter: Arc::clone(&self.path_filter),
            heap: BinaryHeap::with_capacity(cap),
        })
    }

    fn requires_scoring(&self) -> bool {
        true
    }

    fn collect_segment(
        &self,
        weight: &dyn Weight,
        segment_ord: SegmentOrdinal,
        reader: &SegmentReader,
    ) -> tantivy::Result<Self::Fruit> {
        let limit = self.limit;
        if limit == 0 || matches!(self.path_filter.as_ref(), PathFilter::None) {
            return Ok(Vec::new());
        }
        let seg_idx = segment_ord as usize;
        let allowed_bits = match self.path_filter.as_ref() {
            PathFilter::All => None,
            PathFilter::None => return Ok(Vec::new()),
            PathFilter::Allowed(bits) => Some(bits.get(seg_idx).map(Vec::as_slice).unwrap_or(&[])),
        };
        let dates_col = self.segment_dates(reader);
        let max_boost = if dates_col.is_some() {
            1.0 + RECENCY_BOOST
        } else {
            1.0
        };
        let alive_bitset = reader.alive_bitset();
        let seg_meta = self.snapshot.segments.get(seg_idx);
        let name_dates = seg_meta.map(|m| m.name_dates.as_slice()).unwrap_or(&[]);
        let path_ranks = seg_meta.map(|m| m.path_ranks.as_slice()).unwrap_or(&[]);
        let all_undated = seg_meta.is_none_or(|m| m.all_undated);
        let cap = limit.min(reader.num_docs() as usize).min(1024);
        let mut heap: BinaryHeap<RankedDoc> = BinaryHeap::with_capacity(cap);
        let mut threshold = Score::MIN;
        let now = self.now;

        weight.for_each_pruning(Score::MIN, reader, &mut |doc, raw_score| {
            if alive_bitset.is_some_and(|alive| alive.is_deleted(doc)) {
                return threshold;
            }
            if let Some(bits) = allowed_bits {
                if bits.get((doc as usize) >> 6).copied().unwrap_or(0) & (1u64 << (doc & 63)) == 0 {
                    return threshold;
                }
            }
            let score = if let Some(col) = &dates_col {
                let age_days = col
                    .first(doc)
                    .map(|date| (now - date.into_timestamp_secs()) as f32 / 86_400.0);
                raw_score * recency_factor(age_days)
            } else {
                raw_score
            };
            let date_rank = if all_undated {
                u32::MAX
            } else {
                name_dates.get(doc as usize).copied().unwrap_or(u32::MAX)
            };
            let cand = RankedDoc {
                score,
                date_rank,
                path_rank: path_ranks.get(doc as usize).copied().unwrap_or(u32::MAX),
                addr: DocAddress::new(segment_ord, doc),
            };
            if heap.len() < limit {
                heap.push(cand);
                if heap.len() == limit {
                    threshold = pruning_threshold(heap.peek().unwrap(), max_boost);
                }
            } else {
                let mut updated = false;
                if let Some(mut worst) = heap.peek_mut() {
                    if cand.cmp_best_first(&worst).is_lt() {
                        *worst = cand;
                        updated = true;
                    }
                }
                if updated {
                    threshold = pruning_threshold(heap.peek().unwrap(), max_boost);
                }
            }
            threshold
        })?;

        Ok(heap.into_vec())
    }

    fn merge_fruits(&self, segment_fruits: Vec<Self::Fruit>) -> tantivy::Result<Self::Fruit> {
        if self.limit == 0 {
            return Ok(Vec::new());
        }
        let total: usize = segment_fruits.iter().map(Vec::len).sum();
        if total == 0 {
            return Ok(Vec::new());
        }
        if segment_fruits.len() == 1 {
            let mut only = segment_fruits.into_iter().next().unwrap();
            only.sort_unstable_by(RankedDoc::cmp_best_first);
            only.truncate(self.limit);
            return Ok(only);
        }
        let mut heap: BinaryHeap<RankedDoc> = BinaryHeap::with_capacity(self.limit.min(total));
        for fruit in segment_fruits {
            for doc in fruit {
                if heap.len() < self.limit {
                    heap.push(doc);
                } else if let Some(mut worst) = heap.peek_mut() {
                    if doc.cmp_best_first(&worst).is_lt() {
                        *worst = doc;
                    }
                }
            }
        }
        Ok(heap.into_sorted_vec())
    }
}

impl RankedCollector {
    fn segment_dates(
        &self,
        segment: &SegmentReader,
    ) -> Option<tantivy::columnar::Column<tantivy::DateTime>> {
        if !self.plain_text {
            return None;
        }
        segment.fast_fields().date("date").ok().filter(|col| {
            col.values.num_vals() > 0
                && col.max_value().into_timestamp_secs() > self.now - 31 * 86_400
                && col.min_value().into_timestamp_secs() < self.now + 2 * 86_400
        })
    }
}

pub struct Searcher {
    index: Index,
    f: Fields,
    /// Lazily opened: a read-only reader never pays for a writer, and a writer
    /// takes an exclusive lock on the index directory.
    writer: std::sync::Mutex<Option<tantivy::IndexWriter>>,
    /// Cached manual-reload reader + derived per-snapshot path/date metadata.
    /// Drops before `session` and `pin` so Windows file handles close before cleanup.
    reader: RwLock<Option<CachedReader>>,
    /// Incremented after every commit through this `Searcher` so the cached
    /// reader reloads synchronously before the very next query.
    commit_generation: AtomicU64,
    /// Drops after index, writer and reader so Windows handles close before cleanup.
    session: Option<SessionDir>,
    /// Caller-owned liveness pin for the directory this index was opened from.
    /// Drops last, after every index handle, so a collector never sees the
    /// directory unpinned while this searcher can still read it.
    pin: Option<Box<dyn std::any::Any + Send + Sync>>,
}

/// Fast drop-in equivalent of `tantivy::snippet::SnippetGenerator` for the
/// `okilum_bilingual` body field. Skips stemming and heap allocations on tokens
/// whose leading character cannot match any query term's stem, while matching
/// Tantivy's fragment scoring, tie-breaking, and minimal HTML escaping exactly.
struct FastSnippetGenerator {
    terms: HashMap<String, Score>,
    ascii_first_mask: u128,
    non_ascii_first: Vec<char>,
    allow_special_non_ascii: bool,
    analyzer: TextAnalyzer,
    max_num_chars: usize,
    cur_highlights: Vec<Range<usize>>,
    best_highlights: Vec<Range<usize>>,
}

impl FastSnippetGenerator {
    fn create(
        searcher: &tantivy::Searcher,
        query: &dyn Query,
        field: Field,
        max_num_chars: usize,
    ) -> tantivy::Result<Self> {
        let mut unique_terms: BTreeSet<&tantivy::Term> = BTreeSet::new();
        query.query_terms(&mut |term, _| {
            if term.field() == field {
                unique_terms.insert(term);
            }
        });
        let mut terms = HashMap::with_capacity(unique_terms.len());
        let mut ascii_first_mask = 0u128;
        let mut non_ascii_first = Vec::new();
        let mut allow_special_non_ascii = false;
        for term in unique_terms {
            let term_value = term.value();
            let Some(term_str) = term_value.as_str() else {
                continue;
            };
            let doc_freq = searcher.doc_freq(term)?;
            if doc_freq == 0 {
                continue;
            }
            let score = 1.0 / (1.0 + doc_freq as Score);
            let lower = if term_str.is_ascii() {
                term_str.to_ascii_lowercase()
            } else {
                term_str.to_lowercase()
            };
            if let Some(first) = lower.chars().next() {
                if first.is_ascii() {
                    let b = first as u8;
                    ascii_first_mask |= 1u128 << b;
                    if b == b'k' || b == b'i' {
                        allow_special_non_ascii = true;
                    }
                } else if !non_ascii_first.contains(&first) {
                    non_ascii_first.push(first);
                }
            }
            terms.insert(lower, score);
        }
        Ok(Self {
            terms,
            ascii_first_mask,
            non_ascii_first,
            allow_special_non_ascii,
            analyzer: analyzer::analyzer(),
            max_num_chars,
            cur_highlights: Vec::new(),
            best_highlights: Vec::new(),
        })
    }

    #[inline]
    fn may_match_first_char(&self, tok: &str) -> bool {
        let b0 = tok.as_bytes()[0];
        if b0 < 0x80 {
            (self.ascii_first_mask & (1u128 << b0.to_ascii_lowercase())) != 0
        } else {
            if self.allow_special_non_ascii {
                return true;
            }
            if self.non_ascii_first.is_empty() {
                return false;
            }
            let Some(c0) = tok.chars().next() else {
                return false;
            };
            if self.non_ascii_first.contains(&c0) {
                return true;
            }
            c0.to_lowercase()
                .next()
                .is_some_and(|lower| self.non_ascii_first.contains(&lower))
        }
    }

    fn snippet<'a>(&mut self, text: &'a str) -> (&'a str, String) {
        if self.terms.is_empty() || text.is_empty() {
            return ("", String::new());
        }
        self.cur_highlights.clear();
        self.best_highlights.clear();

        let mut best: Option<(Score, usize, usize)> = None;
        let mut cur_start = 0usize;
        let mut cur_stop = 0usize;
        let mut cur_score: Score = 0.0;

        let commit_fragment = |best: &mut Option<(Score, usize, usize)>,
                               best_hi: &mut Vec<Range<usize>>,
                               cur_hi: &mut Vec<Range<usize>>,
                               score: Score,
                               start: usize,
                               stop: usize| {
            if score <= 0.0 {
                return;
            }
            let better = match *best {
                None => true,
                Some((b_score, b_start, b_stop)) => match score.partial_cmp(&b_score) {
                    Some(Ordering::Greater) => true,
                    Some(Ordering::Equal) => (start, stop) < (b_start, b_stop),
                    _ => false,
                },
            };
            if better {
                *best = Some((score, start, stop));
                std::mem::swap(best_hi, cur_hi);
            }
        };

        let bytes = text.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        while i < len {
            let b = bytes[i];
            let is_alnum = if b < 0x80 {
                b.is_ascii_alphanumeric()
            } else {
                text[i..].chars().next().is_some_and(char::is_alphanumeric)
            };
            if !is_alnum {
                i += if b < 0x80 {
                    1
                } else {
                    text[i..].chars().next().map_or(1, char::len_utf8)
                };
                continue;
            }
            let offset_from = i;
            if b < 0x80 {
                i += 1;
            } else {
                i += text[i..].chars().next().map_or(1, char::len_utf8);
            }
            while i < len {
                let nb = bytes[i];
                if nb < 0x80 {
                    if !nb.is_ascii_alphanumeric() {
                        break;
                    }
                    i += 1;
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    if !ch.is_alphanumeric() {
                        break;
                    }
                    i += ch.len_utf8();
                }
            }
            let offset_to = i;
            // Matches `RemoveLongFilter::limit(40)` in `analyzer::analyzer()`.
            if offset_to - offset_from >= 40 {
                continue;
            }
            if offset_to - cur_start > self.max_num_chars {
                commit_fragment(
                    &mut best,
                    &mut self.best_highlights,
                    &mut self.cur_highlights,
                    cur_score,
                    cur_start,
                    cur_stop,
                );
                cur_start = offset_from;
                cur_score = 0.0;
                self.cur_highlights.clear();
            }
            cur_stop = offset_to;
            let tok = &text[offset_from..offset_to];
            if !self.may_match_first_char(tok) {
                continue;
            }
            let mut stream = self.analyzer.token_stream(tok);
            if stream.advance() {
                if let Some(&term_score) = self.terms.get(stream.token().text.as_str()) {
                    cur_score += term_score;
                    self.cur_highlights.push(offset_from..offset_to);
                }
            }
        }
        commit_fragment(
            &mut best,
            &mut self.best_highlights,
            &mut self.cur_highlights,
            cur_score,
            cur_start,
            cur_stop,
        );

        let Some((_, best_start, best_stop)) = best else {
            return ("", String::new());
        };
        let fragment = &text[best_start..best_stop];
        let mut html = String::with_capacity(fragment.len() + self.best_highlights.len() * 7);
        let mut cursor = best_start;
        for range in &self.best_highlights {
            if range.start > cursor {
                push_html_escaped(&mut html, &text[cursor..range.start]);
            }
            html.push_str("<b>");
            push_html_escaped(&mut html, &text[range.start..range.end]);
            html.push_str("</b>");
            cursor = range.end;
        }
        if cursor < best_stop {
            push_html_escaped(&mut html, &text[cursor..best_stop]);
        }
        (fragment, html)
    }
}

fn push_html_escaped(out: &mut String, s: &str) {
    let bytes = s.as_bytes();
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => "&quot;",
            b'&' => "&amp;",
            b'\'' => "&#x27;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            _ => continue,
        };
        if last < i {
            out.push_str(&s[last..i]);
        }
        out.push_str(esc);
        last = i + 1;
    }
    if last < s.len() {
        out.push_str(&s[last..]);
    }
}

/// How much of a body the snippet generator sees. Four times the snippet
/// length on either side of the first match is enough to pick a good fragment
/// and small enough that thirty of them cost nothing.
const SNIPPET_WINDOW: usize = 1500;

fn is_caseless_char(c: char) -> bool {
    (c.is_ascii() && !c.is_ascii_alphabetic())
        || matches!(
            c,
            '\u{0590}'..='\u{05FF}' // Hebrew
            | '\u{0600}'..='\u{06FF}' // Arabic
            | '\u{3040}'..='\u{30FF}' // Hiragana / Katakana
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
        )
}

fn is_simple_unicode_char(c: char) -> bool {
    c.is_ascii() || is_caseless_char(c) || matches!(c, 'а'..='я' | 'ё')
}

#[inline]
fn char_matches_simple_lower(body_ch: char, lower_ch: char) -> bool {
    body_ch == lower_ch
        || (body_ch.is_ascii_uppercase() && body_ch.to_ascii_lowercase() == lower_ch)
        || (('\u{0410}'..='\u{042F}').contains(&body_ch)
            && char::from_u32(body_ch as u32 + 0x20) == Some(lower_ch))
        || (body_ch == 'Ё' && lower_ch == 'ё')
}

enum PreparedNeedle {
    Ascii {
        bytes: Vec<u8>,
        first_lower: u8,
        first_upper: u8,
        /// True when `bytes` contains `'k'` or `'i'`, the only ASCII letters
        /// reachable by `str::to_lowercase()` from non-ASCII code points
        /// (`\u{212A}` Kelvin sign -> `k`, `\u{0130}` dotted capital I -> `i\u{0307}`).
        has_unicode_ascii_fold: bool,
    },
    Caseless {
        finder: Box<memchr::memmem::Finder<'static>>,
    },
    SimpleUnicode {
        chars: Vec<char>,
        lead_bytes: [u8; 2],
        lead_len: usize,
        lower: String,
        has_unicode_ascii_fold: bool,
    },
    General(String),
}

#[inline]
fn body_has_unicode_to_ascii_lowercase(body: &str) -> bool {
    !body.is_ascii() && (body.contains('\u{212A}') || body.contains('\u{0130}'))
}

fn find_via_lower_cache(
    body: &str,
    needle_lower: &str,
    lower_cache: &mut Option<String>,
) -> Option<usize> {
    let lower = lower_cache.get_or_insert_with(|| body.to_lowercase());
    let pos = lower.find(needle_lower)?;
    // Lowercasing can change byte lengths; translate back to source bytes.
    let mut lower_offset = 0;
    for (at, ch) in body.char_indices() {
        if lower_offset >= pos {
            return Some(at);
        }
        lower_offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    Some(body.len())
}

impl PreparedNeedle {
    fn new(lower: String) -> Self {
        if lower.is_ascii() {
            let bytes = lower.into_bytes();
            let first_lower = bytes[0];
            let first_upper = first_lower.to_ascii_uppercase();
            let has_unicode_ascii_fold = bytes.iter().any(|&b| b == b'k' || b == b'i');
            return Self::Ascii {
                bytes,
                first_lower,
                first_upper,
                has_unicode_ascii_fold,
            };
        }
        if lower.chars().all(is_caseless_char) {
            let finder = Box::new(memchr::memmem::Finder::new(lower.as_bytes()).into_owned());
            return Self::Caseless { finder };
        }
        if lower.chars().all(is_simple_unicode_char) {
            let chars: Vec<char> = lower.chars().collect();
            let first = chars[0];
            let (lead_bytes, lead_len) = if first.is_ascii() {
                let b = first as u8;
                let u = b.to_ascii_uppercase();
                if b == u {
                    ([b, b], 1)
                } else {
                    ([b, u], 2)
                }
            } else if matches!(first, 'а'..='я' | 'ё') {
                let mut enc = [0u8; 4];
                let b = first.encode_utf8(&mut enc).as_bytes()[0];
                if b == 0xD0 {
                    ([0xD0, 0xD0], 1)
                } else {
                    ([0xD0, b], 2)
                }
            } else {
                let mut enc = [0u8; 4];
                let b = first.encode_utf8(&mut enc).as_bytes()[0];
                ([b, b], 1)
            };
            let has_unicode_ascii_fold = chars.iter().any(|&c| c == 'k' || c == 'i');
            return Self::SimpleUnicode {
                chars,
                lead_bytes,
                lead_len,
                lower,
                has_unicode_ascii_fold,
            };
        }
        Self::General(lower)
    }

    fn find_in(&self, body: &str, lower_cache: &mut Option<String>) -> Option<usize> {
        match self {
            Self::Ascii {
                bytes,
                first_lower,
                first_upper,
                has_unicode_ascii_fold,
            } => {
                if *has_unicode_ascii_fold && body_has_unicode_to_ascii_lowercase(body) {
                    let needle = std::str::from_utf8(bytes).expect("ASCII needle");
                    return find_via_lower_cache(body, needle, lower_cache);
                }
                let hay = body.as_bytes();
                let n = bytes.len();
                if hay.len() < n {
                    return None;
                }
                let last_start = hay.len() - n;
                let mut pos = 0;
                while pos <= last_start {
                    let rel = if first_lower == first_upper {
                        memchr::memchr(*first_lower, &hay[pos..=last_start])
                    } else {
                        memchr::memchr2(*first_lower, *first_upper, &hay[pos..=last_start])
                    }?;
                    let at = pos + rel;
                    if hay[at + 1..at + n].eq_ignore_ascii_case(&bytes[1..]) {
                        return Some(at);
                    }
                    pos = at + 1;
                }
                None
            }
            Self::Caseless { finder } => finder.find(body.as_bytes()),
            Self::SimpleUnicode {
                chars,
                lead_bytes,
                lead_len,
                lower,
                has_unicode_ascii_fold,
            } => {
                if *has_unicode_ascii_fold && body_has_unicode_to_ascii_lowercase(body) {
                    return find_via_lower_cache(body, lower.as_str(), lower_cache);
                }
                let hay = body.as_bytes();
                let mut pos = 0;
                while pos < hay.len() {
                    let rel = if *lead_len == 1 {
                        memchr::memchr(lead_bytes[0], &hay[pos..])
                    } else {
                        memchr::memchr2(lead_bytes[0], lead_bytes[1], &hay[pos..])
                    }?;
                    let at = pos + rel;
                    if body.is_char_boundary(at) {
                        let mut body_chars = body[at..].chars();
                        let mut matched = true;
                        for &ec in chars {
                            match body_chars.next() {
                                Some(bc) if char_matches_simple_lower(bc, ec) => {}
                                _ => {
                                    matched = false;
                                    break;
                                }
                            }
                        }
                        if matched {
                            return Some(at);
                        }
                    }
                    pos = at + 1;
                }
                None
            }
            Self::General(needle) => find_via_lower_cache(body, needle.as_str(), lower_cache),
        }
    }
}

struct SnippetQuery {
    phrase: Option<PreparedNeedle>,
    terms: Vec<PreparedNeedle>,
}

impl SnippetQuery {
    fn from_query(query: &str) -> Self {
        let terms_lower: Vec<String> = query
            .split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|w| w.len() >= 2 && !w.contains(':'))
            .collect();
        let phrase = (terms_lower.len() >= 2).then(|| PreparedNeedle::new(terms_lower.join(" ")));
        let terms = terms_lower.into_iter().map(PreparedNeedle::new).collect();
        Self { phrase, terms }
    }
}

/// A `window`-byte slice of `body`, centred on the first occurrence of any of
/// `query` terms (case-insensitive), or the head of the body if none is found.
/// Always cut on char boundaries.
fn snippet_window(body: &str, query: &SnippetQuery, window: usize) -> std::ops::Range<usize> {
    if body.len() <= window {
        return 0..body.len();
    }
    let mut lower_cache = None;
    // Prefer the adjacent query words over an earlier isolated common term.
    // Keep their paragraph together so Tantivy can highlight the whole match.
    let phrase_hit = query
        .phrase
        .as_ref()
        .and_then(|p| p.find_in(body, &mut lower_cache));
    if let Some(original) = phrase_hit {
        let start = body[..original].rfind('\n').map_or(0, |at| at + 1);
        let end = body[original..]
            .find('\n')
            .map_or(body.len(), |at| original + at);
        if end - start <= window {
            return start..end;
        }
    }
    let hit = phrase_hit.or_else(|| {
        query
            .terms
            .iter()
            .filter_map(|t| t.find_in(body, &mut lower_cache))
            .min()
    });
    let start = match hit {
        Some(pos) => pos.saturating_sub(window / 2).min(body.len()),
        None => 0,
    };
    let mut start = start;
    while start > 0 && !body.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + window).min(body.len());
    while end < body.len() && !body.is_char_boundary(end) {
        end += 1;
    }
    start..end
}

/// Path split into searchable segments, so `path:archive` matches
/// `archive/gamma.md` without the caller writing a prefix query.
fn path_terms(rel: &str) -> String {
    rel.trim_end_matches(".md").replace(['/', '-', '_'], " ")
}

impl Searcher {
    fn from_parts(index: Index, f: Fields, writer: Option<tantivy::IndexWriter>) -> Self {
        Self {
            index,
            f,
            writer: std::sync::Mutex::new(writer),
            reader: RwLock::new(None),
            commit_generation: AtomicU64::new(0),
            session: None,
            pin: None,
        }
    }

    /// Finish all indexing and merge work before publishing an immutable build.
    /// Dropping an IndexWriter only joins indexing workers; merging can retain
    /// directory/file handles after drop, which prevents Windows directory moves.
    pub fn finish_build(mut self) -> Result<()> {
        *self
            .reader
            .get_mut()
            .map_err(|_| anyhow::anyhow!("index reader poisoned"))? = None;
        if let Some(writer) = self
            .writer
            .get_mut()
            .map_err(|_| anyhow::anyhow!("index writer poisoned"))?
            .take()
        {
            writer.wait_merging_threads()?;
        }
        Ok(())
    }

    /// Build (or rebuild) the persistent index from the vault.
    /// The caller exclusively owns this staging path and must finish previous
    /// searchers before reusing it; concurrent same-path rebuilds are unsupported.
    pub fn build(vault: &Vault, index_dir: &Path) -> Result<Searcher> {
        Self::build_cancellable(vault, index_dir, &mut |_| Ok(()))
    }

    /// Build in a caller-owned directory, checking cancellation between documents.
    pub fn build_cancellable(
        vault: &Vault,
        index_dir: &Path,
        checkpoint: &mut impl FnMut(usize) -> Result<()>,
    ) -> Result<Searcher> {
        let checkpoint = std::cell::RefCell::new(checkpoint);
        Self::build_with_checked(
            Some(index_dir),
            |fields| {
                vault
                    .notes
                    .iter()
                    .enumerate()
                    .filter_map(|(count, note)| {
                        if let Err(error) = checkpoint.borrow_mut()(count) {
                            return Some(Err(error));
                        }
                        // A full build has no earlier document to keep, so an
                        // unreadable note is left out. The scan that made
                        // `vault` read the same file and normally lists it in
                        // `vault.unreadable`; a note that broke between scan
                        // and build is only reported by its next update.
                        // okilum-core has no logger to send it to, and failing
                        // the build would cost every other note its search
                        // over one bad file.
                        Self::document_for(fields, vault, &note.path, &note.title)
                            .ok()
                            .flatten()
                            .map(Ok)
                    })
                    .collect()
            },
            &mut |count| checkpoint.borrow_mut()(count),
        )
    }

    /// Build the Reader index from the exact bytes used for its cache identity.
    /// The existing resolver supplies `links_to`, just as in `build`.
    pub fn build_snapshot(
        vault: &Vault,
        documents: &[SearchDocument],
        index_dir: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Searcher> {
        Self::build_snapshot_at(vault, documents, Some(index_dir), checkpoint)
    }

    /// Rebuildable fallback when the external disk cache cannot be written.
    pub fn build_snapshot_in_memory(
        vault: &Vault,
        documents: &[SearchDocument],
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Searcher> {
        Self::build_snapshot_at(vault, documents, None, checkpoint)
    }

    fn build_snapshot_at(
        vault: &Vault,
        documents: &[SearchDocument],
        index_dir: Option<&Path>,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Searcher> {
        let checkpoint = std::cell::RefCell::new(checkpoint);
        Self::build_with_checked(
            index_dir,
            |fields| {
                documents
                    .iter()
                    .filter(|doc| {
                        !crate::vault::service_path(Path::new(&doc.path))
                            && !vault.folders().asset_content(&doc.path)
                    })
                    .enumerate()
                    .map(|(count, doc)| {
                        checkpoint.borrow_mut()("Parsing searchable text", count)?;
                        Ok(Self::document_for_text(
                            fields, vault, &doc.path, &doc.title, &doc.text,
                        ))
                    })
                    .collect()
            },
            &mut |count| checkpoint.borrow_mut()("Writing search", count),
        )
    }

    /// Index already-read text without reopening canonical files. This lets a
    /// managed source owner enforce revision and no-symlink checks itself.
    pub fn build_documents(documents: &[SearchDocument], index_dir: &Path) -> Result<Searcher> {
        Self::build_with(index_dir, |fields| {
            Ok(documents
                .iter()
                .filter(|doc| {
                    !crate::vault::service_path(Path::new(&doc.path))
                        && !crate::vault_conventions::asset_content(&doc.path)
                })
                .map(|doc| Self::document_from_text(fields, &doc.path, &doc.title, &doc.text))
                .collect())
        })
    }

    fn build_with(
        index_dir: &Path,
        documents: impl FnOnce(Fields) -> Result<Vec<TantivyDocument>>,
    ) -> Result<Searcher> {
        Self::build_with_checked(Some(index_dir), documents, &mut |_| Ok(()))
    }

    fn build_with_checked(
        index_dir: Option<&Path>,
        documents: impl FnOnce(Fields) -> Result<Vec<TantivyDocument>>,
        checkpoint: &mut impl FnMut(usize) -> Result<()>,
    ) -> Result<Searcher> {
        checkpoint(0)?;
        let location = index_dir
            .map(crate::vault::display_path)
            .unwrap_or_else(|| "memory".into());
        if let Some(index_dir) = index_dir {
            if index_dir.exists() {
                // Detect a previous writer still active at this caller-owned path.
                // Release the probe before removing files (Windows locks are handles).
                // This probe is not a concurrency guard: the caller must exclude
                // new writers for the entire replacement (see build()).
                let directory = tantivy::directory::MmapDirectory::open(index_dir)?;
                drop(
                    directory
                        .acquire_lock(&tantivy::directory::INDEX_WRITER_LOCK)
                        .context("Cannot replace search staging while its writer is active")?,
                );
                std::fs::remove_dir_all(index_dir)
                    .with_context(|| format!("Remove owned search staging directory {location}"))?;
            }
            std::fs::create_dir_all(index_dir)
                .with_context(|| format!("Create search staging directory {location}"))?;
        }
        let mut schema = Schema::builder();
        // Prose fields go through the bilingual stemming analyzer; identifier
        // fields (paths, tags, links) keep the plain tokenizer — a stemmed tag
        // would turn `tag:archived` into a search for `archiv`.
        let stemmed = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(analyzer::TOKENIZER)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        );
        // `path` is indexed twice on purpose. The tokenized copy is what a
        // reader queries — `path:archive` should find a subtree, which an
        // untokenized field can never do. The exact copy keeps one term per
        // note, which is what a single-note update deletes on.
        schema.add_text_field("path", TEXT | STORED);
        schema.add_text_field("path_id", STRING | STORED);
        schema.add_text_field("title", stemmed.clone() | STORED);
        schema.add_text_field("body", stemmed.clone() | STORED);
        schema.add_text_field("tag", TEXT);
        schema.add_text_field("heading", stemmed);
        schema.add_text_field("links_to", TEXT);
        // Frontmatter as JSON, so `frontmatter.title:x` addresses one key rather
        // than matching any note that merely contains the word "title".
        //
        // Named for what the acceptance test asked for, which was written before
        // this existed. A shorter `fm` would have meant editing the spec to fit
        // the code — the wrong direction.
        schema.add_json_field(
            "frontmatter",
            JsonObjectOptions::from(TEXT).set_expand_dots_enabled(),
        );
        schema.add_date_field("date", INDEXED | FAST | STORED);
        let schema = schema.build();

        let index = match index_dir {
            Some(path) => Index::create_in_dir(path, schema)
                .with_context(|| format!("Create Tantivy index metadata in {location}"))?,
            None => Index::create_in_ram(schema),
        };
        index
            .tokenizers()
            .register(analyzer::TOKENIZER, analyzer::analyzer());
        let f = Fields::from_schema(&index.schema())?;
        let mut writer = index.writer(64_000_000).with_context(|| {
            format!("Open Tantivy writer and .tantivy-writer.lock in {location}")
        })?;
        let documents = documents(f)?;
        let count = documents.len();
        for (at, document) in documents.into_iter().enumerate() {
            checkpoint(at)?;
            writer
                .add_document(document)
                .with_context(|| format!("Write searchable document in {location}"))?;
        }
        checkpoint(count)?;
        writer
            .commit()
            .with_context(|| format!("Commit search segments and meta.json in {location}"))?;
        checkpoint(count)?;
        Ok(Self::from_parts(index, f, Some(writer)))
    }

    /// The index document for one note — the single place that knows how a
    /// note becomes fields. Both the full build and a single-note update go
    /// through here, so they cannot disagree about what gets indexed.
    ///
    /// `None` only when there is no note to index: the file is gone, or the
    /// path is a service file. Any other read failure is an error (#1933); a
    /// note that is on disk but unreadable right now is not a deletion.
    fn document_for(
        f: Fields,
        vault: &Vault,
        rel: &str,
        title: &str,
    ) -> Result<Option<TantivyDocument>> {
        if crate::vault::service_path(Path::new(rel)) || vault.folders().asset_content(rel) {
            return Ok(None);
        }
        match vault.read_note(rel) {
            Ok(raw) => Ok(Some(Self::document_for_text(f, vault, rel, title, &raw))),
            Err(error)
                if crate::note_symlink::unavailable_reason(&error)
                    == Some(crate::note_symlink::UnavailableNoteLink::OutsideVault)
                    || error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                        matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                        )
                    }) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn document_for_text(
        f: Fields,
        vault: &Vault,
        rel: &str,
        title: &str,
        raw: &str,
    ) -> TantivyDocument {
        let mut d = Self::document_from_text(f, rel, title, raw);
        // What this note links to, as the resolver actually decided it —
        // not re-derived here, or the index and the reader would disagree
        // about an ambiguous link.
        for target in Vault::outbound_links_in(raw) {
            match vault.resolve_from(&target, rel) {
                Resolution::Resolved { path } => d.add_text(f.links, &path),
                Resolution::Ambiguous { candidates } => {
                    for c in candidates {
                        d.add_text(f.links, &c);
                    }
                }
                Resolution::Unresolved => {}
            }
        }
        d
    }

    fn document_from_text(f: Fields, rel: &str, title: &str, raw: &str) -> TantivyDocument {
        let facets = facets::extract(raw);

        let mut d = doc!(
            f.path => path_terms(rel),
            f.path_id => rel.to_string(),
            f.title => title.to_string(),
            f.body => raw.to_owned(),
        );
        for t in &facets.tags {
            d.add_text(f.tag, t);
        }
        for h in &facets.headings {
            d.add_text(f.heading, h);
        }
        if !facets.frontmatter.is_empty() {
            let map: std::collections::BTreeMap<String, tantivy::schema::OwnedValue> = facets
                .frontmatter
                .iter()
                .map(|(k, v)| (k.clone(), tantivy::schema::OwnedValue::Str(v.clone())))
                .collect();
            d.add_object(f.fm, map);
        }
        if let Some(day) = &facets.date {
            if let Ok(dt) = time::Date::parse(
                day,
                &time::macros::format_description!("[year]-[month]-[day]"),
            ) {
                let odt = dt.with_hms(0, 0, 0).unwrap().assume_utc();
                d.add_date(f.date, tantivy::DateTime::from_utc(odt));
            }
        }
        d
    }

    /// Copy search bytes once per Reader session, never canonical sources or a
    /// completed generation. Call only on a worker with no concurrent writer.
    /// The copy lives in the system temp folder; prefer `fork_session_in`.
    pub fn fork_session(&self) -> Result<Self> {
        self.fork_session_with(None)
    }

    /// Like `fork_session`, but the copy lives under `parent` (the app cache).
    /// The system temp folder is often a RAM-backed tmpfs with a per-user quota
    /// that `df` does not show (#933), and a full copy of the index is too large
    /// to put there on every update.
    pub fn fork_session_in(&self, parent: &Path) -> Result<Self> {
        self.fork_session_with(Some(parent))
    }

    fn fork_session_with(&self, parent: Option<&Path>) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(SESSION_PREFIX);
        let directory = match parent {
            Some(parent) => {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Create search session folder {}", parent.display())
                })?;
                builder
                    .tempdir_in(parent)
                    .with_context(|| format!("Create search session in {}", parent.display()))?
            }
            None => builder
                .tempdir()
                .context("Create search session in the system temp folder")?,
        };
        let lock = hold_session(directory.path())?;
        self.copy_committed_to(directory.path())?;
        let mut fork = Self::open(directory.path())?;
        fork.session = Some(SessionDir {
            dir: directory,
            _lock: lock,
        });
        Ok(fork)
    }

    /// Remove session copies left behind by Readers that no longer run (crash,
    /// kill, power loss). A copy is reclaimed only when its lock can be taken,
    /// so one in use by another Reader is never touched, and only once its lock
    /// file is a minute old, so a copy still being made is not mistaken for an
    /// abandoned one. Copies without a lock file (made by older versions) are
    /// left alone. Returns how many were removed. Unix only; a no-op elsewhere.
    pub fn reclaim_abandoned_sessions(parent: &Path) -> usize {
        #[cfg(unix)]
        {
            let Ok(entries) = std::fs::read_dir(parent) else {
                return 0;
            };
            let mut removed = 0;
            for entry in entries.flatten() {
                let named = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(SESSION_PREFIX));
                // `DirEntry::file_type` does not follow symlinks.
                if !named || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let path = entry.path();
                let Ok(lock) = std::fs::File::open(path.join(SESSION_LOCK)) else {
                    continue;
                };
                let settled = lock
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|made| made.elapsed().ok())
                    .is_some_and(|age| age >= SESSION_GRACE);
                if !settled {
                    continue;
                }
                if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                    .is_err()
                {
                    continue;
                }
                if std::fs::remove_dir_all(&path).is_ok() {
                    removed += 1;
                }
            }
            removed
        }
        #[cfg(not(unix))]
        {
            let _ = parent;
            0
        }
    }

    /// Copy committed search files to a caller-owned fresh directory. No parsing
    /// or canonical note I/O; segment footers and metadata remain unchanged.
    pub fn copy_committed_to(&self, destination: &Path) -> Result<()> {
        // In-memory fallback/session indexes can still have merging workers.
        let writer = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("index writer poisoned"))?
            .take();
        if let Some(writer) = writer {
            writer.wait_merging_threads()?;
        }
        let managed = self.index.directory();
        let paths = managed.list_managed_files();
        for path in &paths {
            anyhow::ensure!(
                path.components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                    && path.components().count() == 1,
                "Invalid search segment identity"
            );
            if path == Path::new("meta.json") {
                continue;
            }
            // atomic_read preserves the segment footer; open_read strips it.
            let target = destination.join(path);
            // Committed segment files are immutable. Link them from the private
            // session so a checkpoint writes only new/changed segments. Metadata
            // is still copied below; no mutable index file is ever shared.
            let linked = self.session.as_ref().is_some_and(|session| {
                std::fs::hard_link(session.dir.path().join(path), &target).is_ok()
            });
            if !linked {
                std::fs::write(&target, managed.atomic_read(path)?)
                    .with_context(|| format!("Write search file {}", target.display()))?;
            }
        }
        let meta = destination.join("meta.json");
        std::fs::write(&meta, managed.atomic_read(Path::new("meta.json"))?)
            .with_context(|| format!("Write search file {}", meta.display()))?;
        let managed_list = destination.join(".managed.json");
        std::fs::write(&managed_list, serde_json::to_vec(&paths)?)
            .with_context(|| format!("Write search file {}", managed_list.display()))?;
        Ok(())
    }

    pub fn is_session(&self) -> bool {
        self.session.is_some()
    }

    /// Keep `pin` alive exactly as long as this searcher. Forks never inherit
    /// it: a session owns a private copy of the committed files.
    pub fn pinned(mut self, pin: impl std::any::Any + Send + Sync) -> Self {
        self.pin = Some(Box::new(pin));
        self
    }

    /// Commit exactly one source batch using already-read canonical bytes.
    pub fn update_snapshot_batch(
        &self,
        vault: &Vault,
        documents: &[SearchDocument],
        removed: &[String],
    ) -> Result<()> {
        let parsed: Vec<_> = documents
            .iter()
            .filter(|doc| !vault.folders().asset_content(&doc.path))
            .map(|document| {
                Self::document_for_text(
                    self.f,
                    vault,
                    &document.path,
                    &document.title,
                    &document.text,
                )
            })
            .collect();
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("index writer poisoned"))?;
        if guard.is_none() {
            // Reader batches are usually one document. Starting one worker per
            // CPU adds latency/memory without parallel source work to perform.
            *guard = Some(self.index.writer_with_num_threads(1, 32_000_000)?);
        }
        let writer = guard.as_mut().unwrap();
        let result = (|| -> Result<()> {
            for path in removed
                .iter()
                .map(String::as_str)
                .chain(documents.iter().map(|document| document.path.as_str()))
            {
                writer.delete_term(tantivy::Term::from_field_text(self.f.path_id, path));
            }
            for document in parsed {
                writer.add_document(document)?;
            }
            writer.commit()?;
            Ok(())
        })();
        if result.is_err() {
            writer.rollback()?;
        } else {
            self.commit_generation.fetch_add(1, AtomicOrdering::Release);
        }
        result
    }

    /// Re-index one note in place: delete whatever the index holds for `rel`,
    /// add the current file, commit. No rebuild, no rescan of the rest.
    ///
    /// This is what a file watcher calls on every save. At 3949 notes a full
    /// rebuild is 1.35 s — survivable once, not on every keystroke in an
    /// external editor.
    ///
    /// `vault` must already reflect the file on disk: resolution of the note's
    /// outbound links is read from it, and a stale scan would index stale
    /// links. Rescanning the vault is the caller's decision (#6), not this
    /// method's — a watcher knows which change it is reacting to.
    ///
    /// The note is read before the index is touched. A note that is on disk but
    /// cannot be read is an error and keeps its indexed document (#1933); only
    /// a missing file is removed.
    pub fn update_note(&self, vault: &Vault, rel: &str) -> Result<()> {
        let title = vault.note_title(rel);
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("index writer poisoned"))?;
        // Read under the lock: of two updates racing on one note, the one that
        // commits last must also be the one that read last, or the index keeps
        // the older bytes.
        let document = Self::document_for(self.f, vault, rel, &title)?;
        if guard.is_none() {
            *guard = Some(self.index.writer(32_000_000)?);
        }
        let writer = guard.as_mut().unwrap();
        // The writer is shared: a delete left staged by a failed add or commit
        // would be published by the next caller's commit. Roll back, as the
        // batch update does.
        let result = (|| -> Result<()> {
            writer.delete_term(tantivy::Term::from_field_text(self.f.path_id, rel));
            if let Some(document) = document {
                writer.add_document(document)?;
            }
            writer.commit()?;
            Ok(())
        })();
        if result.is_err() {
            writer.rollback()?;
        } else {
            self.commit_generation.fetch_add(1, AtomicOrdering::Release);
        }
        result
    }

    fn read_meta_bytes(&self) -> Vec<u8> {
        self.index
            .directory()
            .atomic_read(Path::new("meta.json"))
            .unwrap_or_default()
    }

    /// Returns a searcher viewing the latest committed generation, reusing the
    /// cached manual-reload `IndexReader` when neither `commit_generation` nor
    /// `meta.json` changed. Manual reload avoids background watch callbacks
    /// that can recreate `.tantivy-meta.lock` after `finish_build`.
    fn committed_searcher(&self) -> Result<CommittedSearcher> {
        let generation = self.commit_generation.load(AtomicOrdering::Acquire);
        let meta = self.read_meta_bytes();
        {
            let guard = self
                .reader
                .read()
                .map_err(|_| anyhow::anyhow!("index reader poisoned"))?;
            if let Some(cached) = guard.as_ref() {
                if cached.loaded_generation == generation && cached.meta_bytes == meta {
                    return Ok(CommittedSearcher {
                        searcher: cached.reader.searcher(),
                        snapshot: cached.snapshot.clone(),
                        generation,
                        meta,
                    });
                }
            }
        }
        let mut guard = self
            .reader
            .write()
            .map_err(|_| anyhow::anyhow!("index reader poisoned"))?;
        let target_gen = self.commit_generation.load(AtomicOrdering::Acquire);
        let target_meta = self.read_meta_bytes();
        match guard.as_mut() {
            Some(cached) => {
                if cached.loaded_generation != target_gen || cached.meta_bytes != target_meta {
                    cached.reader.reload()?;
                    cached.loaded_generation = target_gen;
                    cached.meta_bytes = target_meta.clone();
                    cached.snapshot = None;
                }
                Ok(CommittedSearcher {
                    searcher: cached.reader.searcher(),
                    snapshot: cached.snapshot.clone(),
                    generation: target_gen,
                    meta: target_meta,
                })
            }
            None => {
                let reader: tantivy::IndexReader = self
                    .index
                    .reader_builder()
                    .reload_policy(tantivy::ReloadPolicy::Manual)
                    .try_into()?;
                let searcher = reader.searcher();
                *guard = Some(CachedReader {
                    reader,
                    loaded_generation: target_gen,
                    meta_bytes: target_meta.clone(),
                    snapshot: None,
                });
                Ok(CommittedSearcher {
                    searcher,
                    snapshot: None,
                    generation: target_gen,
                    meta: target_meta,
                })
            }
        }
    }

    fn snapshot_cache(
        &self,
        searcher: &tantivy::Searcher,
        cached: Option<Arc<SnapshotCache>>,
        generation: u64,
        meta: &[u8],
    ) -> Result<Arc<SnapshotCache>> {
        if let Some(snapshot) = cached {
            return Ok(snapshot);
        }
        let built = Arc::new(SnapshotCache::build(searcher, self.f)?);
        if let Ok(mut guard) = self.reader.write() {
            if let Some(entry) = guard.as_mut() {
                if entry.loaded_generation == generation && entry.meta_bytes == meta {
                    entry.snapshot = Some(Arc::clone(&built));
                }
            }
        }
        Ok(built)
    }

    /// Why `rel` matched `query`: the engine's own scoring explanation, as text.
    ///
    /// `None` when the note is not a hit for that query at all. This is the
    /// difference between "the ranking is wrong" being an argument and being a
    /// shrug — a surprising order can now be read off the terms and fields that
    /// produced it.
    pub fn explain(&self, query: &str, rel: &str) -> Result<Option<String>> {
        let widened = Self::widen_bare_dates(query);
        let parsed = parse_stable(&self.parser(), &widened)
            .map_err(|e| anyhow::anyhow!("could not parse the query: {e}"))?;
        let searcher = self.committed_searcher()?.searcher;
        // Find the document address for this note by its exact path term.
        let by_path = tantivy::query::TermQuery::new(
            tantivy::Term::from_field_text(self.f.path_id, rel),
            tantivy::schema::IndexRecordOption::Basic,
        );
        let Some((_, addr)) = searcher
            .search(&by_path, &TopDocs::with_limit(1).order_by_score())?
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        // Build the weight against the SAME searcher the address came from.
        // `Query::explain` does this internally too, but going through the
        // weight directly lets a "does not match" come back as `None` instead
        // of tripping a docset assertion deep inside tantivy — which is what the
        // first version of this did.
        let weight = parsed.weight(tantivy::query::EnableScoring::enabled_from_searcher(
            &searcher,
        ))?;
        let segment = searcher.segment_reader(addr.segment_ord);
        // A weight explains only documents it matches; check first. Walk with
        // `advance`, not `seek`: `seek` requires the target to be at or beyond
        // the scorer's current doc, and a fresh scorer whose first match lies
        // past our doc trips tantivy's `debug_assert!(doc <= target)`.
        let mut scorer = weight.scorer(segment, 1.0)?;
        let mut doc = scorer.doc();
        while doc < addr.doc_id {
            doc = scorer.advance();
        }
        if doc != addr.doc_id {
            return Ok(None);
        }
        let lexical = weight.explain(segment, addr.doc_id)?;
        let lexical_score = scorer.score();
        // This diagnostic is called explicitly by CLI/MCP, not for result rows.
        // Build the ranked scorer separately: Tantivy's optional phrase weight
        // explanation can seek backwards for a missing clause and panic.
        let ranked = self.with_phrase_preference(parsed, query);
        let ranked_weight = ranked.weight(tantivy::query::EnableScoring::enabled_from_searcher(
            &searcher,
        ))?;
        let mut ranked_scorer = ranked_weight.scorer(segment, 1.0)?;
        while ranked_scorer.doc() < addr.doc_id {
            ranked_scorer.advance();
        }
        let score = ranked_scorer.score();
        let mut explanation = tantivy::query::Explanation::new(
            "lexical relevance plus adjacent phrase preference",
            score,
        );
        explanation.add_detail(lexical);
        explanation.add_detail(tantivy::query::Explanation::new(
            "adjacent phrase bonus",
            score - lexical_score,
        ));
        Ok(Some(explanation.to_pretty_json()))
    }

    /// Remove one note from the index. A deleted file has nothing to add back.
    pub fn remove_note(&self, rel: &str) -> Result<()> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("index writer poisoned"))?;
        if guard.is_none() {
            *guard = Some(self.index.writer(32_000_000)?);
        }
        let writer = guard.as_mut().unwrap();
        writer.delete_term(tantivy::Term::from_field_text(self.f.path_id, rel));
        writer.commit()?;
        self.commit_generation.fetch_add(1, AtomicOrdering::Release);
        Ok(())
    }

    /// Open an existing index (fast startup path).
    pub fn open(index_dir: &Path) -> Result<Searcher> {
        let index = Index::open_in_dir(index_dir)?;
        let schema = index.schema();
        let f = Fields::from_schema(&schema)?;
        anyhow::ensure!(
            matches!(schema.get_field_entry(f.body).field_type(), FieldType::Str(options)
                if options.get_indexing_options().is_some_and(|indexing| indexing.tokenizer() == analyzer::TOKENIZER)),
            "Search index predates the vault-contained source policy"
        );
        // The schema names the analyzer; the code has to supply it every time
        // the index is opened, or every stemmed query silently finds nothing.
        index
            .tokenizers()
            .register(analyzer::TOKENIZER, analyzer::analyzer());
        Ok(Self::from_parts(index, f, None))
    }

    /// Open if present, else build.
    pub fn open_or_build(vault: &Vault, index_dir: &Path) -> Result<Searcher> {
        if index_dir.join("meta.json").exists() {
            if let Ok(s) = Self::open(index_dir) {
                return Ok(s);
            }
        }
        Self::build(vault, index_dir)
    }

    fn parser(&self) -> QueryParser {
        let mut p = QueryParser::for_index(&self.index, vec![self.f.title, self.f.body]);
        p.set_field_boost(self.f.title, 3.0);
        // Space means AND, as it does in every search box a reader has used.
        // tantivy defaults to OR, which turns `path:archive widget` into
        // "in archive, OR mentions widget anywhere" — a filter that widens the
        // result instead of narrowing it is not a filter.
        p.set_conjunction_by_default();
        p
    }

    /// The parser with one edit of slack on the prose fields.
    ///
    /// Used only as a **fallback** when the exact query finds nothing. Fuzzy
    /// on every query was measured and rejected: it doubled p50 (10 -> 21 ms),
    /// pushed p99 into the gray band (26 -> 79 ms), and — worse — a fuzzy
    /// term query carries no exact term for the snippet generator or
    /// explain() to work from, so every snippet came back blank and every
    /// explanation lost the word that matched. Correctness capabilities C11
    /// and C12 broke to buy C8. A fallback keeps all three.
    ///
    /// Identifier fields stay exact: `tag:archive` fuzzing into `archived` is
    /// a different tag, and paths are exact by definition.
    fn fuzzy_parser(&self) -> QueryParser {
        let mut p = self.parser();
        p.set_field_fuzzy(self.f.title, false, 1, true);
        p.set_field_fuzzy(self.f.body, false, 1, true);
        p
    }

    /// The fields a query may name, read off the live schema.
    ///
    /// Derived, never hand-maintained: a hardcoded list drifts from the schema
    /// and then reports a real field as unknown — which is precisely the
    /// dishonesty this error path exists to remove. It did exactly that for
    /// `date` before this was fixed.
    pub fn queryable_fields(&self) -> Vec<String> {
        self.index
            .schema()
            .fields()
            .map(|(_, e)| e.name().to_string())
            .filter(|n| !INTERNAL_FIELDS.contains(&n.as_str()))
            .collect()
    }

    /// tantivy wants RFC 3339 for a date value; a reader writes
    /// `date:[2026-01-01 TO 2026-12-31]` or `date:2026-03-01`. Widen the bare
    /// form rather than making the reader learn the storage format.
    ///
    /// Only values of the `date` field (#1933). Anywhere else a date is text,
    /// and widened it tokenizes into `01t00` and `00z`, which no note contains:
    /// a daily note could not be found by its own name. Quoted text is a
    /// phrase, never a field, and is skipped whole.
    fn widen_bare_dates(query: &str) -> String {
        let bytes = query.as_bytes();
        let mut out = String::with_capacity(query.len());
        let mut last = 0;
        let mut at = 0;
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => at += 2,
                quote @ (b'"' | b'\'') => at = Self::past_quote(bytes, at + 1, quote),
                _ => match Self::date_value(query, at) {
                    Some(value) => {
                        out.push_str(&query[last..value.start]);
                        Self::widen_dates_in(&query[value.clone()], &mut out);
                        last = value.end;
                        at = value.end;
                    }
                    None => at += 1,
                },
            }
        }
        out.push_str(&query[last..]);
        out
    }

    /// The value of a `date` field whose name starts at `at`, if it does: bare,
    /// quoted, a `[…]`/`{…}` range, `>…`/`<=…`, `IN […]` or a `(…)` group. The
    /// name must start a term, so `frontmatter.date:` and `update:` stay other
    /// fields.
    fn date_value(query: &str, at: usize) -> Option<std::ops::Range<usize>> {
        let bytes = query.as_bytes();
        if !bytes[at..].starts_with(b"date") {
            return None;
        }
        let boundary =
            |i: usize| i == 0 || bytes[i - 1] == b'(' || bytes[i - 1].is_ascii_whitespace();
        // An occur sign (`-date:`, `+date:`) still starts the term.
        if !boundary(at) && !(matches!(bytes[at - 1], b'+' | b'-') && boundary(at - 1)) {
            return None;
        }
        let skip_space = |mut i: usize| {
            while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            i
        };
        let colon = skip_space(at + 4);
        if bytes.get(colon) != Some(&b':') {
            return None;
        }
        let start = skip_space(colon + 1);
        let end = match *bytes.get(start)? {
            b'[' | b'{' => Self::past_closing(bytes, start + 1, b"]}"),
            b'(' => Self::past_closing(bytes, start + 1, b")"),
            quote @ (b'"' | b'\'') => Self::past_quote(bytes, start + 1, quote),
            b'I' if bytes[start..].starts_with(b"IN")
                && bytes.get(start + 2).is_some_and(u8::is_ascii_whitespace) =>
            {
                Self::past_closing(bytes, start + 2, b"]")
            }
            first => {
                // `>=` and the like may be spaced from their bound.
                let bound = match first {
                    b'>' | b'<' => {
                        skip_space(start + 1 + usize::from(bytes.get(start + 1) == Some(&b'=')))
                    }
                    _ => start,
                };
                query[bound..]
                    .find(|c: char| c.is_whitespace() || c == ')')
                    .map_or(query.len(), |end| bound + end)
            }
        };
        Some(start..end)
    }

    /// Just past the unescaped `quote` that closes quoted text starting at
    /// `at`, or the end of the query when nothing closes it.
    fn past_quote(bytes: &[u8], mut at: usize, quote: u8) -> usize {
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => at += 2,
                byte if byte == quote => return at + 1,
                _ => at += 1,
            }
        }
        bytes.len()
    }

    /// Just past the first unescaped byte of `ends` at or after `at`, or the
    /// end of the query when there is none. Quoted text is skipped, and so is
    /// a nested group when the `)` closing a group is wanted.
    fn past_closing(bytes: &[u8], mut at: usize, ends: &[u8]) -> usize {
        let group = ends == b")";
        let mut depth = 0usize;
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => at += 2,
                quote @ (b'"' | b'\'') => at = Self::past_quote(bytes, at + 1, quote),
                b'(' if group => {
                    depth += 1;
                    at += 1;
                }
                b')' if group && depth > 0 => {
                    depth -= 1;
                    at += 1;
                }
                byte if ends.contains(&byte) => return at + 1,
                _ => at += 1,
            }
        }
        bytes.len()
    }

    /// Append the `date` value `value` with each bare `YYYY-MM-DD` widened to
    /// midnight UTC, in the form tantivy's grammar accepts where it stands.
    ///
    /// A range bound (`[A TO B]`, `{…}`, `>=A`) is a relaxed word that may hold
    /// `:` and may not be quoted, so it is widened as is. A term (the exact
    /// value, an `IN […]` element, a member of a `(…)` group) is a plain word
    /// that ends at `:`, so an unquoted `2026-03-01T00:00:00Z` does not parse
    /// there: it is quoted, as tantivy's own date terms are. A date already in
    /// quotes is widened inside them. Only a whole word that is exactly a date
    /// is touched, so a datetime or a longer number stays as typed.
    fn widen_dates_in(value: &str, out: &mut String) {
        const MIDNIGHT: &str = "T00:00:00Z";
        let bytes = value.as_bytes();
        let mut last = 0;
        let mut at = 0;
        // Inside `[…]`/`{…}` opened as a range, not as an `IN […]` set.
        let mut range = false;
        // Right after `>`, `>=`, `<` or `<=`: the next word is a bound.
        let mut bound = false;
        // The last word was `IN`, so the next `[` opens a set.
        let mut set_next = false;
        while at < bytes.len() {
            match bytes[at] {
                byte if byte.is_ascii_whitespace() => at += 1,
                quote @ (b'"' | b'\'') => {
                    let end = Self::past_quote(bytes, at + 1, quote);
                    let closed = end >= at + 2 && bytes[end - 1] == quote;
                    if closed && Self::is_bare_date(&value[at + 1..end - 1]) {
                        out.push_str(&value[last..end - 1]);
                        out.push_str(MIDNIGHT);
                        last = end - 1;
                    }
                    (bound, set_next) = (false, false);
                    at = end;
                }
                b'[' | b'{' => {
                    (range, bound, set_next) = (!set_next, false, false);
                    at += 1;
                }
                b']' | b'}' => {
                    range = false;
                    at += 1;
                }
                b'>' | b'<' => {
                    bound = true;
                    at += 1 + usize::from(bytes.get(at + 1) == Some(&b'='));
                }
                b'(' | b')' | b'^' => at += 1,
                sign => {
                    // A word, possibly behind an occur sign.
                    let start = at + usize::from(matches!(sign, b'+' | b'-'));
                    let mut end = start;
                    while end < bytes.len()
                        && !bytes[end].is_ascii_whitespace()
                        && !b"()[]{}\"'^".contains(&bytes[end])
                    {
                        end += if bytes[end] == b'\\' { 2 } else { 1 };
                    }
                    let end = end.min(bytes.len());
                    let word = &value[start..end];
                    if Self::is_bare_date(word) {
                        out.push_str(&value[last..start]);
                        let quote = if range || bound { "" } else { "\"" };
                        out.push_str(quote);
                        out.push_str(word);
                        out.push_str(MIDNIGHT);
                        out.push_str(quote);
                        last = end;
                    }
                    (bound, set_next) = (false, word == "IN");
                    at = end;
                }
            }
        }
        out.push_str(&value[last..]);
    }

    /// Exactly `YYYY-MM-DD`.
    fn is_bare_date(word: &str) -> bool {
        let bytes = word.as_bytes();
        bytes.len() == 10
            && bytes.iter().enumerate().all(|(at, byte)| match at {
                4 | 7 => *byte == b'-',
                _ => byte.is_ascii_digit(),
            })
    }

    /// Search, or say why the query could not be understood.
    ///
    /// A query naming a field this index does not have is an error, not an
    /// excuse to match on the words it was made of.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        self.search_scoped(query, limit, None)
    }

    /// Apply exact path ownership before ranking, not after a global top-N cut.
    pub fn search_in_paths(
        &self,
        query: &str,
        limit: usize,
        paths: &[String],
    ) -> Result<Vec<SearchHit>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        self.search_scoped(query, limit, Some(paths))
    }

    // Plain multiword queries remain conjunctive. A matching adjacent phrase
    // adds a length-independent bonus: a long note should not bury the exact
    // phrase behind short notes containing the same words far apart. Existing
    // positional postings support this without rebuilding the index.
    fn with_phrase_preference(&self, parsed: Box<dyn Query>, query: &str) -> Box<dyn Query> {
        use tantivy::query::PhraseQuery;
        // Field scopes, ranges, quotes, boosts, wildcards and unary/boolean
        // operators are syntax. Interior hyphens/apostrophes are ordinary text
        // and use the same tokenizer as their indexed source.
        if query_syntax(query) {
            return parsed;
        }
        let mut analyzer = analyzer::analyzer();
        let mut stream = analyzer.token_stream(query);
        let mut words = Vec::new();
        while stream.advance() {
            words.push(stream.token().text.clone());
        }
        if !(2..=8).contains(&words.len()) {
            return parsed;
        }
        let mut clauses = vec![(Occur::Must, parsed)];
        for (field, bonus) in [(self.f.body, 12.0), (self.f.title, 18.0)] {
            let terms = words
                .iter()
                .map(|word| tantivy::Term::from_field_text(field, word))
                .collect();
            clauses.push((
                Occur::Should,
                Box::new(ConstScoreQuery::new(
                    Box::new(PhraseQuery::new(terms)),
                    bonus,
                )),
            ));
        }
        Box::new(BooleanQuery::new(clauses))
    }

    fn search_scoped(
        &self,
        query: &str,
        limit: usize,
        paths: Option<&[String]>,
    ) -> Result<Vec<SearchHit>> {
        let widened = Self::widen_bare_dates(query);
        let parsed = match parse_stable(&self.parser(), &widened) {
            Ok(q) => q,
            Err(e) => {
                let known = self.queryable_fields();
                let msg = e.to_string();
                // `field:value` where the field is unknown. Reported by name so
                // the caller can suggest the real ones.
                let unknown = query
                    .split_whitespace()
                    .filter_map(|tok| tok.split_once(':').map(|(f, _)| f))
                    .map(|f| f.trim_start_matches(['-', '+', '(']))
                    .find(|f| {
                        !f.is_empty()
                            && !known.iter().any(|k| k == f)
                            && !f
                                .split_once('.')
                                .is_some_and(|(base, _)| known.iter().any(|k| k == base))
                    })
                    .map(str::to_string);
                let message = match &unknown {
                    Some(f) => {
                        format!(
                            "no field named `{f}` — this vault has: {}",
                            known.join(", ")
                        )
                    }
                    None => format!("could not parse the query: {msg}"),
                };
                return Err(QueryError {
                    message,
                    unknown_field: unknown,
                    known_fields: known,
                }
                .into());
            }
        };

        let CommittedSearcher {
            searcher,
            snapshot: cached_snapshot,
            generation,
            meta,
        } = self.committed_searcher()?;
        if limit == 0 || searcher.num_docs() == 0 {
            return Ok(Vec::new());
        }
        // Recency applies to plain text queries only (#3350): their score is
        // lexical alone. Syntax (`*`, field scopes, date ranges, a bare date
        // widened into a range) keeps the engine's scoring unchanged.
        let plain_text = !query_syntax(query) && widened == query;
        let ranked = self.with_phrase_preference(parsed.box_clone(), query);
        let scoped_syntax = paths.filter(|_| !plain_text);
        let top: Vec<(Score, DocAddress)> = if let Some(allowed_paths) = scoped_syntax {
            // Path-scoped syntax queries keep the exact original `TermSetQuery` +
            // `BooleanQuery` construction and `TopDocs` / `Count` collectors so
            // Tantivy's `*` handling and disjunction f32 accumulation order remain
            // bit-for-bit identical while still reusing the cached reader & snippets.
            let scope = |q: Box<dyn Query>| -> Box<dyn Query> {
                let filter: Box<dyn Query> = Box::new(tantivy::query::TermSetQuery::new(
                    allowed_paths
                        .iter()
                        .map(|p| tantivy::Term::from_field_text(self.f.path_id, p)),
                ));
                Box::new(tantivy::query::BooleanQuery::new(vec![
                    (tantivy::query::Occur::Must, q),
                    (tantivy::query::Occur::Must, filter),
                ]))
            };
            let ranked_hits = |q: &dyn Query| -> tantivy::Result<Vec<(Score, DocAddress)>> {
                let lookahead = limit
                    .saturating_add(1)
                    .min(usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX));
                let (top, count) = searcher
                    .search(q, &(TopDocs::with_limit(lookahead).order_by_score(), Count))?;
                if top.len() > limit
                    && top.len() < count
                    && top[limit - 1].0.total_cmp(&top[limit].0).is_eq()
                {
                    return searcher.search(q, &TopDocs::with_limit(count).order_by_score());
                }
                Ok(top)
            };
            let mut top = ranked_hits(&*scope(ranked))?;
            if top.is_empty() {
                if let Ok(fuzzy) = parse_stable(&self.fuzzy_parser(), &widened) {
                    top = ranked_hits(&*scope(fuzzy))?;
                }
            }
            if top.len() > limit && top[limit - 1].0.total_cmp(&top[limit].0).is_eq() {
                let cutoff = top[limit - 1].0;
                let first_tied = top.partition_point(|(s, _)| s.total_cmp(&cutoff).is_gt());
                let snapshot =
                    self.snapshot_cache(&searcher, cached_snapshot, generation, &meta)?;
                let mut tied: Vec<_> = top[first_tied..]
                    .iter()
                    .take_while(|(score, _)| score.total_cmp(&cutoff).is_eq())
                    .map(|&(_, addr)| {
                        let (date, path) = snapshot.tie_rank(addr);
                        (Reverse(date), path, addr)
                    })
                    .collect();
                tied.sort_unstable();
                for (hit, (_, _, addr)) in top[first_tied..limit].iter_mut().zip(tied) {
                    hit.1 = addr;
                }
            }
            top.truncate(limit);
            top
        } else {
            let snapshot = self.snapshot_cache(&searcher, cached_snapshot, generation, &meta)?;
            let path_filter = match paths {
                Some(paths) => match snapshot.resolve_path_filter(paths) {
                    PathFilter::None => return Ok(Vec::new()),
                    other => Arc::new(other),
                },
                None => Arc::new(PathFilter::All),
            };
            // Recency and name-date tie-breaking run inside a single Block-Max WAND
            // pass without `Count`, without a second search, and without stored-doc
            // reads for non-top-N documents (#3350).
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            let collector = RankedCollector {
                limit,
                plain_text,
                now,
                snapshot,
                path_filter,
            };
            let mut top = searcher.search(&*ranked, &collector)?;
            if top.is_empty() {
                // Nothing exact: allow one typo. The exact query is still what the
                // snippet generator highlights against, so a fuzzy hit shows the
                // word as written in the note rather than nothing at all.
                if let Ok(fuzzy) = parse_stable(&self.fuzzy_parser(), &widened) {
                    top = searcher.search(&*fuzzy, &collector)?;
                }
            }
            top.into_iter().map(|d| (d.score, d.addr)).collect()
        };
        if top.is_empty() {
            return Ok(Vec::new());
        }
        let mut snippets = FastSnippetGenerator::create(&searcher, &*parsed, self.f.body, 180)?;
        // Lowercased query words, for locating the snippet window. Stemming
        // is deliberately not applied here: the window only needs to land
        // near a match, and the generator does the precise highlighting.
        let snippet_query = SnippetQuery::from_query(query);
        let mut hits = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let retrieved: TantivyDocument = searcher.doc(addr)?;
            let path = retrieved
                .get_first(self.f.path_id)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let title = retrieved
                .get_first(self.f.title)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            // Snippet from a bounded window of the body, not the whole note.
            // Measured: search(term, 30) was 20 ms while search(term, 1) was
            // 0.27 ms — the cost was 30 notes' worth of full-body tokenizing
            // through the stemmer, some of them 130 KB, to pick 180 chars.
            // Prefer the adjacent query phrase's paragraph; otherwise centre
            // on the first available term, or fall back to the note head.
            let body = retrieved
                .get_first(self.f.body)
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let window_range = snippet_window(body, &snippet_query, SNIPPET_WINDOW);
            let window = &body[window_range.clone()];
            let (fragment, raw_html) = snippets.snippet(window);
            let html = source_confirmed_snippet_html(raw_html, fragment, window);
            let mut occurrences = window.match_indices(fragment);
            let start = occurrences.next().and_then(|(at, _)| {
                (occurrences.next().is_none()).then_some(window_range.start + at)
            });
            let display_snippet = Some(crate::search_snippet::source_snippet(&html, body, start));
            hits.push(SearchHit {
                path,
                title,
                score,
                snippet_html: html,
                display_snippet,
            });
        }
        if scoped_syntax.is_some() {
            // Exact score ties only: undated notes first, dated ones newest
            // first (#3350), then by path (#4387).
            hits.sort_by(|a, b| {
                b.score.total_cmp(&a.score).then_with(|| {
                    crate::quick_open::name_date(&a.path)
                        .map(Reverse)
                        .cmp(&crate::quick_open::name_date(&b.path).map(Reverse))
                        .then_with(|| a.path.cmp(&b.path))
                })
            });
        }
        Ok(hits)
    }
}

/// Parse `text` into a query whose scores do not depend on the index layout.
fn parse_stable(
    parser: &QueryParser,
    text: &str,
) -> std::result::Result<Box<dyn Query>, QueryParserError> {
    Ok(keep_constant_scores(&*parser.parse_query(text)?, true))
}

/// Give range and nested match-all clauses a score Tantivy cannot drop (#4387).
///
/// Such a clause adds a constant 1.0. In a segment where it matches every note
/// Tantivy uses an `AllScorer` for it, and `BooleanWeight` removes that scorer
/// together with its 1.0. Whether `zephyr date:[a TO b]` scored a note one
/// point higher thus depended on which notes shared its segment.
/// `ConstScoreQuery` matches the same notes and always adds the constant.
/// A query that is only `*` has no clause to lose and stays as it is.
fn keep_constant_scores(query: &dyn Query, root: bool) -> Box<dyn Query> {
    if let Some(boolean) = query.downcast_ref::<BooleanQuery>() {
        let clauses = boolean
            .clauses()
            .iter()
            .map(|(occur, clause)| match occur {
                // Excluding clauses never score.
                Occur::MustNot => (*occur, clause.box_clone()),
                _ => (*occur, keep_constant_scores(&**clause, false)),
            })
            .collect();
        return Box::new(BooleanQuery::with_minimum_required_clauses(
            clauses,
            boolean.get_minimum_number_should_match(),
        ));
    }
    if query.is::<RangeQuery>() || (!root && query.is::<AllQuery>()) {
        return Box::new(ConstScoreQuery::new(query.box_clone(), 1.0));
    }
    query.box_clone()
}

/// Largest share a fresh date adds to a note's score (#3350): enough to lift
/// a note written today above older notes of comparable relevance (a length
/// normalisation difference), never above a clearly better match.
const RECENCY_BOOST: f32 = 0.15;
/// Days over which the boost fades linearly to nothing.
const RECENCY_DAYS: f32 = 30.0;

/// Field scopes, ranges, quotes (double or single), boosts, wildcards and
/// unary/boolean operators are syntax. Interior hyphens/apostrophes are ordinary text and
/// use the same tokenizer as their indexed source.
fn query_syntax(query: &str) -> bool {
    query.chars().any(|c| "\"():[]{}^~*\\".contains(c))
        || query.split_whitespace().any(|word| {
            word.starts_with(['-', '+'])
                // The parser quotes a phrase with single quotes as well; an
                // apostrophe inside a word (O'Brien) stays ordinary text.
                || word.starts_with('\'')
                || word.ends_with('\'')
                || matches!(word, "AND" | "OR" | "NOT")
        })
}

/// Score multiplier for a note whose frontmatter date is `age_days` old.
/// Undated notes, old notes and unreadable dates keep their score.
fn recency_factor(age_days: Option<f32>) -> f32 {
    match age_days {
        // A date up to a day ahead is today in another time zone; a date
        // further ahead is a plan or a typo, not a fresh note.
        Some(age) if age.is_finite() && age >= -1.0 => {
            1.0 + RECENCY_BOOST * (1.0 - age.max(0.0) / RECENCY_DAYS).clamp(0.0, 1.0)
        }
        _ => 1.0,
    }
}

// Tantivy stops at token boundaries and can omit a closing URL delimiter.
// Restore it only from a unique source occurrence, never from a guessed link.
fn source_confirmed_snippet_html(mut html: String, fragment: &str, window: &str) -> String {
    if fragment.contains("](") && !fragment.is_empty() {
        let mut matches = window.match_indices(fragment);
        if let Some((start, _)) = matches.next() {
            if matches.next().is_none() && window[start + fragment.len()..].starts_with(')') {
                html.push(')');
            }
        }
    }
    html
}

#[cfg(all(test, unix))]
mod session_copy_tests {
    use super::*;

    fn searcher(index: &Path) -> Result<Searcher> {
        Searcher::build_documents(
            &[SearchDocument {
                path: "a.md".into(),
                title: "A".into(),
                text: "# A\n\nsessionprobe body".into(),
            }],
            index,
        )
    }

    /// #933: the session copy of the index lives under the caller's folder (the
    /// app cache), not the system temp folder, and a Reader that is still running
    /// is never reclaimed while an abandoned copy is.
    #[test]
    fn session_copy_lives_under_the_given_folder_and_only_abandoned_ones_are_reclaimed(
    ) -> Result<()> {
        let index = tempfile::tempdir()?;
        let parent = tempfile::tempdir()?;
        let sessions = parent.path().join("sessions");
        let live = searcher(index.path())?.fork_session_in(&sessions)?;
        assert!(live.is_session());
        assert_eq!(live.search("sessionprobe", 5)?.len(), 1);
        let ours: Vec<_> = std::fs::read_dir(&sessions)?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        assert_eq!(ours.len(), 1, "exactly one copy, under the given folder");
        // Age the live copy's lock file past the grace period, so that only its
        // held lock, not its age, keeps the reclaim away from it.
        std::fs::File::options()
            .write(true)
            .open(ours[0].join(SESSION_LOCK))?
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))?;

        // An abandoned copy (lock file present and old, no owner), a copy whose
        // lock file is fresh (one being made right now), and two lookalikes.
        let with_lock = |dir: &Path, seconds_old: u64| -> Result<()> {
            std::fs::create_dir_all(dir)?;
            let lock = dir.join(SESSION_LOCK);
            std::fs::write(&lock, b"")?;
            std::fs::File::options()
                .write(true)
                .open(&lock)?
                .set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(seconds_old),
                )?;
            Ok(())
        };
        let abandoned = sessions.join(format!("{SESSION_PREFIX}abandoned"));
        with_lock(&abandoned, 120)?;
        std::fs::write(abandoned.join("segment"), vec![0u8; 4096])?;
        let being_made = sessions.join(format!("{SESSION_PREFIX}being-made"));
        with_lock(&being_made, 5)?;
        let legacy = sessions.join(format!("{SESSION_PREFIX}legacy"));
        std::fs::create_dir_all(&legacy)?;
        std::fs::write(legacy.join("segment"), b"x")?;
        let unrelated = sessions.join("unrelated");
        std::fs::create_dir_all(&unrelated)?;

        assert_eq!(Searcher::reclaim_abandoned_sessions(&sessions), 1);
        assert!(!abandoned.exists(), "the abandoned copy is removed");
        assert!(ours[0].exists(), "a copy in use is never touched");
        assert!(being_made.exists(), "a copy still being made is left alone");
        assert!(legacy.exists(), "a copy without a lock file is left alone");
        assert!(unrelated.exists());
        assert_eq!(live.search("sessionprobe", 5)?.len(), 1);

        // Dropping the owner removes its copy, then there is nothing to reclaim.
        drop(live);
        assert!(!ours[0].exists());
        assert_eq!(Searcher::reclaim_abandoned_sessions(&sessions), 0);
        Ok(())
    }

    /// The failing step is named, so a log line is no longer just "os error 122".
    #[test]
    fn a_failed_session_copy_names_the_folder() -> Result<()> {
        let index = tempfile::tempdir()?;
        let blocker = tempfile::tempdir()?;
        let file = blocker.path().join("file");
        std::fs::write(&file, b"x")?;
        let error = searcher(index.path())?
            .fork_session_in(&file.join("sessions"))
            .err()
            .expect("a folder under a regular file cannot be created");
        assert!(
            format!("{error:#}").contains("Create search session folder"),
            "{error:#}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod hidden_link_context_tests {
    use super::*;
    use crate::search_snippet::plain_snippet;

    #[test]
    fn search_snippets_keep_hebrew_byte_marks_and_confirm_property_context() -> Result<()> {
        let index = tempfile::tempdir()?;
        let searcher = Searcher::build_documents(
            &[
                SearchDocument {
                    path: "he.md".into(),
                    title: "Hebrew".into(),
                    text: "# Hebrew\n\nEnglish שלום Russian проверка.".into(),
                },
                SearchDocument {
                    path: "property.md".into(),
                    title: "Property".into(),
                    text: "---\nqa_label: שלום\nupdated: 2026-10-08\n---\n# Title\nBody".into(),
                },
                SearchDocument {
                    path: "prose.md".into(),
                    title: "Prose".into(),
                    text: "qa_label: שלום".into(),
                },
            ],
            index.path(),
        )?;
        let hits = searcher.search("שלום", 10)?;
        assert_eq!(
            hits.len(),
            3,
            "actual engine acceptance, not manually marked HTML"
        );
        for hit in &hits {
            assert!(hit.snippet_html.contains("<b>שלום</b>"), "{hit:?}");
            let snippet = hit.display_snippet.as_ref().unwrap();
            if hit.path == "property.md" {
                assert!(!snippet.text.contains("qa_label"));
                let property = snippet.property_match.as_ref().unwrap();
                assert_eq!(property.text, "Property · Qa label: שלום");
                assert_eq!(&property.text[property.highlights[0].clone()], "שלום");
            } else {
                assert_eq!(&snippet.text[snippet.highlights[0].clone()], "שלום");
                assert!(snippet.property_match.is_none());
            }
        }
        let positive_control = searcher.search("проверка", 10)?;
        assert_eq!(positive_control.len(), 1);
        let snippet = positive_control[0].display_snippet.as_ref().unwrap();
        assert_eq!(&snippet.text[snippet.highlights[0].clone()], "проверка");
        let serialized = serde_json::to_string(&hits[0])?;
        assert!(
            !serialized.contains("display_snippet"),
            "existing reader/MCP response stays stable"
        );
        Ok(())
    }

    #[test]
    fn actual_search_marks_both_source_cuts_and_never_changes_canonical_text() -> Result<()> {
        let index = tempfile::tempdir()?;
        let text = format!("{} שלום {}", "intro ".repeat(350), "tail ".repeat(350));
        let searcher = Searcher::build_documents(
            &[SearchDocument {
                path: "long.md".into(),
                title: "Long".into(),
                text: text.clone(),
            }],
            index.path(),
        )?;
        let hit = searcher.search("שלום", 1)?.remove(0);
        let snippet = hit.display_snippet.unwrap();
        assert!(
            snippet.text.starts_with('…') && snippet.text.ends_with('…'),
            "{snippet:?}"
        );
        assert_eq!(&snippet.text[snippet.highlights[0].clone()], "שלום");
        assert_eq!(
            crate::quick_open::matched_text(&hit.snippet_html).as_deref(),
            Some("שלום")
        );
        Ok(())
    }

    #[test]
    fn actual_search_recovers_only_source_confirmed_url_delimiter() -> Result<()> {
        let index = tempfile::tempdir()?;
        let searcher = Searcher::build_documents(
            &[
                SearchDocument {
                    path: "valid.md".into(),
                    title: "Valid".into(),
                    text: "[example](https://example.test/зебраюпитер)".into(),
                },
                SearchDocument {
                    path: "malformed.md".into(),
                    title: "Malformed".into(),
                    text: "[example](ordinary зебраюпитер".into(),
                },
            ],
            index.path(),
        )?;
        let hits = searcher.search("зебраюпитер", 10)?;
        assert_eq!(hits.len(), 2);
        for hit in hits {
            let snippet = plain_snippet(&hit.snippet_html);
            if hit.path == "valid.md" {
                assert_eq!(snippet.text, "example");
                let context = snippet.hidden_match.expect("confirmed URL context");
                assert_eq!(&context.text[context.highlights[0].clone()], "зебраюпитер");
            } else {
                assert!(snippet.text.contains("ordinary зебраюпитер"));
                assert!(snippet.hidden_match.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn repeated_fragment_does_not_guess_which_source_continuation_applies() {
        let fragment = "[a](target";
        assert_eq!(
            source_confirmed_snippet_html(fragment.into(), fragment, "[a](target) [a](target"),
            fragment
        );
    }
}

#[cfg(test)]
mod date_query_tests {
    use super::Searcher;

    /// #1933: a bare date is widened only where it is a `date` value, and in a
    /// form tantivy's strict grammar parses there.
    #[test]
    fn only_values_of_the_date_field_are_widened() {
        let widen = Searcher::widen_bare_dates;
        for (query, widened) in [
            // Range and comparison bounds may not be quoted.
            (
                "date:[2026-01-01 TO 2026-12-31]",
                "date:[2026-01-01T00:00:00Z TO 2026-12-31T00:00:00Z]",
            ),
            (
                "date:{2026-01-01 TO *] plan",
                "date:{2026-01-01T00:00:00Z TO *] plan",
            ),
            (
                "plan date: >= 2026-03-01",
                "plan date: >= 2026-03-01T00:00:00Z",
            ),
            ("(-date:<2026-03-01)", "(-date:<2026-03-01T00:00:00Z)"),
            // A term ends at `:` unless it is quoted.
            ("date:2026-03-01", r#"date:"2026-03-01T00:00:00Z""#),
            (
                "-date:2026-03-01 plan",
                r#"-date:"2026-03-01T00:00:00Z" plan"#,
            ),
            (
                "date: IN [2026-03-01 2026-07-15]",
                r#"date: IN ["2026-03-01T00:00:00Z" "2026-07-15T00:00:00Z"]"#,
            ),
            (
                r#"date:IN ["2026-03-01"]"#,
                r#"date:IN ["2026-03-01T00:00:00Z"]"#,
            ),
            (
                "date:(2026-03-01 OR 2026-07-15) 2026-01-01",
                r#"date:("2026-03-01T00:00:00Z" OR "2026-07-15T00:00:00Z") 2026-01-01"#,
            ),
            (
                "date:((2026-03-01) OR [2026-07-01 TO 2026-08-01])",
                r#"date:(("2026-03-01T00:00:00Z") OR [2026-07-01T00:00:00Z TO 2026-08-01T00:00:00Z])"#,
            ),
            (
                r#"date:"2026-03-01" "date 2026-01-01""#,
                r#"date:"2026-03-01T00:00:00Z" "date 2026-01-01""#,
            ),
        ] {
            let got = widen(query);
            assert_eq!(got, widened, "{query}");
            assert!(
                tantivy::query_grammar::parse_query(&got).is_ok(),
                "tantivy cannot parse {got}"
            );
        }
        // Text, quotes, other fields, datetimes and longer numbers stay as typed.
        for query in [
            "2026-01-01",
            "\"2026-01-01\"",
            "path:2026-01-01",
            "frontmatter.date:2026-01-01",
            "update:2026-01-01",
            "\"due date:2026-01-01\"",
            "date:2026-03-01T10:00:00Z",
            "date:12026-01-01",
            "date:2026-01-012",
            "date:x2026-01-01",
        ] {
            assert_eq!(widen(query), query);
        }
    }
}

#[cfg(test)]
#[path = "search_lifecycle_tests.rs"]
mod lifecycle_tests;

#[cfg(test)]
mod recency_tests {
    use super::*;

    /// #3350: among exactly tied hits, an undated note keeps its place and
    /// dated notes list newest first.
    #[test]
    fn exact_ties_keep_undated_first_and_list_dated_newest_first() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [
            "reports/2026-09-09-older.md",
            "reports/summary.md",
            "reports/2026-11-28-newer.md",
        ];
        let documents: Vec<_> = paths
            .iter()
            .map(|path| SearchDocument {
                path: (*path).into(),
                title: "Report".into(),
                text: "zephyr coverage plan".into(),
            })
            .collect();
        let engine = Searcher::build_documents(&documents, dir.path())?;
        let hits = engine.search("zephyr", 3)?;
        assert!(
            hits.windows(2).all(|pair| pair[0].score == pair[1].score),
            "positive control: identical documents tie: {hits:?}"
        );
        let order: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(
            order,
            [
                "reports/summary.md",
                "reports/2026-11-28-newer.md",
                "reports/2026-09-09-older.md"
            ]
        );
        Ok(())
    }

    #[test]
    fn exact_ties_consider_dated_names_after_the_candidate_cut() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let newest = "reports/2026-11-28-newest.md";
        let documents: Vec<_> = (0..250)
            .map(|i| format!("reports/2026-09-09-older-{i}.md"))
            .chain([newest.to_string()])
            .map(|path| SearchDocument {
                path,
                title: "Report".into(),
                text: "zephyr coverage plan".into(),
            })
            .collect();
        // Use a single segment to give the newest note the last DocAddress
        // regardless of how many index workers this host normally starts.
        Searcher::build_documents(&[], dir.path())?.finish_build()?;
        let engine = Searcher::open(dir.path())?;
        let mut writer = engine.index.writer_with_num_threads(1, 32_000_000)?;
        for document in &documents {
            writer.add_document(Searcher::document_from_text(
                engine.f,
                &document.path,
                &document.title,
                &document.text,
            ))?;
        }
        writer.commit()?;
        writer.wait_merging_threads()?;
        let all = engine.search("zephyr", documents.len())?;
        assert_eq!(all.len(), documents.len());
        assert!(all.iter().all(|hit| hit.score == all[0].score));
        assert_eq!(all[0].path, newest);

        let paths = documents
            .into_iter()
            .map(|doc| doc.path)
            .collect::<Vec<_>>();
        for query in ["zephyr", "zephxr"] {
            let hits = engine.search_in_paths(query, 100, &paths)?;
            assert_eq!(hits.len(), 100);
            assert_eq!(hits[0].path, newest, "{query}");
        }
        Ok(())
    }

    #[test]
    fn recency_factor_fades_and_never_penalises() {
        assert_eq!(recency_factor(None), 1.0);
        assert_eq!(recency_factor(Some(f32::NAN)), 1.0);
        assert!((recency_factor(Some(0.0)) - 1.15).abs() < 1e-6);
        assert!((recency_factor(Some(-0.5)) - 1.15).abs() < 1e-6);
        assert_eq!(
            recency_factor(Some(-3.0)),
            1.0,
            "a date days ahead is no boost"
        );
        assert!((recency_factor(Some(15.0)) - 1.075).abs() < 1e-6);
        assert_eq!(recency_factor(Some(30.0)), 1.0);
        assert_eq!(recency_factor(Some(400.0)), 1.0);
    }

    /// #3350: a note dated yesterday lists above an older note of comparable
    /// relevance that the engine scores slightly higher, before the cut;
    /// a clearly better match stays first.
    #[test]
    fn a_fresh_note_rises_above_comparable_older_ones_before_the_cut() -> Result<()> {
        let now = time::OffsetDateTime::now_utc();
        let day = |days_ago: i64| (now - time::Duration::days(days_ago)).date().to_string();
        let (recent, old) = (day(1), day(80));
        let note = |date: &str, text: &str| format!("---\ncreated: {date}\n---\n{text}\n");
        let dir = tempfile::tempdir()?;
        let older = "reports/2026-09-09-older.md";
        let fresh = "reports/2026-11-28-fresh.md";
        let best = "reports/best.md";
        let documents = [
            (older, note(&old, "zephyr coverage plan for the month")),
            (
                fresh,
                note(&recent, "zephyr coverage plan for the month ahead now"),
            ),
            (best, "zephyr zephyr zephyr zephyr".to_string()),
        ]
        .map(|(path, text)| SearchDocument {
            path: path.into(),
            title: "Report".into(),
            text,
        });
        let engine = Searcher::build_documents(&documents, dir.path())?;
        let hits = engine.search("zephyr", 3)?;
        let order: Vec<_> = hits.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(order, [best, fresh, older], "{hits:?}");
        // The cut happens after the boost: one row is the fresh note's.
        assert_eq!(engine.search("zephyr", 2)?[1].path, fresh);
        // Search contents always passes the inventory: the path filter must
        // not lend the boost a constant to scale, so a clearly better match
        // (over twice the lexical score) keeps the first row.
        let all = [older, fresh, best].map(String::from);
        let scoped: Vec<_> = engine
            .search_in_paths("zephyr", 3, &all)?
            .into_iter()
            .map(|hit| hit.path)
            .collect();
        assert_eq!(scoped, [best, fresh, older]);
        assert_eq!(engine.search_in_paths("zephyr", 1, &all)?[0].path, best);
        // Syntax keeps the engine's scoring: no recency for a text query with
        // a date range (its constant clause would be scaled too) ...
        let range = format!(
            "zephyr date:[{}T00:00:00Z TO {}T00:00:00Z]",
            day(400),
            day(-2)
        );
        let ranged = engine.search_in_paths(&range, 3, &all)?;
        let order: Vec<_> = ranged.iter().map(|hit| hit.path.as_str()).collect();
        assert_eq!(order, [older, fresh], "{range}: {ranged:?}");
        // A quoted word is syntax in either quote style: no recency, and both
        // spellings rank alike.
        let quoted = |q: &str| -> Result<Vec<String>> {
            Ok(engine
                .search_in_paths(q, 3, &all)?
                .into_iter()
                .map(|hit| hit.path)
                .collect())
        };
        assert_eq!(quoted("'zephyr'")?, quoted("\"zephyr\"")?);
        assert_eq!(quoted("'zephyr'")?, [best, older, fresh]);
        assert!(!query_syntax("o'brien zephyr") && query_syntax("'zephyr plan'"));
        // ... and a match-all query keeps a positive score for every note.
        let everything = engine.search_in_paths("*", 3, &all)?;
        assert_eq!(everything.len(), 3);
        assert!(
            everything.iter().all(|hit| hit.score > 0.0),
            "{everything:?}"
        );
        // Positive control: without the date the shorter note wins.
        let dir = tempfile::tempdir()?;
        let undated = documents
            .iter()
            .map(|document| SearchDocument {
                text: document.text.replace(&recent, "x").replace(&old, "x"),
                ..document.clone()
            })
            .collect::<Vec<_>>();
        let engine = Searcher::build_documents(&undated, dir.path())?;
        let order: Vec<_> = engine
            .search("zephyr", 3)?
            .into_iter()
            .map(|hit| hit.path)
            .collect();
        assert_eq!(order, [best, older, fresh]);
        Ok(())
    }

    /// An index holding each inner list as one segment, in that order.
    fn segmented(dir: &Path, segments: &[Vec<SearchDocument>]) -> Result<Searcher> {
        Searcher::build_documents(&[], dir)?.finish_build()?;
        let engine = Searcher::open(dir)?;
        let mut writer = engine.index.writer_with_num_threads(1, 32_000_000)?;
        writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
        for segment in segments {
            for note in segment {
                writer.add_document(Searcher::document_from_text(
                    engine.f,
                    &note.path,
                    &note.title,
                    &note.text,
                ))?;
            }
            writer.commit()?;
        }
        writer.wait_merging_threads()?;
        assert_eq!(
            engine
                .committed_searcher()?
                .searcher
                .segment_readers()
                .len(),
            segments.len()
        );
        Ok(engine)
    }

    /// #4387: a full build spreads notes over segments by indexing thread, and
    /// a save moves a note to another one. Neither may change scores or order.
    #[test]
    fn scores_and_order_do_not_depend_on_which_notes_share_a_segment() -> Result<()> {
        let note = |path: &str, text: &str| SearchDocument {
            path: path.into(),
            title: "Report".into(),
            text: text.into(),
        };
        let older = note(
            "older.md",
            "---\ncreated: 2026-01-10\n---\nzephyr coverage plan for the month\n",
        );
        let fresh = note(
            "fresh.md",
            "---\ncreated: 2026-02-10\n---\nzephyr coverage plan for the month ahead now\n",
        );
        let undated = note("undated.md", "zephyr zephyr zephyr zephyr");
        let paths = ["fresh.md", "older.md", "undated.md"].map(String::from);
        // A segment holding only dated notes is the one the range covers whole.
        let layouts = [
            vec![vec![older.clone(), fresh.clone(), undated.clone()]],
            vec![vec![older.clone()], vec![fresh.clone(), undated.clone()]],
            vec![vec![fresh.clone()], vec![older.clone(), undated.clone()]],
            vec![vec![undated.clone()], vec![fresh.clone(), older.clone()]],
            vec![vec![fresh], vec![undated], vec![older]],
        ];
        let cases = [
            (
                "zephyr date:[2026-01-01 TO 2026-12-31]",
                &["older.md", "fresh.md"][..],
            ),
            ("date:[2026-01-01 TO 2026-12-31]", &["fresh.md", "older.md"]),
            (
                "+zephyr date:[2026-01-01 TO 2026-12-31]",
                &["older.md", "fresh.md"],
            ),
            (
                "zephyr AND (* OR date:[2026-02-01 TO 2026-12-31])",
                &["fresh.md", "undated.md", "older.md"],
            ),
            ("*", &["fresh.md", "older.md", "undated.md"]),
        ];
        let mut scores = HashMap::new();
        for (at, layout) in layouts.iter().enumerate() {
            let dir = tempfile::tempdir()?;
            let engine = segmented(dir.path(), layout)?;
            for (query, expected) in cases {
                for scoped in [false, true] {
                    let hits = if scoped {
                        engine.search_in_paths(query, 3, &paths)?
                    } else {
                        engine.search(query, 3)?
                    };
                    let found: Vec<_> = hits.into_iter().map(|hit| (hit.path, hit.score)).collect();
                    let order: Vec<_> = found.iter().map(|(path, _)| path.as_str()).collect();
                    let case = format!("{query}, layout {at}, scoped {scoped}");
                    assert_eq!(order, expected, "{case}: {found:?}");
                    let first = scores
                        .entry((query, scoped))
                        .or_insert_with(|| found.clone());
                    assert_eq!(&found, first, "{case}");
                }
            }
        }
        Ok(())
    }

    /// #4387: exact ties list by path, before the cut, whatever order the
    /// notes were indexed in.
    #[test]
    fn exact_ties_list_by_path_in_any_index_order() -> Result<()> {
        let names: Vec<_> = (0..40).map(|i| format!("notes/tie-{i:02}.md")).collect();
        let notes = |paths: &mut dyn Iterator<Item = &String>| -> Vec<SearchDocument> {
            paths
                .map(|path| SearchDocument {
                    path: path.clone(),
                    title: "Tie".into(),
                    text: "uniformtiebody exactmatch".into(),
                })
                .collect()
        };
        let layouts = [
            vec![notes(&mut names.iter())],
            vec![notes(&mut names.iter().rev())],
            vec![
                notes(&mut names.iter().skip(1).step_by(2)),
                notes(&mut names.iter().step_by(2)),
            ],
        ];
        for (at, layout) in layouts.iter().enumerate() {
            let dir = tempfile::tempdir()?;
            let engine = segmented(dir.path(), layout)?;
            // Plain text, syntax, match-all and the one-typo fallback.
            for query in [
                "uniformtiebody",
                "body:uniformtiebody",
                "*",
                "uniformtiebodx",
            ] {
                for limit in [5, 40] {
                    for scoped in [false, true] {
                        let hits = if scoped {
                            engine.search_in_paths(query, limit, &names)?
                        } else {
                            engine.search(query, limit)?
                        };
                        assert!(hits.iter().all(|hit| hit.score == hits[0].score));
                        let order: Vec<_> = hits.into_iter().map(|hit| hit.path).collect();
                        assert_eq!(
                            order,
                            names[..limit],
                            "{query}, layout {at}, limit {limit}, scoped {scoped}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn cached_reader_reloads_on_every_commit_and_removal() -> Result<()> {
        let work = tempfile::tempdir()?;
        let vault_root = work.path().join("vault");
        let index_dir = work.path().join("index");
        std::fs::create_dir_all(&vault_root)?;
        std::fs::write(vault_root.join("alpha.md"), "# Alpha\n\ninitialtoken\n")?;
        std::fs::write(vault_root.join("beta.md"), "# Beta\n\nkeepme\n")?;

        let vault = Vault::scan(&vault_root)?;
        let searcher = Searcher::build(&vault, &index_dir)?;

        // First search populates the cached manual-reload IndexReader and snapshot.
        let initial = searcher.search("initialtoken", 10)?;
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].path, "alpha.md");
        assert!(searcher.search("freshword", 10)?.is_empty());

        // 1. Update an existing note and add a new note via `update_note`.
        std::fs::write(vault_root.join("alpha.md"), "# Alpha\n\nfreshword\n")?;
        std::fs::write(vault_root.join("gamma.md"), "# Gamma\n\ngammaunique\n")?;
        let vault = Vault::scan(&vault_root)?;
        searcher.update_note(&vault, "alpha.md")?;
        searcher.update_note(&vault, "gamma.md")?;

        // Very next search must see both updates and drop the replaced term.
        assert!(searcher.search("initialtoken", 10)?.is_empty());
        let updated = searcher.search("freshword", 10)?;
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].path, "alpha.md");
        let added = searcher.search_in_paths(
            "gammaunique",
            10,
            &["alpha.md".into(), "beta.md".into(), "gamma.md".into()],
        )?;
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].path, "gamma.md");

        // 2. Remove a note via `remove_note` -> disappears on very next search.
        searcher.remove_note("gamma.md")?;
        assert!(searcher.search("gammaunique", 10)?.is_empty());
        assert!(searcher
            .search_in_paths("gammaunique", 10, &["gamma.md".into()])?
            .is_empty());

        // 3. Batch update adds a note and removes another -> reflected immediately.
        searcher.update_snapshot_batch(
            &vault,
            &[SearchDocument {
                path: "delta.md".into(),
                title: "Delta".into(),
                text: "# Delta\n\nbatchtoken\n".into(),
            }],
            &["beta.md".into()],
        )?;
        assert!(searcher.search("keepme", 10)?.is_empty());
        let batch_hits =
            searcher.search_in_paths("batchtoken", 10, &["alpha.md".into(), "delta.md".into()])?;
        assert_eq!(batch_hits.len(), 1);
        assert_eq!(batch_hits[0].path, "delta.md");

        // 4. External commit on the same directory reloads on the next search.
        searcher.finish_build()?;
        let opened = Searcher::open(&index_dir)?;
        assert_eq!(opened.search("batchtoken", 10)?.len(), 1);
        assert!(opened.search("externalcommitword", 10)?.is_empty());
        let mut ext_writer = opened.index.writer_with_num_threads(1, 32_000_000)?;
        ext_writer.add_document(Searcher::document_from_text(
            opened.f,
            "epsilon.md",
            "Epsilon",
            "externalcommitword",
        ))?;
        ext_writer.commit()?;
        ext_writer.wait_merging_threads()?;
        let ext_hits = opened.search("externalcommitword", 10)?;
        assert_eq!(ext_hits.len(), 1);
        assert_eq!(ext_hits[0].path, "epsilon.md");
        Ok(())
    }

    #[test]
    fn tied_scores_preserve_exact_name_date_and_path_order_across_segments() -> Result<()> {
        let dir = tempfile::tempdir()?;
        Searcher::build_documents(&[], dir.path())?.finish_build()?;
        let engine = Searcher::open(dir.path())?;
        let mut writer = engine.index.writer_with_num_threads(1, 32_000_000)?;
        let add_doc = |writer: &mut tantivy::IndexWriter, path: &str| -> Result<()> {
            writer.add_document(Searcher::document_from_text(
                engine.f,
                path,
                "Tie",
                "uniformtiebody exactmatch",
            ))?;
            Ok(())
        };

        // Segment 0: older dated notes plus one undated note late in the segment.
        for i in 0..120 {
            add_doc(&mut writer, &format!("reports/2026-01-01-old-{i:03}.md"))?;
        }
        add_doc(&mut writer, "reports/2026-06-15-mid-a.md")?;
        add_doc(&mut writer, "reports/0000-00-00-zero.md")?;
        add_doc(&mut writer, "reports/undated-seg0-a.md")?;
        add_doc(&mut writer, "reports/undated-seg0-b.md")?;
        writer.commit()?;

        // Segment 1: newer dated notes plus another undated note.
        for i in 0..120 {
            add_doc(&mut writer, &format!("reports/2026-02-02-old-{i:03}.md"))?;
        }
        add_doc(&mut writer, "reports/2026-06-15-mid-b.md")?;
        add_doc(&mut writer, "reports/2026-12-01-newest.md")?;
        add_doc(&mut writer, "reports/undated-seg1.md")?;
        writer.commit()?;
        writer.wait_merging_threads()?;

        let expected_top = [
            "reports/undated-seg0-a.md",
            "reports/undated-seg0-b.md",
            "reports/undated-seg1.md",
            "reports/2026-12-01-newest.md",
            "reports/2026-06-15-mid-a.md",
            "reports/2026-06-15-mid-b.md",
        ];

        // Unscoped search with a tight cutoff well below total tied docs.
        let hits = engine.search("uniformtiebody", expected_top.len())?;
        assert!(hits.windows(2).all(|w| w[0].score == w[1].score));
        let got: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(got, expected_top);

        // Unsorted + duplicate + extra non-indexed paths in `search_in_paths`.
        let mut subset = vec![
            "reports/2026-06-15-mid-b.md".to_string(),
            "reports/2026-12-01-newest.md".to_string(),
            "reports/0000-00-00-zero.md".to_string(),
            "reports/2026-06-15-mid-a.md".to_string(),
            "reports/nonexistent.md".to_string(),
            "reports/2026-12-01-newest.md".to_string(),
        ];
        let scoped = engine.search_in_paths("uniformtiebody", 4, &subset)?;
        let scoped_paths: Vec<&str> = scoped.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(
            scoped_paths,
            [
                "reports/2026-12-01-newest.md",
                "reports/2026-06-15-mid-a.md",
                "reports/2026-06-15-mid-b.md",
                "reports/0000-00-00-zero.md",
            ]
        );

        // Excluded undated notes must not displace admitted dated notes at limit=2.
        subset.sort();
        let top2 = engine.search_in_paths("uniformtiebody", 2, &subset)?;
        assert_eq!(
            top2.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
            [
                "reports/2026-12-01-newest.md",
                "reports/2026-06-15-mid-a.md",
            ]
        );

        // Fuzzy fallback also respects path scope and exact tie-breaking.
        let fuzzy = engine.search_in_paths("uniformtiebodx", 2, &subset)?;
        assert_eq!(
            fuzzy.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
            [
                "reports/2026-12-01-newest.md",
                "reports/2026-06-15-mid-a.md",
            ]
        );
        Ok(())
    }

    #[test]
    fn snippet_window_matches_ascii_hebrew_cyrillic_and_general_unicode() {
        let pad = "Ordinary prose without the target word. ".repeat(60);
        for (query, target) in [
            ("commonmarker", "CommonMarker"),
            ("adjacent phrase", "Adjacent PHRASE"),
            ("שלום", "שלום"),
            ("проверка", "Проверка"),
            ("ёжик", "Ёжик"),
            ("café", "CAFÉ"),
        ] {
            let body = format!("{pad}\nTarget line with {target} inside.\n{pad}");
            let sq = SnippetQuery::from_query(query);
            let range = snippet_window(&body, &sq, SNIPPET_WINDOW);
            let slice = &body[range];
            assert!(
                slice.contains(target),
                "query={query:?} window missed {target:?}: {slice:?}"
            );
        }
    }

    #[test]
    fn fast_snippet_generator_matches_tantivy_snippet_generator_exactly() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let long_word = "a".repeat(45);
        let texts = [
            format!(
                "Intro prose & <tags> \"quoted\" 'apostrophe'. {long_word} Running runners run! Проверка перезапуска и שלום в одном тексте. {}",
                "More ordinary filler words here. ".repeat(12)
            ),
            "No matching words at all in this note.".to_string(),
            format!(
                "{} commonmarker adjacent phrase שלום {}",
                "Ordinary synthetic prose with unrelated tokens. ".repeat(20),
                "More ordinary source text. ".repeat(20)
            ),
            "Kelvin \u{212A}elvin and dotted \u{0130}stanbul test.".to_string(),
        ];
        let docs: Vec<_> = texts
            .iter()
            .enumerate()
            .map(|(i, text)| SearchDocument {
                path: format!("doc-{i}.md"),
                title: format!("Doc {i}"),
                text: text.clone(),
            })
            .collect();
        let engine = Searcher::build_documents(&docs, dir.path())?;
        let searcher = engine.committed_searcher()?.searcher;
        for query in [
            "running",
            "commonmarker",
            "adjacent phrase",
            "שלום",
            "перезапуск",
            "kelvin",
            "istanbul",
            "running שלום",
        ] {
            let parsed = engine.parser().parse_query(query)?;
            let mut tantivy_gen =
                tantivy::snippet::SnippetGenerator::create(&searcher, &*parsed, engine.f.body)?;
            tantivy_gen.set_max_num_chars(180);
            let mut fast_gen =
                FastSnippetGenerator::create(&searcher, &*parsed, engine.f.body, 180)?;
            for text in &texts {
                let expected = tantivy_gen.snippet(text);
                let (got_frag, got_html) = fast_gen.snippet(text);
                assert_eq!(got_frag, expected.fragment(), "query={query:?}");
                assert_eq!(got_html, expected.to_html(), "query={query:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn scoped_syntax_queries_match_reference_scores_and_order_at_tie_boundaries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let docs = vec![
            // Older dated note has higher lexical BM25 for `marker` (repeated 5x),
            // newer dated note has lower lexical BM25 (1x). Under tiny boost
            // `body:marker^0.00000001`, both scores + 1.0 round in f32 to 1.0, so
            // the newer filename must win at limit 1 just as with `TermSetQuery`.
            SearchDocument {
                path: "archive/2025-01-01-older-strong.md".into(),
                title: "Older Strong".into(),
                text: "marker marker marker marker marker".into(),
            },
            SearchDocument {
                path: "archive/2026-12-01-newer-weak.md".into(),
                title: "Newer Weak".into(),
                text: "marker filler prose to keep length longer than older note".into(),
            },
            SearchDocument {
                path: "archive/2026-06-15-mid.md".into(),
                title: "Mid".into(),
                text: "marker marker ordinary prose".into(),
            },
            SearchDocument {
                path: "archive/undated.md".into(),
                title: "Undated".into(),
                text: "marker alpha beta".into(),
            },
            SearchDocument {
                path: "other/2026-12-31-excluded.md".into(),
                title: "Excluded".into(),
                text: "marker marker marker marker marker marker".into(),
            },
        ];
        let engine = Searcher::build_documents(&docs, dir.path())?;
        // Add a second segment via incremental batch commit to exercise multi-segment merge.
        let vault = Vault::from_note_paths(["archive/2026-11-20-seg2.md".to_string()]);
        engine.update_snapshot_batch(
            &vault,
            &[SearchDocument {
                path: "archive/2026-11-20-seg2.md".into(),
                title: "Seg2".into(),
                text: "marker secondary segment prose".into(),
            }],
            &[],
        )?;

        let allowed = vec![
            "archive/2025-01-01-older-strong.md".to_string(),
            "archive/2026-12-01-newer-weak.md".to_string(),
            "archive/2026-06-15-mid.md".to_string(),
            "archive/2026-11-20-seg2.md".to_string(),
        ];

        // Reference implementation matching the exact pre-optimization `TermSetQuery`
        // + `BooleanQuery` + `TopDocs` + cutoff `name_date` tie-break path.
        let reference_scoped_syntax = |query: &str, limit: usize| -> Result<Vec<(String, f32)>> {
            let widened = Searcher::widen_bare_dates(query);
            let parsed = engine.parser().parse_query(&widened)?;
            let searcher = engine.committed_searcher()?.searcher;
            let ranked = engine.with_phrase_preference(parsed.box_clone(), query);
            let filter: Box<dyn Query> = Box::new(tantivy::query::TermSetQuery::new(
                allowed
                    .iter()
                    .map(|p| tantivy::Term::from_field_text(engine.f.path_id, p)),
            ));
            let scoped = Box::new(tantivy::query::BooleanQuery::new(vec![
                (tantivy::query::Occur::Must, ranked),
                (tantivy::query::Occur::Must, filter),
            ]));
            let run = |q: &dyn Query| -> tantivy::Result<Vec<(f32, DocAddress)>> {
                let lookahead = limit
                    .saturating_add(1)
                    .min(usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX));
                let (top, count) = searcher
                    .search(q, &(TopDocs::with_limit(lookahead).order_by_score(), Count))?;
                if top.len() > limit
                    && top.len() < count
                    && top[limit - 1].0.total_cmp(&top[limit].0).is_eq()
                {
                    return searcher.search(q, &TopDocs::with_limit(count).order_by_score());
                }
                Ok(top)
            };
            let mut top = run(&*scoped)?;
            if top.is_empty() {
                if let Ok(fuzzy) = engine.fuzzy_parser().parse_query(&widened) {
                    let filter: Box<dyn Query> = Box::new(tantivy::query::TermSetQuery::new(
                        allowed
                            .iter()
                            .map(|p| tantivy::Term::from_field_text(engine.f.path_id, p)),
                    ));
                    let scoped_fuzzy = Box::new(tantivy::query::BooleanQuery::new(vec![
                        (tantivy::query::Occur::Must, fuzzy),
                        (tantivy::query::Occur::Must, filter),
                    ]));
                    top = run(&*scoped_fuzzy)?;
                }
            }
            if top.len() > limit && top[limit - 1].0.total_cmp(&top[limit].0).is_eq() {
                let cutoff = top[limit - 1].0;
                let first_tied = top.partition_point(|(s, _)| s.total_cmp(&cutoff).is_gt());
                let mut tied = Vec::new();
                for &(score, addr) in &top[first_tied..] {
                    if !score.total_cmp(&cutoff).is_eq() {
                        break;
                    }
                    let retrieved: TantivyDocument = searcher.doc(addr)?;
                    let date: Option<Reverse<[u8; 10]>> = retrieved
                        .get_first(engine.f.path_id)
                        .and_then(|v| v.as_str())
                        .and_then(crate::quick_open::name_date)
                        .and_then(|d| d.as_bytes().try_into().ok())
                        .map(Reverse);
                    tied.push((date, addr));
                }
                tied.sort_by_key(|&(date, _)| date);
                for (hit, (_, addr)) in top[first_tied..limit].iter_mut().zip(tied) {
                    hit.1 = addr;
                }
            }
            top.truncate(limit);
            let mut out = Vec::with_capacity(top.len());
            for (score, addr) in top {
                let retrieved: TantivyDocument = searcher.doc(addr)?;
                let path = retrieved
                    .get_first(engine.f.path_id)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                out.push((path, score));
            }
            out.sort_by(|a, b| {
                b.1.total_cmp(&a.1).then_with(|| {
                    crate::quick_open::name_date(&a.0)
                        .map(Reverse)
                        .cmp(&crate::quick_open::name_date(&b.0).map(Reverse))
                })
            });
            Ok(out)
        };

        for query in [
            "*",
            "body:marker^0.00000001",
            "body:marker^0.0000001",
            "body:marker",
            "path:archive marker",
            "path:archive",
            "body:markez^0.00000001",
        ] {
            for limit in [1, 2, 3, 4, 10] {
                let expected = reference_scoped_syntax(query, limit)?;
                let actual: Vec<(String, f32)> = engine
                    .search_in_paths(query, limit, &allowed)?
                    .into_iter()
                    .map(|h| (h.path, h.score))
                    .collect();
                assert_eq!(
                    actual.len(),
                    expected.len(),
                    "len mismatch for query={query:?} limit={limit}"
                );
                for (i, ((ap, ascore), (ep, escore))) in actual.iter().zip(&expected).enumerate() {
                    assert_eq!(
                        ap, ep,
                        "path mismatch at idx {i} for query={query:?} limit={limit}: actual={actual:?} expected={expected:?}"
                    );
                    assert_eq!(
                        ascore.to_bits(),
                        escore.to_bits(),
                        "score bits mismatch at idx {i} for query={query:?} limit={limit}: actual={ascore} expected={escore}"
                    );
                }
            }
        }
        // Confirm the exact counterexample picks the newer dated note at limit 1.
        let top1 = engine.search_in_paths("body:marker^0.00000001", 1, &allowed)?;
        assert_eq!(top1[0].path, "archive/2026-12-01-newer-weak.md");
        assert_eq!(top1[0].score.to_bits(), 1.0_f32.to_bits());
        // Confirm scoped `*` scores exactly 1.0, never 2.0.
        let star1 = engine.search_in_paths("*", 1, &allowed)?;
        assert_eq!(star1[0].score.to_bits(), 1.0_f32.to_bits());
        Ok(())
    }

    #[test]
    fn scoped_disjunction_wand_case_and_plain_text_scoped_match_reference() -> Result<()> {
        // Single-segment index with DocIds 0..=2 matching the exact WAND
        // accumulation-order counterexample:
        // - DocId 0: `delta beta gamma`
        // - DocId 1: `alpha beta gamma` (older filename date)
        // - DocId 2: `alpha delta theta` (newer filename date)
        let dir = tempfile::tempdir()?;
        let docs = vec![
            SearchDocument {
                path: "notes/2024-01-01-zero.md".into(),
                title: "Zero".into(),
                text: "delta beta gamma".into(),
            },
            SearchDocument {
                path: "notes/2025-01-01-older.md".into(),
                title: "Older".into(),
                text: "alpha beta gamma".into(),
            },
            SearchDocument {
                path: "notes/2026-12-01-newer.md".into(),
                title: "Newer".into(),
                text: "alpha delta theta".into(),
            },
        ];
        let allowed: Vec<String> = docs.iter().map(|d| d.path.clone()).collect();
        Searcher::build_documents(&[], dir.path())?.finish_build()?;
        let engine = Searcher::open(dir.path())?;
        let vault = Vault::from_note_paths(allowed.clone());
        engine.update_snapshot_batch(&vault, &docs, &[])?;
        assert_eq!(
            engine
                .committed_searcher()?
                .searcher
                .segment_readers()
                .len(),
            1,
            "single-threaded batch must place DocIds 0..=2 in one segment"
        );

        let reference_scoped = |query: &str, limit: usize| -> Result<Vec<(String, f32)>> {
            let widened = Searcher::widen_bare_dates(query);
            let parsed = engine.parser().parse_query(&widened)?;
            let plain_text = !query_syntax(query) && widened == query;
            let searcher = engine.committed_searcher()?.searcher;
            let ranked = engine.with_phrase_preference(parsed.box_clone(), query);
            let filter: Box<dyn Query> = Box::new(tantivy::query::TermSetQuery::new(
                allowed
                    .iter()
                    .map(|p| tantivy::Term::from_field_text(engine.f.path_id, p)),
            ));
            let filter: Box<dyn Query> = if plain_text {
                Box::new(tantivy::query::ConstScoreQuery::new(filter, 0.0))
            } else {
                filter
            };
            let scoped = Box::new(tantivy::query::BooleanQuery::new(vec![
                (tantivy::query::Occur::Must, ranked),
                (tantivy::query::Occur::Must, filter),
            ]));
            let lookahead = limit
                .saturating_add(1)
                .min(usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX));
            let (mut top, count) = searcher.search(
                &*scoped,
                &(TopDocs::with_limit(lookahead).order_by_score(), Count),
            )?;
            if top.len() > limit
                && top.len() < count
                && top[limit - 1].0.total_cmp(&top[limit].0).is_eq()
            {
                top = searcher.search(&*scoped, &TopDocs::with_limit(count).order_by_score())?;
            }
            if top.len() > limit && top[limit - 1].0.total_cmp(&top[limit].0).is_eq() {
                let cutoff = top[limit - 1].0;
                let first_tied = top.partition_point(|(s, _)| s.total_cmp(&cutoff).is_gt());
                let mut tied = Vec::new();
                for &(score, addr) in &top[first_tied..] {
                    if !score.total_cmp(&cutoff).is_eq() {
                        break;
                    }
                    let retrieved: TantivyDocument = searcher.doc(addr)?;
                    let date: Option<Reverse<[u8; 10]>> = retrieved
                        .get_first(engine.f.path_id)
                        .and_then(|v| v.as_str())
                        .and_then(crate::quick_open::name_date)
                        .and_then(|d| d.as_bytes().try_into().ok())
                        .map(Reverse);
                    tied.push((date, addr));
                }
                tied.sort_by_key(|&(date, _)| date);
                for (hit, (_, addr)) in top[first_tied..limit].iter_mut().zip(tied) {
                    hit.1 = addr;
                }
            }
            top.truncate(limit);
            let mut out = Vec::with_capacity(top.len());
            for (score, addr) in top {
                let retrieved: TantivyDocument = searcher.doc(addr)?;
                let path = retrieved
                    .get_first(engine.f.path_id)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                out.push((path, score));
            }
            out.sort_by(|a, b| {
                b.1.total_cmp(&a.1).then_with(|| {
                    crate::quick_open::name_date(&a.0)
                        .map(Reverse)
                        .cmp(&crate::quick_open::name_date(&b.0).map(Reverse))
                })
            });
            Ok(out)
        };

        let wand_query = "body:alpha^1073741824 OR body:beta^32 OR body:gamma^32";
        for query in [wand_query, "*", "alpha", "beta gamma", "delta"] {
            for limit in [1, 2, 3, 10] {
                let expected = reference_scoped(query, limit)?;
                let actual: Vec<(String, f32)> = engine
                    .search_in_paths(query, limit, &allowed)?
                    .into_iter()
                    .map(|h| (h.path, h.score))
                    .collect();
                assert_eq!(
                    actual.len(),
                    expected.len(),
                    "len mismatch for query={query:?} limit={limit}"
                );
                for (i, ((ap, ascore), (ep, escore))) in actual.iter().zip(&expected).enumerate() {
                    assert_eq!(
                        ap, ep,
                        "path mismatch at idx {i} for query={query:?} limit={limit}: actual={actual:?} expected={expected:?}"
                    );
                    assert_eq!(
                        ascore.to_bits(),
                        escore.to_bits(),
                        "score bits mismatch at idx {i} for query={query:?} limit={limit}: actual={ascore} expected={escore}"
                    );
                }
            }
        }
        // Explicitly assert the WAND counterexample picks the newer DocId 2 at limit 1.
        let wand_top1 = engine.search_in_paths(wand_query, 1, &allowed)?;
        assert_eq!(wand_top1[0].path, "notes/2026-12-01-newer.md");
        Ok(())
    }

    #[test]
    fn far_offset_unicode_lowercase_matches_keep_snippet_and_match_target() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let pad = "Ordinary filler prose without the target word. ".repeat(70); // > 3 KB
        let kelvin_body = format!("{pad}\nMeasurement line: 300 \u{212A}elvin recorded.\n{pad}");
        let istanbul_body = format!("{pad}\nCity line: \u{0130}stanbul harbor.\n{pad}");
        let mixed_body = format!("{pad}\nFirst \u{212A}elvin early.\n{pad}\nLater kelvin word.\n");
        let engine = Searcher::build_documents(
            &[
                SearchDocument {
                    path: "kelvin.md".into(),
                    title: "Temperature".into(),
                    text: kelvin_body.clone(),
                },
                SearchDocument {
                    path: "istanbul.md".into(),
                    title: "Travel".into(),
                    text: istanbul_body.clone(),
                },
                SearchDocument {
                    path: "mixed.md".into(),
                    title: "Mixed".into(),
                    text: mixed_body.clone(),
                },
            ],
            dir.path(),
        )?;

        // Full search must find the far-offset Kelvin sign match in its snippet and highlight.
        let hits = engine.search("kelvin", 10)?;
        let kelvin_hit = hits
            .iter()
            .find(|h| h.path == "kelvin.md")
            .expect("kelvin hit");
        assert!(
            kelvin_hit.snippet_html.contains("<b>\u{212A}elvin</b>"),
            "snippet lost far-offset Kelvin highlight: {:?}",
            kelvin_hit.snippet_html
        );
        assert_eq!(
            crate::quick_open::matched_text(&kelvin_hit.snippet_html).as_deref(),
            Some("\u{212A}elvin")
        );

        // When Kelvin sign precedes a later ASCII `kelvin`, the window must still land on
        // the earlier Unicode match, matching `body.to_lowercase().find("kelvin")`.
        let mixed_hit = hits
            .iter()
            .find(|h| h.path == "mixed.md")
            .expect("mixed hit");
        assert!(
            mixed_hit.snippet_html.contains("<b>\u{212A}elvin</b>"),
            "window skipped earlier Kelvin match: {:?}",
            mixed_hit.snippet_html
        );

        // Dotted capital I (`\u{0130}` -> `"i\u{0307}"`): a query ending in ASCII `i`
        // (e.g. `mi` matching `M\u{0130}`) matches `body.to_lowercase().find(...)`,
        // while `istanbul` matches neither old nor new (combining dot sits after `i`).
        let dotted_i_body = format!("{pad}\nCode word: M\u{0130} marker.\n{pad}");
        let dotted_window = &dotted_i_body[snippet_window(
            &dotted_i_body,
            &SnippetQuery::from_query("mi"),
            SNIPPET_WINDOW,
        )];
        assert!(
            dotted_window.contains("M\u{0130}"),
            "window missed far-offset dotted I match `mi`: {dotted_window:?}"
        );
        // Differential check against the old `body.to_lowercase().find(...)` window.
        for (query, body) in [
            ("kelvin", kelvin_body.as_str()),
            ("kelvin", mixed_body.as_str()),
            ("mi", dotted_i_body.as_str()),
            ("istanbul", istanbul_body.as_str()),
        ] {
            let expected = {
                let lower = body.to_lowercase();
                let pos = lower.find(query).map(|lp| {
                    let mut off = 0;
                    for (at, ch) in body.char_indices() {
                        if off >= lp {
                            return at;
                        }
                        off += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
                    }
                    body.len()
                });
                let start = match pos {
                    Some(p) => p.saturating_sub(SNIPPET_WINDOW / 2).min(body.len()),
                    None => 0,
                };
                let mut s = start;
                while s > 0 && !body.is_char_boundary(s) {
                    s -= 1;
                }
                let mut e = (s + SNIPPET_WINDOW).min(body.len());
                while e < body.len() && !body.is_char_boundary(e) {
                    e += 1;
                }
                s..e
            };
            let actual = snippet_window(body, &SnippetQuery::from_query(query), SNIPPET_WINDOW);
            assert_eq!(
                actual, expected,
                "snippet_window diverged for query={query:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn exhaustive_unicode_lowercase_assumptions_hold_for_snippet_fast_paths() {
        for ch in '\u{80}'..=char::MAX {
            let lower: String = ch.to_lowercase().collect();
            for lc in lower.chars() {
                if lc.is_ascii() {
                    assert!(
                        matches!(ch, '\u{0130}' | '\u{212A}'),
                        "unexpected non-ASCII char U+{:04X} lowercases to ASCII {:?}",
                        ch as u32,
                        lc
                    );
                    assert!(matches!(lc, 'i' | 'k'));
                }
                if lower != ch.to_string() {
                    assert!(
                        !is_caseless_char(lc),
                        "char U+{:04X} lowercases into caseless range ({:?})",
                        ch as u32,
                        lc
                    );
                    if matches!(lc, 'а'..='я' | 'ё') {
                        assert!(
                            ('\u{0410}'..='\u{042F}').contains(&ch) || ch == 'Ё',
                            "unexpected char U+{:04X} lowercases to Cyrillic {:?}",
                            ch as u32,
                            lc
                        );
                    }
                }
            }
        }
    }
}
