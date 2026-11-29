use anyhow::{Context as _, Result};
use serde::Serialize;
use std::cmp::Reverse;
use std::path::Path;
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{Query, QueryParser};
use tantivy::schema::{
    Field, IndexRecordOption, JsonObjectOptions, Schema, TextFieldIndexing, TextOptions, Value,
    FAST, INDEXED, STORED, STRING, TEXT,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::Directory;
use tantivy::DocSet;
use tantivy::{doc, Index, TantivyDocument};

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

pub struct Searcher {
    index: Index,
    f: Fields,
    /// Lazily opened: a read-only reader never pays for a writer, and a writer
    /// takes an exclusive lock on the index directory.
    writer: std::sync::Mutex<Option<tantivy::IndexWriter>>,
    /// Drops after index and writer so Windows handles close before cleanup.
    session: Option<SessionDir>,
    /// Caller-owned liveness pin for the directory this index was opened from.
    /// Drops last, after every index handle, so a collector never sees the
    /// directory unpinned while this searcher can still read it.
    pin: Option<Box<dyn std::any::Any + Send + Sync>>,
}

/// How much of a body the snippet generator sees. Four times the snippet
/// length on either side of the first match is enough to pick a good fragment
/// and small enough that thirty of them cost nothing.
const SNIPPET_WINDOW: usize = 1500;

/// A `window`-byte slice of `body`, centred on the first occurrence of any of
/// `terms` (case-insensitive), or the head of the body if none is found.
/// Always cut on char boundaries.
fn snippet_window(body: &str, terms: &[String], window: usize) -> std::ops::Range<usize> {
    if body.len() <= window {
        return 0..body.len();
    }
    let lower = body.to_lowercase();
    // Prefer the adjacent query words over an earlier isolated common term.
    // Keep their paragraph together so Tantivy can highlight the whole match.
    let phrase = (terms.len() >= 2).then(|| terms.join(" "));
    let phrase_hit = phrase.as_ref().and_then(|p| lower.find(p));
    if let Some(pos) = phrase_hit {
        // Lowercasing can change byte lengths; translate back to source bytes.
        let mut lower_offset = 0;
        let mut original = 0;
        for (at, ch) in body.char_indices() {
            if lower_offset >= pos {
                original = at;
                break;
            }
            lower_offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        }
        let start = body[..original].rfind('\n').map_or(0, |at| at + 1);
        let end = body[original..]
            .find('\n')
            .map_or(body.len(), |at| original + at);
        if end - start <= window {
            return start..end;
        }
    }
    let hit = phrase_hit.or_else(|| terms.iter().filter_map(|t| lower.find(t.as_str())).min());
    let start = match hit {
        // The lowercase copy may differ in byte length from the original for
        // non-ASCII text, so the offset is a hint, clamped and boundary-fixed.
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
    /// Finish all indexing and merge work before publishing an immutable build.
    /// Dropping an IndexWriter only joins indexing workers; merging can retain
    /// directory/file handles after drop, which prevents Windows directory moves.
    pub fn finish_build(mut self) -> Result<()> {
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
        Ok(Searcher {
            index,
            f,
            writer: std::sync::Mutex::new(Some(writer)),
            session: None,
            pin: None,
        })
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
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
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
        }
        result
    }

    /// Each query opens the current commit synchronously. A delayed reload is
    /// both redundant and unsafe here: Tantivy can retain an already-dispatched
    /// callback after this short-lived reader drops. That callback opens a meta
    /// lock file even after finish_build has joined every indexing/merge worker.
    fn committed_reader(&self) -> Result<tantivy::IndexReader> {
        Ok(self
            .index
            .reader_builder()
            .reload_policy(tantivy::ReloadPolicy::Manual)
            .try_into()?)
    }

    /// Why `rel` matched `query`: the engine's own scoring explanation, as text.
    ///
    /// `None` when the note is not a hit for that query at all. This is the
    /// difference between "the ranking is wrong" being an argument and being a
    /// shrug — a surprising order can now be read off the terms and fields that
    /// produced it.
    pub fn explain(&self, query: &str, rel: &str) -> Result<Option<String>> {
        let widened = Self::widen_bare_dates(query);
        let parsed = self
            .parser()
            .parse_query(&widened)
            .map_err(|e| anyhow::anyhow!("could not parse the query: {e}"))?;
        let reader = self.committed_reader()?;
        let searcher = reader.searcher();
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
        Ok(())
    }

    /// Open an existing index (fast startup path).
    pub fn open(index_dir: &Path) -> Result<Searcher> {
        let index = Index::open_in_dir(index_dir)?;
        // The schema names the analyzer; the code has to supply it every time
        // the index is opened, or every stemmed query silently finds nothing.
        index
            .tokenizers()
            .register(analyzer::TOKENIZER, analyzer::analyzer());
        let f = Fields::from_schema(&index.schema())?;
        Ok(Searcher {
            index,
            f,
            writer: std::sync::Mutex::new(None),
            session: None,
            pin: None,
        })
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
        use tantivy::query::{BooleanQuery, ConstScoreQuery, Occur, PhraseQuery};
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
        let parsed = match self.parser().parse_query(&widened) {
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

        // A fresh reader per search sees the latest commit, which is what an
        // update_note() followed by a search must guarantee. Readers are cheap;
        // a cached one would need reload plumbing for no measured gain yet.
        let reader = self.committed_reader()?;
        let searcher = reader.searcher();
        // Recency applies to plain text queries only (#3350): their score is
        // lexical alone. Syntax (`*`, field scopes, date ranges, a bare date
        // widened into a range) keeps the engine's scoring unchanged.
        let plain_text = !query_syntax(query) && widened == query;
        let scoped = |query: Box<dyn Query>| -> Box<dyn Query> {
            if let Some(paths) = paths {
                let filter: Box<dyn Query> = Box::new(tantivy::query::TermSetQuery::new(
                    paths
                        .iter()
                        .map(|p| tantivy::Term::from_field_text(self.f.path_id, p)),
                ));
                // For plain text the path filter is membership only, so the
                // recency factor scales relevance and never a constant.
                let filter = if plain_text {
                    Box::new(tantivy::query::ConstScoreQuery::new(filter, 0.0))
                } else {
                    filter
                };
                Box::new(tantivy::query::BooleanQuery::new(vec![
                    (tantivy::query::Occur::Must, query),
                    (tantivy::query::Occur::Must, filter),
                ]))
            } else {
                query
            }
        };
        let ranked = self.with_phrase_preference(parsed.box_clone(), query);
        let filtered = scoped(ranked);
        // Recency is part of the score before the top-N cut, read from the
        // `date` fast field (frontmatter date/created/updated): no document
        // reads, and undated notes keep their engine score (#3350).
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let collector = |candidate_limit| {
            TopDocs::with_limit(candidate_limit).tweak_score(
                move |segment: &tantivy::SegmentReader| {
                    let dates = segment.fast_fields().date("date").ok();
                    move |doc: tantivy::DocId, score: tantivy::Score| {
                        let age_days = dates
                            .as_ref()
                            .and_then(|column| column.first(doc))
                            .map(|date| (now - date.into_timestamp_secs()) as f32 / 86_400.0);
                        if plain_text {
                            score * recency_factor(age_days)
                        } else {
                            score
                        }
                    }
                },
            )
        };
        if limit == 0 || searcher.num_docs() == 0 {
            return Ok(Vec::new());
        }
        // Read one hit past the cutoff, while counting matches. When the
        // boundary ties, a second pass can fetch every possible contender
        // on the same snapshot without repeatedly rescoring the query.
        let ranked_hits = |query: &dyn Query| -> tantivy::Result<_> {
            let lookahead = limit
                .saturating_add(1)
                .min(usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX));
            let (top, count) = searcher.search(query, &(collector(lookahead), Count))?;
            if top.len() > limit
                && top.len() < count
                && top[limit - 1].0.total_cmp(&top[limit].0).is_eq()
            {
                return searcher.search(query, &collector(count));
            }
            Ok(top)
        };
        let mut top = ranked_hits(&*filtered)?;
        if top.is_empty() {
            // Nothing exact: allow one typo. The exact query is still what the
            // snippet generator highlights against, so a fuzzy hit shows the
            // word as written in the note rather than nothing at all.
            if let Ok(fuzzy) = self.fuzzy_parser().parse_query(&widened) {
                top = ranked_hits(&*scoped(fuzzy))?;
            }
        }
        if top.len() > limit && top[limit - 1].0.total_cmp(&top[limit].0).is_eq() {
            let cutoff = top[limit - 1].0;
            let first_tied = top.partition_point(|(score, _)| score.total_cmp(&cutoff).is_gt());
            let mut tied = Vec::new();
            for &(score, addr) in &top[first_tied..] {
                if !score.total_cmp(&cutoff).is_eq() {
                    break;
                }
                let retrieved: TantivyDocument = searcher.doc(addr)?;
                let date: Option<Reverse<[u8; 10]>> = retrieved
                    .get_first(self.f.path_id)
                    .and_then(|value| value.as_str())
                    .and_then(crate::quick_open::name_date)
                    .and_then(|date| date.as_bytes().try_into().ok())
                    .map(Reverse);
                tied.push((date, addr));
            }
            // Keep the engine's address order when name dates agree. These
            // are the only extra stored reads; snippets are built after the cut.
            tied.sort_by_key(|&(date, _)| date);
            for (hit, (_, addr)) in top[first_tied..limit].iter_mut().zip(tied) {
                hit.1 = addr;
            }
        }
        top.truncate(limit);
        let mut snippets = SnippetGenerator::create(&searcher, &*parsed, self.f.body)?;
        snippets.set_max_num_chars(180);
        // Lowercased query words, for locating the snippet window. Stemming
        // is deliberately not applied here: the window only needs to land
        // near a match, and the generator does the precise highlighting.
        let terms_lower: Vec<String> = query
            .split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|w| w.len() >= 2 && !w.contains(':'))
            .collect();
        let mut hits = Vec::new();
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
            let window_range = snippet_window(body, &terms_lower, SNIPPET_WINDOW);
            let window = &body[window_range.clone()];
            let snippet = snippets.snippet(window);
            let html = source_confirmed_snippet_html(snippet.to_html(), snippet.fragment(), window);
            let mut occurrences = window.match_indices(snippet.fragment());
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
        // Exact score ties only: undated notes keep their place, dated ones
        // list newest first (#3350). Stable, so everything else keeps the
        // engine order.
        hits.sort_by(|a, b| {
            b.score.total_cmp(&a.score).then_with(|| {
                crate::quick_open::name_date(&a.path)
                    .map(Reverse)
                    .cmp(&crate::quick_open::name_date(&b.path).map(Reverse))
            })
        });
        Ok(hits)
    }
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
        let ranged: Vec<_> = engine
            .search_in_paths(&range, 3, &all)?
            .into_iter()
            .map(|hit| hit.path)
            .collect();
        assert_eq!(ranged, [older, fresh], "{range}");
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
}
