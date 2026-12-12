//! Progressive Reader preparation. Workers own data, never GPUI entities.
use super::*;
use anyhow::{bail, Context as _, Result};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) use reader_cache::validate_external_cache;

const MAX_MEMORY_SEARCH_BYTES: usize = 128 * 1024 * 1024;

/// How long a history write waits out another window's write before the
/// failure is shown (#1325); writes take milliseconds.
const HISTORY_LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
/// Plain-words description of the network polling fallback (#516). The
/// bounds are `okilum_core::watch::{MIN,MAX}_POLL_INTERVAL`.
const NETWORK_POLL_TOOLTIP: &str =
    "This vault is on a network drive. Okilum checks it for changes \
     from other devices every 10 seconds to 5 minutes, depending on the drive's speed. \
     Rescan checks now.";

pub(super) struct SessionRecord {
    pub(super) root: PathBuf,
    pub(super) document: String,
    pub(super) single_file: bool,
    pub(super) cache: Option<PathBuf>,
    pub(super) cache_lease: Option<Arc<reader_cache::Lease>>,
    pub(super) diagnostics: Option<reader_diagnostics::Trace>,
}

#[derive(Clone, Default)]
pub(crate) struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            bail!("Opening cancelled");
        }
        Ok(())
    }
}

pub(crate) struct Loading {
    #[cfg(any(target_os = "macos", test))]
    pub cloud_download: Option<reader_icloud::Batch>,
    pub generation: u64,
    pub cancellation: Cancellation,
    pub phase: String,
    pub active: bool,
    pub published: bool,
    pub warm: bool,
    pub show_progress: bool,
    pub warm_progress_scheduled: bool,
    pub opts: Opts,
    pub warnings: Vec<okilum_core::vault::UnreadableEntry>,
    pub network: bool,
    pub limited_external_refresh: bool,
    pub network_waiting: bool,
    pub network_poll_unavailable: bool,
    pub progress_revision: u64,
    /// The bound vault folder of a failed preparation was replaced (#2589).
    /// Only an explicit Retry re-attaches a folder re-created at that path.
    pub replaced_root: Option<PathBuf>,
}
impl Drop for Loading {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

/// The first preparation's events, kept until the window's first draw (#3563).
pub(crate) struct FirstReceiver {
    generation: u64,
    receive: async_channel::Receiver<Event>,
}

/// How long a new window's first draw waits for its prepared note (#3563).
/// The worker usually sends it a few milliseconds after the Reader starts;
/// a slower preparation keeps the placeholder frame.
const FIRST_DOCUMENT_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a warm publication should immediately schedule the delayed toolbar
/// progress indicator (#3689). When a cached search index is already open,
/// silent background verification stays invisible unless real search/graph
/// update work begins.
fn warm_publish_needs_progress(warm: bool, has_cached_search: bool) -> bool {
    warm && !has_cached_search
}

/// Background phases that represent real graph or search rebuild work rather
/// than silent unchanged-vault verification (#3689).
fn warm_phase_needs_progress(phase: &str) -> bool {
    phase == "Checking search data"
        || phase == "Preparing search"
        || phase == "Preparing search in memory"
        || phase == "Updating changed notes"
        || phase.starts_with("Preparing backlinks")
        || phase.starts_with("Preparing aliases")
        // Changed or full note reads are real rebuild work; the silent
        // unchanged-vault phases ("Checking notes", "Checking changed folders")
        // stay hidden.
        || phase.starts_with("Reading changed notes")
        || phase.starts_with("Reading notes")
        || phase.starts_with("Indexing ·")
}

enum Event {
    First {
        intent: reader_open::OpenIntent,
        cache_lease: Option<Arc<reader_cache::Lease>>,
        vault: Vault,
        searcher: Option<Box<Searcher>>,
        snapshot: Option<Box<okilum_core::vault::warm::Snapshot>>,
        document: Option<(String, prepared_links::PreparedDocument)>,
        published: Option<async_channel::Sender<()>>,
        recovery_notice: Option<String>,
        path_moves: reader_path_moves::Plan,
        /// A log opened in the quick viewer; `document` is then the empty selection.
        log: Option<reader_log::LogDocument>,
    },
    NetworkRoot(bool),
    LimitedExternalRefresh(bool),
    Progress(String),
    Siblings(Vault, Option<VaultWatcher>),
    Inventory {
        vault: Arc<Vault>,
        reconciled_names: Option<Vec<okilum_core::vault::Note>>,
    },
    PanelPreferences {
        root: PathBuf,
        path: Option<PathBuf>,
        widths: reader_layout::Widths,
        revision: u64,
    },
    Ready {
        move_snapshot: Box<okilum_core::vault::warm::Snapshot>,
        vault: Arc<Vault>,
        searcher: Option<Box<Searcher>>,
        watcher: Option<VaultWatcher>,
        warnings: Vec<okilum_core::vault::UnreadableEntry>,
        index: Option<PathBuf>,
        titles: std::collections::HashMap<String, String>,
        path_moves: reader_path_moves::Plan,
        /// Evaluated off the UI thread so ambiguous root EACCES checks never block GPUI.
        root_unavailable: bool,
    },
    Failed(String, Option<PathBuf>),
}

#[cfg(test)]
fn prepare_first(opts: &Opts, cancel: &Cancellation) -> Result<Event> {
    prepare_first_with_ui_notes(opts, cancel, &Default::default(), &Default::default())
}

fn prepare_first_with_ui_notes(
    opts: &Opts,
    cancel: &Cancellation,
    notes: &std::collections::BTreeMap<PathBuf, String>,
    navigation_paths: &std::collections::BTreeMap<PathBuf, Vec<String>>,
) -> Result<Event> {
    let mut recovery_notice = None;
    let mut moves = None;
    let directory = opts.session_directory.as_deref();
    let resolve_moves = |root: &Path, paths: Vec<String>| {
        let mut plan = reader_path_moves::resolve(root, directory, paths, None);
        let mut known = reader_path_moves::known_roots(directory, opts.restore_workspace);
        known.extend(notes.keys().cloned());
        if let (Some(cutover), Some(directory)) = (
            reader_path_moves::Cutover::into_grove(root, &known),
            directory,
        ) {
            let old = reader_sidebar::State::load(&reader_sidebar::State::path(
                directory,
                &cutover.archive,
            ));
            plan.import = Some(Box::new((cutover, old)));
        }
        plan
    };
    let extras = |root: &Path| {
        let mut paths = navigation_paths.get(root).cloned().unwrap_or_default();
        if let Some(directory) = &opts.session_directory {
            paths.extend(
                reader_open_windows::load_session_windows(directory)
                    .into_iter()
                    .filter(|((saved_root, _), single)| saved_root == root && !single)
                    .filter_map(|((_, note), _)| note),
            );
        }
        paths
    };
    let mut event = prepare_first_with_last_document(opts, cancel, |root| {
        let saved = match notes.get(root) {
            Some(note) => Some(note.clone()),
            None => match directory {
                Some(directory) => {
                    let (document, notice) =
                        reader_history::ReadingHistory::last_document_or_recover(directory, root)?;
                    recovery_notice = notice;
                    document
                }
                None => None,
            },
        };
        let paths = extras(root)
            .into_iter()
            .chain(saved.iter().cloned())
            .collect();
        let plan = resolve_moves(root, paths);
        let unresolved = saved.as_deref().filter(|note| plan.uncertain(note));
        if let Some(path) = unresolved {
            recovery_notice = Some(format!("{path} (moved?)"));
            moves = Some(plan);
            return Ok(Some(String::new()));
        }
        let document = saved
            .map(|note| plan.target(&note).map_or(note.clone(), str::to_owned))
            .or_else(|| {
                let (cutover, _) = plan.import.as_deref()?;
                let note = notes.get(&cutover.archive).cloned().or_else(|| {
                    reader_history::ReadingHistory::last_document(directory?, &cutover.archive)
                        .ok()
                        .flatten()
                })?;
                cutover.target(&note)
            });
        moves = Some(plan);
        Ok(document)
    })?;
    if let Event::First {
        intent,
        recovery_notice: notice,
        path_moves,
        ..
    } = &mut event
    {
        *notice = recovery_notice;
        if !intent.single_file {
            *path_moves =
                moves.unwrap_or_else(|| resolve_moves(&intent.root, extras(&intent.root)));
        }
    }
    Ok(event)
}

/// Indexes the log on this worker and publishes it with an empty Markdown
/// selection; the Reader then mounts the log view for `rel`.
fn prepare_log(path: &Path, root: Option<&Path>, cancel: &Cancellation) -> Result<Event> {
    let mut intent = reader_open::OpenIntent::validate(path, root, None)?;
    intent.single_file = true;
    let rel = intent
        .note
        .clone()
        .context("A quick viewer requires a document")?;
    cancel.check()?;
    let started = std::time::Instant::now();
    let file = okilum_core::log::LogFile::open(path)?;
    let elapsed = started.elapsed();
    cancel.check()?;
    let mut vault = Vault::from_note_paths(std::iter::empty::<String>());
    vault.root = intent.root.clone();
    vault.single_file = true;
    Ok(Event::First {
        intent,
        vault,
        cache_lease: None,
        searcher: None,
        snapshot: None,
        document: Some((String::new(), prepared_links::PreparedDocument::empty())),
        published: None,
        recovery_notice: None,
        path_moves: Default::default(),
        log: Some(reader_log::LogDocument {
            rel,
            file: Arc::new(file),
            elapsed,
        }),
    })
}

/// A folder opened like a file (#3098): the quick viewer of that folder with
/// no document selected yet. Nothing is indexed, cached or recorded as a
/// vault; the siblings listing follows publication as for a single file, and
/// «Open folder as vault» converts the window.
fn prepare_folder_view(root: &Path, cancel: &Cancellation) -> Result<Event> {
    std::fs::read_dir(root).context("The requested directory cannot be read")?;
    cancel.check()?;
    let intent = reader_open::OpenIntent {
        root: root.to_path_buf(),
        single_file: true,
        note: None,
        created_note: false,
    };
    let mut vault = Vault::from_note_paths(std::iter::empty::<String>());
    vault.root = intent.root.clone();
    vault.single_file = true;
    Ok(Event::First {
        intent,
        vault,
        cache_lease: None,
        searcher: None,
        snapshot: None,
        document: Some((String::new(), prepared_links::PreparedDocument::empty())),
        published: None,
        recovery_notice: None,
        path_moves: Default::default(),
        log: None,
    })
}

/// Opened through the file viewer, like `open_note` does, never rendered as a note.
fn opens_as_file(rel: &str) -> bool {
    !rel.is_empty() && !rel.to_lowercase().ends_with(".md")
}

/// Plain attachments have no Markdown projection or search index. Their preview
/// owns the background read after the containing quick folder is published.
fn prepare_plain_file(path: &Path, root: Option<&Path>, cancel: &Cancellation) -> Result<Event> {
    let mut intent = reader_open::OpenIntent::validate(path, root, None)?;
    intent.single_file = true;
    cancel.check()?;
    let mut vault = Vault::from_note_paths(std::iter::empty::<String>());
    vault.root = intent.root.clone();
    vault.single_file = true;
    Ok(Event::First {
        intent,
        vault,
        cache_lease: None,
        searcher: None,
        snapshot: None,
        document: Some((String::new(), prepared_links::PreparedDocument::empty())),
        published: None,
        recovery_notice: None,
        path_moves: Default::default(),
        log: None,
    })
}

fn prepare_first_with_last_document(
    opts: &Opts,
    cancel: &Cancellation,
    last_document: impl FnOnce(&Path) -> Result<Option<String>>,
) -> Result<Event> {
    cancel.check()?;
    let mut opts = opts.clone();
    if let Some(path) = opts.open_path.as_deref() {
        let link_vault = reader_open::enclosing_link_vault(path, &opts.reusable_roots);
        let root = opts.vault.as_deref().or(link_vault.as_deref());
        let (path, created) = if opts.existing_path_only {
            (reader_open::resolve_requested_path(path, root)?, false)
        } else {
            reader_open::resolve_explicit_path(path, root)?
        };
        if let Some(session) = opts.session_directory.as_deref() {
            if path
                .parent()
                .is_some_and(|folder| reader_untitled::draft_folder(session, folder).is_some())
            {
                reader_untitled::types::recover_before_open(session, &path)?;
            }
        }
        opts.open_path = Some(path);
        opts.created_note |= created;
    }
    let mut event = prepare_first_existing_document(&opts, cancel, last_document)?;
    if let Event::First { intent, .. } = &mut event {
        intent.created_note = opts.created_note;
    }
    Ok(event)
}

pub(super) fn now_start_note(directory: &Path, root: &Path) -> Option<String> {
    let saved = reader_sidebar::State::load(&reader_sidebar::State::path(directory, root));
    if saved.now_enabled() && saved.left_mode == reader_sidebar::LeftMode::Now {
        return okilum_core::vault_descriptor::start_note(root);
    }
    None
}

fn prepare_first_existing_document(
    opts: &Opts,
    cancel: &Cancellation,
    last_document: impl FnOnce(&Path) -> Result<Option<String>>,
) -> Result<Event> {
    cancel.check()?;
    let root = opts.vault.as_deref();
    let path = opts
        .open_path
        .clone()
        .unwrap_or_else(|| match (&opts.vault, &opts.note) {
            (Some(root), Some(note)) => root.join(note),
            (Some(root), None) => root.clone(),
            _ => PathBuf::new(),
        });
    let resolve_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("requested_path_resolve"));
    let link_vault = reader_open::enclosing_link_vault(&path, &opts.reusable_roots);
    let root = root.or(link_vault.as_deref());
    let canonical_path = reader_open::resolve_requested_path(&path, root).with_context(|| {
        format!(
            "Resolve requested path {}",
            okilum_core::vault::display_path(&path)
        )
    })?;
    drop(resolve_phase);
    let scratch = opts.session_directory.as_deref().is_some_and(|state| {
        okilum_shell_kit::draft_storage::Storage::new(state).contains(&canonical_path)
    });
    if scratch {
        anyhow::ensure!(
            canonical_path.is_file()
                && canonical_path.file_name()
                    != Some(okilum_shell_kit::draft_storage::METADATA.as_ref()),
            "Open scratch drafts from Open / Drafts."
        );
    }
    let root = if scratch {
        canonical_path.parent()
    } else {
        root
    };
    let single_file = opts.single_file || scratch;
    let reusable = opts
        .reusable_roots
        .iter()
        .find(|root| canonical_path.starts_with(root));
    // Direct file delivery uses quick mode. An explicit vault-mode switch
    // prepares the vault and mounts the same typed preview after publication.
    let outside_link = root.is_some_and(|root| {
        okilum_core::note_symlink::classify(root, &canonical_path)
            == okilum_core::note_symlink::LinkKind::Outside
    });
    let quick_file = (single_file || root.is_none()) && !outside_link;
    if quick_file && canonical_path.is_file() && okilum_core::log::is_log_path(&canonical_path) {
        return prepare_log(&canonical_path, root, cancel);
    }
    if quick_file
        && canonical_path.is_file()
        && (reader_delimited::previewable(&canonical_path.to_string_lossy())
            || (root.is_some() && opens_as_file(&canonical_path.to_string_lossy())))
    {
        return prepare_plain_file(&canonical_path, root, cancel);
    }
    if single_file && canonical_path.is_dir() {
        return prepare_folder_view(&canonical_path, cancel);
    }
    if !outside_link
        && (single_file || (canonical_path.is_file() && root.is_none() && reusable.is_none()))
    {
        let mut intent = reader_open::OpenIntent::validate_cached(&canonical_path, root, None)?;
        intent.single_file = true;
        let rel = intent
            .note
            .clone()
            .context("A quick viewer requires a document")?;
        let mut vault = Vault::from_note_paths([rel.clone()]);
        vault.root = intent.root.clone();
        vault.single_file = true;
        let document = if opts.use_html {
            prepared_links::PreparedDocument::html(&vault, &rel, None)?
        } else {
            let document = okilum_core::render::reader_document(&vault, &rel)?;
            document.into()
        };
        return Ok(Event::First {
            intent,
            vault,
            cache_lease: None,
            searcher: None,
            snapshot: None,
            document: Some((rel, document)),
            published: None,
            recovery_notice: None,
            path_moves: Default::default(),
            log: None,
        });
    }
    // Local derived data is prepared before preferences, recursive watching or
    // reconciliation. Publish it atomically with the first usable document.
    let candidate_root = if canonical_path.is_dir() {
        Some(canonical_path.clone())
    } else {
        root.or(reusable.map(PathBuf::as_path))
            .and_then(|root| okilum_core::vault::canonical_root(root).ok())
    };
    let mut scoped_opts = opts.clone();
    if let (Some(trace), Some(root)) = (&opts.diagnostics, &candidate_root) {
        scoped_opts.diagnostics = Some(trace.for_root(root.clone()));
    }
    if opts.index_dir.is_none() {
        if let Some(root) = &candidate_root {
            scoped_opts.cache_lease = acquire_cache_lease(root, opts);
        }
    }
    let opts = &scoped_opts;
    let snapshot = candidate_root.as_ref().and_then(|root| {
        let base = reader_open::cache_path_for(root, opts)
            .ok()?;
        validate_external_cache(&base, root).ok()?;
        let _phase = opts.diagnostics.as_ref().map(|trace| trace.phase("startup_snapshot_load"));
        let result = okilum_core::vault::warm::StartupSnapshot::load(&base, root);
        if let Some(trace) = &opts.diagnostics {
            trace.event("warm_cache", serde_json::json!({ "found": result.is_ok(), "reason": result.as_ref().err().map(|error| format!("{error:#}")), "startup_bytes": std::fs::metadata(base.join("reader-startup.json")).ok().map(|m| m.len()), "source_bank_bytes": std::fs::metadata(base.join(okilum_core::vault::warm::SNAPSHOT_FILE)).ok().map(|m| m.len()) }));
        }
        result.ok()
    });
    let cached_primary = candidate_root
        .as_ref()
        .and_then(|root| {
            let rel = canonical_path.strip_prefix(root).ok()?;
            snapshot
                .as_ref()?
                .source(&okilum_core::vault::note_path(rel))
        })
        .is_some();
    let validation_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("primary_path_validation"));
    let mut intent = if cached_primary {
        reader_open::OpenIntent::validate_cached(
            &canonical_path,
            root,
            reusable.map(PathBuf::as_path),
        )?
    } else {
        reader_open::OpenIntent::validate(&canonical_path, root, reusable.map(PathBuf::as_path))?
    };
    drop(validation_phase);
    let mut validated_opts = opts.clone();
    if let Some(trace) = &opts.diagnostics {
        validated_opts.diagnostics = Some(trace.for_root(intent.root.clone()));
    }
    if validated_opts.index_dir.is_none() {
        validated_opts.cache_lease = acquire_cache_lease(&intent.root, opts);
    }
    let opts = &validated_opts;
    cancel.check()?;
    let selection_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("history_and_primary_discovery"));
    if opts.exact_restore && (Some(&intent.root) != opts.vault.as_ref() || intent.note != opts.note)
    {
        bail!("Saved Reader path changed identity");
    }
    let start = (intent.note.is_none() && opts.note.is_none() && !opts.exact_restore)
        .then(|| now_start_note(opts.session_directory.as_deref()?, &intent.root))
        .flatten();
    let selected = match intent.note.as_ref().or(start.as_ref()) {
        Some(note) => Some(note.clone()),
        None if opts.exact_restore => {
            if Vault::discover_document(&intent.root, &mut || cancel.check())?.is_some() {
                bail!("Saved empty Reader root now contains documents; choose one explicitly");
            }
            None
        }
        None if opts.note.as_deref() == Some("") => Some(String::new()),
        None => {
            let saved =
                last_document(&intent.root)?.filter(|hint| reader_ui_state::valid_note(hint));
            let show_start_page = saved
                .as_deref()
                .is_some_and(|hint| hint.is_empty() || !intent.root.join(hint).is_file());
            let hint = saved.filter(|hint| !hint.is_empty()).and_then(|hint| {
                let path = intent.root.join(&hint);
                let validated = if snapshot.as_ref().and_then(|s| s.source(&hint)).is_some() {
                    reader_open::OpenIntent::validate_cached(&path, Some(&intent.root), None)
                } else {
                    reader_open::OpenIntent::validate(&path, Some(&intent.root), None)
                };
                validated.ok().and_then(|validated| validated.note)
            });
            match hint {
                Some(note) => Some(note),
                None if show_start_page => Some(String::new()),
                // A folder with no notes opens as an empty vault, inviting
                // the first note; unreadable Markdown stays a failure (#1123).
                None => match Vault::discover(&intent.root, &mut || cancel.check())? {
                    okilum_core::vault::Discovery::Found(rel) => Some(rel),
                    okilum_core::vault::Discovery::Empty
                    | okilum_core::vault::Discovery::CloudPending => Some(String::new()),
                    okilum_core::vault::Discovery::Unreadable => None,
                },
            }
        }
    };
    drop(selection_phase);
    // Deterministic first-read fault injection for candidate-publication tests.
    // Unix mode bits do not deny reads to root/CAP_DAC_OVERRIDE runners.
    #[cfg(test)]
    let selected = selected.filter(|rel| {
        rel.is_empty()
            || opts
                .first_document_read
                .as_ref()
                .is_none_or(|read| read(&intent.root.join(rel)).is_ok())
    });
    // A PDF, image or archive is not rendered as the first document: the Reader
    // publishes an empty one and opens the file in its viewer (#1080).
    let selected = selected.map(|rel| {
        if opens_as_file(&rel) {
            intent.note = Some(rel);
            String::new()
        } else {
            rel
        }
    });
    let inventory_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("cached_inventory_construct"));
    let mut vault = snapshot
        .as_ref()
        .map(|snapshot| snapshot.vault())
        .unwrap_or_else(|| {
            Vault::from_note_paths(selected.iter().filter(|rel| !rel.is_empty()).cloned())
        });
    vault.root = intent.root.clone();
    drop(inventory_phase);
    if let Some(trace) = &opts.diagnostics {
        trace.event("primary_selection", serde_json::json!({ "path": selected, "cached": selected.as_ref().is_some_and(|path| snapshot.as_ref().and_then(|s| s.source(path)).is_some()) }));
    }
    let document_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("primary_source_and_render"));
    let document = selected
        .map(|rel| {
            cancel.check()?;
            let saved = snapshot.as_ref().and_then(|snapshot| snapshot.source(&rel));
            let display = if rel.is_empty() {
                None
            } else {
                Some(match saved {
                    Some(text) => okilum_core::vault::DisplayNote {
                        text,
                        encoding: vault.note_encoding(&rel),
                    },
                    None => match vault.read_note_display(&rel) {
                        Ok(display) => display,
                        Err(error) => match okilum_core::note_symlink::unavailable_reason(&error) {
                            Some(reason) => {
                                return Ok((
                                    rel,
                                    prepared_links::PreparedDocument::unavailable(reason),
                                ))
                            }
                            None => return Err(error),
                        },
                    },
                })
            };
            let encoding = display
                .as_ref()
                .map(|source| source.encoding)
                .unwrap_or_default();
            let saved = display.map(|source| source.text);
            let mut document = if rel.is_empty() {
                prepared_links::PreparedDocument::empty()
            } else if opts.use_html {
                prepared_links::PreparedDocument::html(&vault, &rel, saved.clone())?
            } else {
                let document = match &saved {
                    Some(raw) => {
                        okilum_core::render::reader_document_from_source(&vault, &rel, raw)
                    }
                    None => okilum_core::render::reader_document(&vault, &rel)?,
                };
                document.into()
            };
            document.encoding = encoding;
            if encoding.read_only() {
                document.canonical_source = None;
            }
            cancel.check()?;
            Ok::<_, anyhow::Error>((rel, document))
        })
        .transpose()?;
    drop(document_phase);
    let search_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("saved_search_index_open"));
    let searcher = snapshot.as_ref().and_then(|snapshot| {
        let generation = snapshot.search_generation.as_ref()?;
        let base = reader_open::cache_path_for(&intent.root, opts).ok()?;
        open_completed_generation(&base.join("generations").join(generation))
    });
    drop(search_phase);
    if let Some(trace) = &opts.diagnostics {
        trace.event("first_worker_ready", serde_json::json!({ "notes": vault.notes.len(), "warm": snapshot.is_some(), "cached_search": searcher.is_some() }));
    }
    Ok(Event::First {
        cache_lease: opts.cache_lease.clone(),
        intent,
        vault,
        searcher: searcher.map(Box::new),
        snapshot: snapshot.and_then(|snapshot| snapshot.into_previous()),
        document,
        published: None,
        recovery_notice: None,
        path_moves: Default::default(),
        log: None,
    })
}

/// Idle cleanup after the persisted hints name the published generation. A
/// failure leaves derived generations in place and is retried next time.
pub(super) fn collect_search_generations(root: &Path, opts: &Opts) {
    let Ok(base) = reader_open::cache_path_for(root, opts) else {
        return;
    };
    if validate_external_cache(&base, root).is_ok() {
        collect_search_generations_at(&base, opts.diagnostics.as_ref());
    }
}

pub(super) fn collect_search_generations_at(
    base: &Path,
    diagnostics: Option<&super::reader_diagnostics::Trace>,
) {
    let started = std::time::Instant::now();
    let result = reader_cache::collect_generations(base);
    if let Some(trace) = diagnostics {
        trace.event(
            "search_generation_retention",
            serde_json::json!({
                "duration_ms":started.elapsed().as_secs_f64()*1000.,
                "retired":result.as_ref().ok().map(|report| report.retired.len()),
                "retained":result.as_ref().ok().map(|report| report.retained),
                "skipped":result.as_ref().ok().and_then(|report| report.skipped),
                "cleanup_errors":result.as_ref().ok().map(|report| &report.cleanup_errors),
                "error":result.as_ref().err().map(|e| format!("{e:#}")),
            }),
        );
    }
}

fn acquire_cache_lease(root: &Path, opts: &Opts) -> Option<Arc<reader_cache::Lease>> {
    let result = reader_open::cache_path_for(root, opts).and_then(|path| {
        if let Some(lease) = opts
            .cache_lease
            .as_ref()
            .filter(|lease| lease.root == root && lease.path == path)
        {
            return Ok(lease.clone());
        }
        reader_cache::Lease::acquire(path, root).map(Arc::new)
    });
    if let Some(trace) = &opts.diagnostics {
        trace.for_root(root.to_owned()).event(
            "vault_cache_lease",
            serde_json::json!({
                "acquired":result.is_ok(), "error":result.as_ref().err().map(|e| format!("{e:#}")),
            }),
        );
    }
    result.ok()
}

#[cfg(test)]
fn prepare_rest(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
) -> Result<Event> {
    prepare_rest_with_reader(root, opts, cancel, send, &mut |path| std::fs::read(path))
}

fn prepare_rest_with_snapshot(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    previous: Option<okilum_core::vault::warm::Snapshot>,
) -> Result<Event> {
    let network = okilum_core::watch::is_network_root(root);
    #[cfg(all(target_os = "linux", debug_assertions))]
    let network = network
        || std::env::var_os("OKILUM_VERIFY_NETWORK_VAULT").as_deref() == Some(root.as_os_str());
    send.send_blocking(Event::NetworkRoot(network))
        .map_err(|_| anyhow::anyhow!("Reader closed"))?;
    send.send_blocking(Event::LimitedExternalRefresh(
        network || okilum_core::watch::is_remote_fuse_root(root),
    ))
    .map_err(|_| anyhow::anyhow!("Reader closed"))?;
    let vault_root = root.to_path_buf();
    prepare_rest_with_io_and_snapshot(
        root,
        opts,
        cancel,
        send,
        &mut |path| okilum_core::vault::read_note_source_bytes(&vault_root, path),
        |root| {
            // Native events miss other clients' writes on a share (#516):
            // walk metadata periodically instead, shown in the header.
            if network {
                return VaultWatcher::polling(root).map_err(anyhow::Error::new);
            }
            VaultWatcher::new(root).map_err(anyhow::Error::new)
        },
        MAX_MEMORY_SEARCH_BYTES,
        previous,
        true,
    )
}

#[cfg(test)]
fn prepare_rest_with_reader(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<Event> {
    prepare_rest_with_io(
        root,
        opts,
        cancel,
        send,
        read,
        |root| VaultWatcher::new(root).map_err(anyhow::Error::new),
        MAX_MEMORY_SEARCH_BYTES,
    )
}

#[cfg(test)]
fn prepare_rest_with_io(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    watch: impl FnOnce(&Path) -> Result<VaultWatcher>,
    memory_search_budget: usize,
) -> Result<Event> {
    prepare_rest_with_io_and_snapshot(
        root,
        opts,
        cancel,
        send,
        read,
        watch,
        memory_search_budget,
        None,
        false,
    )
}

// The final inputs inject I/O failures in preparation tests.
#[allow(clippy::too_many_arguments)]
fn prepare_rest_with_io_and_snapshot(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    watch: impl FnOnce(&Path) -> Result<VaultWatcher>,
    memory_search_budget: usize,
    previous: Option<okilum_core::vault::warm::Snapshot>,
    parallel: bool,
) -> Result<Event> {
    cancel.check()?;
    let outside_capture = if opts.publication_vault.is_some() {
        if let Some(snapshot) = opts.outside_notes.as_deref().and_then(|notes| notes.get()) {
            snapshot.revalidate(root);
        }
        None
    } else {
        opts.outside_notes.as_deref()
    };
    send.send_blocking(Event::Progress("Watching for changes".into()))
        .map_err(|_| anyhow::anyhow!("Reader closed"))?;
    let base =
        reader_open::cache_path_for(root, opts).context("Choose external Reader search cache")?;
    let mut warnings = Vec::new();
    let disk_cache = match validate_external_cache(&base, root) {
        Ok(()) => true,
        Err(error) if error.chain().any(|cause| cause.is::<std::io::Error>()) => {
            warnings.push(preparation_warning(&base, "validate search cache", &error));
            false
        }
        Err(error) => return Err(error), // Unsafe cache locations remain a failed open.
    };
    let mut disk_search = disk_cache;
    // Register before inventory so events during scan/index are retained.
    let watcher_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("watcher_registration"));
    let mut watcher = match watch(root) {
        Ok(watcher) => Some(watcher),
        Err(error) => {
            warnings.push(preparation_warning(
                root,
                "watch vault (automatic refresh unavailable)",
                &error.context(format!(
                    "Register recursive change watcher {}",
                    okilum_core::vault::display_path(root)
                )),
            ));
            None
        }
    };
    drop(watcher_phase);
    use okilum_core::vault::warm;
    let bank_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("reconcile_source_bank_load"));
    let mut previous = if disk_search {
        previous.or_else(|| {
            let loaded = warm::Snapshot::load_checked(&base, root);
            if let Some(trace) = &opts.diagnostics {
                trace.event(
                    "reconcile_source_cache",
                    serde_json::json!({
                        "found": loaded.is_ok(),
                        "reason": loaded.as_ref().err().map(|error| format!("{error:#}")),
                    }),
                );
            }
            loaded.ok()
        })
    } else {
        None
    };
    drop(bank_phase);
    let replay_phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("replay_cursor_load"));
    let replay = reader_replay::prepare(
        root,
        opts.session_directory.as_deref(),
        previous.as_ref().map(|p| p.id.as_str()),
    );
    drop(replay_phase);
    if let Some(trace) = &opts.diagnostics {
        trace.event(
            "replay_invalidations",
            serde_json::json!({
                "dirty_paths": replay.dirty.len(),
                "whole_root_dirty": replay.dirty.iter().any(String::is_empty),
                "directory_paths": replay.directories.len(),
                "root_directory_changed": replay.directories.iter().any(String::is_empty),
                "force_all": replay.force_all,
            }),
        );
    }
    if let Some(snapshot) = &mut previous {
        snapshot.invalidate_paths(&replay.dirty);
    }
    let force_source_read = replay.force_all || opts.force_source_read;
    let mut priority = opts.note.iter().cloned().collect::<Vec<_>>();
    if let Some(current) = &opts.note {
        if let Some(parent) = Path::new(current).parent() {
            let parent = okilum_core::vault::note_path(parent);
            priority.push(if parent.is_empty() {
                "/".into()
            } else {
                format!("{parent}/")
            });
        }
        if let Some(saved) = &previous {
            // Reuse the prepared graph, including Markdown/property/ambiguous
            // targets. Scheduling must not introduce per-link filesystem I/O.
            priority.extend(saved.linked_paths_from(current));
        }
    }
    priority.extend(opts.reconcile_recent.iter().cloned());
    // Checkpoint generations published here stay pinned until the persisted
    // hints name them, so idle collection cannot retire them in between.
    let mut publication_pins = Vec::new();
    loop {
        cancel.check()?;
        let mut last = std::time::Instant::now();
        let mut measured_phase = String::new();
        let mut phase_started = std::time::Instant::now();
        let reconcile_phase = opts
            .diagnostics
            .as_ref()
            .map(|trace| trace.phase("background_reconcile"));
        let mut report = |phase: &str, count| {
            if phase != measured_phase {
                if !measured_phase.is_empty() {
                    if let Some(trace) = &opts.diagnostics {
                        trace.event("reconcile_phase", serde_json::json!({ "name": measured_phase, "duration_ms": phase_started.elapsed().as_secs_f64() * 1000., "notes": count }));
                    }
                }
                measured_phase = phase.to_owned();
                phase_started = std::time::Instant::now();
            }
            cancel.check()?;
            if last.elapsed() >= Duration::from_millis(80) {
                progress(
                    send,
                    format!(
                        "{phase} · {}",
                        crate::count_label::count_label(count, "note", "notes")
                    ),
                )?;
                last = std::time::Instant::now();
            }
            Ok(())
        };
        let publish_metadata = |vault: &Vault| {
            send.send_blocking(Event::Inventory {
                vault: Arc::new(vault.clone()),
                reconciled_names: None,
            })
            .map_err(|_| anyhow::anyhow!("Reader closed"))
        };
        let reconciled = if parallel {
            warm::reconcile_parallel_prioritized_with_inventory(
                root,
                previous.as_ref(),
                force_source_read,
                &priority,
                &mut report,
                publish_metadata,
                outside_capture,
            )
        } else {
            warm::reconcile_with_reader_and_inventory(
                root,
                previous.as_ref(),
                force_source_read,
                &mut report,
                read,
                publish_metadata,
            )
        };
        let (vault, mut snapshot, stats) = reconciled.with_context(|| {
            format!(
                "Scan vault inventory {}",
                okilum_core::vault::display_path(root)
            )
        })?;
        if let Some(trace) = &opts.diagnostics {
            trace.event("reconcile_phase", serde_json::json!({ "name": measured_phase, "duration_ms": phase_started.elapsed().as_secs_f64() * 1000. }));
        }
        drop(reconcile_phase);
        if let Some(trace) = &opts.diagnostics {
            trace.event("reconcile_stats", serde_json::json!({ "notes": vault.notes.len(), "read": stats.read, "reused": stats.reused, "unreadable": vault.unreadable.len(), "cloud_pending": vault.cloud_placeholders.len(), "replay_force_all": replay.force_all, "manual_force_read": opts.force_source_read, "reuse": stats.reuse, "graph_reused": stats.graph_reused, "graph_refresh": stats.graph_refresh, "graph_updated_sources":if stats.graph_reused { stats.affected.len() } else { vault.notes.len() } }));
        }
        let search_phase = opts
            .diagnostics
            .as_ref()
            .map(|trace| trace.phase("background_search_prepare"));
        let published = match opts
            .publication_vault
            .as_ref()
            .filter(|previous| previous.publish_semantics(&vault))
        {
            Some(previous) => previous.clone(),
            None => Arc::new(vault),
        };
        let vault = &*published;
        let names = vault
            .notes
            .iter()
            .filter(|note| {
                snapshot.has_source(&note.path) || vault.note_link_is_unavailable(&note.path)
            })
            .cloned();
        // The Ready inventory and its incremental baseline share this index, so
        // note opens and Live Preview blocks never build it on the UI (#2803).
        published.warm_attachment_index();
        send.send_blocking(Event::Inventory {
            reconciled_names: Some(okilum_core::quick_open::inventory(names, &vault.entries)),
            vault: published.clone(),
        })
        .map_err(|_| anyhow::anyhow!("Reader closed"))?;
        #[cfg(test)]
        if let Some(hook) = &opts.rest_snapshot_hook {
            hook();
        }
        // Content-addressed immutable generations need no shared mutable pointer.
        // Concurrent attempts may reuse the same completed bytes, never delete an
        // active index, or publish an older generation over newer data.
        // An unchanged graph keeps its completed generation; skip materialising
        // SearchDocuments and hashing every source byte on cache hits.
        let reuse_generation = disk_search
            && stats.graph_reused
            && stats.affected.is_empty()
            && snapshot.search_generation.is_some();
        if !reuse_generation {
            progress(send, "Checking search data".into())?;
        }
        let mut documents: Option<Vec<okilum_core::search::SearchDocument>> = None;
        let mut generation = String::new();
        let mut searcher = None;
        if disk_search && stats.graph_reused {
            if let Some(old_generation) = &snapshot.search_generation {
                let prior = base.join("generations").join(old_generation);
                if stats.affected.is_empty() {
                    generation = old_generation.clone();
                } else {
                    let updated: Vec<_> = vault
                        .notes
                        .iter()
                        .filter(|note| stats.affected.contains(&note.path))
                        .filter_map(|note| {
                            Some(okilum_core::search::SearchDocument {
                                path: note.path.clone(),
                                title: note.title.clone(),
                                text: snapshot.source_cow(&note.path)?.into_owned(),
                            })
                        })
                        .collect();
                    let removed: Vec<_> = stats
                        .affected
                        .iter()
                        .filter(|path| {
                            !snapshot.is_note_source(path)
                                || vault.note_encoding(path)
                                    == okilum_core::text_encoding::TextEncoding::Unsupported
                        })
                        .cloned()
                        .collect();
                    match prepare_search_batch(vault, &updated, &removed, &base, &prior, cancel) {
                        Ok(Some((prepared, published, pin))) => {
                            searcher = Some(prepared);
                            generation = published;
                            publication_pins.push(pin);
                            if let Some(trace) = &opts.diagnostics {
                                trace.event("search_incremental_prepare", serde_json::json!({"updated":updated.len(),"removed":removed.len(),"baseline_hit":true}));
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            cancel.check()?;
                            if let Some(trace) = &opts.diagnostics {
                                trace.event(
                                    "search_incremental_fallback",
                                    serde_json::json!({"cause":format!("{error:#}")}),
                                );
                            }
                        }
                    }
                }
            }
        }
        if disk_search && searcher.is_none() {
            if generation.is_empty() {
                let (built, computed) =
                    snapshot.search_documents(&vault.notes, true, &mut || cancel.check())?;
                documents = Some(built);
                generation = computed.unwrap_or_default();
            }
            let destination = base.join("generations").join(&generation);
            match prepare_search_generation(
                vault,
                Some(&snapshot),
                &mut documents,
                &base,
                &destination,
                opts,
                cancel,
                send,
            ) {
                Ok(prepared) => searcher = Some(prepared),
                Err(error) => {
                    cancel.check()?; // Cancellation is never converted into partial success.
                    warnings.push(preparation_warning(&base, "persist search cache", &error));
                    disk_search = false;
                }
            }
        }
        if searcher.is_none() {
            let docs = match &mut documents {
                Some(docs) => docs.as_slice(),
                None => {
                    let (built, _) =
                        snapshot.search_documents(&vault.notes, false, &mut || cancel.check())?;
                    documents.insert(built).as_slice()
                }
            };
            let source_bytes = docs.iter().fold(0usize, |total, document| {
                total.saturating_add(document.text.len())
            });
            if source_bytes <= memory_search_budget {
                progress(send, "Preparing search in memory".into())?;
                searcher = Some(
                    Searcher::build_snapshot_in_memory(vault, docs, &mut |_, _| cancel.check())
                        .context("Build in-memory Reader search fallback")?,
                );
            } else {
                warnings.push(preparation_warning(&base, "prepare search (unavailable)",
                    &anyhow::anyhow!("Search is unavailable: {source_bytes} bytes of readable content exceeds the {memory_search_budget}-byte in-memory fallback limit. Reading, note-name search and backlinks remain available.")));
            }
        }
        drop(search_phase);
        snapshot.search_generation = disk_search.then_some(generation);
        cancel.check()?;
        if let Some(changes) = watcher
            .as_mut()
            .and_then(VaultWatcher::drain_preparation_changes)
        {
            if let Some(trace) = &opts.diagnostics {
                trace.event("reconcile_scan_time_changes", serde_json::json!({
                    "changed":changes.changed.len(), "removed":changes.removed.len(),
                    "directory_hints":changes.directories.len(), "rescan":changes.rescan,
                    "examples":changes.changed.iter().chain(&changes.removed).chain(&changes.directories).take(8).collect::<Vec<_>>()
                }));
            }
            previous = Some(snapshot);
            progress(send, "Updating changed notes".into())?;
            continue;
        }
        if disk_cache && vault.inventory_scanned {
            let _phase = opts
                .diagnostics
                .as_ref()
                .map(|trace| trace.phase("snapshot_persist"));
            match warm::save_provisional(&snapshot, vault, &base, opts.note.as_deref()) {
                Ok(()) => {
                    if let Err(error) = replay.save(&snapshot.id) {
                        diagnostic_error!("Cannot save replay cursor: {error}");
                    }
                }
                Err(error) => {
                    diagnostic_error!("Cannot save warm Reader snapshot: {error}");
                    if let Some(trace) = &opts.diagnostics {
                        trace.event(
                            "snapshot_persist_failed",
                            serde_json::json!({ "error": format!("{error:#}") }),
                        );
                    }
                }
            }
        }
        super::reader_diagnostics::record_scan_with_warnings(
            vault,
            &warnings,
            opts.session_directory.as_deref(),
        );
        let title_phase = opts
            .diagnostics
            .as_ref()
            .map(|trace| trace.phase("cached_backlink_titles"));
        let titles = snapshot.display_titles(&vault.notes);
        drop(title_phase);
        drop(publication_pins);
        let root_unavailable = network_root_unavailable(&published);
        return Ok(Event::Ready {
            move_snapshot: Box::new(snapshot),
            vault: published,
            searcher: searcher.map(Box::new),
            watcher,
            warnings,
            index: Some(base),
            titles,
            path_moves: Default::default(),
            root_unavailable,
        });
    }
}

fn preparation_warning(
    path: &Path,
    operation: &'static str,
    error: &anyhow::Error,
) -> okilum_core::vault::UnreadableEntry {
    okilum_core::vault::UnreadableEntry {
        path: path.to_path_buf(),
        operation,
        error: okilum_core::vault::display_error(&format!("{error:#}")),
    }
}

/// An image resolved from the previous inventory may still have a file URL
/// after its asset moved. Re-render it when publishing the reconciled graph.
pub(super) fn render_depends_on_inventory(rendered: &str) -> bool {
    okilum_core::render::has_pending_embeds(rendered)
        || okilum_core::render::has_unavailable_images(rendered)
        || (rendered.contains("![") && rendered.contains("file://"))
}

/// Fork a completed immutable baseline; never mutate an index used by First or
/// another Reader. Publication uses the same complete-marker scheme as save.
fn prepare_search_batch(
    vault: &Vault,
    documents: &[okilum_core::search::SearchDocument],
    removed: &[String],
    base: &Path,
    prior: &Path,
    cancel: &Cancellation,
) -> Result<Option<(Searcher, String, reader_cache::GenerationPin)>> {
    // Repairs belong to this exact generation, never an older ID. Incremental
    // checkpoints (and Windows full builds) intentionally have no direct index.
    let Some(old) = open_completed_generation(prior) else {
        return Ok(None);
    };
    cancel.check()?;
    // The session copy lives in the app cache, not the system temp folder, whose
    // per-user quota can be exhausted while the disk is nearly empty (#933).
    let sessions = base.join("sessions");
    Searcher::reclaim_abandoned_sessions(&sessions);
    let searcher = old
        .fork_session_in(&sessions)
        .context("Fork the search session")?;
    drop(old);
    searcher
        .update_snapshot_batch(vault, documents, removed)
        .context("Update the forked search index")?;
    cancel.check()?;
    use sha2::{Digest, Sha256};
    let generation = format!("{:x}", Sha256::digest(uuid::Uuid::new_v4().as_bytes()));
    let pin = reader_cache::GenerationPin::acquire(base, &generation)?;
    let repairs = base
        .join("generations")
        .join(format!("{generation}.repairs"));
    std::fs::create_dir_all(&repairs)?;
    let owned = tempfile::Builder::new()
        .prefix("session-")
        .tempdir_in(&repairs)?;
    searcher.copy_committed_to(owned.path())?;
    cancel.check()?;
    std::fs::write(owned.path().join("complete"), b"1")?;
    let _ = owned.keep();
    Ok(Some((searcher, generation, pin)))
}

/// The pin is taken before lookup and staging and travels with the returned
/// searcher, which reads the published directory for its whole lifetime.
#[allow(clippy::too_many_arguments)]
fn prepare_search_generation(
    vault: &Vault,
    snapshot: Option<&okilum_core::vault::warm::Snapshot>,
    documents: &mut Option<Vec<okilum_core::search::SearchDocument>>,
    base: &Path,
    destination: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
) -> Result<Searcher> {
    let pin = pin_generation(destination).with_context(|| {
        format!(
            "Pin external search generation {}",
            okilum_core::vault::display_path(destination)
        )
    })?;
    prepare_search_generation_pinned(
        vault,
        snapshot,
        documents,
        base,
        destination,
        opts,
        cancel,
        send,
    )
    .map(|searcher| searcher.pinned(pin))
}

#[allow(clippy::too_many_arguments)]
fn prepare_search_generation_pinned(
    vault: &Vault,
    snapshot: Option<&okilum_core::vault::warm::Snapshot>,
    documents: &mut Option<Vec<okilum_core::search::SearchDocument>>,
    base: &Path,
    destination: &Path,
    _opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
) -> Result<Searcher> {
    use okilum_core::vault::display_path;
    let cached = {
        let _phase = _opts
            .diagnostics
            .as_ref()
            .map(|trace| trace.phase("search_generation_lookup"));
        open_completed_unpinned(destination)
    };
    if let Some(trace) = &_opts.diagnostics {
        trace.event(
            "search_generation_cache",
            serde_json::json!({"hit":cached.is_some()}),
        );
    }
    if let Some(searcher) = cached {
        return Ok(searcher);
    }
    let documents = match documents {
        Some(docs) => docs.as_slice(),
        None => {
            let snapshot = snapshot.context("Missing source snapshot for search build")?;
            let (built, _) =
                snapshot.search_documents(&vault.notes, false, &mut || cancel.check())?;
            documents.insert(built).as_slice()
        }
    };
    // Windows does not permit moving directories with open descendant handles.
    // Build an immutable UUID sibling in the existing repairs namespace instead.
    // The completion marker publishes it; unfinished builds remain invisible.
    let in_place = cfg!(windows);
    #[cfg(test)]
    let in_place = in_place || _opts.search_publish_in_place;
    let id = uuid::Uuid::new_v4();
    let mut owned = Staging(
        if in_place {
            destination.with_extension("repairs").join(id.to_string())
        } else {
            // Named by family so collection can reclaim a crashed attempt.
            base.join("attempts").join(format!(
                "{}.{id}",
                destination
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ))
        },
        true,
    );
    progress(send, "Preparing search".into())?;
    let mut last = std::time::Instant::now();
    let built = Searcher::build_snapshot(vault, documents, &owned.0, &mut |phase, count| {
        #[cfg(test)]
        if let Some(hook) = &_opts.index_build_hook {
            hook(&owned.0);
        }
        cancel.check()?;
        if last.elapsed() >= Duration::from_millis(80) {
            progress(
                send,
                format!(
                    "{phase} · {}",
                    crate::count_label::count_label(count, "note", "notes")
                ),
            )?;
            last = std::time::Instant::now();
        }
        Ok(())
    })
    .with_context(|| {
        format!(
            "Build external search generation {}",
            display_path(&owned.0)
        )
    })?;
    built
        .finish_build()
        .context("Finish search indexing and merges")?;
    cancel.check()?;
    let marker = owned.0.join("complete");
    std::fs::write(&marker, b"1")
        .with_context(|| format!("Write search completion marker {}", display_path(&marker)))?;
    if in_place {
        // Publication transfers cleanup ownership before opening: another Reader
        // can already use the completed generation even if our open fails.
        owned.1 = false;
        return Searcher::open(&owned.0).with_context(|| {
            format!(
                "Open published search generation {}",
                display_path(&owned.0)
            )
        });
    }
    let generations = destination.parent().unwrap();
    std::fs::create_dir_all(generations).with_context(|| {
        format!(
            "Create search generations directory {}",
            display_path(generations)
        )
    })?;
    match std::fs::rename(&owned.0, destination) {
        Ok(()) => Searcher::open(destination).with_context(|| {
            format!(
                "Open published search generation {}",
                display_path(destination)
            )
        }),
        Err(publish_error) => {
            if let Some(searcher) = open_completed_unpinned(destination) {
                return Ok(searcher);
            }
            // Never delete a corrupt/concurrently published generation in use.
            let repairs = destination.with_extension("repairs");
            let repair = (|| -> Result<Searcher> {
                std::fs::create_dir_all(&repairs).with_context(|| {
                    format!("Create search repair directory {}", display_path(&repairs))
                })?;
                let repaired = repairs.join(uuid::Uuid::new_v4().to_string());
                cancel.check()?;
                std::fs::rename(&owned.0, &repaired).with_context(|| {
                    format!(
                        "Move search staging {} to {}",
                        display_path(&owned.0),
                        display_path(&repaired)
                    )
                })?;
                Searcher::open(&repaired).with_context(|| {
                    format!(
                        "Open repaired search generation {}",
                        display_path(&repaired)
                    )
                })
            })();
            repair.with_context(|| {
                format!(
                    "Publish search generation {} to {} failed: {publish_error}",
                    display_path(&owned.0),
                    display_path(destination)
                )
            })
        }
    }
}

fn pin_generation(destination: &Path) -> Result<reader_cache::GenerationPin> {
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .context("Invalid search generation path")?;
    let base = destination
        .parent()
        .and_then(Path::parent)
        .context("Search generation has no cache directory")?;
    reader_cache::GenerationPin::acquire(base, name)
}

/// Open a completed generation pinned for the searcher's lifetime. Without a
/// pin the generation is not used: collection could retire it under us.
fn open_completed_generation(destination: &Path) -> Option<Searcher> {
    let pin = pin_generation(destination).ok()?;
    open_completed_unpinned(destination).map(|searcher| searcher.pinned(pin))
}

/// Callers must already hold a pin on the generation family.
fn open_completed_unpinned(destination: &Path) -> Option<Searcher> {
    let open = |path: &Path| {
        path.join("complete")
            .is_file()
            .then(|| Searcher::open(path).ok())
            .flatten()
    };
    open(destination).or_else(|| {
        std::fs::read_dir(destination.with_extension("repairs"))
            .ok()?
            .filter_map(Result::ok)
            .find_map(|entry| open(&entry.path()))
    })
}

fn progress(send: &async_channel::Sender<Event>, phase: String) -> Result<()> {
    send.send_blocking(Event::Progress(phase))
        .map_err(|_| anyhow::anyhow!("Reader closed"))
}

struct Staging(PathBuf, bool);
impl Drop for Staging {
    fn drop(&mut self) {
        if self.1 {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// A document's outline and the milliseconds its scan took.
type PreparedOutline = (Vec<okilum_core::document_links::HeadingEntry>, f64);

pub(crate) struct PendingDocument {
    intent: reader_open::OpenIntent,
    path_moves: reader_path_moves::Plan,
    vault: Vault,
    searcher: Option<Box<Searcher>>,
    rel: String,
    document: prepared_links::PreparedDocument,
    content: Entity<TextViewState>,
    published: Option<async_channel::Sender<()>>,
    log: Option<reader_log::LogDocument>,
    _observer: Subscription,
    languages_prepared: bool,
    language_task: Option<Task<()>>,
    /// The outline, scanned while the TextView parses (#3073).
    outline_task: Option<Task<Option<PreparedOutline>>>,
    /// When this document was staged: the open's `note_open_prepare`
    /// diagnostic (#3073).
    staged_at: std::time::Instant,
}

/// Install the outline and mark the code languages prepared; the
/// `note_open_prepare` diagnostic splits the wait by cause (#3073).
fn mark_languages_prepared(
    pending: &mut PendingDocument,
    parsed_at: std::time::Instant,
    languages_ms: f64,
    outline: Option<PreparedOutline>,
    trace: Option<&reader_diagnostics::Trace>,
) {
    let outline_ms = outline.as_ref().map(|(_, ms)| *ms);
    pending.document.outline = outline.map(|(outline, _)| outline);
    pending.languages_prepared = true;
    if let Some(trace) = trace {
        trace.event(
            "note_open_prepare",
            serde_json::json!({
                "duration_ms": pending.staged_at.elapsed().as_secs_f64() * 1000.,
                "parse_ms": (parsed_at - pending.staged_at).as_secs_f64() * 1000.,
                "code_languages_ms": languages_ms,
                "outline_ms": outline_ms,
                "bytes": pending.document.source.len(),
            }),
        );
    }
}

/// Saved Source, or Settings → Editor → Open notes in → Edit (#2817).
fn note_opens_in_source(root: &Path, rel: &str, cx: &App) -> bool {
    if !rel.to_ascii_lowercase().ends_with(".md") {
        return false;
    }
    if reader_ui_state::layout(root, cx).is_some_and(|(saved, _)| saved.source) {
        return true;
    }
    reader_ui_state::note_open_mode(cx) == reader_ui_state::NoteOpenMode::Edit
}

#[cfg(test)]
mod source_open_probe {
    use std::cell::Cell;

    thread_local! {
        static HELD: Cell<u32> = const { Cell::new(0) };
        static SHOWN_BEFORE_PREVIEW: Cell<bool> = const { Cell::new(false) };
        static UI_MS: Cell<f64> = const { Cell::new(f64::NAN) };
    }

    pub(super) fn reset() {
        HELD.with(|held| held.set(0));
        SHOWN_BEFORE_PREVIEW.with(|shown| shown.set(false));
        UI_MS.with(|ui_ms| ui_ms.set(f64::NAN));
    }

    pub(super) fn hold() {
        HELD.with(|held| held.set(held.get() + 1));
    }

    pub(super) fn shown(before_preview: bool, ui_ms: f64) {
        SHOWN_BEFORE_PREVIEW.with(|shown| shown.set(before_preview));
        UI_MS.with(|slot| slot.set(ui_ms));
    }

    pub(super) fn held() -> u32 {
        HELD.with(|held| held.get())
    }

    pub(super) fn shown_before_preview() -> bool {
        SHOWN_BEFORE_PREVIEW.with(|shown| shown.get())
    }

    pub(super) fn ui_ms() -> f64 {
        UI_MS.with(|ui_ms| ui_ms.get())
    }
}

impl Reader {
    #[allow(clippy::too_many_arguments)] // One atomic document/inventory publication.
    fn stage_first_document(
        &mut self,
        intent: reader_open::OpenIntent,
        vault: Vault,
        document: Option<(String, prepared_links::PreparedDocument)>,
        searcher: Option<Box<Searcher>>,
        published: Option<async_channel::Sender<()>>,
        log: Option<reader_log::LogDocument>,
        path_moves: reader_path_moves::Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((rel, document)) = document else {
            // A terminal candidate result is not a publication. Keep every
            // field of the previously usable Reader, including its watcher.
            if let Some(load) = &mut self.loading {
                load.phase = "This folder contains no readable Markdown documents.".into();
                load.active = false;
                load.opts.cache_lease = None;
                load.cancellation.cancel();
            }
            drop(published);
            cx.notify();
            return;
        };
        let configured = reader_plugins(
            self.vault_root.clone(),
            TextView::markdown("prepared-reader-configuration", ""),
            cx.entity().downgrade(),
            self.sel_format,
            Arc::default(),
            &self.pane.link_identities,
            !self.single_file
                && reader_features::enabled(reader_features::Feature::Agents, cx)
                && okilum_core::agent_imports::is_agent_document(&rel),
        );
        let _phase = self.loading.as_ref().and_then(|load| {
            load.opts
                .diagnostics
                .as_ref()
                .map(|trace| trace.phase("text_state_stage"))
        });
        let content = cx.new(|cx| {
            let mut state = if self.pane.use_html {
                TextViewState::html("", cx)
            } else {
                TextViewState::markdown("", cx)
            }
            .scrollable(true)
            .selectable(true)
            .selection_format(self.sel_format)
            .retain_selection_on_layout(true);
            configured.prepare_state(&mut state, cx);
            state.set_text_with_source(
                &document.source,
                document.original.clone().map(SharedString::from),
                cx,
            );
            state
        });
        // The pending document belongs to this pane. While another pane is
        // active its parse progress waits; `resume_active_pane` publishes it
        // once this pane is active again.
        let pane = self.pane.id();
        let observer = cx.observe_in(&content, window, move |this, _, window, cx| {
            if this.is_active_pane(pane) {
                this.publish_pending_document(window, cx)
            }
        });
        // The outline scan is linear but slow on a long note; run it beside
        // the parse rather than on the UI thread at publication (#3073).
        let outline_task = (!self.pane.use_html).then(|| {
            let source = document.source.clone();
            cx.background_executor().spawn(async move {
                let started = std::time::Instant::now();
                // Contain parser panics inside the worker so the UI can still
                // publish the document. An empty outline also prevents a retry
                // of the same failing scan on the UI thread.
                let outline = std::panic::catch_unwind(|| crate::note_outline(&source))
                    .unwrap_or_else(|_| {
                        diagnostic_error!("Note outline preparation panicked");
                        Vec::new()
                    });
                Some((outline, started.elapsed().as_secs_f64() * 1000.))
            })
        });
        self.pane.pending_open_document = Some(PendingDocument {
            intent,
            path_moves,
            vault,
            searcher,
            rel,
            document,
            content,
            published,
            log,
            _observer: observer,
            languages_prepared: false,
            language_task: None,
            outline_task,
            staged_at: std::time::Instant::now(),
        });
        self.publish_pending_document(window, cx);
    }

    /// The heading scan stays on the worker. An empty outline stands in until
    /// it finishes, so publication does not scan a long note on the UI thread.
    fn defer_preview_outline(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pane.pending_open_document.as_mut() else {
            return;
        };
        if pending.document.outline.is_some() {
            return;
        }
        pending.document.outline = Some(Vec::new());
        let Some(task) = pending.outline_task.take() else {
            return;
        };
        let rel = pending.rel.clone();
        cx.spawn(async move |this, cx| {
            let outline = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some((outline, _)) = outline else {
                    return;
                };
                if this.pane.current_rel != rel {
                    return;
                }
                this.pane.outline = outline;
                if this.pane.editing.is_none() {
                    this.outline_list.reset_with_uniform_height(
                        this.pane.outline.len(),
                        px(super::OUTLINE_ROW_HEIGHT),
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn publish_pending_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pane.pending_open_document.as_ref() else {
            return;
        };
        let mut status = pending.content.read(cx).preparation_status();
        // Before a new window's first draw, Read waits for its parse within
        // the first-draw budget, so that draw shows the note (#3563).
        if let Some(deadline) = self.first_draw_deadline.filter(|_| {
            status.is_none()
                && !(!self.pane.use_html
                    && note_opens_in_source(&pending.intent.root, &pending.rel, cx))
        }) {
            let content = pending.content.clone();
            content.update(cx, |state, cx| {
                state.wait_for_preparation(
                    deadline.saturating_duration_since(std::time::Instant::now()),
                    cx,
                )
            });
            status = content.read(cx).preparation_status();
        }
        let Some(pending) = self.pane.pending_open_document.as_ref() else {
            return;
        };
        // Source does not need the hidden Reader preview. A 10 MiB note's
        // parse is about a second and was the rest of the open after the UI
        // freeze was fixed (#3073). Publish the editor while that parse runs.
        let source_first = status.is_none()
            && !self.pane.use_html
            && note_opens_in_source(&pending.intent.root, &pending.rel, cx);
        if status.is_none() && !source_first {
            #[cfg(test)]
            source_open_probe::hold();
            return;
        }
        if source_first {
            self.defer_preview_outline(cx);
        }
        if status.as_ref().is_some_and(|status| status.is_ok()) {
            let pane = self.pane.id();
            let trace = self
                .loading
                .as_ref()
                .and_then(|load| load.opts.diagnostics.clone());
            let pending = self.pane.pending_open_document.as_mut().unwrap();
            if !pending.languages_prepared {
                if pending.language_task.is_none() {
                    let parsed_at = std::time::Instant::now();
                    if let Some(trace) = &trace {
                        trace.event(
                            "note_open_parse",
                            serde_json::json!({
                                "duration_ms": (parsed_at - pending.staged_at).as_secs_f64() * 1000.,
                                "bytes": pending.document.source.len(),
                            }),
                        );
                    }
                    let content = pending.content.clone();
                    let work = content
                        .read(cx)
                        .prepare_code_languages(reader_code_language::resolver(), cx);
                    let outline = pending.outline_task.take();
                    let prepared = async move {
                        work.await;
                        let languages_ms = parsed_at.elapsed().as_secs_f64() * 1000.;
                        let outline = match outline {
                            Some(task) => task.await,
                            None => None,
                        };
                        (languages_ms, outline)
                    };
                    // Before a new window's first draw both run on workers
                    // within the first-draw budget, so that draw shows the
                    // note (#3563). Otherwise, or when the budget runs out,
                    // they finish asynchronously as before.
                    let prepared = match self.first_draw_deadline {
                        Some(deadline) => match cx.foreground_executor().block_with_timeout(
                            deadline.saturating_duration_since(std::time::Instant::now()),
                            prepared,
                        ) {
                            Ok((languages_ms, outline)) => {
                                mark_languages_prepared(
                                    pending,
                                    parsed_at,
                                    languages_ms,
                                    outline,
                                    trace.as_ref(),
                                );
                                None
                            }
                            Err(rest) => Some(futures_util::FutureExt::boxed_local(rest)),
                        },
                        None => Some(futures_util::FutureExt::boxed_local(prepared)),
                    };
                    if let Some(prepared) = prepared {
                        pending.language_task = Some(cx.spawn_in(window, async move |this, cx| {
                            let (languages_ms, outline) = prepared.await;
                            let _ = this.update_in_own_window(cx, |this, window, cx| {
                                // Mark the pane that started the work, even when
                                // another pane is active now; a closed pane took
                                // its pending document with it.
                                let Some(pending) = this
                                    .surface_mut(pane)
                                    .and_then(|surface| surface.pending_open_document.as_mut())
                                else {
                                    return;
                                };
                                if pending.content != content {
                                    return;
                                }
                                mark_languages_prepared(
                                    pending,
                                    parsed_at,
                                    languages_ms,
                                    outline,
                                    trace.as_ref(),
                                );
                                if this.is_active_pane(pane) {
                                    this.publish_pending_document(window, cx);
                                }
                            });
                        }));
                    }
                }
                if !pending.languages_prepared {
                    return;
                }
            }
        }
        if self.pane.pending_open_document.is_some() && self.leaving_deleted_note(None, cx) {
            self.ask_leaving_deleted_note(
                Box::new(|this, window, cx| this.publish_pending_document(window, cx)),
                window,
                cx,
            );
            return;
        }
        let Some(pending) = self.pane.pending_open_document.take() else {
            return;
        };
        if let Some(Err(error)) = status {
            if let Some(load) = &mut self.loading {
                load.phase = error;
                load.active = false;
                load.cancellation.cancel();
            }
            cx.notify();
            return;
        }
        self.pane.navigation.preparation_generation =
            self.pane.navigation.preparation_generation.wrapping_add(1);
        #[cfg(any(unix, windows))]
        {
            self.creation = None;
        }
        // Switching the displayed folder's mode changes its capabilities,
        // not its document. A cold candidate has no attachment inventory yet;
        // replacing the render would drop images and reset the viewport (#593).
        // Ready reconciles any source edits against the complete inventory.
        let switching_mode = self.single_file != pending.intent.single_file
            && self.vault_root == pending.intent.root;
        let preserve_preview = switching_mode
            && self.pane.file_preview.as_ref().is_some_and(|preview| {
                pending.intent.note.as_deref() == Some(preview.rel.as_str())
            });
        let preserve_document = switching_mode
            && (self.pane.current_rel == pending.rel || preserve_preview)
            && self.document_ready();
        let root_changed = self.vault_root != pending.intent.root;
        if root_changed {
            self.tree_preview.close();
            self.reminder_notifier.reset_banner();
        }
        self.vault_root = pending.intent.root.clone();
        self.scratch_storage = self.session_directory.as_deref().is_some_and(|state| {
            okilum_shell_kit::draft_storage::Storage::new(state).contains(&self.vault_root)
        });
        let opts = &self.loading.as_ref().unwrap().opts;
        self.single_file = pending.intent.single_file;
        if self.single_file {
            self.shared_session = None;
            self.shared_version = 0;
            self.archive_state = Default::default();
            self.archive_successor_root = None;
            self.archive_successor_ambiguous.clear();
            self.archive_lookup_notice = None;
        } else {
            self.quick_viewer_vault = None;
        }
        self.index_dir = if self.single_file {
            None
        } else {
            reader_open::cache_path_for(&self.vault_root, opts).ok()
        };
        self.cache_lease = opts.cache_lease.clone();
        // No predecessor-root capability survives publication. Eligibility is
        // installed only by the matching background preference result.
        self.panel_settings = None;
        self.panel_preferences_ready = false;
        self.resizing_panel = None;
        self.vault = Arc::new(pending.vault);
        self.outside_notes = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.outside_notes.clone());
        if !self.single_file {
            self.apply_startup_moves(&pending.path_moves, cx);
        }
        if self.single_file {
            // Retire vault-only projections and invalidate any late Inbox result.
            // The Inbox source otherwise pins the complete predecessor graph.
            self.inbox.clear();
            self.inbox_source = None;
            self.inbox_ready_root = None;
            self.backlink_titles = Arc::default();
            self.set_backlinks(Vec::new(), true);
        }
        self.quick_open.invalidate();
        self.quick_open.recent.clear();
        let warm = self.vault.inventory_scanned;
        self.quick_open.inventory = warm.then(|| {
            Arc::new(okilum_core::quick_open::inventory(
                self.vault.notes.clone(),
                &self.vault.entries,
            ))
        });
        self.searcher = pending.searcher.map(|searcher| Arc::new(*searcher));
        let has_cached_search = self.searcher.is_some();
        self.loading.as_mut().unwrap().warm = warm;
        self.loading.as_mut().unwrap().show_progress = !warm;
        self.loading.as_mut().unwrap().warm_progress_scheduled = false;
        if warm {
            // Late Inbox rows must not re-center an already usable warm tree.
            self.inbox_ready_root = Some(self.vault_root.clone());
            self.loading.as_mut().unwrap().phase = "Checking search data".into();
            if warm_publish_needs_progress(warm, has_cached_search) {
                self.delay_warm_progress(cx);
            }
        }
        #[cfg(any(unix, windows))]
        {
            self.move_index = None;
        }
        self.watcher = None;
        self.quick_folders.clear();
        self.quick_folder_refreshes.clear();
        self.watcher_poll_active = false;
        self.watcher_generation = self.watcher_generation.wrapping_add(1);
        self.deferred_vault_changes = Default::default();
        if !preserve_document {
            self.pane.navigation.history.clear();
            self.pane.navigation.history_positions.clear();
            self.pane.navigation.history_ix = 0;
        }
        self.loading.as_mut().unwrap().published = true;
        let plain_file = pending
            .intent
            .note
            .clone()
            .filter(|rel| reader_delimited::previewable(rel) || opens_as_file(rel));
        let created_note = pending.intent.created_note;
        reader_open::register(cx.entity().downgrade(), pending.intent.root, cx);
        if self.single_file {
            self.refresh_quick_viewer_vault(cx);
        } else {
            self.refresh_archive_state(root_changed, cx);
        }
        if preserve_document {
            self.link_notice = None;
            self.pane.last_recorded_document = None;
            self.record_usable_document(cx);
        } else {
            self.accept_prepared_document_using(
                prepared_links::DocumentRequest {
                    rel: pending.rel,
                    jump: None,
                    heading: None,
                    history_index: None,
                    restore_position: None,
                },
                Ok(pending.document),
                Some(pending.content),
                window,
                cx,
            );
        }
        if !preserve_document {
            self.restore_ui_state(window, cx);
        }
        if source_first && !preserve_document {
            let started = std::time::Instant::now();
            self.restore_ui_source(window, cx);
            let ui_ms = started.elapsed().as_secs_f64() * 1000.;
            #[cfg(test)]
            source_open_probe::shown(
                self.pane.editing.is_some()
                    && self.pane.content.read(cx).preparation_status().is_none(),
                ui_ms,
            );
            if let Some(trace) = self
                .loading
                .as_ref()
                .and_then(|load| load.opts.diagnostics.clone())
            {
                trace.event(
                    "source_before_preview",
                    serde_json::json!({
                        "ui_ms": ui_ms,
                        "bytes": self.pane.note_source.len(),
                        "editing": self.pane.editing.is_some(),
                    }),
                );
            }
        }
        reader_open_windows::record_soon(cx);
        let first_link = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.landing.clone())
            .filter(|_| !preserve_document);
        if let Some(note) = self.pane.queued_open_note.take() {
            let edit = self.queued_edit_note.take().as_deref() == Some(note.as_str());
            match self.pane.queued_landing.take() {
                Some(position) => self.open_link(&note, position, window, cx),
                None if edit => self.open_created_note(&note, window, cx),
                None => self.open_note(&note, None, window, cx),
            }
        } else if let Some(log) = pending.log.filter(|_| !preserve_preview) {
            self.mount_log(log, window, cx);
            // More log files from the command line join the view (#1160).
            let extra = self
                .loading
                .as_ref()
                .map(|load| load.opts.extra_logs.clone())
                .unwrap_or_default();
            if let (false, Some(view)) = (
                extra.is_empty(),
                self.pane
                    .file_preview
                    .as_ref()
                    .and_then(|preview| preview.log.clone()),
            ) {
                view.update(cx, |view, cx| view.add_file_paths(extra, cx));
            }
        } else if let Some(rel) = plain_file.filter(|_| !preserve_preview) {
            self.preview_file(&rel, window, cx);
        } else if let Some(position) = first_link {
            self.open_first_link(position, window, cx);
        } else if created_note && self.pane.editing.is_none() {
            self.toggle_source(window, cx);
        }
        self.sync_layout_search(window, cx);
        self.refresh_quick_open(cx);
        if let Some(trace) = &self.loading.as_ref().unwrap().opts.diagnostics {
            trace.event("document_published", serde_json::json!({ "notes": self.vault.notes.len(), "warm": warm, "unreadable": self.vault.unreadable.len() }));
        }
        if let Some(published) = pending.published {
            let _ = published.try_send(());
        }
    }

    fn current_document_is_cloud_pending(&self) -> bool {
        let path = self.vault_root.join(&self.pane.current_rel);
        self.vault
            .cloud_placeholders
            .iter()
            .any(|pending| okilum_core::vault::cloud_document_path(pending) == path)
    }

    pub(super) fn reconcile_inventory_document(
        &mut self,
        sources: &std::collections::HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An explicitly closed selection has no document to reconcile.
        if self.pane.current_rel.is_empty() {
            return;
        }
        if self.pane.outside_link {
            self.reconcile_document_source(None, window, cx);
            return;
        }
        if self.current_document_is_cloud_pending() {
            // A previously queued refresh must not publish a late read failure
            // after metadata has identified the document as merely pending.
            self.pane.navigation.reconciliation_generation = self
                .pane
                .navigation
                .reconciliation_generation
                .wrapping_add(1);
            self.refresh_link_preparation(cx);
            return;
        }
        if self.has_open_note_watch() {
            self.reconcile_published_document(window, cx);
            self.refresh_link_preparation(cx);
            return;
        }
        if self.pane.editing.is_some() {
            self.refresh_source_in_background(window, cx);
            self.refresh_link_preparation(cx);
            return;
        }
        if self.deleted_current().is_some() {
            self.reconcile_deleted_source_in_background(window, cx);
            return;
        }
        if self.is_generated_ai_digest() {
            self.reconcile_document_source(None, window, cx);
            return;
        }
        // A deleted note stays on screen with its own notice (#1986).
        if self.track_deleted_note(sources, cx) {
            self.refresh_link_preparation(cx);
            return;
        }
        let Some(raw) = sources.get(&self.pane.current_rel) else {
            if self.document_ready() && !self.pane.note_source.is_empty() {
                self.link_notice = Some("The displayed document is no longer available; showing its last readable contents.".into());
            }
            self.refresh_link_preparation(cx);
            return;
        };
        // Supersede inventory work without cancelling a user navigation that
        // may already be preparing another note. Even a source equal to the
        // displayed snapshot cancels an older, different in-flight snapshot.
        self.pane.navigation.reconciliation_generation = self
            .pane
            .navigation
            .reconciliation_generation
            .wrapping_add(1);
        if !render_depends_on_inventory(&self.pane.note_source)
            && self.pane.note_canonical_source.as_deref() == Some(raw.as_ref())
            && self.note_encoding == self.vault.note_encoding(&self.pane.current_rel)
        {
            self.refresh_link_preparation(cx);
            return;
        }
        self.reconcile_document_source(Some(raw.clone().into()), window, cx);
    }

    /// Refresh from the immutable published graph even when a shared worker owns
    /// the mutable source baseline. Consuming a publication must not lose this
    /// window's document refresh merely because another sibling started polling.
    pub(super) fn reconcile_published_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.editing.is_some() {
            self.refresh_source_in_background(window, cx);
            return;
        }
        if self.deleted_current().is_some() {
            self.reconcile_deleted_source_in_background(window, cx);
            return;
        }
        if self.track_deleted_note(&Default::default(), cx) {
            return;
        }
        self.reconcile_document_source(None, window, cx);
    }

    /// A hidden document's list may have been reset by a derived replacement.
    /// Its stored place, or a still-pending landing, remains authoritative.
    pub(super) fn retained_document_position(&self, cx: &App) -> ListOffset {
        self.pane
            .navigation
            .pending_landing
            .or_else(|| {
                self.project_navigation
                    .dashboard_visible
                    .then(|| {
                        self.pane
                            .navigation
                            .places
                            .get(&(self.vault_root.clone(), self.pane.current_rel.clone()))
                            .copied()
                    })
                    .flatten()
            })
            .unwrap_or_else(|| self.pane.content.read(cx).list_state().logical_scroll_top())
    }

    pub(super) fn reconcile_document_source(
        &mut self,
        raw: Option<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.current_rel.is_empty() {
            return;
        }
        if self.current_document_is_cloud_pending() {
            // A previously queued refresh must not publish a late read failure
            // after metadata has identified the document as merely pending.
            self.pane.navigation.reconciliation_generation = self
                .pane
                .navigation
                .reconciliation_generation
                .wrapping_add(1);
            self.refresh_link_preparation(cx);
            return;
        }
        if self.pane.editing.is_some() {
            self.refresh_source_in_background(window, cx);
            self.refresh_link_preparation(cx);
            return;
        }
        if self.deleted_current().is_some() {
            self.reconcile_deleted_source_in_background(window, cx);
            return;
        }
        if self.track_deleted_note(&Default::default(), cx) {
            self.refresh_link_preparation(cx);
            return;
        }
        let vault = self.vault.clone();
        let rel = self.pane.current_rel.clone();
        let root = self.vault_root.clone();
        let navigation = self.pane.navigation_ticket();
        let preparation = self.pane.preparation_ticket();
        let html = self.pane.use_html;
        self.pane.navigation.reconciliation_generation = self
            .pane
            .navigation
            .reconciliation_generation
            .wrapping_add(1);
        let reconciliation = self.pane.navigation.reconciliation_generation;
        let previous_canonical = self.pane.note_canonical_source.clone();
        let previous_rendered = self.pane.link_rendered_source.clone();
        let previous_original = self.pane.link_original_source.clone();
        let previous_encoding = self.note_encoding;
        let outside_notes = self.pane.outside_link.then(|| self.outside_notes.clone());
        cx.spawn_in(window, async move |this, cx| {
            let target = rel.clone();
            let result =
                cx.background_executor()
                    .spawn(async move {
                        if let Some(snapshot) = outside_notes {
                            if snapshot.as_ref().and_then(|notes| notes.get()).is_some_and(
                                |notes| notes.still_points_to_opening_target(&vault.root, &target),
                            ) {
                                return Ok(None);
                            }
                            return Ok(Some(prepared_links::PreparedDocument::unavailable(
                                okilum_core::note_symlink::UnavailableNoteLink::OutsideVault,
                            )));
                        }
                        // A live source owner reads once, then shares the same
                        // immutable bytes with equality checks and rendering. A
                        // graph-only publication must keep authored-link identity,
                        // document selection and history when source is unchanged.
                        let generated = (target == okilum_core::ai_digest::VIEW_PATH)
                            .then(|| okilum_core::ai_digest::view_source(&vault.root))
                            .flatten();
                        let (raw, encoding) = match (raw, generated.as_ref()) {
                            (_, Some(source)) => {
                                (Arc::<str>::from(source.as_str()), Default::default())
                            }
                            (Some(raw), None) => (raw, vault.note_encoding(&target)),
                            (None, None) => {
                                anyhow::ensure!(
                                    vault.root.canonicalize()? == vault.root,
                                    "The opened folder has been redirected"
                                );
                                let display = vault.read_note_display(&target)?;
                                (Arc::<str>::from(display.text), display.encoding)
                            }
                        };
                        if previous_canonical.as_ref() == Some(&raw)
                            && previous_encoding == encoding
                            && previous_rendered
                                .as_deref()
                                .is_some_and(|source| !render_depends_on_inventory(source))
                        {
                            return Ok(None);
                        }
                        let mut document: prepared_links::PreparedDocument = if html {
                            prepared_links::PreparedDocument::html(
                                &vault,
                                &target,
                                Some(raw.to_string()),
                            )?
                        } else {
                            okilum_core::render::reader_document_from_source(&vault, &target, &raw)
                                .into()
                        };
                        document.encoding = encoding;
                        if encoding.read_only() {
                            document.canonical_source = None;
                        }
                        document.built_in = generated.is_some();
                        if document.canonical_source == previous_canonical
                            && document.encoding == previous_encoding
                            && Some(document.source.as_str()) == previous_rendered.as_deref()
                            && document.original.as_deref() == previous_original.as_deref()
                        {
                            Ok(None)
                        } else {
                            Ok(Some(document))
                        }
                    })
                    .await;
            let _ = this.update_in_own_window(cx, move |this, window, cx| {
                this.run_for_pane(navigation.pane(), window, cx, move |this, window, cx| {
                    if this.vault_root != root
                        || this.pane.current_rel != rel
                        || !this.pane.holds_navigation(navigation)
                        || !this.pane.holds_preparation(preparation)
                        || this.pane.navigation.reconciliation_generation != reconciliation
                    {
                        return;
                    }
                    if this.deleted_current().is_some() {
                        this.reconcile_deleted_source_in_background(window, cx);
                        return;
                    }
                    if this.track_deleted_note(&Default::default(), cx) {
                        return;
                    }
                    let result = match result {
                        Ok(None) => {
                            this.refresh_link_preparation(cx);
                            return;
                        }
                        Ok(Some(document)) => Ok(document),
                        Err(error) => Err(error),
                    };
                    // Sample the position after preparation, so intervening scrolling
                    // cannot be overwritten with the earlier reconciliation position.
                    // A consumed session snapshot may still await its first layout
                    // landing. Carry that intent through this same-document derived
                    // replacement instead of substituting the not-yet-landed top.
                    let position = this.retained_document_position(cx);
                    let request = prepared_links::DocumentRequest {
                        rel,
                        jump: None,
                        heading: None,
                        history_index: Some(this.pane.navigation.history_ix),
                        restore_position: Some(position),
                    };
                    // A watcher refresh updates the retained document, not the
                    // user's project surface. Explicit note navigation still leaves the dashboard.
                    let dashboard_visible = this.project_navigation.dashboard_visible;
                    this.accept_prepared_document(request, result, window, cx);
                    this.project_navigation.dashboard_visible = dashboard_visible;
                    if dashboard_visible {
                        // Its TextView is unmounted behind the dashboard. Keep the reading
                        // place for an explicit return without polling an invisible layout.
                        this.pane.navigation.places.insert(
                            (this.vault_root.clone(), this.pane.current_rel.clone()),
                            position,
                        );
                        this.cancel_pending_landing();
                    }
                });
            });
        })
        .detach();
    }

    fn watch_network_progress(&self, cx: &mut Context<Self>) {
        let generation = self.loading.as_ref().unwrap().generation;
        cx.spawn(async move |this, cx| {
            let mut revision = 0;
            let mut idle_ticks = 0;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_waiting = this
                    .update(cx, |this, cx| {
                        let Some(load) = this
                            .loading
                            .as_mut()
                            .filter(|load| load.active && load.generation == generation)
                        else {
                            return false;
                        };
                        if load.progress_revision != revision {
                            revision = load.progress_revision;
                            idle_ticks = 0;
                        } else {
                            idle_ticks += 1;
                        }
                        if load.network && idle_ticks >= 5 && !load.network_waiting {
                            load.network_waiting = true;
                            if let Some(trace) = &load.opts.diagnostics {
                                trace.event("network_not_responding", serde_json::json!({"generation": generation, "idle_seconds": idle_ticks}));
                            }
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_waiting {
                    break;
                }
            }
        })
        .detach();
    }

    fn delay_warm_progress(&mut self, cx: &mut Context<Self>) {
        let Some(load) = self.loading.as_mut() else {
            return;
        };
        if load.show_progress || load.warm_progress_scheduled {
            return;
        }
        load.warm_progress_scheduled = true;
        let generation = load.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(load) = this
                    .loading
                    .as_mut()
                    .filter(|load| load.active && load.warm && load.generation == generation)
                {
                    load.show_progress = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn start_session_records(&mut self, cx: &mut Context<Self>) {
        let Some(directory) = self.session_directory.clone() else {
            return;
        };
        let (send, receive) = async_channel::unbounded::<SessionRecord>();
        self.session_records = Some(send);
        cx.spawn(async move |this, cx| {
            let mut opened_root: Option<PathBuf> = None;
            while let Ok(SessionRecord {
                root,
                document,
                single_file,
                cache,
                cache_lease,
                diagnostics,
            }) = receive.recv().await
            {
                let requested_root = root.clone();
                let requested_document = document.clone();
                let opened_at = if !single_file && opened_root.as_ref() != Some(&root) {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|time| time.as_secs())
                } else {
                    None
                };
                // Restored windows record their notes at the same moment
                // (#1325): a busy lock is waited out, not reported.
                let mut result;
                let mut delay = std::time::Duration::from_millis(20);
                let mut waited = std::time::Duration::ZERO;
                loop {
                    let (directory, root, document) =
                        (directory.clone(), root.clone(), document.clone());
                    result = cx
                        .background_executor()
                        .spawn(async move {
                            crate::reader_history::ReadingHistory::record_document_opened(
                                &directory, &root, &document, single_file, opened_at,
                            )
                        })
                        .await;
                    let busy = result
                        .as_ref()
                        .is_err_and(|e| e.is::<crate::reader_history::Busy>());
                    if !busy || waited >= HISTORY_LOCK_PATIENCE {
                        break;
                    }
                    cx.background_executor().timer(delay).await;
                    waited += delay;
                    delay = (delay * 2).min(std::time::Duration::from_millis(500));
                }
                if result.is_ok() && !single_file {
                    opened_root = Some(root.clone());
                }
                cx.background_executor()
                    .spawn(async move {
                        let _cache_lease = cache_lease;
                        if !document.is_empty() && !opens_as_file(&document) {
                            if let Some(base) = cache {
                                let started = std::time::Instant::now();
                                let cached = validate_external_cache(&base, &root).and_then(|_| {
                                    okilum_core::vault::warm::remember_primary(
                                        &base, &root, &document,
                                    )
                                });
                                if let Some(trace) = &diagnostics {
                                    trace.event("last_document_cache", serde_json::json!({
                                        "path": document, "duration_ms": started.elapsed().as_secs_f64() * 1000.,
                                        "saved": cached.is_ok(), "error": cached.as_ref().err().map(|e| format!("{e:#}")),
                                    }));
                                }
                                if let Err(error) = cached {
                                    diagnostic_error!("Cannot cache last Reader document: {error:#}");
                                }
                            }
                        }
                    })
                    .await;
                if let Err(error) = result {
                    let _ = this.update(cx, |this, cx| {
                        if this.vault_root == requested_root
                            && this.selected_file() == requested_document
                        {
                            this.link_notice =
                                Some(format!("Reading history could not be saved: {error:#}").into());
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    /// #1003: when the note body's parse lands, and how long the frame that
    /// first lays it out takes. Diagnostics only; nothing waits on it. One
    /// watcher per open: a newer note replaces it, so none outlive their note.
    pub(crate) fn trace_note_body(
        &mut self,
        bytes: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_body_trace = None;
        let (Some(trace), Some(started)) = (reader_diagnostics::trace(cx), self.open_started)
        else {
            return;
        };
        let report = move |window: &mut Window, trace: reader_diagnostics::Trace| {
            let platform_probe = platform::text_diagnostics::Probe::start();
            let ms = move |t: std::time::Instant| t.duration_since(started).as_secs_f64() * 1000.;
            trace.event(
                "note_open_parsed",
                serde_json::json!({ "since_open_ms": ms(std::time::Instant::now()), "bytes": bytes }),
            );
            // The frame after the parse lays the body out; the next frame starts
            // when that layout is done.
            window.on_next_frame(move |window, _| {
                let frame = std::time::Instant::now();
                window.on_next_frame(move |_, _| {
                    let done = std::time::Instant::now();
                    trace.event(
                        "note_open_body_painted",
                        serde_json::json!({
                            "since_open_ms": ms(done),
                            "layout_frame_ms": done.duration_since(frame).as_secs_f64() * 1000.,
                            "platform": platform_probe.report(),
                        }),
                    );
                });
            });
        };
        // Small notes parse synchronously: they are ready already.
        if self.pane.content.read(cx).preparation_status().is_some() {
            report(window, trace);
            return;
        }
        // Reports once; the watcher itself lives until the next open replaces it.
        let reported = std::rc::Rc::new(std::cell::Cell::new(false));
        self.note_body_trace =
            Some(
                cx.observe_in(&self.pane.content, window, move |_, content, window, cx| {
                    if reported.get() || content.read(cx).preparation_status().is_none() {
                        return;
                    }
                    reported.set(true);
                    report(window, trace.clone());
                }),
            );
    }

    pub(crate) fn record_usable_document(&mut self, cx: &Context<Self>) {
        if self.pane.file_preview.is_none()
            && (!self.document_ready()
                || !matches!(
                    self.pane.content.read(cx).preparation_status(),
                    Some(Ok(()))
                ))
        {
            return;
        }
        // Shipped content has no file to restore.
        if self.pane.built_in_document && self.pane.file_preview.is_none() {
            return;
        }
        let identity = (
            self.vault_root.clone(),
            self.selected_file().to_owned(),
            self.pane.navigation.generation,
        );
        if self.pane.last_recorded_document.as_ref() == Some(&identity) {
            return;
        }
        if let Some(send) = &self.session_records {
            // A pending candidate's options do not own the displayed document.
            let cache = if self.single_file {
                None
            } else {
                self.index_dir
                    .clone()
                    .or_else(|| reader_open::cache_candidate_path(&identity.0).ok())
            };
            if send
                .try_send(SessionRecord {
                    root: identity.0.clone(),
                    document: identity.1.clone(),
                    single_file: self.single_file,
                    cache,
                    cache_lease: self.cache_lease.clone(),
                    diagnostics: self
                        .loading
                        .as_ref()
                        .and_then(|load| load.opts.diagnostics.clone()),
                })
                .is_ok()
            {
                self.pane.last_recorded_document = Some(identity);
            }
        }
    }

    pub(crate) fn document_ready(&self) -> bool {
        self.pane.usable_document
    }

    pub(crate) fn cancel_loading(&mut self, cx: &mut Context<Self>) {
        if let Some(load) = self.loading.as_mut().filter(|l| l.active) {
            load.cancellation.cancel();
            self.pane.pending_open_document = None;
            load.active = false;
            load.phase = "Preparation cancelled".into();
            load.opts.cache_lease = None;
            self.pane.navigation.preparation_generation =
                self.pane.navigation.preparation_generation.wrapping_add(1);
            cx.notify();
        }
    }

    pub(crate) fn start_loading(
        &mut self,
        opts: Opts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A Rules window keeps its capabilities for its lifetime.
        if self.read_only && (!opts.read_only || !opts.single_file) {
            return;
        }
        // A deleted note asks before its contents are left behind (#1986).
        let other = opts.vault.as_ref() != Some(&self.vault_root)
            || opts.open_path.is_some()
            || opts.note.as_deref() != Some(self.pane.current_rel.as_str())
            || opts.single_file != self.single_file;
        if other && self.leaving_deleted_note(None, cx) {
            self.ask_leaving_deleted_note(
                Box::new(move |this, window, cx| this.start_loading(opts, window, cx)),
                window,
                cx,
            );
            return;
        }
        let switching_current_file = opts.single_file != self.single_file
            && opts.vault.as_ref() == Some(&self.vault_root)
            && opts.open_path.is_none()
            && opts.note.as_deref() == Some(self.selected_file());
        if switching_current_file {
            // Capabilities change, but this editor still owns the same document.
            // Save first and retain its native buffer, caret and viewport.
            if !self.save_source_for_navigation(cx) {
                return;
            }
        } else if !self.leave_source(cx) {
            return;
        }
        if !switching_current_file {
            self.pane.file_preview = None;
        }
        self.file_menu = None;
        if opts.vault.as_ref() != Some(&self.vault_root)
            || opts.open_path.is_some()
            || opts.single_file != self.single_file
        {
            self.reset_vault_projects(window, cx);
            self.shared_session = None;
            self.shared_version = 0;
        }
        self.start_preparation(opts, None, window, cx);
    }

    pub(crate) fn refresh_inventory(
        &mut self,
        changes: okilum_core::Changes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_inventory_with_read(changes, false, window, cx);
    }

    pub(crate) fn refresh_inventory_with_read(
        &mut self,
        changes: okilum_core::Changes,
        force_source_read: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .loading
            .as_ref()
            .is_some_and(|load| load.active && load.network_waiting)
        {
            reader_toast::transient(
                "Waiting for the vault location; the current scan will resume when it responds.",
                window,
                cx,
            );
            return;
        }
        if self.shared_session.is_some() {
            self.queue_shared_reconcile(changes, force_source_read);
            return;
        }
        self.refresh_inventory_unshared(changes, force_source_read, window, cx);
    }

    pub(crate) fn refresh_inventory_unshared(
        &mut self,
        changes: okilum_core::Changes,
        force_source_read: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_file {
            self.load_quick_folder(String::new(), cx);
            self.refresh_quick_document(window, cx);
            return;
        }
        self.invalidate_links();
        let opts = Opts {
            force_source_read,
            reconcile_recent: self.quick_open.recent.clone(),
            vault: Some(self.vault_root.clone()),
            note: Some(self.pane.current_rel.clone()),
            diagnostics: self
                .loading
                .as_ref()
                .and_then(|load| load.opts.diagnostics.clone()),
            index_dir: self.index_dir.clone(),
            cache_lease: self.cache_lease.clone(),
            use_html: self.pane.use_html,
            ..Default::default()
        };
        // A stalled filesystem call cannot be cancelled by dropping its task.
        // Keep one scan in flight even when Retry is clicked repeatedly.
        if self
            .loading
            .as_ref()
            .is_some_and(|load| load.active && load.network_waiting)
        {
            return;
        }
        self.start_preparation(opts, Some(changes), window, cx);
    }

    pub(super) fn start_preparation(
        &mut self,
        mut opts: Opts,
        refresh: Option<okilum_core::Changes>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        opts.outside_notes = if refresh.is_some() {
            self.outside_notes.clone()
        } else {
            Some(OutsideNoteSnapshot::default())
        };
        if self.read_only || opts.session_directory.is_none() {
            opts.session_directory = self.session_directory.clone();
        }
        if opts.reconcile_recent.is_empty() {
            opts.reconcile_recent = self.quick_open.recent.clone();
        }
        if let Some(cancel) = self.incremental_cancel.take() {
            cancel.cancel();
        }
        self.incremental_epoch = self.incremental_epoch.wrapping_add(1);
        let retired = (
            self.incremental_state.take(),
            self.tasks_index.take(),
            std::mem::take(&mut self.projects),
            self.view_query_index.take(),
            std::mem::take(&mut self.workbench),
        );
        cx.background_executor()
            .spawn(async move {
                drop(retired);
            })
            .detach();
        self.workbench_ready = None;
        self.workbench_pending = self.workbench_pending.wrapping_add(1);
        self.incremental_initializing = false;
        self.incremental_active = false;
        #[cfg(any(unix, windows))]
        {
            self.move_index = None;
        }
        // Supersession is not terminal session failure: the replacement still
        // owns the intent to publish. Explicit Cancel uses cancel_loading.
        if let Some(load) = &self.loading {
            load.cancellation.cancel();
        }
        self.pane.pending_open_document = None;
        let generation = self
            .loading
            .as_ref()
            .map_or(1, |l| l.generation.wrapping_add(1));
        let cancel = Cancellation::default();
        let network = refresh.is_some() && self.loading.as_ref().is_some_and(|load| load.network);
        let limited_external_refresh = refresh.is_some()
            && self
                .loading
                .as_ref()
                .is_some_and(|load| load.limited_external_refresh);
        let network_waiting = network
            && self
                .loading
                .as_ref()
                .is_some_and(|load| load.network_waiting);
        let warnings = if refresh.is_some() {
            self.loading
                .as_ref()
                .map(|load| load.warnings.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        #[cfg(any(target_os = "macos", test))]
        let cloud_download = if refresh.is_some() {
            self.loading
                .as_mut()
                .and_then(|load| load.cloud_download.take())
        } else {
            None
        };
        self.loading = Some(Loading {
            #[cfg(any(target_os = "macos", test))]
            cloud_download,
            generation,
            cancellation: cancel.clone(),
            phase: "Opening document".into(),
            active: true,
            published: refresh.is_some() && self.document_ready(),
            warm: refresh.is_some() && self.vault.inventory_scanned,
            show_progress: !(refresh.is_some() && self.vault.inventory_scanned),
            warm_progress_scheduled: false,
            opts: opts.clone(),
            warnings,
            network,
            limited_external_refresh,
            network_waiting,
            network_poll_unavailable: false,
            progress_revision: 0,
            replaced_root: None,
        });
        self.watch_network_progress(cx);
        if self.loading.as_ref().unwrap().warm {
            self.loading.as_mut().unwrap().phase = "Checking search data".into();
            if warm_publish_needs_progress(true, self.searcher.is_some()) {
                self.delay_warm_progress(cx);
            }
        }
        self.pane.navigation.preparation_generation =
            self.pane.navigation.preparation_generation.wrapping_add(1);
        if refresh.is_none() {
            self.cancel_pending_landing();
        }
        let (send, receive) = async_channel::unbounded();
        let refresh_worker = refresh.is_some();
        let publication_vault = refresh_worker.then(|| self.vault.clone());
        let prepare_preferences = !refresh_worker || !self.panel_preferences_ready;
        let panel_revision = self.panel_widths_revision;
        let recovery_startup = self.pane.recovery_startup;
        let ui_notes = reader_ui_state::notes(cx);
        let saved_navigation = ui_notes
            .keys()
            .filter_map(|root| {
                let (layout, true) = reader_ui_state::layout(root, cx)? else {
                    return None;
                };
                let paths = std::iter::once(layout.note)
                    .chain(layout.history.into_iter().map(|visit| visit.note))
                    .collect();
                Some((root.clone(), paths))
            })
            .collect();
        let live_navigation = refresh_worker.then(|| self.navigation_paths());
        let archive_cutover = refresh
            .as_ref()
            .is_some_and(okilum_core::Changes::archive_cutover);
        cx.background_executor()
            .spawn(async move {
                let mut opts = opts;
                opts.publication_vault = publication_vault;
                let result = async {
                    #[cfg(test)]
                    if let Some(hold) = &opts.validation_hold {
                        hold.recv()
                            .await
                            .map_err(|_| anyhow::anyhow!("Test hold closed"))?;
                        cancel.check()?;
                    }
                    let (root, previous) = if refresh_worker {
                        (opts.vault.clone().expect("refresh root"), None)
                    } else {
                        if let Some(trace) = &opts.diagnostics {
                            trace.event("first_worker_start", serde_json::json!({}));
                        }
                        #[cfg(target_os = "macos")]
                        {
                            reader_icloud::prepare_explicit_open(
                                &mut opts.open_path,
                                opts.vault.as_deref(),
                                opts.note.as_deref(),
                                |path| reader_icloud::materialize(path, || {
                                    cancel.check()?;
                                    send.send_blocking(Event::Progress(reader_icloud::DOWNLOADING.into()))
                                        .map_err(|_| anyhow::anyhow!("Reader closed"))
                                }),
                            )?;
                        }
                        let mut first = prepare_first_with_ui_notes(&opts, &cancel, &ui_notes, &saved_navigation)?;
                        if let Event::First { document, intent, .. } = &first {
                            opts.note = document.as_ref().map(|(path, _)| path.clone())
                                .filter(|path| !path.is_empty()).or_else(|| intent.note.clone());
                        }
                        let Event::First {
                            ref intent,
                            ref cache_lease,
                            ref mut published,
                            ref mut snapshot,
                            ..
                        } = first
                        else {
                            unreachable!()
                        };
                        opts.single_file = intent.single_file;
                        let root = intent.root.clone();
                        opts.cache_lease = cache_lease.clone();
                        if let Some(trace) = &opts.diagnostics {
                            opts.diagnostics = Some(trace.for_root(root.clone()));
                        }
                        let previous = snapshot.take().map(|snapshot| *snapshot);
                        let (ack, accepted) = async_channel::bounded(1);
                        *published = Some(ack);
                        send.send_blocking(first)
                            .map_err(|_| anyhow::anyhow!("Reader closed"))?;
                        accepted
                            .recv()
                            .await
                            .map_err(|_| anyhow::anyhow!("Reader closed before publication"))?;
                        if let Some(lease) = &opts.cache_lease {
                            let result = lease.mark_published();
                            if let Some(trace) = &opts.diagnostics {
                                trace.event("vault_cache_published", serde_json::json!({"saved":result.is_ok(), "error":result.as_ref().err().map(|e| format!("{e:#}"))}));
                            }
                        }
                        (root, previous)
                    };
                    cancel.check()?;
                    if prepare_preferences {
                        // First usable publication never waits for preference I/O.
                        // This is the existing worker, not a second scan/job.
                        #[cfg(test)]
                        if let Some(hold) = &opts.panel_preferences_hold {
                            let _ = hold.recv().await;
                        }
                        cancel.check()?;
                        #[cfg(test)]
                        let path = match &opts.panel_settings_override {
                            Some(path) => reader_layout::settings_path_at(&root, path.clone()),
                            None => reader_layout::settings_path(&root),
                        };
                        #[cfg(not(test))]
                        let path = reader_layout::settings_path(&root);
                        let widths = path
                            .as_ref()
                            .filter(|_| !recovery_startup)
                            .map(|path| reader_layout::Widths::load(path))
                            .unwrap_or_default();
                        cancel.check()?;
                        send.send_blocking(Event::PanelPreferences {
                            root: root.clone(),
                            path,
                            widths,
                            revision: panel_revision,
                        })
                        .map_err(|_| anyhow::anyhow!("Reader closed"))?;
                    }
                    if opts.single_file {
                        let folders: std::collections::BTreeSet<String> = opts.note.as_deref()
                            .and_then(|note| Path::new(note).parent())
                            .into_iter().flat_map(|parent| parent.ancestors())
                            .map(okilum_core::vault::note_path)
                            .chain(std::iter::once(String::new())).collect();
                        let watcher = VaultWatcher::for_folders(&root).and_then(|mut watcher| {
                            watcher.watch_folders(&folders)?;
                            Ok(watcher)
                        });
                        let mut vault = quick_vault(&root, vec![]);
                        for folder in &folders {
                            vault = quick_folder(&root, folder, &vault.entries, &cancel)?;
                        }
                        let watcher = match watcher {
                            Ok(watcher) => Some(watcher),
                            Err(error) => {
                                vault.inventory_complete = false;
                                vault.unreadable.push(okilum_core::vault::UnreadableEntry {
                                    path: root.clone(), operation: "watch folder", error: error.to_string(),
                                });
                                None
                            }
                        };
                        send.send_blocking(Event::Siblings(vault, watcher)).map_err(|_| anyhow::anyhow!("Reader closed"))?;
                        return Ok(());
                    }
                    #[cfg(test)]
                    if let Some(hold) = &opts.preparation_hold {
                        hold.recv()
                            .await
                            .map_err(|_| anyhow::anyhow!("Test hold closed"))?;
                        cancel.check()?;
                    }
                    let mut ready = prepare_rest_with_snapshot(&root, &opts, &cancel, &send, previous)
                        .with_context(|| {
                            format!("Prepare vault {}", okilum_core::vault::display_path(&root))
                        })
                        .inspect_err(|error| {
                            if cancel.check().is_ok() {
                                super::reader_diagnostics::record_failure(
                                    &root,
                                    opts.session_directory.as_deref(),
                                    error,
                                );
                            }
                        })?;
                    if let (Some(paths), Event::Ready { vault, path_moves, .. }) = (live_navigation, &mut ready) {
                        *path_moves = reader_path_moves::live_plan(
                            vault, opts.session_directory.as_deref(), paths, archive_cutover,
                        );
                    }
                    cancel.check()?;
                    if let Some(trace) = &opts.diagnostics {
                        trace.event("ready_worker_send", serde_json::json!({}));
                    }
                    send.send_blocking(ready)
                        .map_err(|_| anyhow::anyhow!("Reader closed"))?;
                    collect_search_generations(&root, &opts);
                    if !refresh_worker {
                        if let Some(lease) = &opts.cache_lease {
                            let started = std::time::Instant::now();
                            let result = lease.prune();
                            if let Some(trace) = &opts.diagnostics {
                                trace.event(
                                    "cache_retention",
                                    serde_json::json!({
                                        "duration_ms":started.elapsed().as_secs_f64()*1000.,
                                        "evicted":result.as_ref().ok().map(|report| report.removed.len()),
                                        "cleanup_errors":result.as_ref().ok().map(|report| &report.cleanup_errors),
                                        "error":result.as_ref().err().map(|e| format!("{e:#}")),
                                    }),
                                );
                            }
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                if let Err(error) = result {
                    if cancel.check().is_ok() {
                        let _ = send.send_blocking(Event::Failed(
                            okilum_core::vault::display_error(&format!("{error:#}")),
                            okilum_write_authority::replaced_root(&error),
                        ));
                    }
                }
            })
            .detach();
        self.first_receiver = (!refresh_worker).then(|| FirstReceiver {
            generation,
            receive: receive.clone(),
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = receive.recv().await {
                if this
                    .update_in_own_window(cx, |this, window, cx| {
                        this.apply_preparation_event(generation, event, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Stage the prepared first note before the window's first draw, so that
    /// draw shows the note instead of an empty placeholder (#3563). On a
    /// software renderer the placeholder frame blocked the UI thread for
    /// hundreds of milliseconds after the note was ready. Waits at most
    /// [`FIRST_DOCUMENT_WAIT`] in all, including Read's parse and the
    /// code-language and outline work a parsed note waits for; the remaining
    /// events and any work past the budget reach the Reader as usual.
    pub(crate) fn stage_first_before_draw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FirstReceiver {
            generation,
            receive,
        }) = self.first_receiver.take()
        else {
            return;
        };
        // GPUI's test scheduler times out a blocking wait at random; tests
        // keep the asynchronous publication they were written against.
        // Restored macOS windows draw while their documents are prepared.
        if cfg!(test)
            || (cfg!(target_os = "macos")
                && self
                    .loading
                    .as_ref()
                    .is_some_and(|load| load.opts.frame_slot.is_some()))
        {
            return;
        }
        let started = std::time::Instant::now();
        let deadline = started + FIRST_DOCUMENT_WAIT;
        let mut outcome = "timeout";
        self.first_draw_deadline = Some(deadline);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let event = match cx
                .foreground_executor()
                .block_with_timeout(remaining, receive.recv())
            {
                Ok(Ok(event)) => event,
                Ok(Err(_)) => {
                    outcome = "closed";
                    break;
                }
                Err(_) => break,
            };
            let first = matches!(event, Event::First { .. });
            self.apply_preparation_event(generation, event, window, cx);
            if first {
                outcome = "staged";
                break;
            }
        }
        self.first_draw_deadline = None;
        if let Some(trace) = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.diagnostics.as_ref())
        {
            trace.event(
                "first_document_before_draw",
                serde_json::json!({
                    "outcome": outcome,
                    "waited_ms": started.elapsed().as_secs_f64() * 1000.,
                    "published": self.document_ready(),
                }),
            );
        }
    }

    /// Apply one event of the preparation worker for `generation`.
    fn apply_preparation_event(
        &mut self,
        generation: u64,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .loading
            .as_ref()
            .is_some_and(|l| l.active && l.generation == generation)
        {
            return;
        }
        if let Event::First { intent, .. } = &event {
            let load = self.loading.as_mut().unwrap();
            if let Some(trace) = &load.opts.diagnostics {
                load.opts.diagnostics = Some(trace.for_root(intent.root.clone()));
            }
        }
        let event_phase = match &event {
            Event::First { .. } => Some("first_ui_stage"),
            Event::Inventory { .. } => Some("inventory_ui_publish"),
            Event::Ready { .. } => Some("ready_ui_publish"),
            _ => None,
        };
        if matches!(&event, Event::Ready { .. }) {
            if let Some(trace) = &self.loading.as_ref().unwrap().opts.diagnostics {
                trace.event("ready_event_received", serde_json::json!({}));
            }
        }
        let _ui_phase = event_phase.and_then(|name| {
            self.loading
                .as_ref()
                .and_then(|load| load.opts.diagnostics.as_ref())
                .map(|trace| trace.phase(name))
        });
        match event {
            Event::First {
                intent,
                cache_lease,
                vault,
                document,
                searcher,
                snapshot: _,
                published,
                recovery_notice,
                log,
                path_moves,
            } => {
                if let Some(trace) = &self.loading.as_ref().unwrap().opts.diagnostics {
                    trace.event("first_event_received", serde_json::json!({}));
                }
                self.loading.as_mut().unwrap().opts.cache_lease = cache_lease;
                self.stage_first_document(
                    intent, vault, document, searcher, published, log, path_moves, window, cx,
                );
                #[cfg(target_os = "linux")]
                reader_sync_conflicts::show_startup_notice(window, cx);
                if let Some(notice) = recovery_notice {
                    reader_toast::error(notice, window, cx);
                }
            }
            Event::Siblings(vault, watcher) => {
                self.watcher = watcher;
                self.quick_folders.insert(String::new());
                let selected = self.selected_file().to_owned();
                if let Some(parent) = Path::new(&selected).parent() {
                    for parent in parent.ancestors() {
                        let folder = okilum_core::vault::note_path(parent);
                        self.quick_folders.insert(folder.clone());
                        self.tree.set_expanded(&folder, true);
                    }
                }
                self.publish_quick_folder(vault, cx);
                self.refresh_quick_document(window, cx);
                self.loading.as_mut().unwrap().active = false;
                self.loading.as_mut().unwrap().phase = "Ready".into();
            }
            Event::NetworkRoot(network) => {
                self.loading.as_mut().unwrap().network |= network;
            }
            Event::LimitedExternalRefresh(limited) => {
                self.loading.as_mut().unwrap().limited_external_refresh |= limited;
            }
            Event::Progress(phase) => {
                let schedule_warm = {
                    let load = self.loading.as_mut().unwrap();
                    load.progress_revision = load.progress_revision.wrapping_add(1);
                    if !load.warm {
                        load.phase = phase;
                        false
                    } else if warm_phase_needs_progress(&phase) {
                        load.phase = phase;
                        true
                    } else {
                        false
                    }
                };
                if schedule_warm {
                    self.delay_warm_progress(cx);
                }
            }
            Event::PanelPreferences {
                root,
                path,
                widths,
                revision,
            } => {
                if self.vault_root != root || !self.loading.as_ref().unwrap().published {
                    return;
                }
                self.panel_settings = path;
                self.panel_preferences_ready = true;
                if self.panel_widths_revision == revision && self.resizing_panel.is_none() {
                    self.panel_widths = widths;
                }
            }
            Event::Inventory {
                vault,
                reconciled_names,
            } => {
                // Keep the warm tree and graph until reconciliation replaces them.
                if reconciled_names.is_none() && self.vault.inventory_scanned {
                    return;
                }
                self.source_publication_epoch = self.source_publication_epoch.wrapping_add(1);
                self.vault = vault;
                self.set_backlinks(self.vault.backlinks(self.selected_file()), false);
                self.quick_open.inventory = reconciled_names.map(Arc::new);
                self.refresh_quick_open(cx);
            }
            Event::Ready {
                move_snapshot,
                vault,
                searcher,
                watcher,
                warnings,
                index,
                titles,
                path_moves,
                root_unavailable,
            } => {
                if self.loading.as_ref().unwrap().network && root_unavailable {
                    let load = self.loading.as_mut().unwrap();
                    load.active = false;
                    load.network_waiting = true;
                    load.phase =
                        "Vault location is unavailable — showing last loaded content".into();
                    self.finish_shared_refresh_error();
                    cx.notify();
                    return;
                }
                self.incremental_initializing = true;
                let current_source = (!self.pane.current_rel.is_empty())
                    .then(|| move_snapshot.source(&self.pane.current_rel))
                    .flatten();
                let index_root = self.vault_root.clone();
                let generation = self.loading.as_ref().map(|load| load.generation);
                let epoch = self.incremental_epoch;
                let ready_vault = vault;
                let state_vault = ready_vault.clone();
                let shared_publication = self.shared_session.is_some();
                let shared_path_moves = path_moves.clone();
                #[cfg(any(unix, windows))]
                {
                    self.move_index = None;
                }
                let index_task = cx.background_executor().spawn(async move {
                    let tasks = reader_tasks::from_snapshot(&move_snapshot);
                    let projects =
                        Arc::new(okilum_core::projects::Index::from_snapshot(&move_snapshot));
                    let view_query = reader_view_query::load_index(&state_vault, &move_snapshot);
                    let workbench = reader_workbench::from_snapshot(
                        &move_snapshot,
                        &state_vault.root,
                        &view_query,
                    );
                    let state = okilum_core::vault::warm::incremental::State::new(
                        (*state_vault).clone(),
                        *move_snapshot,
                    );
                    #[cfg(any(unix, windows))]
                    let candidates = state.candidates.clone();
                    let sources = if shared_publication {
                        reader_publication::snapshot_sources(&state)
                    } else {
                        Arc::default()
                    };
                    (state, tasks, projects, view_query, workbench, sources, {
                        #[cfg(any(unix, windows))]
                        {
                            Some(candidates)
                        }
                        #[cfg(not(any(unix, windows)))]
                        {
                            None::<()>
                        }
                    })
                });
                cx.spawn(async move |this, cx| {
                    let (state, tasks, projects, view_query, workbench, sources, candidates) =
                        index_task.await;
                    let _ = this.update(cx, |this, cx| {
                        if this.vault_root == index_root
                            && this.incremental_epoch == epoch
                            && this.loading.as_ref().map(|load| load.generation) == generation
                        {
                            this.tasks_index = Some(tasks);
                            this.projects = projects;
                            this.publish_view_query(view_query, cx);
                            this.publish_workbench(workbench, cx);
                            this.incremental_state = Some(state);
                            this.incremental_initializing = false;
                            #[cfg(any(unix, windows))]
                            {
                                this.move_index = candidates;
                                this.reminder_tick(cx);
                            }
                            this.publish_shared_ready(sources, shared_path_moves);
                            #[cfg(not(any(unix, windows)))]
                            let _ = candidates;
                            cx.notify();
                        }
                    });
                })
                .detach();
                self.source_publication_epoch = self.source_publication_epoch.wrapping_add(1);
                self.vault = ready_vault;
                self.searcher = searcher.map(|searcher| Arc::new(*searcher));
                self.watcher = watcher;
                self.watcher_generation = self.watcher_generation.wrapping_add(1);
                self.index_dir = index;
                self.set_backlinks(self.vault.backlinks(self.selected_file()), false);
                self.sync_tree();
                self.backlink_titles = Arc::new(titles);
                if !self.apply_live_moves(&path_moves, window, cx) {
                    let sources: std::collections::HashMap<String, String> = current_source
                        .map(|raw| (self.pane.current_rel.clone(), raw))
                        .into_iter()
                        .collect();
                    self.reconcile_inventory_document(&sources, window, cx);
                }
                if self.loading.as_ref().unwrap().network_waiting {
                    if let Some(trace) = &self.loading.as_ref().unwrap().opts.diagnostics {
                        trace.event(
                            "network_recovered",
                            serde_json::json!({"generation": generation}),
                        );
                    }
                    reader_toast::transient("Back online, rescanned", window, cx);
                }
                self.loading.as_mut().unwrap().network_waiting = false;
                self.loading.as_mut().unwrap().network_poll_unavailable = false;
                self.loading.as_mut().unwrap().active = false;
                self.loading.as_mut().unwrap().warnings = warnings;
                self.sync_layout_search(window, cx);
                self.refresh_quick_open(cx);
                self.check_stignore(window, cx);
                self.loading.as_mut().unwrap().phase = "Ready".into();
                if let Some(trace) = &self.loading.as_ref().unwrap().opts.diagnostics {
                    trace.event("vault_ready", serde_json::json!({ "notes": self.vault.notes.len(), "unreadable": self.vault.unreadable.len(), "cloud_pending": self.vault.cloud_placeholders.len() }));
                }
            }
            Event::Failed(error, replaced_root) => {
                self.loading.as_mut().unwrap().active = false;
                let load = self.loading.as_mut().unwrap();
                load.replaced_root = replaced_root;
                load.phase = if load.replaced_root.is_some() {
                    "Vault folder changed. Re-attach it to continue.".into()
                } else if load.network {
                    load.network_waiting = true;
                    "Cannot refresh vault — showing last loaded content".into()
                } else {
                    error
                };
                load.opts.cache_lease = None;
                self.finish_shared_refresh_error();
            }
        }
        cx.notify();
    }

    /// Retry a failed preparation. After "Vault root replaced" this click is the
    /// explicit user action that re-attaches a folder re-created in place (#2589);
    /// write-authority refuses links, live writers and running holds.
    pub(crate) fn retry_loading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(load) = self.loading.as_mut() else {
            return;
        };
        if let Some(root) = load.replaced_root.take() {
            let generation = load.generation;
            let rebind = cx.background_executor().spawn(async move {
                let result = okilum_write_authority::Authority::rebind_replaced_root(&root);
                (root, result.map(drop))
            });
            cx.spawn_in(window, async move |this, cx| {
                let (root, result) = rebind.await;
                let _ = this.update_in_own_window(cx, |this, window, cx| {
                    // A newer preparation owns the status line now.
                    if !this
                        .loading
                        .as_ref()
                        .is_some_and(|load| load.generation == generation && !load.active)
                    {
                        return;
                    }
                    match result {
                        Ok(()) => this.retry_loading(window, cx),
                        Err(error) => {
                            let load = this.loading.as_mut().unwrap();
                            load.phase = okilum_core::vault::display_error(&format!(
                                "Re-attach vault {}: {error:#}",
                                okilum_core::vault::display_path(&root)
                            ));
                            // The refusal names what to finish; the user may re-attach again.
                            load.replaced_root = Some(root);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }
        let opts = load.opts.clone();
        if load.published {
            self.refresh_inventory(okilum_core::Changes::default(), window, cx);
        } else {
            self.start_loading(opts, window, cx);
        }
    }

    pub(super) fn update_network_poll_availability(
        &mut self,
        unavailable: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(load) = self
            .loading
            .as_mut()
            .filter(|load| !load.active && load.network_poll_unavailable != unavailable)
        else {
            return;
        };
        load.network_poll_unavailable = unavailable;
        if let Some(trace) = &load.opts.diagnostics {
            trace.event(
                "network_poll_availability",
                serde_json::json!({"unavailable": unavailable}),
            );
        }
        cx.notify();
    }

    pub(crate) fn render_loading(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // docs/design/reader.md §Status text: idle states say nothing; only
        // active loading and failures are visible.
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let issue_count = self
            .vault
            .unreadable
            .iter()
            .filter(|item| reader_diagnostics::needs_attention(item))
            .count();
        let warning_count = self.loading.as_ref().map_or(0, |load| {
            load.warnings
                .iter()
                .filter(|warning| {
                    !warning.operation.starts_with("watch vault")
                        && reader_diagnostics::needs_attention(warning)
                })
                .count()
        });
        let network_waiting = self
            .loading
            .as_ref()
            .is_some_and(|load| load.network_waiting);
        let network_poll_unavailable = self.loading.as_ref().is_some_and(|load| {
            !load.active && load.phase == "Ready" && load.network_poll_unavailable
        });
        h_flex()
            .id("reader-loading")
            .flex_shrink(1.)
            .min_w_0()
            .max_w(px(420.))
            .gap_2()
            .text_xs()
            .when_some(
                reader_diagnostics::cloud_status(self.vault.cloud_placeholders.len()),
                |view, status| {
                    let view = view.child(
                        div()
                            .id("reader-cloud-pending")
                            .text_color(muted)
                            .child(status),
                    );
                    #[cfg(target_os = "macos")]
                    let view = {
                        let active = self
                            .loading
                            .as_ref()
                            .and_then(|load| load.cloud_download.as_ref())
                            .is_some_and(|batch| batch.active);
                        view.child(
                            Button::new("reader-cloud-download-all")
                                .ghost()
                                .small()
                                .label(if active {
                                    "Requesting downloads…"
                                } else {
                                    "Download all"
                                })
                                .disabled(active)
                                .tooltip(reader_icloud::KEEP_DOWNLOADED)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.download_all_icloud(cx)),
                                ),
                        )
                    };
                    view
                },
            )
            .when(issue_count > 0 && !network_waiting, |view| {
                view.child(
                    Button::new("reader-unreadable-items")
                        .ghost()
                        .small()
                        .label(if issue_count == 1 {
                            "1 item unreadable".to_string()
                        } else {
                            format!("{issue_count} items unreadable")
                        })
                        .tooltip("Show items needing attention")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_unreadable_items(window, cx);
                        })),
                )
            })
            .when(warning_count > 0 && !network_waiting, |view| {
                view.child(
                    Button::new("reader-preparation-warnings")
                        .ghost()
                        .small()
                        .label(format!(
                            "{warning_count} warning{}",
                            if warning_count == 1 { "" } else { "s" }
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_unreadable_items(window, cx)
                        })),
                )
            })
            .when(
                self.loading.as_ref().is_some_and(|load| {
                    !load.active
                        && !load.network_waiting
                        && (load.network
                            || load.limited_external_refresh
                            || load
                                .warnings
                                .iter()
                                .any(|warning| warning.operation.starts_with("watch vault")))
                }),
                |view| {
                    // A network root is polled (#516); remote FUSE and a failed
                    // watcher registration still depend on Rescan alone.
                    let polled = self.loading.as_ref().is_some_and(|load| {
                        load.network
                            && !load
                                .warnings
                                .iter()
                                .any(|warning| warning.operation.starts_with("watch vault"))
                    });
                    let (status, action, tooltip) = if network_poll_unavailable {
                        (
                            "Network drive unavailable",
                            "Retry",
                            "Showing last loaded content. Retry checks the network drive now.",
                        )
                    } else if polled {
                        ("Periodic refresh", "Rescan", NETWORK_POLL_TOOLTIP)
                    } else {
                        (
                            "Auto-refresh limited",
                            "Rescan",
                            "Changes from other devices may need Rescan.",
                        )
                    };
                    view.child(div().text_color(muted).child(status))
                        .child(
                            Button::new("rescan-network-vault")
                                .debug_selector(|| "rescan-network-vault".into())
                                .small()
                                .label(action)
                                .tooltip(tooltip)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.refresh_inventory_with_read(
                                        okilum_core::Changes::default(),
                                        true,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                },
            )
            .when_some(
                self.loading.as_ref().filter(|load| {
                    if load.active {
                        load.show_progress || load.network_waiting
                    } else {
                        load.phase != "Ready"
                    }
                }),
                |view, load| {
                    view.when(load.active && !load.warm, |view| {
                        view.child(
                            gpui_component::spinner::Spinner::new()
                                .xsmall()
                                .color(muted),
                        )
                    })
                    .child({
                        // Error chains can be long; keep Retry and the header
                        // controls reachable and show the full text on hover.
                        let failed = !load.active && !load.phase.contains("cancelled");
                        let phase = if load.network_waiting && load.active {
                            "Vault location is not responding — showing last loaded content"
                                .to_string()
                        } else {
                            load.phase.clone()
                        };
                        div()
                            .id("reader-loading-phase")
                            .debug_selector(|| "reader-loading-phase".into())
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if failed { danger } else { muted })
                            .child(phase.clone())
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(phase.clone())
                                    .build(window, cx)
                            })
                    })
                    .when(load.active && !load.warm, |view| {
                        view.child(
                            Button::new("cancel-reader-loading")
                                .label("Cancel")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_loading(cx))),
                        )
                    })
                    .when(
                        (!load.active && load.phase != "Ready") || load.network_waiting,
                        |view| {
                            view.child(
                                Button::new("retry-reader-loading")
                                    .label(if load.replaced_root.is_some() {
                                        "Re-attach folder"
                                    } else {
                                        "Retry"
                                    })
                                    .small()
                                    .when(load.replaced_root.is_some(), |button| {
                                        button.tooltip(
                                            "The vault folder was re-created at the same path, \
                                             for example by Sync. Re-attach it to save notes again.",
                                        )
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.retry_loading(window, cx)
                                    })),
                            )
                        },
                    )
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::WindowExt;

    // Exercise a failed read through the real asynchronous candidate-publication
    // path, independently of runner identity and platform file-sharing rules.
    struct DeniedNote {
        read: FirstDocumentRead,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl DeniedNote {
        fn new(path: PathBuf) -> Self {
            std::fs::write(&path, "# Unreadable candidate\n").unwrap();
            assert!(
                path.is_file(),
                "the candidate is a note, not an empty vault"
            );
            let path = path.canonicalize().unwrap();
            let expected_path = path.clone();
            let read: FirstDocumentRead = Arc::new(move |requested| {
                assert_eq!(
                    requested, expected_path,
                    "only the failed candidate is injected"
                );
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "synthetic candidate read denial",
                ))
            });
            // Probe the same injected read used by the worker, without counting
            // the probe as evidence that the asynchronous path actually fired.
            let error = read(&path).expect_err("positive control: injected read must fail");
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied,
                "positive control: the expected I/O failure, not decoding"
            );
            Self {
                read,
                calls: Default::default(),
            }
        }

        fn inject(&self, mut opts: Opts) -> Opts {
            let read = self.read.clone();
            let calls = self.calls.clone();
            opts.first_document_read = Some(Arc::new(move |path| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                read(path)
            }));
            opts
        }

        fn assert_fired(&self) {
            assert!(
                self.calls.load(std::sync::atomic::Ordering::SeqCst) > 0,
                "positive control: the candidate worker actually attempted the failing read"
            );
        }
    }

    #[gpui::test]
    fn damaged_utf8_opens_read_only_without_attention_and_stays_searchable(
        cx: &mut TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("Damaged.md");
        let mut bytes = b"# Synthetic note\n\nencodingcanary Before ".to_vec();
        bytes.push(0xff);
        bytes.extend_from_slice(b" After\n");
        std::fs::write(&path, &bytes).unwrap();
        std::fs::write(root.join("Valid.md"), "# Valid\n\nLiteral \u{fffd}\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Damaged.md".into()),
                        session_directory: Some(fixture.path().join("state")),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert!(r.document_ready());
            assert_eq!(r.pane.current_rel, "Damaged.md");
            assert!(r.pane.note_source.contains("encodingcanary"));
            assert!(r.pane.note_source.contains('\u{fffd}'));
            assert!(r.note_encoding.read_only());
            assert!(r.pane.note_canonical_source.is_none());
            assert_eq!(
                r.searcher
                    .as_ref()
                    .unwrap()
                    .search("encodingcanary", 10)
                    .unwrap()
                    .len(),
                1
            );
            r.toggle_source(window, cx);
            r.open_live_preview(window, cx);
            assert!(
                r.pane.editing.is_none(),
                "neither editing entry accepts lossy text"
            );
            assert!(r.save_source(cx)); // Saving without an editor is a no-op.
            r.show_unreadable_items(window, cx);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("note-encoding-notice").is_some());
        assert!(visual.debug_bounds("reader-attention-items").is_none());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // A real, valid replacement character must not make another note read-only.
        reader.update_in(visual, |r, window, cx| {
            r.open_note("Valid.md", None, window, cx)
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(r.pane.current_rel, "Valid.md");
            assert!(!r.note_encoding.read_only());
            r.toggle_source(window, cx);
            assert!(r.pane.editing.is_some());
            assert!(r.save_source(cx));
            r.toggle_source(window, cx);
            // Positive control: ordinary I/O errors still open the attention dialog.
            Arc::make_mut(&mut r.vault)
                .unreadable
                .push(okilum_core::vault::UnreadableEntry {
                    path: root.join("Unavailable.md"),
                    operation: "read note",
                    error: "Permission denied (synthetic)".into(),
                });
            r.show_unreadable_items(window, cx);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("note-encoding-notice").is_none());
        assert!(visual.debug_bounds("reader-attention-items").is_some());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn delimited_quick_open_has_no_markdown_projection_or_recursive_index() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("folder");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("unrelated.md"), "# Not a CSV header\n").unwrap();
        let source = b"\xef\xbb\xbfname,value\r\nhello,42\r\n";
        for name in ["sheet.csv", "sheet.TSV", "sheet.txt"] {
            let path = root.join(name);
            std::fs::write(&path, source).unwrap();
            let Event::First {
                intent,
                vault,
                document,
                searcher,
                snapshot,
                cache_lease,
                ..
            } = prepare_first(
                &Opts {
                    open_path: Some(path.clone()),
                    ..Default::default()
                },
                &Cancellation::default(),
            )
            .unwrap()
            else {
                panic!("first publication")
            };
            assert!(intent.single_file && vault.single_file);
            assert_eq!(intent.note.as_deref(), Some(name));
            assert!(vault.notes.is_empty());
            let (_, document) = document.unwrap();
            assert!(document.source.is_empty() && document.canonical_source.is_none());
            assert!(searcher.is_none() && snapshot.is_none() && cache_lease.is_none());
            assert_eq!(std::fs::read(&path).unwrap(), source);
        }
        let Event::First { document, .. } = prepare_first(
            &Opts {
                open_path: Some(root.join("unrelated.md")),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap() else {
            panic!("Markdown positive control")
        };
        assert!(document.unwrap().1.source.contains("Not a CSV header"));
        assert!(!root.join(".okilum-index").exists());
    }

    #[gpui::test]
    fn delimited_quick_file_mounts_table_and_exact_editor(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("sheet.tsv");
        let source = "name\tvalue\r\nשלום\t42\r\n";
        std::fs::write(&path, source).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(path.clone()),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        assert!(visual.debug_bounds("delimited-cell-1-0").is_some());
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file);
            assert_eq!(r.selected_file(), "sheet.tsv");
            assert!(r.searcher.is_none() && r.watcher.is_some());
            assert!(r
                .pane
                .file_preview
                .as_ref()
                .unwrap()
                .code
                .as_ref()
                .unwrap()
                .read(cx)
                .table_view()
                .is_some());
            r.toggle_source(window, cx);
            assert_eq!(
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .test_input()
                    .read(cx)
                    .value()
                    .as_ref(),
                source
            );
            assert!(r.save_source(cx));
            r.toggle_source(window, cx);
            assert!(r
                .pane
                .file_preview
                .as_ref()
                .unwrap()
                .code
                .as_ref()
                .unwrap()
                .read(cx)
                .table_view()
                .is_some());
        });
        assert_eq!(std::fs::read(path).unwrap(), source.as_bytes());
    }
    use ::core::prelude::v1::test;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("okilum-review-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn canonical_source_refreshes_frontmatter_and_close_rejects_pending_snapshot(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let initial = "\u{feff}---\r\ntype: dashboard\r\nview: tasks\r\n---\r\n# Same body\r\n";
        let changed = initial.replace("view: tasks", "view: future-view");
        std::fs::write(root.join("Dashboard.md"), initial).unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Dashboard.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let (old_snapshot, rendered) = reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.note_canonical_source.as_deref(), Some(initial));
            (
                r.pane.note_canonical_source.clone().unwrap(),
                r.pane.note_source.clone(),
            )
        });
        // The worker must use this accepted inventory snapshot, not reopen the
        // older file on disk. Only frontmatter differs; rendered body is equal.
        let sources = std::collections::HashMap::from([("Dashboard.md".into(), changed.clone())]);
        reader.update_in(visual, |r, window, cx| {
            r.reconcile_inventory_document(
                &std::collections::HashMap::from([(
                    "Dashboard.md".into(),
                    initial.replace("view: tasks", "view: stale-view"),
                )]),
                window,
                cx,
            );
            r.reconcile_inventory_document(&sources, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.note_source, rendered);
            assert_eq!(
                r.pane.note_canonical_source.as_deref(),
                Some(changed.as_str())
            );
            assert_eq!(
                old_snapshot.as_ref(),
                initial,
                "retained evidence stays immutable"
            );
            assert_eq!(
                r.pane.properties,
                okilum_core::properties::parse(
                    okilum_core::properties::frontmatter_block(&changed).unwrap()
                )
            );
            assert!(matches!(
                okilum_core::typed_view::select(
                    r.pane.note_canonical_source.as_deref().unwrap(),
                    &Default::default()
                ),
                okilum_core::typed_view::Selection::Fallback(_)
            ));
        });
        assert_eq!(
            std::fs::read_to_string(root.join("Dashboard.md")).unwrap(),
            initial
        );
        // Reverting to the already displayed bytes still cancels older work.
        reader.update_in(visual, |r, window, cx| {
            r.reconcile_inventory_document(
                &std::collections::HashMap::from([("Dashboard.md".into(), initial.into())]),
                window,
                cx,
            );
            r.reconcile_inventory_document(&sources, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(
                r.pane.note_canonical_source.as_deref(),
                Some(changed.as_str())
            );
        });
        // Shared-session fallback has no retained source map. Its worker must
        // publish canonical bytes from the same read as the rendered document.
        reader.update_in(visual, |r, window, cx| {
            r.reconcile_published_document(window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.note_canonical_source.as_deref(), Some(initial));
            assert_eq!(r.pane.note_source, rendered);
        });
        reader.update_in(visual, |r, window, cx| {
            r.reconcile_inventory_document(&sources, window, cx);
            r.close_note(window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(r.pane.current_rel.is_empty());
            assert!(
                r.pane.note_canonical_source.is_none(),
                "late preparation cannot revive a closed note"
            );
        });
    }

    #[gpui::test]
    fn cache_is_bound_to_new_vault_before_background_ready(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("start.md"), "# Start").unwrap();
        }
        let a = a.canonicalize().unwrap();
        let b = b.canonicalize().unwrap();
        let opts_for = |root: &Path| Opts {
            vault: Some(root.to_owned()),
            cache_base_override: Some(temp.path().join("os-cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        };
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| Reader::new(opts_for(&a), window, cx));
            reader = Some(v.clone());
            Root::new(v, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let old_lease = reader.read_with(visual, |v, _| {
            Arc::downgrade(v.cache_lease.as_ref().unwrap())
        });
        assert!(
            old_lease.upgrade().is_some(),
            "positive control: published old-root lease"
        );
        let old_cache = reader.read_with(visual, |v, _| v.index_dir.clone().unwrap());
        let (release, hold) = async_channel::bounded(1);
        let mut opts = opts_for(&b);
        opts.preparation_hold = Some(hold);
        let new_cache = reader_open::cache_path_for(&b, &opts).unwrap();
        reader.update_in(visual, |v, window, cx| v.start_loading(opts, window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.document_ready() && v.loading.as_ref().unwrap().active);
            assert_eq!(v.vault_root, b);
            let lease = v.cache_lease.as_ref().unwrap();
            assert_eq!(lease.root, b);
            assert_eq!(lease.path, new_cache);
            assert!(
                old_lease.upgrade().is_none(),
                "new publication releases predecessor lease"
            );
            assert_ne!(
                old_cache, new_cache,
                "positive control: vault-scoped cache paths"
            );
            assert_eq!(
                v.index_dir.as_ref(),
                Some(&new_cache),
                "Retry/Rescan must not reuse the previous vault's cache before Ready"
            );
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        let published_lease = reader.read_with(visual, |v, _| {
            Arc::downgrade(v.cache_lease.as_ref().unwrap())
        });
        let empty = temp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        // Actual read denial must preserve the published vault/cache; damaged
        // encoding is admitted read-only and is no longer a failed candidate.
        let denied = DeniedNote::new(empty.join("bad.md"));
        let empty = empty.canonicalize().unwrap();
        let opts = denied.inject(opts_for(&empty));
        let unused_cache = reader_open::cache_path_for(&empty, &opts).unwrap();
        reader.update_in(visual, |v, window, cx| v.start_loading(opts, window, cx));
        visual.run_until_parked();
        denied.assert_fired();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.vault_root, b);
            assert_eq!(v.index_dir.as_ref(), Some(&new_cache));
            assert!(published_lease.upgrade().is_some());
            assert!(v.loading.as_ref().unwrap().opts.cache_lease.is_none());
        });
        assert!(
            !unused_cache.exists(),
            "failed candidate creates no empty recent cache"
        );
    }

    #[test]
    fn quick_file_open_discards_a_foreign_candidate_lease() {
        let temp = TestDirectory::new();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("start.md"), "# Start").unwrap();
        }
        let a = a.canonicalize().unwrap();
        let b = b.canonicalize().unwrap();
        let mut opts = Opts {
            open_path: Some(b.join("start.md")),
            cache_base_override: Some(temp.path().join("os-cache")),
            ..Default::default()
        };
        let old_path = reader_open::cache_path_for(&a, &opts).unwrap();
        opts.cache_lease = Some(Arc::new(
            reader_cache::Lease::acquire(old_path.clone(), &a).unwrap(),
        ));
        opts.cache_lease.as_ref().unwrap().mark_published().unwrap();
        assert!(old_path.exists(), "published vault cache positive control");
        let quick_cache = reader_open::cache_path_for(&b, &opts).unwrap();
        let Event::First {
            intent,
            cache_lease,
            ..
        } = prepare_first_with_last_document(&opts, &Cancellation::default(), |_| Ok(None))
            .unwrap()
        else {
            unreachable!()
        };
        assert!(cache_lease.is_none());
        assert!(intent.single_file);
        assert_eq!(intent.root, b);
        assert!(old_path.exists(), "existing published cache remains intact");
        assert!(!quick_cache.exists(), "quick open never creates its cache");
    }

    #[gpui::test]
    fn switching_vaults_reuses_each_tree_last_document_and_search_before_reconcile(
        cx: &mut TestAppContext,
    ) {
        warm_switch_fixture(cx, 16);
    }

    #[gpui::test]
    #[ignore = "same-host 5001-note warm-switch profile"]
    fn five_thousand_note_warm_switch_profile(cx: &mut TestAppContext) {
        warm_switch_fixture(cx, 5001);
    }

    fn warm_switch_fixture(cx: &mut TestAppContext, count: usize) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let roots: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|name| {
                let root = temp.path().join(name);
                std::fs::create_dir(&root).unwrap();
                for n in 0..count {
                    std::fs::write(
                        root.join(format!("{n:05}.md")),
                        format!(
                            "# {name} {n}\n\n{}",
                            if name == "a" {
                                "orchardvaultsentinel"
                            } else {
                                "mountainvaultsentinel"
                            }
                        ),
                    )
                    .unwrap();
                }
                root.canonicalize().unwrap()
            })
            .collect();
        let opts_for = |root: &Path, note: Option<String>| Opts {
            vault: Some(root.to_owned()),
            note,
            cache_base_override: Some(temp.path().join("os-cache")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        };
        let note = format!("{:05}.md", count - 1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| Reader::new(opts_for(&roots[0], Some(note.clone())), window, cx));
            reader = Some(v.clone());
            Root::new(v, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(opts_for(&roots[1], Some("00000.md".into())), window, cx)
        });
        visual.run_until_parked();
        for index in [0, 1, 0] {
            let root = &roots[index];
            let expected = if index == 0 { &note } else { "00000.md" };
            let (release, hold) = async_channel::bounded(1);
            let mut opts = opts_for(root, None);
            opts.preparation_hold = Some(hold);
            let started = std::time::Instant::now();
            reader.update_in(visual, |v, window, cx| v.start_loading(opts, window, cx));
            visual.run_until_parked();
            let first = started.elapsed();
            reader.read_with(visual, |v, cx| {
                assert!(
                    v.document_ready()
                        && v.loading.as_ref().unwrap().warm
                        && v.loading.as_ref().unwrap().active
                );
                assert_eq!(v.vault_root, *root);
                assert_eq!(v.pane.current_rel, expected);
                assert_eq!(
                    v.vault.notes.len(),
                    count,
                    "full cached tree before reconcile"
                );
                assert!(v.vault.inventory_scanned);
                assert_eq!(v.pane.content.read(cx).preparation_status(), Some(Ok(())));
                let own = if index == 0 {
                    "orchardvaultsentinel"
                } else {
                    "mountainvaultsentinel"
                };
                let other = if index == 0 {
                    "mountainvaultsentinel"
                } else {
                    "orchardvaultsentinel"
                };
                let search = v
                    .searcher
                    .as_ref()
                    .expect("saved search available before reconcile");
                assert!(!search.search(own, 1).unwrap().is_empty());
                assert!(
                    search.search(other, 1).unwrap().is_empty(),
                    "no predecessor-root results"
                );
            });
            diagnostic_error!(
                "{count}-note warm switch to vault {index}: first_usable={first:?}; background held; native timing NOT_RUN"
            );
            release.try_send(()).unwrap();
            visual.run_until_parked();
        }
    }

    /// The wait between staging the first note and publishing it has its own
    /// diagnostic, split by cause, and the outline is scanned beside the
    /// parse instead of on the UI thread at publication (#3073).
    #[gpui::test]
    fn first_note_preparation_is_traced_and_publishes_the_background_outline(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::test_init);
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let state = temp.path().join("state");
        std::fs::create_dir(&root).unwrap();
        let note = "# Outline control\n\nText.\n\n```text\nplain\n```\n\n> # Quoted heading\n\n## Second section\n";
        std::fs::write(root.join("first.md"), note).unwrap();
        let trace = reader_diagnostics::Trace::new(Some(state.clone()), None);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("first.md".into()),
                        diagnostics: Some(trace),
                        index_dir: Some(temp.path().join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        let mut prepare = None;
        for _ in 0..500 {
            visual.run_until_parked();
            let text =
                std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
            prepare = text
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|event| event["phase"] == "note_open_prepare");
            if prepare.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let details = prepare.expect("note_open_prepare logged")["details"].clone();
        for key in ["duration_ms", "parse_ms", "code_languages_ms", "outline_ms"] {
            assert!(
                details[key].as_f64().is_some_and(|ms| ms >= 0.),
                "{key}: {details}"
            );
        }
        assert!(details["duration_ms"].as_f64() >= details["parse_ms"].as_f64());
        assert!(details["bytes"].as_u64().is_some_and(|bytes| bytes > 0));
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.current_rel, "first.md");
            // The background outline is the one published, container filter included.
            assert_eq!(
                r.pane
                    .outline
                    .iter()
                    .map(|h| h.text.as_str())
                    .collect::<Vec<_>>(),
                ["Outline control", "Second section"]
            );
            assert_eq!(r.pane.outline, crate::note_outline(&r.pane.note_source));
        });
    }

    #[gpui::test]
    fn folder_picker_open_binds_worker_and_ui_diagnostics_to_resolved_root(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::test_init);
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let state = temp.path().join("state");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("first.md"), "# Positive control").unwrap();
        let trace = reader_diagnostics::Trace::new(Some(state.clone()), None);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(root.clone()),
                        diagnostics: Some(trace),
                        index_dir: Some(temp.path().join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            Root::new(view, window, cx)
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let expected = okilum_core::vault::display_path(&root.canonicalize().unwrap());
        let mut events = Vec::new();
        for _ in 0..100 {
            let text =
                std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
            events = text
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .collect();
            if events.iter().any(|event| event["phase"] == "vault_ready") {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        for phase in [
            "first_worker_ready",
            "reconcile_stats",
            "first_ui_stage",
            "vault_ready",
        ] {
            let event = events
                .iter()
                .find(|event| event["phase"] == phase)
                .unwrap_or_else(|| panic!("missing positive control phase {phase}"));
            assert_eq!(event["vault"], expected, "resolved context for {phase}");
        }
    }

    #[test]
    fn search_publication_failure_still_persists_warm_inventory_and_sources() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(root.join("last.md"), "# Last\n\npositivecontrol [[target]]").unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        // Deny only search publication; the source-bank directory is writable.
        std::fs::write(cache.join("generations"), "search publication obstruction").unwrap();
        let before = source_manifest(&root);
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("last.md".into()),
            index_dir: Some(cache.clone()),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        let mut reads = 0;
        let Event::Ready {
            searcher: Some(searcher),
            warnings,
            ..
        } = prepare_rest_with_io(
            &root,
            &opts,
            &Cancellation::default(),
            &send,
            &mut |path| {
                reads += 1;
                std::fs::read(path)
            },
            |_| Err(anyhow::anyhow!("test watcher unavailable")),
            MAX_MEMORY_SEARCH_BYTES,
        )
        .unwrap()
        else {
            panic!("Ready with memory search")
        };
        assert_eq!(reads, 2, "cold source-read positive control");
        assert!(warnings
            .iter()
            .any(|w| w.operation == "persist search cache"));
        assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
        let saved = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
        assert!(
            saved.search_generation.is_none(),
            "never persist a nonexistent disk generation"
        );
        assert_eq!(
            saved.source("last.md").as_deref(),
            Some("# Last\n\npositivecontrol [[target]]")
        );
        let Event::First {
            vault,
            document,
            searcher,
            ..
        } = prepare_first(&opts, &Cancellation::default()).unwrap()
        else {
            panic!("warm First")
        };
        assert!(vault.inventory_scanned);
        assert_eq!(vault.notes.len(), 2);
        assert!(document.unwrap().1.source.contains("positivecontrol"));
        assert!(searcher.is_none());
        let Event::Ready { .. } = prepare_rest_with_io(
            &root,
            &opts,
            &Cancellation::default(),
            &send,
            &mut |_| panic!("unchanged precise source must be reused despite search failure"),
            |_| Err(anyhow::anyhow!("test watcher unavailable")),
            MAX_MEMORY_SEARCH_BYTES,
        )
        .unwrap() else {
            panic!("warm Ready")
        };
        assert_eq!(source_manifest(&root), before);
    }

    #[test]
    fn cold_inventory_is_published_before_search_build() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("last.md"), "# Last [[target]]").unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        let (send, receive) = async_channel::unbounded();
        let observed = Arc::new(AtomicBool::new(false));
        let hook_observed = observed.clone();
        let hook = Arc::new(move |_: &Path| {
            while let Ok(event) = receive.try_recv() {
                if let Event::Inventory {
                    reconciled_names: Some(notes),
                    vault,
                } = event
                {
                    assert_eq!(notes.len(), 2);
                    assert_eq!(vault.notes.len(), 2);
                    assert!(vault.inventory_scanned);
                    assert_eq!(vault.backlinks("target.md").len(), 1);
                    hook_observed.store(true, Ordering::SeqCst);
                }
            }
            assert!(
                hook_observed.load(Ordering::SeqCst),
                "tree inventory precedes any search work"
            );
        });
        prepare_rest(
            &root,
            &Opts {
                index_dir: Some(temp.path().join("cache")),
                index_build_hook: Some(hook),
                ..Default::default()
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap();
        assert!(
            observed.load(Ordering::SeqCst),
            "build checkpoint positive control"
        );
    }

    #[test]
    fn in_place_search_publication_is_complete_immutable_and_reusable() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let base = temp.path().join("cache");
        let destination = base.join("generations").join("a".repeat(64));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("last.md"), "positivecontrol").unwrap();
        let vault = Vault::scan(&root).unwrap();
        let documents = vec![okilum_core::search::SearchDocument {
            path: "last.md".into(),
            title: "Last".into(),
            text: "positivecontrol".into(),
        }];
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let builds = attempts.clone();
        let hook_destination = destination.clone();
        let hook = Arc::new(move |_: &Path| {
            builds.fetch_add(1, Ordering::SeqCst);
            assert!(
                open_completed_generation(&hook_destination).is_none(),
                "unfinished index must never be published"
            );
        });
        let opts = Opts {
            search_publish_in_place: true,
            index_build_hook: Some(hook),
            ..Default::default()
        };
        let cancel = Cancellation::default();
        let (send, _receive) = async_channel::unbounded();
        let mut docs = Some(documents);
        let active = prepare_search_generation(
            &vault,
            None,
            &mut docs,
            &base,
            &destination,
            &opts,
            &cancel,
            &send,
        )
        .unwrap();
        assert!(
            attempts.load(Ordering::SeqCst) > 0,
            "build positive control"
        );
        assert!(!base.join("attempts").exists());
        assert!(
            !destination.exists(),
            "no directory move or mutable pointer"
        );
        let completed = std::fs::read_dir(destination.with_extension("repairs"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(completed.len(), 1);
        assert_eq!(std::fs::read(completed[0].join("complete")).unwrap(), b"1");
        let count = attempts.load(Ordering::SeqCst);
        let reused = prepare_search_generation(
            &vault,
            None,
            &mut docs,
            &base,
            &destination,
            &opts,
            &cancel,
            &send,
        )
        .unwrap();
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            count,
            "warm search never rebuilds"
        );
        assert_eq!(active.search("positivecontrol", 10).unwrap().len(), 1);
        assert_eq!(reused.search("positivecontrol", 10).unwrap().len(), 1);
    }

    #[test]
    fn manual_rescan_reads_unchanged_revisions_and_replaces_search_contents() {
        let temp = TestDirectory::new();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note\noldword").unwrap();
        let mut opts = Opts {
            index_dir: Some(temp.path().join("cache")),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        drop(prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap());
        let mut reads = 0;
        let Event::Ready {
            searcher: Some(searcher),
            ..
        } = prepare_rest_with_reader(&root, &opts, &Cancellation::default(), &send, &mut |_| {
            reads += 1;
            Ok(b"# Note\nnewword".to_vec())
        })
        .unwrap()
        else {
            panic!("warm Ready")
        };
        assert_eq!(reads, 0, "precise unchanged revision positive control");
        assert_eq!(searcher.search("oldword", 10).unwrap().len(), 1);
        drop(searcher);
        opts.force_source_read = true;
        let Event::Ready {
            move_snapshot,
            searcher: Some(searcher),
            ..
        } = prepare_rest_with_reader(&root, &opts, &Cancellation::default(), &send, &mut |_| {
            reads += 1;
            Ok(b"# Note\nnewword".to_vec())
        })
        .unwrap()
        else {
            panic!("manual Rescan Ready")
        };
        assert_eq!(reads, 1, "manual refresh reads despite unchanged metadata");
        assert!(move_snapshot.source("note.md").unwrap().contains("newword"));
        assert_eq!(searcher.search("oldword", 10).unwrap().len(), 0);
        assert_eq!(searcher.search("newword", 10).unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            "# Note\noldword"
        );
    }

    #[test]
    fn prepare_publishes_readable_inventory_when_an_entry_is_permission_denied() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let cache = temp.path().join("cache");
        let state = temp.path().join("state");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("readable.md"),
            "# Readable\n\npositivecontrol [[locked]]",
        )
        .unwrap();
        std::fs::write(root.join("locked.md"), "# Locked\n\ndeniedcontent").unwrap();
        let before = source_manifest(&root);
        let locked = root.canonicalize().unwrap().join("locked.md");
        let mut denied = 0;
        let mut watch_attempted = false;
        let (send, _receive) = async_channel::unbounded();
        let Event::Ready {
            move_snapshot,
            vault,
            searcher: Some(searcher),
            warnings,
            titles,
            watcher,
            ..
        } = prepare_rest_with_io(
            &root,
            &Opts {
                index_dir: Some(cache.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
            &send,
            &mut |path| {
                if path == locked {
                    denied += 1;
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "Access is denied. (os error 5)",
                    ))
                } else {
                    std::fs::read(path)
                }
            },
            // A real recursive watcher depends on the host fd/inotify limits
            // and is not under test here; keep this test independent of them.
            |path| {
                watch_attempted = true;
                assert_eq!(path, root);
                Err(anyhow::anyhow!("test watcher disabled"))
            },
            MAX_MEMORY_SEARCH_BYTES,
        )
        .unwrap()
        else {
            panic!("Ready must publish readable inventory")
        };
        assert_eq!(denied, 1, "The denied read actually fired");
        assert!(watch_attempted, "Stub watcher positive control");
        assert!(watcher.is_none());
        assert!(vault.inventory_scanned);
        assert!(!vault.inventory_complete);
        assert_eq!(vault.unreadable.len(), 1);
        assert_eq!(vault.unreadable[0].path, locked);
        assert_eq!(vault.unreadable[0].operation, "read note");
        // The only preparation warning is the stubbed watcher; no search
        // cache warning means disk search was validated, built and persisted.
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].operation.starts_with("watch vault"));
        assert!(warnings[0].error.contains("test watcher disabled"));
        assert!(move_snapshot.has_source("readable.md"));
        assert!(!move_snapshot.has_source("locked.md"));
        assert_eq!(titles["readable.md"], "Readable");
        assert_eq!(
            titles["locked.md"], "locked",
            "unavailable title keeps the filename without another read"
        );
        assert_eq!(vault.backlinks("locked.md").len(), 1);
        assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
        assert!(searcher.search("deniedcontent", 10).unwrap().is_empty());
        let saved = okilum_core::vault::warm::Snapshot::load(&cache, &root).unwrap();
        assert!(
            !saved.vault().inventory_complete,
            "Partial cache stays provisional"
        );
        assert!(
            saved.search_generation.is_some(),
            "Disk search positive control"
        );
        let startup = okilum_core::vault::warm::StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(startup.vault().notes.len(), 2);
        assert_eq!(startup.vault().unreadable.len(), 1);
        let Event::First {
            vault: first_vault,
            searcher: first_search,
            ..
        } = prepare_first(
            &Opts {
                vault: Some(root.clone()),
                note: Some("readable.md".into()),
                index_dir: Some(cache.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap()
        else {
            panic!("cached First expected")
        };
        assert!(first_vault.inventory_scanned);
        assert!(!first_vault.inventory_complete);
        assert_eq!(first_vault.notes.len(), 2);
        assert_eq!(first_vault.unreadable.len(), 1);
        assert_eq!(
            first_search
                .unwrap()
                .search("positivecontrol", 10)
                .unwrap()
                .len(),
            1
        );
        let log = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap();
        assert!(
            log.contains("locked.md") && log.contains("read note") && log.contains("os error 5")
        );
        assert_eq!(
            source_manifest(&root),
            before,
            "No canonical bytes or paths changed"
        );
    }

    #[test]
    fn denied_cache_keeps_inventory_backlinks_and_search_and_reports_operation_chain() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let cache = temp.path().join("blocked-cache");
        let state = temp.path().join("state");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("readable.md"),
            "# Readable\n\npositivecontrol [[target]]",
        )
        .unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        // A real, deterministic filesystem failure, independent of root/ACL privileges.
        std::fs::write(&cache, "cache path is a file").unwrap();
        let before = source_manifest(&root);
        let (send, _receive) = async_channel::unbounded();
        let opts = Opts {
            index_dir: Some(cache.clone()),
            session_directory: Some(state.clone()),
            ..Default::default()
        };
        let Event::Ready {
            move_snapshot,
            vault,
            searcher: Some(searcher),
            warnings,
            ..
        } = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
        else {
            panic!("Ready despite cache failure")
        };
        assert!(vault.inventory_scanned && vault.inventory_complete);
        assert!(vault.unreadable.is_empty());
        assert_eq!(move_snapshot.source_paths().count(), 2);
        assert_eq!(vault.backlinks("target.md").len(), 1);
        assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].path, cache);
        // Pinning is the first cache write of a generation build.
        assert!(warnings[0].error.contains("Pin external search generation"));
        assert!(warnings[0]
            .error
            .contains("Create search generation pin directory"));
        assert!(warnings[0].error.contains("blocked-cache"));
        let log = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap();
        assert!(
            log.contains("preparation_warnings")
                && log.contains("Create search generation pin directory")
        );
        assert_eq!(
            std::fs::read_to_string(&cache).unwrap(),
            "cache path is a file"
        );
        assert_eq!(source_manifest(&root), before);
        // Retry after the external obstruction is removed returns to persistent search.
        std::fs::remove_file(&cache).unwrap();
        let Event::Ready { warnings, .. } =
            prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
        else {
            panic!("Ready after recovery")
        };
        assert!(warnings.is_empty());
        assert!(cache
            .join(okilum_core::vault::warm::SNAPSHOT_FILE)
            .is_file());
        assert_eq!(source_manifest(&root), before);
    }

    #[test]
    fn displayed_error_chains_hide_verbatim_prefixes_without_changing_io_paths() {
        use okilum_core::vault::{display_error, display_path};
        let path = PathBuf::from(r"\\?\C:\Users\user\Obsidian Vault");
        #[cfg(windows)]
        assert_eq!(display_path(&path), r"C:\Users\user\Obsidian Vault");
        #[cfg(not(windows))]
        assert_eq!(display_path(&path), path.to_str().unwrap());
        assert_eq!(path.to_str().unwrap(), r"\\?\C:\Users\user\Obsidian Vault");
        let message = r"Prepare vault \\?\C:\vault: Read note \\?\UNC\server\share\locked.md: Access is denied. (os error 5)";
        #[cfg(windows)]
        assert_eq!(
            display_error(message),
            r"Prepare vault C:\vault: Read note \\server\share\locked.md: Access is denied. (os error 5)"
        );
        #[cfg(not(windows))]
        assert_eq!(display_error(message), message);
    }

    #[test]
    fn watcher_permission_denied_is_visible_without_blocking_readable_inventory() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("readable.md"), "# Readable\n\npositivecontrol").unwrap();
        let before = source_manifest(&root);
        let (send, _receive) = async_channel::unbounded();
        let mut attempted = false;
        let Event::Ready {
            vault,
            watcher,
            warnings,
            searcher: Some(searcher),
            ..
        } = prepare_rest_with_io(
            &root,
            &Opts {
                index_dir: Some(temp.path().join("cache")),
                ..Default::default()
            },
            &Cancellation::default(),
            &send,
            &mut |path| std::fs::read(path),
            |path| {
                attempted = true;
                assert_eq!(path, root);
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Access is denied. (os error 5)",
                )
                .into())
            },
            MAX_MEMORY_SEARCH_BYTES,
        )
        .unwrap()
        else {
            panic!("Ready despite watcher failure")
        };
        assert!(attempted, "Watcher failure positive control");
        assert!(vault.inventory_scanned && vault.inventory_complete);
        assert!(watcher.is_none());
        assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].path, root);
        assert!(warnings[0]
            .operation
            .contains("automatic refresh unavailable"));
        assert!(
            warnings[0]
                .error
                .contains("Register recursive change watcher")
                && warnings[0].error.contains("os error 5")
        );
        assert_eq!(source_manifest(&root), before);
    }

    #[test]
    fn oversized_memory_fallback_keeps_notes_ready_and_reports_search_unavailable() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        let cache = temp.path().join("blocked-cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("readable.md"),
            "# Readable\n\npositivecontrol [[target]]",
        )
        .unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        std::fs::write(&cache, "external cache obstruction").unwrap();
        let before = source_manifest(&root);
        let (send, _receive) = async_channel::unbounded();
        let Event::Ready {
            move_snapshot,
            vault,
            searcher,
            warnings,
            ..
        } = prepare_rest_with_io(
            &root,
            &Opts {
                index_dir: Some(cache),
                ..Default::default()
            },
            &Cancellation::default(),
            &send,
            &mut |path| std::fs::read(path),
            |path| VaultWatcher::new(path).map_err(anyhow::Error::new),
            1,
        )
        .unwrap()
        else {
            panic!("Ready without content search")
        };
        assert!(vault.inventory_scanned && vault.inventory_complete);
        assert_eq!(move_snapshot.source_paths().count(), 2);
        assert_eq!(vault.backlinks("target.md").len(), 1);
        assert!(searcher.is_none());
        assert!(
            warnings.iter().any(|issue| issue
                .error
                .contains("Create search generation pin directory")),
            "A real cache failure precedes the budget guard"
        );
        assert!(warnings
            .iter()
            .any(|issue| issue.error.contains("in-memory fallback limit")));
        assert_eq!(source_manifest(&root), before);
    }

    #[gpui::test]
    fn panel_preferences_rebind_without_writing_new_root(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("start.md"), "# Readable").unwrap();
        }
        let settings = b.join("config/okilum/reader-layout.json");
        let opts = Opts {
            vault: Some(a.clone()),
            panel_settings_override: Some(settings.clone()),
            index_dir: Some(temp.path().join("cache")),
            ..Default::default()
        };
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(opts.clone(), window, cx));
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, _, _| {
            assert_eq!(v.panel_settings.as_ref(), Some(&settings));
            v.set_panel_width(reader_layout::Panel::Notes, 410.);
            v.persist_panel_width(reader_layout::Panel::Notes);
        });
        let bytes = std::fs::read(&settings).unwrap(); // Save positive control.
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                Opts {
                    vault: Some(b.clone()),
                    panel_preferences_hold: Some(hold),
                    ..opts.clone()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, _, _| {
            assert_eq!(v.vault_root, b);
            assert!(v.document_ready());
            assert!(
                v.panel_settings.is_none(),
                "publication revokes predecessor capability"
            );
            v.set_panel_width(reader_layout::Panel::Notes, 510.);
            v.persist_panel_width(reader_layout::Panel::Notes);
        });
        assert_eq!(std::fs::read(&settings).unwrap(), bytes);
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.panel_preferences_ready);
            assert!(
                v.panel_settings.is_none(),
                "settings inside accepted root refused"
            );
            v.persist_panel_width(reader_layout::Panel::Notes);
            v.start_loading(
                Opts {
                    vault: Some(temp.path().join("missing")),
                    ..opts.clone()
                },
                window,
                cx,
            );
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.vault_root, b);
            assert!(v.panel_settings.is_none());
        });
        assert_eq!(std::fs::read(&settings).unwrap(), bytes);
    }

    #[gpui::test]
    fn panel_preferences_held_io_keeps_document_input_and_live_widths(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Usable before preferences").unwrap();
        let settings = temp.path().join("settings.json");
        std::fs::write(&settings, r#"{"notes":620,"backlinks":420}"#).unwrap();
        let (release, hold) = async_channel::bounded(1);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        panel_settings_override: Some(settings.clone()),
                        panel_preferences_hold: Some(hold),
                        index_dir: Some(temp.path().join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            assert!(!reader.read(cx).panel_preferences_ready);
            assert_eq!(
                reader.read(cx).panel_widths.notes,
                reader_layout::DEFAULT_PANEL_WIDTH
            );
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert!(!v.panel_preferences_ready);
            v.open_find(window, cx);
            v.pane
                .find_input
                .update(cx, |input, cx| input.set_value("Usable", window, cx));
            v.set_panel_width(reader_layout::Panel::Notes, 350.);
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.panel_preferences_ready);
            assert_eq!(v.panel_settings.as_ref(), Some(&settings));
            assert_eq!(
                v.panel_widths.notes, 350.,
                "late disk widths cannot overwrite live edit"
            );
        });
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                Opts {
                    vault: Some(root.clone()),
                    panel_preferences_hold: Some(hold),
                    panel_settings_override: Some(settings.clone()),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, _, cx| {
            assert!(v.document_ready());
            v.cancel_loading(cx);
            assert!(!v.loading.as_ref().unwrap().active);
        });
        let next = temp.path().join("next");
        std::fs::create_dir(&next).unwrap();
        std::fs::write(next.join("next.md"), "# Next root").unwrap();
        let next_settings = temp.path().join("next-settings.json");
        std::fs::write(&next_settings, r#"{"notes":470,"backlinks":430}"#).unwrap();
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                Opts {
                    vault: Some(next.clone()),
                    panel_settings_override: Some(next_settings.clone()),
                    index_dir: Some(temp.path().join("next-cache")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.vault_root, next);
            assert_eq!(v.panel_settings.as_ref(), Some(&next_settings));
            assert_eq!(
                v.panel_widths.notes, 470.,
                "stale held job cannot override new root"
            );
        });
    }

    #[gpui::test]
    fn panel_preferences_failed_root_exact_retry_rebinds(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("later");
        let settings = temp.path().join("settings.json");
        std::fs::write(&settings, r#"{"notes":620,"backlinks":420}"#).unwrap();
        let opts = Opts {
            open_path: Some(root.join("start.md")),
            panel_settings_override: Some(settings.clone()),
            index_dir: Some(temp.path().join("cache")),
            ..Default::default()
        };
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(opts.clone(), window, cx));
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.document_ready());
            assert!(v.panel_settings.is_none());
        });
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Exact retry").unwrap();
        reader.update_in(visual, |v, window, cx| {
            let retry = v.loading.as_ref().unwrap().opts.clone();
            v.start_loading(retry, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, _, _| {
            assert_eq!(v.vault_root, root);
            assert_eq!(v.pane.current_rel, "start.md");
            assert_eq!(v.panel_settings.as_ref(), Some(&settings));
            assert_eq!(v.panel_widths.notes, 620.);
            v.set_panel_width(reader_layout::Panel::Notes, 480.);
            v.persist_panel_width(reader_layout::Panel::Notes);
        });
        assert_eq!(reader_layout::Widths::load(&settings).notes, 480.);
    }

    #[gpui::test]
    fn local_writer_admission_recreated_vault_reattaches_on_explicit_retry(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Before").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.loading.as_ref().unwrap().phase, "Ready");
        });
        // Sync re-receives the vault: a new folder at the same path (#2589).
        std::fs::rename(&root, temp.path().join("vault.previous")).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("start.md"), "# After").unwrap();
        reader.update_in(visual, |v, window, cx| {
            v.refresh_inventory_unshared(Default::default(), true, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading.as_ref().unwrap();
            assert!(!load.active);
            assert_eq!(
                load.phase,
                "Vault folder changed. Re-attach it to continue."
            );
            assert_eq!(
                load.replaced_root.as_deref(),
                Some(root.canonicalize().unwrap().as_path())
            );
        });
        assert!(
            okilum_write_authority::operation(&root).is_err(),
            "writes stay refused until the user re-attaches the folder"
        );
        reader.update_in(visual, |v, window, cx| v.retry_loading(window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading.as_ref().unwrap();
            assert_eq!(load.phase, "Ready");
            assert!(load.replaced_root.is_none());
        });
        okilum_write_authority::operation(&root).unwrap();
    }

    #[gpui::test]
    fn retained_watcher_survives_candidate_cancel_and_new_root_clears_search_rows(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        for name in ["a", "b", "empty"] {
            std::fs::create_dir(temp.path().join(name)).unwrap();
        }
        let denied = DeniedNote::new(temp.path().join("empty/bad.md"));
        std::fs::write(
            temp.path().join("a/shared.md"),
            format!(
                "# A\n\noldrootword\n\n{}",
                "Distinct paragraph for scrolling.\n\n".repeat(40)
            ),
        )
        .unwrap();
        std::fs::write(temp.path().join("b/shared.md"), "# B\n\nnewrootword").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(temp.path().join("a")),
                        note: Some("shared.md".into()),
                        index_dir: Some(temp.path().join("cache-a")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        let (release_poll, hold_poll) = async_channel::bounded(1);
        let (release_validation, hold_validation) = async_channel::bounded(1);
        let published_cache = reader.read_with(visual, |v, _| v.index_dir.clone());
        let (content, epoch) = reader.update_in(visual, |v, window, cx| {
            assert!(v.watcher.is_some());
            assert_eq!(
                v.searcher
                    .as_ref()
                    .unwrap()
                    .search("oldrootword", 30)
                    .unwrap()
                    .len(),
                1,
                "old search positive control"
            );
            v.pane.content.read(cx).list_state().scroll_to(ListOffset {
                item_ix: 5,
                offset_in_item: px(3.),
            });
            window.focus(&v.pane.content.read(cx).focus_handle().clone(), cx);
            v.watcher_poll_hold = Some(hold_poll);
            v.poll_vault(window, cx);
            assert!(v.watcher.is_none(), "worker really borrowed the watcher");
            let identity = (v.pane.content.entity_id(), v.watcher_generation);
            v.start_loading(
                Opts {
                    vault: Some(temp.path().join("b")),
                    validation_hold: Some(hold_validation),
                    ..Default::default()
                },
                window,
                cx,
            );
            identity
        });
        release_poll.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(
                v.watcher.is_some(),
                "old published root regains its borrowed watcher during candidate load"
            );
            assert_eq!(v.watcher_generation, epoch);
            v.cancel_loading(cx);
            assert_eq!(v.pane.content.entity_id(), content);
            assert_eq!(
                v.searcher
                    .as_ref()
                    .unwrap()
                    .search("oldrootword", 30)
                    .unwrap()
                    .len(),
                1
            );
            assert!(v.pane.content.read(cx).focus_handle().is_focused(window));
        });
        release_validation.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                denied.inject(Opts {
                    vault: Some(temp.path().join("empty")),
                    ..Default::default()
                }),
                window,
                cx,
            )
        });
        visual.run_until_parked();
        denied.assert_fired();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert!(v.watcher.is_some());
            assert_eq!(v.pane.content.entity_id(), content);
            assert_eq!(v.vault_root, temp.path().join("a"));
            assert_eq!(v.index_dir, published_cache);
            assert!(
                v.loading.as_ref().unwrap().opts.cache_lease.is_none(),
                "failed candidate no longer pins an unused cache"
            );
            assert_eq!(
                v.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .item_ix,
                5
            );
            assert!(v.pane.content.read(cx).focus_handle().is_focused(window));
            assert_eq!(
                v.searcher
                    .as_ref()
                    .unwrap()
                    .search("oldrootword", 30)
                    .unwrap()
                    .len(),
                1
            );
        });
        let path = temp.path().join("a/shared.md");
        let updated = format!(
            "{}\nWatcherSurvivedPositiveControl\n",
            std::fs::read_to_string(&path).unwrap()
        );
        std::fs::write(&path, updated).unwrap();
        // Poll as the app does until the change arrives: a fixed 390 ms missed it on a
        // busy CI runner (main run 6634). The deadline still fails a dead watcher.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            std::thread::sleep(Duration::from_millis(40));
            reader.update_in(visual, |v, window, cx| v.poll_vault(window, cx));
            visual.run_until_parked();
            let arrived = reader.read_with(visual, |v, _| {
                v.pane
                    .note_source
                    .contains("WatcherSurvivedPositiveControl")
            });
            if arrived || std::time::Instant::now() > deadline {
                break;
            }
        }
        reader.read_with(visual, |v, _| {
            assert!(
                v.pane
                    .note_source
                    .contains("WatcherSurvivedPositiveControl"),
                "the retained watcher actually delivers later source changes"
            )
        });
        let (release_rest, hold_rest) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                Opts {
                    vault: Some(temp.path().join("b")),
                    note: Some("shared.md".into()),
                    preparation_hold: Some(hold_rest),
                    index_dir: Some(temp.path().join("cache-b")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        reader.update_in(visual, |v, _, cx| {
            assert_eq!(v.vault_root, temp.path().join("b"));
            assert!(v.pane.note_source.contains("newrootword"));
            assert!(
                v.searcher.is_none(),
                "old-root rows disappear at first publication"
            );
            v.cancel_loading(cx);
            assert!(v.searcher.is_none());
            assert!(v.document_ready());
        });
        release_rest.try_send(()).unwrap();
        visual.run_until_parked();
    }

    #[test]
    fn cancelled_staged_build_cannot_remove_concurrent_completed_generation() {
        cancelled_search_build(false);
        cancelled_search_build(true);
    }

    fn cancelled_search_build(in_place: bool) {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Concurrent\n\nsearchable").unwrap();
        let manifest = source_manifest(&root);
        let (entered, received) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        let held = std::sync::Mutex::new(held);
        let once = AtomicBool::new(false);
        let hook = Arc::new(move |path: &Path| {
            if path.exists() && !once.swap(true, Ordering::SeqCst) {
                entered.send(path.to_path_buf()).unwrap();
                held.lock().unwrap().recv().unwrap();
            }
        });
        let cache = temp.path().join("cache");
        let opts = Opts {
            index_dir: Some(cache),
            index_build_hook: Some(hook),
            search_publish_in_place: in_place,
            ..Default::default()
        };
        let cancellation = Cancellation::default();
        let worker_cancel = cancellation.clone();
        let worker_root = root.clone();
        let worker_opts = opts.clone();
        let worker = std::thread::spawn(move || {
            let (send, _receive) = async_channel::unbounded();
            prepare_rest(&worker_root, &worker_opts, &worker_cancel, &send)
        });
        // A rendezvous with the hook, not a speed check: it only guards against a
        // hang. Ten seconds expired on a loaded host (#3271).
        let staged = received.recv_timeout(Duration::from_secs(120)).unwrap();
        assert!(
            staged.is_dir(),
            "first worker owns an actual in-progress index"
        );
        let (send, _receive) = async_channel::unbounded();
        let Event::Ready {
            searcher: Some(winner),
            ..
        } = prepare_rest(
            &root,
            &Opts {
                index_build_hook: None,
                ..opts
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap()
        else {
            panic!("winner")
        };
        cancellation.cancel();
        release.send(()).unwrap();
        assert!(worker.join().unwrap().is_err());
        assert!(
            !staged.exists(),
            "only cancelled attempt's staging is removed"
        );
        assert_eq!(winner.search("searchable", 10).unwrap().len(), 1);
        assert_eq!(source_manifest(&root), manifest);
    }

    #[gpui::test]
    fn parser_configuration_revision_is_part_of_preparation_readiness(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        let text = "# Title\n\nLong prepared paragraph.\n\n".repeat(300);
        let content = cx.new(|cx| TextViewState::markdown(&text, cx));
        cx.run_until_parked();
        content.update(cx, |state, cx| {
            assert_eq!(state.preparation_status(), Some(Ok(())));
            let configured = markdown_plugins(
                TextView::markdown("configuration-regression", ""),
                Arc::new(|_, _, _, _| {}),
                Arc::new(|_| None),
                SelectionFormat::Plain,
            );
            configured.prepare_state(state, cx);
            assert_eq!(
                state.preparation_status(),
                None,
                "equal source bytes cannot acknowledge a pending configuration parse"
            );
        });
        cx.run_until_parked();
        content.read_with(cx, |state, _| {
            assert_eq!(state.preparation_status(), Some(Ok(())))
        });
    }

    #[test]
    fn corrupt_generation_rebuilds_without_deleting_active_cache_or_source() {
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Repair\n\nsearchable").unwrap();
        let cache = temp.path().join("cache");
        let opts = Opts {
            index_dir: Some(cache.clone()),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        let Event::Ready {
            searcher: Some(old),
            ..
        } = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
        else {
            panic!("ready")
        };
        let old_directory = std::fs::read_dir(cache.join("generations"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(
            root.join("note.md"),
            "# Repair\n\nsearchable new generation",
        )
        .unwrap();
        let manifest = source_manifest(&root);
        assert!(matches!(
            prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap(),
            Event::Ready { .. }
        ));
        let generation = std::fs::read_dir(cache.join("generations"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| *path != old_directory)
            .unwrap();
        std::fs::write(generation.join("meta.json"), "broken metadata").unwrap();
        let Event::Ready {
            searcher: Some(repaired),
            ..
        } = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
        else {
            panic!("repaired")
        };
        assert_eq!(old.search("searchable", 10).unwrap().len(), 1);
        assert_eq!(repaired.search("searchable", 10).unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(generation.join("meta.json")).unwrap(),
            "broken metadata"
        );
        let repairs = generation.with_extension("repairs");
        let count = std::fs::read_dir(&repairs).unwrap().count();
        assert!(count > 0);
        assert!(matches!(
            prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap(),
            Event::Ready { .. }
        ));
        assert_eq!(
            std::fs::read_dir(&repairs).unwrap().count(),
            count,
            "warm reuse of healthy repair"
        );
        assert_eq!(source_manifest(&root), manifest);
        let invalid = Opts {
            index_dir: Some(temp.path().join("not-created/../source/cache")),
            ..Default::default()
        };
        assert!(prepare_rest(&root, &invalid, &Cancellation::default(), &send).is_err());
        assert!(!temp.path().join("not-created").exists());
        assert_eq!(
            source_manifest(&root),
            manifest,
            "F8: no cache names or bytes under source"
        );
    }

    #[gpui::test]
    fn configured_first_document_reconciles_pending_embeds_and_scan_time_edits(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir(&root).unwrap();
        let source = format!(
            "# Start\n\n> [!note] SpecialCallout\n> ==highlighted body==\n\n![[target]]\n\n{}",
            "Paragraph filler for asynchronous parsing.\n\n".repeat(180)
        );
        std::fs::write(root.join("start.md"), &source).unwrap();
        std::fs::write(
            root.join("target.md"),
            "# Embedded\n\nEmbeddedPositiveControl",
        )
        .unwrap();
        let (release, hold) = async_channel::bounded(1);
        let changed = root.join("start.md");
        let hook_source = format!("{source}\nScanTimePositiveControl\n");
        let once = Arc::new(AtomicBool::new(false));
        let hook = Arc::new(move || {
            if !once.swap(true, Ordering::SeqCst) {
                std::fs::write(&changed, &hook_source).unwrap();
                // Let the real notify receiver observe the edit before draining.
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        preparation_hold: Some(hold),
                        rest_snapshot_hook: Some(hook),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert!(v.searcher.is_none());
            assert!(v.pane.note_source.contains("pending target"));
            assert!(!v.pane.note_source.contains("missing target"));
            assert_eq!(v.pane.content.read(cx).preparation_status(), Some(Ok(())));
            let configured = reader_plugins(
                v.vault_root.clone(),
                TextView::new(&v.pane.content),
                cx.entity().downgrade(),
                v.sel_format,
                v.pane.prepared_links.clone(),
                &v.pane.link_identities,
                v.agent_document_enabled(cx),
            );
            v.pane.content.update(cx, |state, cx| {
                configured.prepare_state(state, cx);
                assert_eq!(
                    state.preparation_status(),
                    Some(Ok(())),
                    "visible parser configuration must not start a replacement parse"
                );
                state.set_search_query("SpecialCallout", cx);
                assert!(
                    state.search_status().1 > 0,
                    "parsed custom callout positive control"
                );
            });
            window.focus(&v.pane.content.read(cx).focus_handle().clone(), cx);
            v.pane.content.read(cx).list_state().scroll_to(ListOffset {
                item_ix: 10,
                offset_in_item: px(3.),
            });
        });
        visual.run_until_parked();
        let (history, position) = reader.read_with(visual, |v, cx| {
            (
                v.pane.navigation.history.clone(),
                v.pane.content.read(cx).list_state().logical_scroll_top(),
            )
        });
        // This edit happens before watcher registration, independently of the
        // scan-time hook. Both must be reconciled by the prepared source snapshot.
        std::fs::write(
            root.join("target.md"),
            "# Embedded\n\nEmbeddedPositiveControl changed before watcher",
        )
        .unwrap();
        release.try_send(()).unwrap();
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        reader.read_with(visual, |v, cx| {
            assert!(v.pane.note_source.contains("ScanTimePositiveControl"));
            assert!(v
                .pane
                .note_source
                .contains("EmbeddedPositiveControl changed before watcher"));
            assert!(!v.pane.note_source.contains("pending target"));
            assert_eq!(v.pane.navigation.history, history);
            let now = v.pane.content.read(cx).list_state().logical_scroll_top();
            assert_eq!(now.item_ix, position.item_ix);
            assert_eq!(now.offset_in_item, position.offset_in_item);
            assert!(v
                .searcher
                .as_ref()
                .unwrap()
                .search("ScanTimePositiveControl", 10)
                .unwrap()
                .iter()
                .any(|hit| hit.path == "start.md"));
        });
        std::fs::remove_file(root.join("start.md")).unwrap();
        reader.update_in(visual, |v, window, cx| {
            v.refresh_inventory(Default::default(), window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            // #1986: the deleted-note notice keeps the last contents on screen.
            assert!(v.deleted_current().is_some(), "{:?}", v.link_notice);
            assert!(v.pane.note_source.contains("ScanTimePositiveControl"));
            assert_eq!(v.pane.current_rel, "start.md");
            assert_eq!(v.pane.navigation.history, history);
        });
    }

    /// #932: an unchanged note whose only pending embed is a block embed must
    /// still be rendered again once the inventory is complete.
    #[gpui::test]
    fn unchanged_note_resolves_pending_block_embeds_without_reopening(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir(&root).unwrap();
        let source = format!(
            "# Start\n\n![[target#^blk932]]\n\n{}",
            "Paragraph filler for asynchronous parsing.\n\n".repeat(180)
        );
        std::fs::write(root.join("start.md"), &source).unwrap();
        std::fs::write(root.join("target.md"), "# Target\n\nBlockBody932 ^blk932\n").unwrap();
        let (release, hold) = async_channel::bounded(1);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.document_ready());
            // Positive control: the first render really is waiting on the inventory.
            assert!(okilum_core::render::has_pending_embeds(&v.pane.note_source));
            assert!(!v.pane.note_source.contains("BlockBody932"));
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.pane.current_rel, "start.md");
            assert!(!okilum_core::render::has_pending_embeds(
                &v.pane.note_source
            ));
            assert!(v.pane.note_source.contains("BlockBody932"));
        });
    }

    /// #932 on 0.1.10993: one non-UTF-8 note in the vault kept every block
    /// embed on "Loading embedded block…", even after reopening (night QA on
    /// Windows and macOS). Since #1120 an unreadable note no longer holds the
    /// inventory open; this pins that for block embeds.
    #[gpui::test]
    fn block_embeds_resolve_on_first_open_despite_a_non_utf8_note(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir_all(root.join("Archive")).unwrap();
        std::fs::write(
            root.join("embeds.md"),
            "# Embeds\n\n![[block-src#^qa0909a]]\n\n![[block-src#^missing0909]]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("block-src.md"),
            "# Block source\n\nQuietBlock932 ^qa0909a\n",
        )
        .unwrap();
        // Windows-1252 bytes that are not UTF-8, as in the night QA fixture.
        std::fs::write(root.join("legacy.md"), b"# Legacy\n\nCaf\xe9 \xff\xfe\n").unwrap();
        std::fs::write(root.join("Archive/old.md"), b"# Old\n\n\x80\x81\n").unwrap();
        let (release, hold) = async_channel::bounded(1);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("embeds.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            // Positive control: the first render waits on the inventory.
            assert!(okilum_core::render::has_pending_embeds(&v.pane.note_source));
            assert!(!v.pane.note_source.contains("QuietBlock932"));
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.pane.current_rel, "embeds.md");
            assert!(
                !okilum_core::render::has_pending_embeds(&v.pane.note_source),
                "no embed may stay on Loading"
            );
            assert!(v.pane.note_source.contains("QuietBlock932"));
        });
    }

    /// #1126: in a fresh vault, the first note's local image is drawn once the
    /// inventory completes, without navigating away and back.
    #[gpui::test]
    fn first_note_of_a_fresh_vault_draws_its_local_image_without_reopening(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("source");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("Recovery.md"),
            "# Recovery\n\nA paragraph.\n\n![Blue](blue.png)\n\n[[Other]]\n",
        )
        .unwrap();
        std::fs::write(root.join("Other.md"), "# Other\n\n[[Recovery]]\n").unwrap();
        std::fs::write(root.join("blue.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        let (release, hold) = async_channel::bounded(1);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Recovery.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.document_ready());
            // Positive control: the first render really ran before the
            // inventory knew the image.
            assert!(okilum_core::render::has_unavailable_images(
                &v.pane.note_source
            ));
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.pane.current_rel, "Recovery.md", "no navigation");
            assert!(!okilum_core::render::has_unavailable_images(
                &v.pane.note_source
            ));
            // The image now points at the vault file.
            assert!(
                v.pane
                    .note_source
                    .split(['(', ')'])
                    .any(|url| url.starts_with("file://") && url.ends_with("/blue.png")),
                "{}",
                v.pane.note_source
            );
        });
    }

    fn source_manifest(root: &Path) -> std::collections::BTreeMap<PathBuf, String> {
        fn visit(base: &Path, path: &Path, out: &mut std::collections::BTreeMap<PathBuf, String>) {
            use sha2::{Digest, Sha256};
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.insert(path.strip_prefix(base).unwrap().into(), "directory".into());
                    visit(base, &path, out);
                } else {
                    out.insert(
                        path.strip_prefix(base).unwrap().into(),
                        format!("{:x}", Sha256::digest(std::fs::read(path).unwrap())),
                    );
                }
            }
        }
        let mut result = std::collections::BTreeMap::new();
        visit(root, root, &mut result);
        result
    }

    #[gpui::test]
    fn network_stall_keeps_document_coalesces_retry_and_recovers(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Before\nOriginal content").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("start.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.simulate_resize(size(px(1600.), px(960.)));
        visual.run_until_parked();
        // Remote FUSE keeps its local watcher and gains only the inline
        // Rescan control. This must not open a modal or lose the document.
        for limited in [true, false] {
            reader.update_in(visual, |v, window, cx| {
                let load = v.loading.as_mut().unwrap();
                assert!(!load.active);
                assert!(!load.network);
                load.limited_external_refresh = limited;
                assert!(
                    v.watcher.is_some()
                        || v.shared_session
                            .as_ref()
                            .is_some_and(reader_session::has_native_watcher),
                    "limited visibility must retain native watching"
                );
                assert!(!window.has_active_dialog(cx));
                cx.notify();
            });
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(
                visual.debug_bounds("rescan-network-vault").is_some(),
                limited
            );
            reader.update(visual, |v, _| {
                assert!(v.document_ready());
                assert!(!v.loading.as_ref().unwrap().network_waiting);
            });
        }
        // A slow local scan is the negative control: elapsed time alone must
        // never classify an ordinary folder as a disconnected network vault.
        for network in [false, true] {
            let (release, hold) = async_channel::bounded(1);
            let (content, generation) = reader.update_in(visual, |v, window, cx| {
                assert!(v.document_ready());
                assert!(!v.loading.as_ref().unwrap().active);
                v.loading.as_mut().unwrap().network = network;
                let mut opts = v.loading.as_ref().unwrap().opts.clone();
                opts.validation_hold = Some(hold);
                opts.force_source_read = true;
                v.start_preparation(opts, Some(Default::default()), window, cx);
                (
                    v.pane.content.entity_id(),
                    v.loading.as_ref().unwrap().generation,
                )
            });
            visual.run_until_parked();
            for _ in 0..6 {
                visual.executor().advance_clock(Duration::from_secs(1));
                visual.run_until_parked();
            }
            reader.update_in(visual, |v, window, cx| {
                let load = v.loading.as_ref().unwrap();
                assert!(load.active);
                assert_eq!(load.network_waiting, network);
                assert_eq!(
                    v.pane.content.entity_id(),
                    content,
                    "last readable document retained"
                );
                if network {
                    v.refresh_inventory(Default::default(), window, cx);
                    assert_eq!(
                        v.loading.as_ref().unwrap().generation,
                        generation,
                        "Retry must not accumulate blocked filesystem workers"
                    );
                }
            });
            std::fs::write(
                root.join("start.md"),
                format!("# After\nReconnect positive control {network}"),
            )
            .unwrap();
            release.try_send(()).unwrap();
            visual.run_until_parked();
            reader.read_with(visual, |v, _| {
                let load = v.loading.as_ref().unwrap();
                assert!(!load.active, "released worker completes");
                assert!(!load.network_waiting);
                assert_eq!(load.network, network, "network capability survives refresh");
                assert!(v
                    .pane
                    .note_source
                    .contains(&format!("Reconnect positive control {network}")));
            });
        }
        // A completed root failure is different from a blocked syscall: Retry
        // must start a new scan, while retaining the last usable publication.
        let offline = temp.path().join("offline");
        std::fs::rename(&root, &offline).unwrap();
        let (old_source, failed_generation) = reader.update_in(visual, |v, window, cx| {
            let old = v.pane.note_source.clone();
            v.refresh_inventory_unshared(Default::default(), true, window, cx);
            (old, v.loading.as_ref().unwrap().generation)
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.loading.as_ref().unwrap().active);
            assert!(v.loading.as_ref().unwrap().network_waiting);
            assert_eq!(v.pane.note_source, old_source);
            assert!(!v.vault.notes.is_empty(), "failed root retains inventory");
        });
        std::fs::rename(&offline, &root).unwrap();
        reader.update_in(visual, |v, window, cx| {
            v.refresh_inventory_unshared(Default::default(), true, window, cx);
            assert!(v.loading.as_ref().unwrap().generation > failed_generation);
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.loading.as_ref().unwrap().active);
            assert!(!v.loading.as_ref().unwrap().network_waiting);
            assert_eq!(v.loading.as_ref().unwrap().phase, "Ready");
        });
    }

    #[test]
    fn explicit_missing_never_falls_back_and_discovery_is_read_only() {
        let root =
            std::env::temp_dir().join(format!("okilum-progressive-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("other.md"), "# Other").unwrap();
        let mut opts = Opts {
            vault: Some(root.clone()),
            note: Some("absent.md".into()),
            ..Default::default()
        };
        assert!(prepare_first(&opts, &Cancellation::default()).is_err());
        opts.note = None;
        let Event::First {
            document, vault, ..
        } = prepare_first(&opts, &Cancellation::default()).unwrap()
        else {
            panic!("first")
        };
        assert_eq!(document.unwrap().0, "other.md");
        assert!(!vault.inventory_complete);
        assert_eq!(
            std::fs::read_to_string(root.join("other.md")).unwrap(),
            "# Other"
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let cancel = Cancellation::default();
        cancel.cancel();
        assert!(prepare_first(&opts, &cancel).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn warm_tree_note_and_search_precede_background_work_and_keep_position(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture = std::env::temp_dir().join(format!("okilum-warm-ui-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        std::fs::create_dir_all(root.join("folder")).unwrap();
        let source = (0..100)
            .map(|n| format!("## Section {n}\n\nSaved paragraph {n}.\n\n"))
            .collect::<String>();
        std::fs::write(root.join("last.md"), &source).unwrap();
        for n in 0..100 {
            std::fs::write(root.join(format!("stable-{n:02}.md")), "stable canary").unwrap();
        }
        std::fs::write(root.join("folder/old.md"), "oldcanary").unwrap();
        std::fs::write(root.join("unreadable.md"), [0xff]).unwrap();
        let state = fixture.join("state");
        let diagnostics = reader_diagnostics::Trace::new(Some(state.clone()), Some(root.clone()));
        let opts = Opts {
            diagnostics: Some(diagnostics),
            vault: Some(root.clone()),
            index_dir: Some(fixture.join("cache")),
            session_directory: Some(fixture.join("state")),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        drop(
            prepare_rest(
                &root,
                &Opts {
                    note: Some("last.md".into()),
                    ..opts.clone()
                },
                &Cancellation::default(),
                &send,
            )
            .unwrap(),
        );
        std::fs::remove_file(root.join("unreadable.md")).unwrap();
        reader_history::ReadingHistory::record_usable_document(
            opts.session_directory.as_ref().unwrap(),
            &root,
            "last.md",
        )
        .unwrap();
        std::fs::remove_file(root.join("folder/old.md")).unwrap();
        std::fs::write(root.join("folder/new.md"), "newcanary").unwrap();
        let (release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        preparation_hold: Some(hold),
                        ..opts
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        reader.update_in(visual, |v, _, _| v.panels.open(reader_layout::Panel::Notes));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert_eq!(v.pane.current_rel, "last.md");
            assert_eq!(v.vault.notes.len(), 103);
            assert_eq!(
                v.vault.unreadable.len(),
                1,
                "cached partial inventory remains explicit"
            );
            assert!(v.vault.entries.iter().any(|e| e.path == "folder/old.md"));
            assert!(v.loading.as_ref().unwrap().active);
            assert!(v.loading.as_ref().unwrap().warm);
            assert!(!v.loading.as_ref().unwrap().show_progress);
            assert!(!v.vault.inventory_complete, "reconciliation is held");
            assert_eq!(
                v.searcher
                    .as_ref()
                    .unwrap()
                    .search("oldcanary", 5)
                    .unwrap()
                    .len(),
                1
            );
            v.sync_tree();
            v.tree.toggle("folder");
            v.tree.cursor = Some("stable-30.md".into());
            v.tree_scroll.scroll_to_item_strict(20, ScrollStrategy::Top);
            v.pane.content.update(cx, |state, cx| state.select_all(cx));
            v.pane.content.read(cx).list_state().scroll_to(ListOffset {
                item_ix: 20,
                offset_in_item: px(6.),
            });
            v.open_quick_open(false, window, cx);
            v.quick_open
                .input
                .update(cx, |input, cx| input.set_value("old", window, cx));
            v.refresh_quick_open(cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.quick_open.rows[0].path, "folder/old.md")
        });
        visual.executor().advance_clock(Duration::from_millis(500));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let (content, selected, tree_offset) = reader.read_with(visual, |v, cx| {
            // Cached search is already open and no rebuild has started yet, so
            // silent warm verification must not show "Checking search data" (#3689).
            assert!(!v.loading.as_ref().unwrap().show_progress);
            let selected = v.pane.content.read(cx).selected_text();
            assert!(
                !selected.is_empty(),
                "selection established before reconciliation"
            );
            let tree_offset = v.tree_scroll.0.borrow().base_handle.offset().y;
            assert!(
                tree_offset < px(-100.),
                "nonzero tree-scroll positive control"
            );
            (v.pane.content.entity_id(), selected, tree_offset)
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        reader.read_with(visual, |v, cx| {
            assert!(v.vault.inventory_complete, "completion positive control");
            assert!(!v.loading.as_ref().unwrap().active);
            assert!(!v.vault.entries.iter().any(|e| e.path == "folder/old.md"));
            assert!(v.vault.entries.iter().any(|e| e.path == "folder/new.md"));
            assert!(
                v.tree.rows.iter().any(|row| row.path == "folder/new.md"),
                "expanded folder survived"
            );
            assert_eq!(v.tree.cursor.as_deref(), Some("stable-30.md"));
            assert_eq!(v.tree_scroll.0.borrow().base_handle.offset().y, tree_offset);
            assert_eq!(v.pane.content.entity_id(), content);
            assert_eq!(v.pane.content.read(cx).selected_text(), selected);
            assert_eq!(
                v.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .item_ix,
                20
            );
            assert_eq!(
                v.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .offset_in_item,
                px(6.)
            );
            assert_eq!(
                v.searcher
                    .as_ref()
                    .unwrap()
                    .search("newcanary", 5)
                    .unwrap()
                    .len(),
                1
            );
            assert!(v
                .searcher
                .as_ref()
                .unwrap()
                .search("oldcanary", 5)
                .unwrap()
                .is_empty());
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let log =
                std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
            let events = log
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .collect::<Vec<_>>();
            if events
                .iter()
                .any(|event| event["phase"] == "inventory_first_paint")
            {
                assert!(events.iter().any(
                    |event| event["phase"] == "warm_cache" && event["details"]["found"] == true
                ));
                assert!(events
                    .iter()
                    .any(|event| event["phase"] == "document_published"
                        && event["details"]["warm"] == true));
                assert!(events
                    .iter()
                    .any(|event| event["phase"] == "primary_selection"
                        && event["details"]["cached"] == true));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "real paint callback timing positive control"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn warm_progress_policy_suppresses_silent_checks_and_shows_real_search_work() {
        assert!(!warm_publish_needs_progress(false, false));
        assert!(!warm_publish_needs_progress(false, true));
        assert!(!warm_publish_needs_progress(true, true));
        assert!(warm_publish_needs_progress(true, false));

        for silent in [
            "Watching for changes",
            "Discovering notes · 7,989 notes",
            "Checking notes · 7,989 notes",
            "Checking changed folders · 40 notes",
            "Checking changed notes · 40 notes",
        ] {
            assert!(
                !warm_phase_needs_progress(silent),
                "{silent:?} should remain silent on a warm launch"
            );
        }
        for active in [
            "Checking search data",
            "Preparing search",
            "Preparing search in memory",
            "Updating changed notes",
            "Preparing backlinks",
            "Preparing backlinks · 12 notes",
            "Indexing · 42 notes",
            "Reading changed notes · 3,000 notes",
            "Reading notes · 7,989 notes",
            "Preparing aliases · 7,989 notes",
        ] {
            assert!(
                warm_phase_needs_progress(active),
                "{active:?} should schedule warm progress"
            );
        }
    }

    #[gpui::test]
    fn warm_launch_with_missing_search_cache_shows_progress_after_delay(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture =
            std::env::temp_dir().join(format!("okilum-warm-cold-search-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Warm note\n\nSearchable body.").unwrap();
        let cache = fixture.join("cache");
        let opts = Opts {
            vault: Some(root.clone()),
            index_dir: Some(cache.clone()),
            session_directory: Some(fixture.join("state")),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        drop(
            prepare_rest(
                &root,
                &Opts {
                    note: Some("note.md".into()),
                    ..opts.clone()
                },
                &Cancellation::default(),
                &send,
            )
            .unwrap(),
        );
        // Remove the persisted search generation so warm launch has no usable searcher.
        std::fs::remove_dir_all(cache.join("generations")).unwrap();

        let (release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        preparation_hold: Some(hold),
                        ..opts
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading.as_ref().unwrap();
            assert!(load.active && load.warm);
            assert!(
                v.searcher.is_none(),
                "missing cache leaves search unavailable"
            );
            assert!(!load.show_progress);
        });
        visual.executor().advance_clock(Duration::from_millis(499));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.loading.as_ref().unwrap().show_progress);
        });
        visual.executor().advance_clock(Duration::from_millis(1));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading.as_ref().unwrap();
            assert!(load.show_progress);
            assert_eq!(load.phase, "Checking search data");
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.loading.as_ref().unwrap().active);
            assert!(v.searcher.is_some());
        });
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[gpui::test]
    fn warm_launch_with_cached_search_shows_progress_only_on_real_search_rebuild(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture =
            std::env::temp_dir().join(format!("okilum-warm-rebuild-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Warm note\n\nSearchable body.").unwrap();
        let opts = Opts {
            vault: Some(root.clone()),
            index_dir: Some(fixture.join("cache")),
            session_directory: Some(fixture.join("state")),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        drop(
            prepare_rest(
                &root,
                &Opts {
                    note: Some("note.md".into()),
                    ..opts.clone()
                },
                &Cancellation::default(),
                &send,
            )
            .unwrap(),
        );

        let (release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        preparation_hold: Some(hold),
                        ..opts
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_secs(2));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading.as_ref().unwrap();
            assert!(load.active && load.warm);
            assert!(v.searcher.is_some());
            assert!(!load.show_progress);
        });
        reader.update_in(visual, |v, window, cx| {
            let generation = v.loading.as_ref().unwrap().generation;
            v.apply_preparation_event(
                generation,
                Event::Progress("Preparing search".into()),
                window,
                cx,
            );
        });
        visual.executor().advance_clock(Duration::from_millis(499));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.loading.as_ref().unwrap().show_progress);
        });
        visual.executor().advance_clock(Duration::from_millis(1));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading.as_ref().unwrap();
            assert!(load.show_progress);
            assert_eq!(load.phase, "Preparing search");
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(!v.loading.as_ref().unwrap().active);
        });
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
        std::fs::remove_dir_all(fixture).unwrap();
    }

    /// Same-host test-renderer publication probe. Optional Linux preload delays
    /// actual vault I/O before publication; the preferences hold only isolates
    /// that phase from the deterministic executor's serial background work.
    #[gpui::test]
    #[ignore = "manual before/after warm first-tree frame measurement"]
    fn warm_first_tree_frame_profile(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture =
            std::env::temp_dir().join(format!("okilum-warm-frame-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let paragraphs = std::env::var("OKILUM_WARM_PROFILE_PARAGRAPHS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(40);
        #[cfg(unix)]
        std::fs::write(
            root.join("asset:literal-name.bin"),
            "literal name cache positive control",
        )
        .unwrap();
        let filesystem_delay = std::env::var_os("OKILUM_SLOW_FS_MS").is_some();
        let set_fs_phase = |name: &'static std::ffi::CStr| {
            if !filesystem_delay {
                return;
            }
            #[cfg(target_os = "linux")]
            unsafe {
                #[link(name = "dl")]
                unsafe extern "C" {
                    fn dlsym(
                        handle: *mut std::ffi::c_void,
                        name: *const std::ffi::c_char,
                    ) -> *mut std::ffi::c_void;
                }
                let symbol = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
                assert!(!symbol.is_null(), "use the slow-vault-fs preload");
                let set: unsafe extern "C" fn(*const std::ffi::c_char) =
                    std::mem::transmute(symbol);
                set(name.as_ptr());
            }
            #[cfg(not(target_os = "linux"))]
            panic!("filesystem-delay probe is Linux-only: {name:?}");
        };
        let unreadable = std::env::var_os("OKILUM_WARM_PROFILE_UNREADABLE").is_some();
        let total_notes = if unreadable { 5002 } else { 5001 };
        if unreadable {
            std::fs::write(root.join("unreadable.md"), [0xff]).unwrap();
        }
        for section in 0..10 {
            let dir = root.join(format!("section-{section}"));
            std::fs::create_dir(&dir).unwrap();
            for note in 0..500 {
                std::fs::write(
                    dir.join(format!("note-{section}-{note}.md")),
                    format!(
                        "# Note {section} {note}\n\n[[last]]\n\n{}",
                        "Unicode текст paragraph.\n\n".repeat(paragraphs)
                    ),
                )
                .unwrap();
            }
        }
        let links = std::env::var("OKILUM_WARM_PROFILE_LINKS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        assert!(links <= 5000);
        let mut primary = String::from("# Last\n\nSaved searchcanary\n\n");
        for n in 0..links {
            primary.push_str(&format!("[Note {n}](note-{}-{}.md)\n\n", n / 500, n % 500));
        }
        std::fs::write(root.join("last.md"), &primary).unwrap();
        if filesystem_delay {
            set_fs_phase(c"positive_control");
            let delay: u64 = std::env::var("OKILUM_SLOW_FS_MS").unwrap().parse().unwrap();
            let start = std::time::Instant::now();
            std::fs::metadata(root.join("last.md")).unwrap();
            assert!(start.elapsed() >= Duration::from_millis(delay));
            let start = std::time::Instant::now();
            assert_eq!(
                std::fs::read_to_string(root.join("last.md")).unwrap(),
                primary
            );
            assert!(start.elapsed() >= Duration::from_millis(delay));
            set_fs_phase(c"setup");
        }
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("last.md".into()),
            index_dir: Some(fixture.join("cache")),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        drop(prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap());
        let delays = if filesystem_delay {
            vec![0]
        } else {
            vec![0, 650]
        };
        let samples = if filesystem_delay { 3 } else { 5 };
        for delay_ms in delays {
            for sample in 0..samples {
                let (release, hold) = async_channel::bounded(1);
                let mut reader = None;
                set_fs_phase(c"warm_primary");
                let start = std::time::Instant::now();
                let (_, visual) = cx.add_window_view(|window, cx| {
                    let view = cx.new(|cx| {
                        Reader::new(
                            Opts {
                                panel_preferences_hold: Some(hold),
                                ..opts.clone()
                            },
                            window,
                            cx,
                        )
                    });
                    reader = Some(view.clone());
                    Root::new(view, window, cx)
                });
                let reader = reader.unwrap();
                reader.update_in(visual, |v, _, _| v.panels.open(reader_layout::Panel::Notes));
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                let first_document_ms = start.elapsed().as_secs_f64() * 1000.;
                let early_tree =
                    reader.read_with(visual, |v, _| v.vault.notes.len() == total_notes);
                let mut first_tree_ms = early_tree.then(|| start.elapsed().as_secs_f64() * 1000.);
                set_fs_phase(c"setup");
                reader.update_in(visual, |v, _, cx| {
                    assert!(v.document_ready());
                    assert_eq!(v.pane.link_identities.len(), links);
                    assert_eq!(
                        v.pane.link_original_source.as_deref(),
                        Some(primary.as_str())
                    );
                    assert!(v.tree.rows.iter().any(|row| row.path == "last.md"));
                    v.pane.content.update(cx, |state, cx| {
                        state.set_search_query("searchcanary", cx);
                        assert!(
                            state.search_status().1 > 0,
                            "parsed document input positive control"
                        );
                    });
                });
                // Positive control: preferences/reconciliation are provably unfinished.
                reader.read_with(visual, |v, _| assert!(v.loading.as_ref().unwrap().active));
                if filesystem_delay {
                    // The deterministic executor would run the blocking rest
                    // worker serially. Measure first publication, then cancel;
                    // normal regressions cover reconciliation and retention.
                    assert!(early_tree, "complete cached tree precedes reconciliation");
                    reader.update_in(visual, |v, _, cx| v.cancel_loading(cx));
                }
                std::thread::sleep(Duration::from_millis(delay_ms));
                release.try_send(()).unwrap();
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                let tree_ms = first_tree_ms
                    .take()
                    .unwrap_or_else(|| start.elapsed().as_secs_f64() * 1000.);
                reader.read_with(visual, |v, _| {
                    assert_eq!(v.vault.notes.len(), total_notes);
                    assert_eq!(v.pane.current_rel, "last.md");
                    assert!(!v.loading.as_ref().unwrap().active);
                    assert_eq!(
                        v.searcher
                            .as_ref()
                            .unwrap()
                            .search("searchcanary", 5)
                            .unwrap()
                            .len(),
                        1
                    );
                });
                visual.update(|window, _| window.remove_window());
                visual.run_until_parked();
                diagnostic_error!(
                    "WARM_FRAME_PROFILE sample={sample} notes={total_notes} links={links} filesystem_delay={filesystem_delay} paragraphs={paragraphs} unreadable={unreadable} first_document_ms={first_document_ms:.2} first_tree_frame_ms={tree_ms:.2} tree_before_reconcile={early_tree}; GPUI test renderer, OS-warm fixture, controlled {delay_ms}ms preferences hold, native timing NOT_RUN"
                );
            }
        }
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn warm_snapshot_is_published_before_reconciliation_and_updates_search() {
        let temp = std::env::temp_dir().join(format!("okilum-warm-{}", uuid::Uuid::new_v4()));
        let root = temp.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Target.md"), "# Target").unwrap();
        std::fs::write(root.join("Note.md"), "[[Target]] oldcanary").unwrap();
        let opts = Opts {
            vault: Some(root.clone()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        };
        let (send, receive) = async_channel::unbounded();
        let cold = prepare_rest(
            &root,
            &Opts {
                note: Some("Note.md".into()),
                ..opts.clone()
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap();
        while let Ok(event) = receive.try_recv() {
            assert!(!matches!(event, Event::First { .. }));
        }
        drop(cold);
        std::fs::write(
            root.join("Note.md"),
            "[[Target]] newcanary plus changed length",
        )
        .unwrap();
        let (send, receive) = async_channel::unbounded();
        let Event::First {
            vault,
            searcher,
            document,
            ..
        } = prepare_first_with_last_document(&opts, &Cancellation::default(), |_| {
            Ok(Some("Note.md".into()))
        })
        .unwrap()
        else {
            panic!("first publication expected")
        };
        assert_eq!(vault.notes.len(), 2);
        assert_eq!(vault.backlinks("Target.md").len(), 1);
        assert!(!vault.inventory_complete, "saved state is provisional");
        assert_eq!(searcher.unwrap().search("oldcanary", 10).unwrap().len(), 1);
        assert!(document.unwrap().1.source.contains("oldcanary"));
        let ready = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
        while receive.try_recv().is_ok() {}
        let Event::Ready {
            vault, searcher, ..
        } = ready
        else {
            panic!("ready inventory expected")
        };
        assert!(vault.inventory_complete);
        let searcher = searcher.unwrap();
        assert!(searcher.search("oldcanary", 10).unwrap().is_empty());
        assert_eq!(searcher.search("newcanary", 10).unwrap().len(), 1);
        // Best effort: background indexing may still be writing here (main run 6557 failed
        // only in this cleanup, with every assertion above passing).
        let _ = std::fs::remove_dir_all(temp);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn issue2044_startup_repairs_before_primary_path_and_cached_inventory() {
        use okilum_sync_controller::conflicts::{self, ApplyOutcome, Choice};
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let state = fixture.path().join("state");
        let recovery = state.join("sync-conflicts");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&state).unwrap();
        conflicts::prepare_recovery(&recovery).unwrap();
        let copy = Path::new("note.sync-conflict-20261104-123456-ABC2345.md");
        std::fs::write(root.join("note.md"), b"this").unwrap();
        std::fs::write(root.join(copy), b"that").unwrap();
        let preview = conflicts::preview(&root, copy).unwrap();
        let ApplyOutcome::Applied(receipt) =
            conflicts::apply(&preview, Choice::KeepBoth, &recovery).unwrap()
        else {
            panic!("fixture must apply")
        };
        // Model the durable capture gap. Actual process termination at both
        // captures is independently exercised by the controller subprocess test.
        std::fs::remove_file(receipt.recovery_record.with_extension("complete")).unwrap();
        std::fs::remove_file(root.join("note.md")).unwrap();
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            session_directory: Some(state),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        assert!(!root.join("note.md").exists(), "gap control");
        assert_eq!(
            crate::reader_sync_conflicts::recover_before_open(&opts).len(),
            1
        );
        let Event::First {
            document, vault, ..
        } = prepare_first(&opts, &Cancellation::default()).unwrap()
        else {
            panic!("first document expected")
        };
        assert_eq!(document.unwrap().0, "note.md");
        assert!(vault.notes.iter().any(|note| note.path == "note.md"));
        assert_eq!(std::fs::read(root.join("note.md")).unwrap(), b"this");
        assert_eq!(std::fs::read(root.join(copy)).unwrap(), b"that");
    }

    #[cfg(unix)]
    #[test]
    fn outside_symlink_startup_preserves_link_identity_with_an_empty_pane() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let outside = fixture.path().join("outside.md");
        std::fs::write(&outside, "# External\n\nOutside target body.").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Linked.md")).unwrap();

        let Event::First {
            intent, document, ..
        } = prepare_first(
            &Opts {
                vault: Some(root.clone()),
                note: Some("Linked.md".into()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap()
        else {
            panic!("expected a first document");
        };
        assert_eq!(intent.root, root.canonicalize().unwrap());
        assert_eq!(intent.note.as_deref(), Some("Linked.md"));
        let (rel, prepared) = document.unwrap();
        assert_eq!(rel, "Linked.md");
        assert!(prepared.source.is_empty());
        assert!(prepared.canonical_source.is_none());
        assert_eq!(
            prepared.unavailable_reason,
            Some(okilum_core::note_symlink::UnavailableNoteLink::OutsideVault)
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    fn outside_symlink_restore_and_full_refresh_respect_opening_snapshot(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let outside = fixture.path().join("outside.md");
        std::fs::write(&outside, "# Original outside note").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Linked.md")).unwrap();
        let other = fixture.path().join("other.md");
        std::fs::write(&other, "# Original outside note").unwrap();
        std::os::unix::fs::symlink(&other, root.join("Other.md")).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.canonicalize().unwrap()),
                        note: Some("Linked.md".into()),
                        exact_restore: true,
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        let assert_refused = |r: &Reader, rel| {
            assert_eq!(r.pane.current_rel, rel);
            assert!(r.pane.note_source.is_empty());
            assert!(!r.pane.outside_link);
            assert_eq!(
                r.link_notice.as_deref(),
                Some(okilum_core::note_symlink::OUTSIDE_UNAVAILABLE),
            );
        };
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert!(r.document_ready());
            assert_refused(r, "Linked.md");
            r.open_selected_note("Linked.md", None, None, window, cx);
        });
        visual.run_until_parked();
        let refresh = |r: &mut Reader, window: &mut Window, cx: &mut Context<Reader>| {
            r.refresh_inventory_unshared(okilum_core::Changes::default(), true, window, cx);
        };
        let assert_original = |r: &Reader| {
            assert!(r.pane.outside_link);
            assert!(r.pane.note_source.contains("Original outside note"));
        };
        reader.update_in(visual, |r, window, cx| {
            assert_original(r);
            refresh(r, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_original(r);
            r.open_selected_note("Linked.md", None, None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_original(r);
            std::fs::rename(&outside, fixture.path().join("retired.md")).unwrap();
            std::fs::write(&outside, "# Replacement outside note").unwrap();
            refresh(r, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_refused(r, "Linked.md");
            r.open_selected_note("Other.md", None, None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_original(r);
            std::fs::remove_file(root.join("Other.md")).unwrap();
            refresh(r, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_refused(r, "Other.md");
            assert!(r.pane.deleted_note.is_none());
        });
    }

    #[test]
    fn corrupt_history_does_not_block_folder_open() {
        let temp =
            std::env::temp_dir().join(format!("okilum-open-history-{}", uuid::Uuid::new_v4()));
        let root = temp.join("vault");
        let state = temp.join("state");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(root.join("first.md"), "# First").unwrap();
        for bytes in [b"broken".as_slice(), b"{\"schema\":999}"] {
            std::fs::write(state.join("update-session.json"), bytes).unwrap();
            let Event::First {
                document,
                recovery_notice,
                ..
            } = prepare_first(
                &Opts {
                    vault: Some(root.clone()),
                    session_directory: Some(state.clone()),
                    ..Default::default()
                },
                &Cancellation::default(),
            )
            .unwrap()
            else {
                panic!("first document expected")
            };
            assert_eq!(document.unwrap().0, "first.md");
            assert!(recovery_notice.is_some());
            assert_eq!(std::fs::read(root.join("first.md")).unwrap(), b"# First");
        }
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn root_open_uses_start_note_only_in_saved_now_mode() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("vault");
        std::fs::create_dir_all(root.join(".okilum")).unwrap();
        let root = root.canonicalize().unwrap();
        let descriptor = okilum_core::vault_descriptor::path(&root);
        std::fs::write(&descriptor, r#"{"start":{"note":"Feed.md"}}"#).unwrap();
        std::fs::write(root.join("Feed.md"), "# Feed").unwrap();
        std::fs::write(root.join("Other.md"), "# Other").unwrap();
        let sidebar_path = reader_sidebar::State::path(&state, &root);
        let opts = Opts {
            vault: Some(root.clone()),
            session_directory: Some(state),
            ..Default::default()
        };
        let opens = |opts: &Opts, expected: &str, reads_history: bool| {
            let Event::First { document, .. } =
                prepare_first_with_last_document(opts, &Cancellation::default(), |_| {
                    assert!(reads_history, "history must not supply this target");
                    Ok(Some("Other.md".into()))
                })
                .unwrap()
            else {
                panic!("first document expected");
            };
            assert_eq!(document.unwrap().0, expected);
        };
        opens(&opts, "Other.md", true);
        let mut saved = reader_sidebar::State::default();
        saved.choose_now(true);
        saved.select_left_mode(reader_sidebar::LeftMode::Tree);
        saved.save(&sidebar_path).unwrap();
        opens(&opts, "Other.md", true);
        saved.select_left_mode(reader_sidebar::LeftMode::Now);
        saved.save(&sidebar_path).unwrap();
        opens(&opts, "Feed.md", false);

        let explicit = Opts {
            note: Some("Other.md".into()),
            ..opts.clone()
        };
        opens(&explicit, "Other.md", false);
        opens(
            &Opts {
                exact_restore: true,
                ..explicit.clone()
            },
            "Other.md",
            false,
        );
        opens(
            &Opts {
                single_file: true,
                ..explicit
            },
            "Other.md",
            false,
        );
        opens(
            &Opts {
                open_path: Some(root.join("Other.md")),
                ..opts.clone()
            },
            "Other.md",
            false,
        );

        std::fs::write(&descriptor, r#"{"start":{"note":"../Feed.md"}}"#).unwrap();
        opens(&opts, "Other.md", true);
        std::fs::remove_file(descriptor).unwrap();
        opens(&opts, "Other.md", true);
    }

    #[test]
    fn root_bound_last_document_hint_is_validated_and_missing_hint_falls_back() {
        let root = std::env::temp_dir().join(format!("okilum-last-hint-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("first.md"), "# First").unwrap();
        std::fs::write(root.join("last.md"), "# Last").unwrap();
        let opts = Opts {
            vault: Some(root.clone()),
            ..Default::default()
        };
        let Event::First { document, .. } =
            prepare_first_with_last_document(&opts, &Cancellation::default(), |queried| {
                assert_eq!(queried, root.canonicalize().unwrap());
                Ok(Some("last.md".into()))
            })
            .unwrap()
        else {
            panic!("first")
        };
        assert_eq!(document.unwrap().0, "last.md");
        std::fs::remove_file(root.join("last.md")).unwrap();
        let Event::First { document, .. } =
            prepare_first_with_last_document(&opts, &Cancellation::default(), |_| {
                Ok(Some("last.md".into()))
            })
            .unwrap()
        else {
            panic!("first")
        };
        assert_eq!(document.unwrap().0, "");
        let explicit = Opts {
            note: Some("absent.md".into()),
            ..opts
        };
        assert!(
            prepare_first_with_last_document(&explicit, &Cancellation::default(), |_| panic!(
                "explicit request must not consult last document"
            ))
            .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vault_note_that_is_an_archive_opens_as_a_file_not_a_document() {
        // `--vault <v> --note qa.zip` (#1080): the vault loads with an empty first
        // document and the archive keeps its place as the requested file.
        let root = std::env::temp_dir().join(format!("okilum-zip-note-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("first.md"), "# First").unwrap();
        std::fs::write(root.join("qa.zip"), b"PK\x05\x06").unwrap();
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("qa.zip".into()),
            ..Default::default()
        };
        let Event::First {
            intent, document, ..
        } = prepare_first_with_last_document(&opts, &Cancellation::default(), |_| Ok(None))
            .unwrap()
        else {
            panic!("first")
        };
        assert!(!intent.single_file);
        assert_eq!(intent.note.as_deref(), Some("qa.zip"));
        assert_eq!(document.unwrap().0, "");
        // The remembered archive uses the same preview path as the explicit open.
        let vault = Opts { note: None, ..opts };
        let Event::First {
            intent, document, ..
        } = prepare_first_with_last_document(&vault, &Cancellation::default(), |_| {
            Ok(Some("qa.zip".into()))
        })
        .unwrap()
        else {
            panic!("first")
        };
        assert_eq!(intent.note.as_deref(), Some("qa.zip"));
        assert_eq!(document.unwrap().0, "");

        std::fs::remove_file(root.join("qa.zip")).unwrap();
        let Event::First {
            intent, document, ..
        } = prepare_first_with_last_document(&vault, &Cancellation::default(), |_| {
            Ok(Some("qa.zip".into()))
        })
        .unwrap()
        else {
            panic!("first")
        };
        assert_eq!(intent.note, None);
        assert_eq!(document.unwrap().0, "");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn uncached_deep_document_switches_before_inventory_and_survives_completion(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = TestDirectory::new();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("deep/new")).unwrap();
        std::fs::write(root.join("first.md"), "# Initial").unwrap();
        for n in 0..5000 {
            std::fs::write(root.join(format!("note{n}.md")), "# Inventory\n\n[[first]]").unwrap();
        }
        let (release, hold) = async_channel::bounded(1);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("first.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        // Created AFTER first publication, never inventoried or cached.
        let deep = "deep/new/Unicode-заметка.md";
        let source = (0..300)
            .map(|n| format!("## Fresh {n}\n\nUncached readable paragraph {n}.\n\n"))
            .collect::<String>();
        std::fs::write(root.join(deep), &source).unwrap();
        let started = std::time::Instant::now();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.loading.as_ref().unwrap().active);
            assert!(!v.vault.inventory_complete);
            assert!(!v.vault.notes.iter().any(|note| note.path == deep));
            assert!(v.searcher.is_none());
            v.open_note(deep, None, window, cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let readable = started.elapsed();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(v.pane.current_rel, deep);
            assert!(v.pane.note_source.contains("Fresh 299"));
            assert_eq!(v.pane.content.read(cx).preparation_status(), Some(Ok(())));
            assert!(v.searcher.is_none());
            v.open_find(window, cx);
            v.pane
                .find_input
                .update(cx, |input, cx| input.set_value("Uncached", window, cx));
            v.run_find(window, cx);
            assert_eq!(v.pane.content.read(cx).search_status().1, 300);
        });
        // Find intentionally reveals its first match on the next layout.
        // Settle that user action before establishing the scroll baseline.
        visual.run_until_parked();
        for _ in 0..3 {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        reader.update_in(visual, |v, _, cx| {
            v.pane.content.read(cx).list_state().scroll_to(ListOffset {
                item_ix: 10,
                offset_in_item: px(7.),
            });
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        let content = reader.read_with(visual, |v, cx| {
            let position = v.pane.content.read(cx).list_state().logical_scroll_top();
            assert_eq!(
                position.item_ix, 10,
                "nonzero baseline established BEFORE inventory release"
            );
            assert_eq!(position.offset_in_item, px(7.));
            assert!(!v.vault.inventory_complete);
            v.pane.content.entity_id()
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, cx| {
            assert_eq!(v.pane.current_rel, deep);
            assert_eq!(
                v.pane.content.entity_id(),
                content,
                "inventory must not replace unchanged selected document"
            );
            assert!(v.vault.inventory_complete);
            assert!(v.searcher.is_some());
            assert_eq!(
                v.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .item_ix,
                10
            );
            assert_eq!(
                v.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .offset_in_item,
                px(7.)
            );
            assert_eq!(v.pane.find_input.read(cx).value().as_ref(), "Uncached");
        });
        assert_eq!(std::fs::read_to_string(root.join(deep)).unwrap(), source);
        diagnostic_error!(
            "338 uncached deep >4KiB selected after publication, 5002 synthetic notes: readable={readable:?}; inventory held; no native timing claim"
        );
    }

    #[gpui::test]
    fn first_document_and_input_work_before_inventory_release(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let root =
            std::env::temp_dir().join(format!("okilum-progressive-ui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let source = (0..200)
            .map(|i| format!("## Section {i}\n\nReadable paragraph {i}.\n\n"))
            .collect::<String>();
        std::fs::write(root.join("first.md"), &source).unwrap();
        for n in 0..5000 {
            std::fs::write(
                root.join(format!("note-{n}.md")),
                format!("# Synthetic {n}\n\n[[first]]"),
            )
            .unwrap();
        }
        let (release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let start = std::time::Instant::now();
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("first.md".into()),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let first_frame = start.elapsed();
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let first = start.elapsed();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert_eq!(v.pane.current_rel, "first.md");
            assert!(v.loading.as_ref().unwrap().active);
            assert!(v.searcher.is_none(), "positive unfinished-work control");
            assert!(!v.vault.inventory_complete);
            v.open_find(window, cx);
            v.pane
                .find_input
                .update(cx, |input, cx| input.set_value("Readable", window, cx));
            v.run_find(window, cx);
            v.pane
                .content
                .read(cx)
                .list_state()
                .scroll_to_reveal_item(100);
        });
        visual.run_until_parked();
        let input = start.elapsed();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(v.pane.find_input.read(cx).value().as_ref(), "Readable");
            assert!(
                v.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .item_ix
                    > 0
            );
            v.dismiss(window, cx);
            assert!(!v.loading.as_ref().unwrap().active);
            assert!(v.document_ready());
            assert_eq!(v.pane.current_rel, "first.md");
        });
        let cancelled = start.elapsed();
        // An independently delayed worker phase remains held for >3 seconds.
        // Input and cancellation above ran while it was provably unfinished.
        let delayed_release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(3100));
            release
        });
        delayed_release.join().unwrap().try_send(()).unwrap();
        visual.run_until_parked();
        let teardown = start.elapsed();
        reader.update_in(visual, |v, _, _| {
            assert!(v.searcher.is_none());
            assert_eq!(v.pane.current_rel, "first.md");
            assert_eq!(v.loading.as_ref().unwrap().phase, "Preparation cancelled");
        });
        diagnostic_error!(
            "progressive GPUI harness, 5001 synthetic notes: first_frame={first_frame:?}, first_document={first:?}, input_scroll={input:?}, cancel_ack={cancelled:?}, worker_teardown={teardown:?}; all input before >3s inventory release; whole_ready=cancelled; native timing NOT_RUN"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("first.md")).unwrap(),
            source
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 5001);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[gpui::test]
    fn cancelled_prepublication_and_superseded_open_preserve_current_document(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let root = std::env::temp_dir().join(format!("okilum-open-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a/first.md"), "# Old document").unwrap();
        std::fs::write(root.join("b/second.md"), "# New document").unwrap();
        let (old_release, old_hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.join("a")),
                        note: Some("first.md".into()),
                        preparation_hold: Some(old_hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        let (late_release, late_hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            let content = v.pane.content.entity_id();
            let history = v.pane.navigation.history.clone();
            v.start_loading(
                Opts {
                    vault: Some(root.join("missing")),
                    validation_hold: Some(late_hold),
                    ..Default::default()
                },
                window,
                cx,
            );
            v.cancel_loading(cx);
            assert_eq!(v.pane.content.entity_id(), content);
            assert_eq!(v.pane.navigation.history, history);
            assert_eq!(v.vault_root, root.join("a"));
            assert!(v.document_ready());
        });
        let (new_release, new_hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                Opts {
                    vault: Some(root.join("b")),
                    note: Some("second.md".into()),
                    preparation_hold: Some(new_hold),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        old_release.try_send(()).unwrap();
        late_release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, _, cx| {
            assert_eq!(v.pane.current_rel, "second.md");
            assert_eq!(v.vault_root, root.join("b"));
            assert_eq!(v.pane.navigation.history, ["second.md"]);
            assert!(v.link_notice.is_none());
            assert!(v.loading.as_ref().unwrap().active);
            v.cancel_loading(cx);
        });
        new_release.try_send(()).unwrap();
        visual.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn search_batch_uses_only_the_named_complete_generation_including_repairs() {
        use okilum_core::search::SearchDocument;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let base = fixture.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        for path in ["a.md", "b.md"] {
            std::fs::write(root.join(path), "source").unwrap();
        }
        let vault = Vault::scan(&root).unwrap();
        let documents = [
            SearchDocument {
                path: "a.md".into(),
                title: "A".into(),
                text: "initialcanary".into(),
            },
            SearchDocument {
                path: "b.md".into(),
                title: "B".into(),
                text: "retainedcanary".into(),
            },
        ];
        let baseline =
            Searcher::build_snapshot_in_memory(&vault, &documents, &mut |_, _| Ok(())).unwrap();
        let prior = base.join("generations").join("a".repeat(64));
        let completed = prior.with_extension("repairs").join("completed");
        std::fs::create_dir_all(&completed).unwrap();
        baseline.copy_committed_to(&completed).unwrap();
        std::fs::write(completed.join("complete"), b"1").unwrap();
        assert!(
            !prior.exists(),
            "Windows/checkpoint storage positive control"
        );
        let updated = [SearchDocument {
            path: "a.md".into(),
            title: "A".into(),
            text: "updatedcanary".into(),
        }];
        let cancel = Cancellation::default();
        let (first, generation, _first_pin) =
            prepare_search_batch(&vault, &updated, &[], &base, &prior, &cancel)
                .unwrap()
                .unwrap();
        assert!(first.search("initialcanary", 5).unwrap().is_empty());
        assert_eq!(first.search("updatedcanary", 5).unwrap().len(), 1);
        assert_eq!(first.search("retainedcanary", 5).unwrap().len(), 1);
        assert_eq!(baseline.search("initialcanary", 5).unwrap().len(), 1);
        let next = base.join("generations").join(generation);
        assert!(!next.exists());
        let (second, _, _) =
            prepare_search_batch(&vault, &[], &["b.md".into()], &base, &next, &cancel)
                .unwrap()
                .unwrap();
        assert_eq!(second.search("updatedcanary", 5).unwrap().len(), 1);
        assert!(second.search("retainedcanary", 5).unwrap().is_empty());
        assert_eq!(first.search("retainedcanary", 5).unwrap().len(), 1);
        // Other IDs' completed repairs cannot satisfy a missing baseline.
        let missing = base.join("generations").join("b".repeat(64));
        assert!(
            prepare_search_batch(&vault, &[], &[], &base, &missing, &cancel)
                .unwrap()
                .is_none()
        );
        // Index files copied before a crash are not published without the marker.
        let incomplete = missing.with_extension("repairs").join("incomplete");
        std::fs::create_dir_all(&incomplete).unwrap();
        first.copy_committed_to(&incomplete).unwrap();
        assert!(
            prepare_search_batch(&vault, &[], &[], &base, &missing, &cancel)
                .unwrap()
                .is_none()
        );
    }

    /// Each launch is a new process with only the persisted snapshot/search bank.
    #[test]
    fn second_unchanged_relaunch_reuses_sources_and_graph() {
        unchanged_relaunch_fixture(false, 0);
    }

    #[test]
    fn second_unchanged_relaunch_after_topology_delta_reuses_sources_and_graph() {
        unchanged_relaunch_fixture(true, 0);
    }

    #[test]
    fn persisted_relaunch_with_small_source_batch_refreshes_graph_and_search() {
        for changed in [1, 10] {
            unchanged_relaunch_fixture(false, changed);
        }
    }

    fn unchanged_relaunch_fixture(topology_delta: bool, changed_sources: usize) {
        let fixture = tempfile::Builder::new()
            .prefix("okilum-unchanged-relaunch-")
            .tempdir()
            .unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("last.md"), "# Last\n\nunchangedcanary").unwrap();
        for n in 0..5000 {
            std::fs::write(
                root.join(format!("notes/note-{n}.md")),
                format!(
                    "# Note {n}\n\n[[last]]\n[Last](../last.md)\n{}",
                    "Stable paragraph.\n\n".repeat(40)
                ),
            )
            .unwrap();
            std::fs::File::options()
                .write(true)
                .open(root.join(format!("notes/note-{n}.md")))
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new().set_modified(
                        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + n),
                    ),
                )
                .unwrap();
        }
        for launch in 0..=2 {
            if launch == 1 {
                for n in 0..changed_sources {
                    std::fs::write(root.join(format!("notes/note-{n}.md")),
                        format!("# Changed {n}\n\nnewbatchcanary\n[[notes/note-4999]]\n[New](note-4999.md)")).unwrap();
                }
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "reader_loading::tests::unchanged_relaunch_probe_child",
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("OKILUM_UNCHANGED_RELAUNCH_FIXTURE", fixture.path())
                .env("OKILUM_UNCHANGED_RELAUNCH_NUMBER", launch.to_string())
                .env(
                    "OKILUM_RELAUNCH_CHANGED_SOURCES",
                    changed_sources.to_string(),
                )
                .env(
                    "OKILUM_RELAUNCH_TOPOLOGY_DELTA",
                    if topology_delta { "1" } else { "0" },
                )
                .status()
                .unwrap();
            assert!(status.success(), "fresh-process launch {launch}");
        }
    }

    #[test]
    fn unchanged_relaunch_probe_child() {
        let Some(fixture) = std::env::var_os("OKILUM_UNCHANGED_RELAUNCH_FIXTURE") else {
            return;
        };
        let fixture = PathBuf::from(fixture);
        let root = fixture.join("vault").canonicalize().unwrap();
        let launch: usize = std::env::var("OKILUM_UNCHANGED_RELAUNCH_NUMBER")
            .unwrap()
            .parse()
            .unwrap();
        let changed_sources: usize = std::env::var("OKILUM_RELAUNCH_CHANGED_SOURCES")
            .unwrap_or_else(|_| "0".into())
            .parse()
            .unwrap();
        #[cfg(target_os = "linux")]
        let calls = if std::env::var_os("OKILUM_SLOW_FS_MS").is_some() {
            #[link(name = "dl")]
            unsafe extern "C" {
                fn dlsym(
                    handle: *mut std::ffi::c_void,
                    name: *const std::ffi::c_char,
                ) -> *mut std::ffi::c_void;
            }
            unsafe {
                let set = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
                let count = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_count".as_ptr());
                assert!(
                    !set.is_null() && !count.is_null(),
                    "filesystem injection must be installed"
                );
                let set: unsafe extern "C" fn(*const std::ffi::c_char) = std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(*const std::ffi::c_char),
                >(set);
                let count: unsafe extern "C" fn(i32) -> std::ffi::c_ulong = std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
                >(count);
                set(c"positive_control".as_ptr());
                std::fs::read(root.join("last.md")).unwrap();
                okilum_core::vault::warm::SourceRevision::read(&root.join("last.md")).unwrap();
                assert!(
                    count(0) > 0 && count(1) > 0 && count(2) > 0,
                    "open/read/stat positive control"
                );
                set(c"warm_reconcile".as_ptr());
                Some(count)
            }
        } else {
            None
        };
        let state = fixture.join(format!("trace-{launch}"));
        let session = fixture.join("session");
        let trace = reader_diagnostics::Trace::new(Some(state.clone()), Some(root.clone()));
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("last.md".into()),
            index_dir: Some(fixture.join("cache")),
            session_directory: Some(session),
            diagnostics: Some(trace.clone()),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let first = prepare_first(&opts, &Cancellation::default()).unwrap();
        let first_ms = started.elapsed().as_secs_f64() * 1000.;
        let Event::First {
            snapshot,
            vault: first_vault,
            searcher: first_searcher,
            ..
        } = first
        else {
            panic!("first publication")
        };
        if launch > 0 {
            assert_eq!(first_vault.notes.len(), 5001, "cached first inventory");
            assert!(
                first_searcher.is_some(),
                "persisted search generation must open before reconcile"
            );
        }
        let (send, _receive) = async_channel::unbounded();
        let ready = prepare_rest_with_snapshot(
            &root,
            &opts,
            &Cancellation::default(),
            &send,
            snapshot.map(|snapshot| *snapshot),
        )
        .unwrap();
        let Event::Ready { move_snapshot, .. } = &ready else {
            panic!("ready source bank")
        };
        assert_eq!(move_snapshot.source_paths().count(), 5001);
        assert!(
            move_snapshot
                .source_paths()
                .all(|path| move_snapshot.source_revision(path).is_some()),
            "every unchanged/read source must retain a verified stamp regardless of ctime age"
        );
        let ready_ms = started.elapsed().as_secs_f64() * 1000.;
        if launch == 0 && std::env::var("OKILUM_RELAUNCH_TOPOLOGY_DELTA").as_deref() == Ok("1") {
            let Event::Ready {
                move_snapshot,
                vault,
                searcher: Some(searcher),
                ..
            } = ready
            else {
                panic!("ready baseline")
            };
            let mut state =
                okilum_core::vault::warm::incremental::State::new((*vault).clone(), *move_snapshot);
            let session = searcher.fork_session().unwrap();
            let transient = root.join("transient.md");
            for present in [true, false] {
                if present {
                    std::fs::write(&transient, "# Transient\n\n[[last]]").unwrap();
                } else {
                    std::fs::remove_file(&transient).unwrap();
                }
                let mut changes = okilum_core::Changes::default();
                if present {
                    changes.changed.insert("transient.md".into());
                } else {
                    changes.removed.insert("transient.md".into());
                }
                let batch = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
                let documents: Vec<_> = batch
                    .affected
                    .iter()
                    .filter_map(|path| {
                        Some(okilum_core::search::SearchDocument {
                            path: path.clone(),
                            title: path.clone(),
                            text: state.snapshot.source(path)?,
                        })
                    })
                    .collect();
                session
                    .update_snapshot_batch(
                        &state.vault,
                        &documents,
                        &batch.removed.into_iter().collect::<Vec<_>>(),
                    )
                    .unwrap();
            }
            let generation = "abcdef0123456789".repeat(4);
            let cache = fixture.join("cache");
            let destination = cache.join("generations").join(&generation);
            std::fs::create_dir_all(&destination).unwrap();
            session.copy_committed_to(&destination).unwrap();
            std::fs::write(destination.join("complete"), b"1").unwrap();
            state.set_search_generation(Some(generation));
            state.persist_delta(&cache).unwrap();
        } else {
            let Event::Ready {
                vault,
                searcher: Some(searcher),
                ..
            } = ready
            else {
                panic!("ready search");
            };
            if changed_sources > 0 && launch > 0 {
                assert_eq!(
                    searcher.search("newbatchcanary", 20).unwrap().len(),
                    changed_sources
                );
                assert_eq!(
                    vault.backlinks("notes/note-4999.md").len(),
                    2 * changed_sources
                );
                assert_eq!(
                    vault.backlinks("last.md").len(),
                    2 * (5000 - changed_sources)
                );
                // First's prior generation stays immutable while reconcile commits.
                assert_eq!(
                    first_searcher
                        .unwrap()
                        .search("newbatchcanary", 20)
                        .unwrap()
                        .len(),
                    if launch == 1 { 0 } else { changed_sources }
                );
            }
        }
        trace.event("unchanged_relaunch_probe_done", serde_json::json!({}));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let events = loop {
            let events: Vec<serde_json::Value> =
                std::fs::read_to_string(state.join("reader-diagnostic.log"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
            if events
                .iter()
                .any(|e| e["phase"] == "unchanged_relaunch_probe_done")
            {
                break events;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "diagnostic delivery positive control"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let stats: Vec<_> = events
            .iter()
            .filter(|e| e["phase"] == "reconcile_stats")
            .map(|e| e["details"].clone())
            .collect();
        let replay = events
            .iter()
            .find(|e| e["phase"] == "replay_invalidations")
            .unwrap()["details"]
            .clone();
        assert!(!stats.is_empty());
        for s in &stats {
            assert_eq!(
                s["reuse"]["invalidated_revision"], 0,
                "elapsed time must not invalidate saved revisions: {s}"
            );
        }
        if launch == 0 {
            assert_eq!(stats[0]["read"], 5001, "cold read counter positive control");
            assert_eq!(stats[0]["reused"], 0);
        }
        if launch == 1 && changed_sources > 0 {
            let batch = events
                .iter()
                .find(|event| event["phase"] == "search_incremental_prepare")
                .expect("incremental search must run against persisted generation");
            assert_eq!(batch["details"]["updated"], changed_sources);
            let graph = events
                .iter()
                .find(|event| {
                    event["phase"] == "reconcile_phase"
                        && event["details"]["name"] == "Preparing backlinks"
                })
                .expect("graph refresh positive control");
            if std::env::var_os("OKILUM_SLOW_FS_MS").is_some() {
                assert!(
                    graph["details"]["duration_ms"].as_f64().unwrap() < 300.,
                    "bounded graph refresh budget"
                );
            }
            diagnostic_error!(
                "CHANGED_RELAUNCH graph_ms={} search_ms={}",
                graph["details"]["duration_ms"],
                events
                    .iter()
                    .find(|e| e["phase"] == "background_search_prepare")
                    .unwrap()["details"]["duration_ms"]
            );
            for s in &stats {
                assert_eq!(s["read"], changed_sources);
                assert_eq!(s["reused"], 5001 - changed_sources);
                assert_eq!(s["graph_reused"], true);
                assert_eq!(s["graph_updated_sources"], changed_sources);
            }
        } else if launch > 0 {
            let search_lookups: Vec<_> = events
                .iter()
                .filter(|event| event["phase"] == "search_generation_cache")
                .collect();
            assert!(
                !search_lookups.is_empty(),
                "search cache lookup positive control"
            );
            assert!(
                search_lookups
                    .iter()
                    .all(|event| event["details"]["hit"] == true),
                "unchanged relaunch must not rebuild search"
            );
            for s in &stats {
                assert_eq!(
                    s["read"], 0,
                    "unchanged fresh relaunch must not read sources: {s}"
                );
                assert_eq!(s["reused"], 5001);
                assert_eq!(s["graph_reused"], true);
                assert_eq!(s["replay_force_all"], false);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(count) = calls {
            diagnostic_error!(
                "ACTUAL_FS_CALLS launch={launch} {:?}",
                (0..4).map(|i| unsafe { count(i) }).collect::<Vec<_>>()
            );
        }
        diagnostic_error!(
            "UNCHANGED_RELAUNCH launch={launch} first_ms={first_ms:.2} ready_ms={ready_ms:.2} stats={} replay={replay}",
            serde_json::to_string(&stats).unwrap()
        );
    }

    /// Generated vault for the warm startup tail (#652): 5000 notes in 50
    /// folders (~7 KiB each), every third with a frontmatter title, plus `last.md`.
    fn warm_tail_fixture(root: &Path, notes: usize) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("last.md"), "# Last\n\nwarmtailcanary").unwrap();
        for n in 0..notes {
            let folder = root.join(format!("area-{}", n % 50));
            std::fs::create_dir_all(&folder).unwrap();
            let frontmatter = if n % 3 == 0 {
                format!("---\ntitle: Titled {n}\ntags: [generated]\n---\n")
            } else {
                String::new()
            };
            std::fs::write(
                folder.join(format!("note-{n}.md")),
                format!(
                    "{frontmatter}# Note {n}\n\n[[last]] [[note-{}]] [Last](../last.md)\n\n{}",
                    (n + 1) % notes,
                    "A stable generated paragraph with ordinary words for search.\n\n".repeat(110)
                ),
            )
            .unwrap();
        }
    }

    /// Positive-controlled trace reader: waits for `sentinel`, which is
    /// enqueued after every phase of interest has been dropped.
    fn trace_events(state: &Path, trace: &reader_diagnostics::Trace) -> Vec<serde_json::Value> {
        trace.event("warm_tail_probe_done", serde_json::json!({}));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let events: Vec<serde_json::Value> =
                std::fs::read_to_string(state.join("reader-diagnostic.log"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect();
            if events
                .iter()
                .any(|event| event["phase"] == "warm_tail_probe_done")
            {
                return events;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "diagnostic delivery positive control"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn phase_ms(events: &[serde_json::Value], phase: &str) -> Option<f64> {
        events
            .iter()
            .find(|event| event["phase"] == phase)
            .and_then(|event| event["details"]["duration_ms"].as_f64())
    }

    struct WarmLaunch {
        events: Vec<serde_json::Value>,
        rest_ms: f64,
        sources: std::collections::HashMap<String, String>,
        titles: Vec<(String, String)>,
        id: String,
        generation: Option<String>,
    }

    /// One complete launch as the desktop worker runs it: First, then Ready.
    fn warm_tail_launch(root: &Path, cache: &Path, state: PathBuf) -> WarmLaunch {
        let trace = reader_diagnostics::Trace::new(Some(state.clone()), Some(root.to_path_buf()));
        let opts = Opts {
            vault: Some(root.to_path_buf()),
            note: Some("last.md".into()),
            index_dir: Some(cache.to_path_buf()),
            diagnostics: Some(trace.clone()),
            ..Default::default()
        };
        let Event::First { snapshot, .. } = prepare_first(&opts, &Cancellation::default()).unwrap()
        else {
            panic!("first publication")
        };
        let (send, _receive) = async_channel::unbounded();
        let started = std::time::Instant::now();
        let ready = prepare_rest_with_snapshot(
            root,
            &opts,
            &Cancellation::default(),
            &send,
            snapshot.map(|snapshot| *snapshot),
        )
        .unwrap();
        let rest_ms = started.elapsed().as_secs_f64() * 1000.;
        let Event::Ready {
            move_snapshot,
            vault,
            titles,
            searcher: Some(searcher),
            ..
        } = ready
        else {
            panic!("ready with search")
        };
        assert_eq!(searcher.search("warmtailcanary", 5).unwrap().len(), 1);
        let sources = move_snapshot.note_sources(&vault.notes);
        let mut titles: Vec<_> = titles.into_iter().collect();
        titles.sort();
        WarmLaunch {
            events: trace_events(&state, &trace),
            rest_ms,
            sources,
            titles,
            id: move_snapshot.id.clone(),
            generation: move_snapshot.search_generation.clone(),
        }
    }

    fn file_identity(path: &Path) -> (u64, std::time::SystemTime, Vec<u8>) {
        let metadata = std::fs::metadata(path).unwrap();
        (
            metadata.len(),
            metadata.modified().unwrap(),
            std::fs::read(path).unwrap(),
        )
    }

    /// #652: an unchanged warm relaunch publishes identical Ready data without
    /// rewriting the source bank; a changed note still rewrites it.
    #[test]
    fn unchanged_warm_relaunch_keeps_persisted_snapshot_and_ready_data() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let cache = fixture.path().join("cache");
        warm_tail_fixture(&root, 60);
        let root = root.canonicalize().unwrap();
        let cold = warm_tail_launch(&root, &cache, fixture.path().join("trace-cold"));
        let bank = cache.join(okilum_core::vault::warm::SNAPSHOT_FILE);
        let startup = cache.join("reader-startup.json");
        let (bank_before, startup_before) = (file_identity(&bank), file_identity(&startup));
        // Coarse filesystem timestamps must not hide a rewrite.
        std::thread::sleep(Duration::from_millis(20));

        let warm = warm_tail_launch(&root, &cache, fixture.path().join("trace-warm"));
        let stats = &warm
            .events
            .iter()
            .find(|event| event["phase"] == "reconcile_stats")
            .unwrap()["details"];
        assert_eq!(
            (stats["read"].clone(), stats["reused"].clone()),
            (0.into(), 61.into())
        );
        assert_eq!(stats["graph_reused"], true);
        assert!(
            phase_ms(&warm.events, "snapshot_persist").is_some(),
            "persist phase still runs and decides"
        );
        assert_eq!(
            file_identity(&bank),
            bank_before,
            "unchanged bank is not rewritten"
        );
        assert_eq!(
            file_identity(&startup),
            startup_before,
            "unchanged manifest is not rewritten"
        );
        assert_eq!(
            warm.id, cold.id,
            "identical content keeps its snapshot identity"
        );
        assert_eq!(warm.generation, cold.generation);
        assert_eq!(warm.sources, cold.sources);
        assert_eq!(warm.titles, cold.titles);
        assert!(warm
            .titles
            .contains(&("area-0/note-0.md".into(), "Note 0".into())));

        // Positive control: the same probe observes a rewrite after an edit.
        std::fs::write(
            root.join("area-1/note-1.md"),
            "# Edited\n\n[[last]] warmtailedit",
        )
        .unwrap();
        let edited = warm_tail_launch(&root, &cache, fixture.path().join("trace-edit"));
        assert_ne!(
            file_identity(&bank),
            bank_before,
            "edited vault rewrites the bank"
        );
        assert_ne!(edited.id, cold.id);
        let saved = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(saved.id, edited.id);
        assert!(saved
            .source("area-1/note-1.md")
            .unwrap()
            .contains("warmtailedit"));

        // A different primary note changes only the small startup manifest.
        let startup_edited = file_identity(&startup);
        let bank_edited = file_identity(&bank);
        std::thread::sleep(Duration::from_millis(20));
        let trace = reader_diagnostics::Trace::new(None, Some(root.clone()));
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("area-2/note-2.md".into()),
            index_dir: Some(cache.clone()),
            diagnostics: Some(trace),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        prepare_rest_with_snapshot(&root, &opts, &Cancellation::default(), &send, None).unwrap();
        assert_eq!(file_identity(&bank), bank_edited);
        assert_ne!(
            file_identity(&startup),
            startup_edited,
            "new primary is persisted"
        );
        let manifest = okilum_core::vault::warm::StartupSnapshot::load(&cache, &root).unwrap();
        assert!(manifest.source("area-2/note-2.md").is_some());
    }

    /// #652 benchmark. Run in the release profile on one host:
    /// `cargo test --release --locked -p okilum-shell warm_startup_tail_profile -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "release-profile benchmark; run explicitly"]
    fn warm_startup_tail_profile() {
        // Release budget for the unchanged-vault tail after document publication
        // (search prepare + snapshot persist + titles). Calibrated on the Linux
        // host in docs/reader-startup-diagnostics.md: ~460-520 ms before #652,
        // ~100-200 ms after. Override only for a slower host, never to pass.
        let budget_ms: f64 = std::env::var("OKILUM_WARM_TAIL_BUDGET_MS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(400.);
        let samples: usize = std::env::var("OKILUM_WARM_TAIL_SAMPLES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3);
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let cache = fixture.path().join("cache");
        warm_tail_fixture(&root, 5000);
        let root = root.canonicalize().unwrap();
        let cold = warm_tail_launch(&root, &cache, fixture.path().join("trace-cold"));
        let bytes = std::fs::metadata(cache.join(okilum_core::vault::warm::SNAPSHOT_FILE))
            .unwrap()
            .len();
        diagnostic_error!(
            "WARM_TAIL cold rest_ms={:.2} bank_bytes={bytes} notes={}",
            cold.rest_ms,
            cold.sources.len()
        );
        let phases = [
            "background_reconcile",
            "background_search_prepare",
            "search_generation_lookup",
            "snapshot_persist",
            "cached_backlink_titles",
        ];
        for sample in 0..samples {
            let warm = warm_tail_launch(
                &root,
                &cache,
                fixture.path().join(format!("trace-{sample}")),
            );
            let stats = &warm
                .events
                .iter()
                .find(|event| event["phase"] == "reconcile_stats")
                .unwrap()["details"];
            // Positive controls: this is the unchanged warm path, not a rebuild.
            assert_eq!(stats["read"], 0, "{stats}");
            assert_eq!(stats["reused"], 5001);
            assert_eq!(stats["graph_reused"], true);
            assert_eq!(warm.sources, cold.sources);
            assert_eq!(warm.titles, cold.titles);
            let mut tail = 0.;
            let mut line = format!("WARM_TAIL sample={sample} rest_ms={:.2}", warm.rest_ms);
            for phase in phases {
                let ms = phase_ms(&warm.events, phase);
                if matches!(
                    phase,
                    "background_search_prepare" | "snapshot_persist" | "cached_backlink_titles"
                ) {
                    tail += ms.expect("tail phase recorded");
                }
                line.push_str(&format!(" {phase}={:.2}", ms.unwrap_or(f64::NAN)));
            }
            diagnostic_error!("{line} tail_ms={tail:.2}");
            if !cfg!(debug_assertions) {
                assert!(
                    tail < budget_ms,
                    "warm tail {tail:.2} ms exceeds {budget_ms} ms"
                );
            }
        }
    }

    #[test]
    fn cold_warm_cache_is_external_complete_and_immutable() {
        let fixture =
            std::env::temp_dir().join(format!("okilum-cache-generation-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("source");
        let cache = fixture.join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "# Alpha\n\noldword").unwrap();
        for folder in 0..10 {
            let directory = root.join(format!("section-{folder}"));
            std::fs::create_dir_all(&directory).unwrap();
            for note in 0..500 {
                std::fs::write(
                    directory.join(format!("synthetic-{note}.md")),
                    format!("# Synthetic {folder} {note}\n\n[[a]] generated corpus"),
                )
                .unwrap();
            }
        }
        let before = source_manifest(&root);
        let opts = Opts {
            vault: Some(root.clone()),
            index_dir: Some(cache.clone()),
            ..Default::default()
        };
        let (send, _receive) = async_channel::unbounded();
        let started = std::time::Instant::now();
        let first = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
        let cold_ready = started.elapsed();
        let Event::Ready {
            searcher: Some(first),
            ..
        } = first
        else {
            panic!("ready")
        };
        assert_eq!(first.search("oldword", 10).unwrap().len(), 1);
        let entries = std::fs::read_dir(cache.join("generations"))
            .unwrap()
            .count();
        let started = std::time::Instant::now();
        let warm = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
        let warm_ready = started.elapsed();
        assert_eq!(
            source_manifest(&root),
            before,
            "all source names/bytes unchanged by cold and warm preparation"
        );
        diagnostic_error!(
            "5001 nested synthetic notes: cold_whole_ready={cold_ready:?}, warm_whole_ready={warm_ready:?}; same host/session, external cache"
        );
        assert!(matches!(warm, Event::Ready { .. }));
        assert_eq!(
            std::fs::read_dir(cache.join("generations"))
                .unwrap()
                .count(),
            entries
        );
        std::fs::write(root.join("a.md"), "# Alpha\n\nnewword").unwrap();
        let next = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
        let Event::Ready {
            searcher: Some(next),
            ..
        } = next
        else {
            panic!("ready")
        };
        assert_eq!(next.search("newword", 10).unwrap().len(), 1);
        assert_eq!(
            first.search("oldword", 10).unwrap().len(),
            1,
            "active previous generation remains readable"
        );
        assert!(validate_external_cache(&root.join("derived"), &root).is_err());
        assert!(validate_external_cache(&fixture.join("absent/../source"), &root).is_err());
        assert!(!fixture.join("absent").exists(), "validation is read-only");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 11);
        assert_eq!(
            std::fs::read_to_string(root.join("a.md")).unwrap(),
            "# Alpha\n\nnewword"
        );
        drop((first, next, warm));
        std::fs::remove_dir_all(fixture).unwrap();
    }
    #[gpui::test]
    fn inventory_completion_does_not_reopen_initial_document(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture =
            std::env::temp_dir().join(format!("okilum-ready-navigation-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("source");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("first.md"), "# First").unwrap();
        std::fs::write(
            root.join("second.md"),
            "# Second\n\nReadable second document",
        )
        .unwrap();
        let before = source_manifest(&root);
        let (release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("first.md".into()),
                        index_dir: Some(fixture.join("cache")),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert!(v.searcher.is_none());
            v.open_note("second.md", None, window, cx);
        });
        visual.run_until_parked();
        let (content, history) = reader.update_in(visual, |v, _, _| {
            assert_eq!(v.pane.current_rel, "second.md");
            (
                v.pane.content.entity_id(),
                v.pane.navigation.history.clone(),
            )
        });
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, _, _| {
            assert_eq!(v.pane.current_rel, "second.md");
            assert_eq!(v.pane.content.entity_id(), content);
            assert_eq!(v.pane.navigation.history, history);
            assert!(v.vault.inventory_complete);
            assert!(
                v.searcher.is_some(),
                "uncancelled completion positive control"
            );
            assert_eq!(v.loading.as_ref().unwrap().phase, "Ready");
        });
        assert_eq!(source_manifest(&root), before);
        std::fs::create_dir_all(fixture.join("empty")).unwrap();
        let denied = DeniedNote::new(fixture.join("empty/bad.md"));
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                denied.inject(Opts {
                    vault: Some(fixture.join("empty")),
                    index_dir: Some(fixture.join("empty-cache")),
                    ..Default::default()
                }),
                window,
                cx,
            )
        });
        visual.run_until_parked();
        denied.assert_fired();
        reader.update_in(visual, |v, _, _| {
            assert!(v.document_ready(), "previous document remains usable");
            assert_eq!(v.pane.current_rel, "second.md");
            assert_eq!(v.pane.content.entity_id(), content);
            assert_eq!(v.pane.navigation.history, history);
            assert!(!v.loading.as_ref().unwrap().published);
            assert!(!v.loading.as_ref().unwrap().active);
            assert!(v.loading.as_ref().unwrap().phase.contains("no readable"));
        });
        std::fs::remove_dir_all(fixture).unwrap();
    }
    #[gpui::test]
    fn shared_session_history_records_only_published_documents_and_is_root_specific(
        cx: &mut TestAppContext,
    ) {
        use crate::reader_history::ReadingHistory;
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture =
            std::env::temp_dir().join(format!("okilum-shared-history-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("a");
        let other = fixture.join("b");
        let state = fixture.join("state");
        let cache = fixture.join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(root.join("first.md"), "# First").unwrap();
        std::fs::write(root.join("last.md"), "# Last").unwrap();
        std::fs::write(other.join("other.md"), "# Other root").unwrap();
        ReadingHistory::record_usable_document(&state, &root, "last.md").unwrap();
        let (release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        index_dir: Some(cache.clone()),
                        session_directory: Some(state.clone()),
                        preparation_hold: Some(hold),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |v, window, cx| {
            assert_eq!(
                v.pane.current_rel, "last.md",
                "shared saved hint selected before inventory"
            );
            v.open_note("first.md", None, window, cx);
        });
        visual.run_until_parked();
        assert_eq!(
            ReadingHistory::last_document(&state, &root)
                .unwrap()
                .as_deref(),
            Some("first.md")
        );
        // Reconcile publication can trail navigation; the first frame of the
        // next launch must use the newly selected source without hydrating it.
        let (send, _receive) = async_channel::unbounded();
        drop(
            prepare_rest(
                &root,
                &Opts {
                    note: Some("last.md".into()),
                    index_dir: Some(cache.clone()),
                    session_directory: Some(state.clone()),
                    ..Default::default()
                },
                &Cancellation::default(),
                &send,
            )
            .unwrap(),
        );
        std::fs::write(root.join("first.md"), [0xff]).unwrap();
        let Event::First { document, .. } = prepare_first(
            &Opts {
                vault: Some(root.clone()),
                index_dir: Some(cache.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap() else {
            panic!("cached First expected")
        };
        let (rel, document) = document.unwrap();
        assert_eq!(rel, "first.md");
        assert!(document.source.contains("First"));
        let (release_validation, validation_hold) = async_channel::bounded(1);
        reader.update_in(visual, |v, window, cx| {
            v.start_loading(
                Opts {
                    vault: Some(other.clone()),
                    validation_hold: Some(validation_hold),
                    ..Default::default()
                },
                window,
                cx,
            );
            v.cancel_loading(cx);
        });
        release.try_send(()).unwrap();
        release_validation.try_send(()).unwrap();
        visual.run_until_parked();
        assert_eq!(ReadingHistory::last_document(&state, &other).unwrap(), None);
        let Event::First { document, .. } = prepare_first(
            &Opts {
                vault: Some(other.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap() else {
            panic!("first")
        };
        assert_eq!(document.unwrap().0, "other.md");
        reader.update_in(visual, |v, _, _| assert_eq!(v.vault_root, root));
        std::fs::remove_dir_all(fixture).unwrap();
    }
}

/// A directory is enumerated only after publication or an explicit expansion.
/// No recursive scanner, source reads, index, or cache participates.
fn quick_folder(
    root: &Path,
    folder: &str,
    previous: &[okilum_core::vault::VaultEntry],
    cancel: &Cancellation,
) -> Result<Vault> {
    let (mut entries, warnings) = list_folder(root, folder, cancel)?;
    entries.extend(
        previous
            .iter()
            .filter(|entry| Path::new(&entry.path).parent() != Some(Path::new(folder)))
            .cloned(),
    );
    let mut vault = quick_vault(root, entries);
    vault.inventory_complete = warnings.is_empty();
    vault.unreadable = warnings;
    Ok(vault)
}

fn list_folder(
    root: &Path,
    folder: &str,
    cancel: &Cancellation,
) -> Result<(
    Vec<okilum_core::vault::VaultEntry>,
    Vec<okilum_core::vault::UnreadableEntry>,
)> {
    use okilum_core::vault::{EntryKind, VaultEntry};
    anyhow::ensure!(
        Path::new(folder)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_))),
        "Invalid quick viewer folder path"
    );
    let requested = root.join(folder);
    let directory = requested.canonicalize()?;
    if directory != requested || !directory.starts_with(root) {
        bail!("Folder is outside the quick viewer root or redirects through a symlink");
    }
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        cancel.check()?;
        let entry = entry?;
        let kind = entry.file_type()?;
        // Match the Reader inventory policy: do not follow symlink entries.
        if kind.is_symlink() {
            continue;
        }
        let entry_path = entry.path();
        let Some(path) = entry_path.strip_prefix(root)?.to_str() else {
            warnings.push(okilum_core::vault::UnreadableEntry {
                path: entry_path,
                operation: "list siblings",
                error: "Filename is not valid UTF-8".into(),
            });
            continue;
        };
        let path = okilum_core::vault::note_path(Path::new(path));
        if okilum_core::vault::service_path(Path::new(&path)) {
            continue;
        }
        let kind = if kind.is_dir() {
            EntryKind::Directory
        } else if kind.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("md"))
        {
            EntryKind::Markdown
        } else if kind.is_file() {
            EntryKind::Attachment
        } else {
            continue;
        };
        entries.push(VaultEntry { path, kind });
    }
    Ok((entries, warnings))
}

fn quick_vault(root: &Path, mut entries: Vec<okilum_core::vault::VaultEntry>) -> Vault {
    use okilum_core::vault::EntryKind;
    entries.retain(|entry| !okilum_core::vault::service_path(Path::new(&entry.path)));
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut vault = Vault::from_note_paths(
        entries
            .iter()
            .filter(|e| e.kind == EntryKind::Markdown)
            .map(|e| e.path.clone()),
    );
    vault.root = root.to_owned();
    vault.entries = entries;
    // Complete within the explicitly browsed folders, never a vault-wide graph.
    vault.inventory_complete = true;
    vault.inventory_scanned = true;
    vault.single_file = true;
    vault
}

/// A shallow listing may finish after a newer refresh or after its parent was
/// removed. Keep per-folder request identity as well as the Reader lifecycle.
struct QuickFolderRefresh {
    root: PathBuf,
    folder: String,
    loading: Option<u64>,
    watcher: u64,
    identity: Arc<()>,
}

impl QuickFolderRefresh {
    fn begin(reader: &mut Reader, folder: String) -> Self {
        let identity = Arc::new(());
        reader.quick_folders.insert(folder.clone());
        reader
            .quick_folder_refreshes
            .insert(folder.clone(), identity.clone());
        Self {
            root: reader.vault_root.clone(),
            folder,
            loading: reader.loading.as_ref().map(|load| load.generation),
            watcher: reader.watcher_generation,
            identity,
        }
    }

    fn is_current(&self, reader: &Reader) -> bool {
        reader.single_file
            && reader.vault_root == self.root
            && reader.loading.as_ref().map(|load| load.generation) == self.loading
            && reader.watcher_generation == self.watcher
            && reader.quick_folders.contains(&self.folder)
            && reader
                .quick_folder_refreshes
                .get(&self.folder)
                .is_some_and(|identity| Arc::ptr_eq(identity, &self.identity))
    }
}

impl Reader {
    /// Populate only the tree from explicit browsing. The outer vault's source
    /// bank, resolver, Quick Open and projections retain their own inventory.
    pub(super) fn load_nested_tree_folders(
        &mut self,
        folders: Vec<String>,
        reveal: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let root = self.vault_root.clone();
        let generation = self.watcher_generation;
        let identity = Arc::new(());
        for folder in &folders {
            self.quick_folder_refreshes
                .insert(folder.clone(), identity.clone());
        }
        cx.spawn(async move |this, cx| {
            let browse_root = root.clone();
            let results =
                cx.background_executor()
                    .spawn(async move {
                        folders
                            .into_iter()
                            .map(|folder| {
                                let result =
                                    list_folder(&browse_root, &folder, &Cancellation::default())
                                        .map(|(entries, _)| {
                                            let markers = entries
                                                .iter()
                                                .filter(|entry| {
                                                    entry.kind
                                                        == okilum_core::vault::EntryKind::Directory
                                                })
                                                .filter_map(|entry| {
                                                    okilum_core::vault_descriptor::marked_boundary(
                                                        &browse_root.join(&entry.path),
                                                    )
                                                    .map(|boundary| (entry.path.clone(), boundary))
                                                })
                                                .collect();
                                            (entries, markers)
                                        });
                                (folder, result)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
            let _ = this.update(cx, |this, cx| {
                if this.vault_root != root
                    || this.watcher_generation != generation
                    || this.single_file
                {
                    return;
                }
                let mut updated = false;
                for (folder, result) in results {
                    if this.vault.nested_boundary(&folder).is_none()
                        || !this
                            .quick_folder_refreshes
                            .get(&folder)
                            .is_some_and(|active| Arc::ptr_eq(active, &identity))
                    {
                        continue;
                    }
                    this.quick_folder_refreshes.remove(&folder);
                    match result {
                        Ok((entries, markers)) => {
                            this.tree.set_nested_listing(folder, entries, markers);
                            updated = true;
                        }
                        Err(error) => {
                            this.link_notice =
                                Some(format!("Cannot list folder: {error:#}").into());
                        }
                    }
                }
                if updated {
                    this.tree.refresh_from_vault(&root, &this.vault);
                    if let Some(index) = reveal.as_deref().and_then(|path| this.tree.reveal(path)) {
                        this.scroll_tree_to(index);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn window_mode_label(&self) -> &'static str {
        if self.single_file {
            "Open folder as vault"
        } else {
            "Switch to single file mode"
        }
    }

    pub(super) fn can_switch_window_mode(&self) -> bool {
        !self.read_only && !self.scratch_storage
    }

    pub(super) fn switch_window_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_switch_window_mode() {
            return;
        }
        // A folder view has no file yet and still converts to a vault (#3098);
        // single-file mode needs the file it will show.
        if (!self.single_file && self.selected_file().is_empty())
            || self.loading.as_ref().is_some_and(|load| load.active)
        {
            return;
        }
        self.start_loading(
            Opts {
                vault: Some(self.vault_root.clone()),
                note: Some(self.selected_file().to_owned()).filter(|note| !note.is_empty()),
                single_file: !self.single_file,
                use_html: self.pane.use_html,
                index_dir: self
                    .loading
                    .as_ref()
                    .and_then(|load| load.opts.index_dir.clone()),
                diagnostics: self
                    .loading
                    .as_ref()
                    .and_then(|load| load.opts.diagnostics.clone()),
                #[cfg(test)]
                cache_base_override: self
                    .loading
                    .as_ref()
                    .and_then(|load| load.opts.cache_base_override.clone()),
                ..Default::default()
            },
            window,
            cx,
        );
    }

    fn refresh_quick_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_single_folder_document(window, cx);
    }

    fn publish_quick_folder(&mut self, mut vault: Vault, cx: &mut Context<Self>) {
        if self.scratch_storage {
            vault
                .entries
                .retain(|entry| entry.path != okilum_shell_kit::draft_storage::METADATA);
        }
        // A content-only watcher event (notably Follow appends) can relist the
        // same shallow folder. Its metadata has no Reader/SidePanel consequence;
        // the open viewer owns source updates independently.
        if self.vault.single_file
            && self.vault.root == vault.root
            && self.vault.entries == vault.entries
            && self.vault.unreadable == vault.unreadable
            && self.vault.inventory_complete == vault.inventory_complete
            && self.vault.inventory_scanned == vault.inventory_scanned
        {
            return;
        }
        self.quick_folders.retain(|folder| {
            folder.is_empty()
                || vault.entries.iter().any(|entry| {
                    entry.path == *folder && entry.kind == okilum_core::vault::EntryKind::Directory
                })
        });
        self.quick_folder_refreshes
            .retain(|folder, _| self.quick_folders.contains(folder));
        self.vault = Arc::new(vault);
        self.quick_open.inventory = Some(Arc::new(okilum_core::quick_open::inventory(
            self.vault.notes.clone(),
            &self.vault.entries,
        )));
        self.sync_tree();
        self.refresh_link_preparation(cx);
        self.refresh_quick_open(cx);
        cx.notify();
    }

    /// A completed paste/drop knows the exact files it created. Publish that
    /// local mutation without depending on a platform-specific watcher event.
    pub(super) fn pasted_attachments_saved(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        use okilum_core::vault::{EntryKind, VaultEntry};
        let relatives: Vec<_> = paths
            .iter()
            .filter_map(|path| path.strip_prefix(&self.vault_root).ok())
            .filter(|path| {
                !path.as_os_str().is_empty()
                    && path
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
                    && !okilum_core::vault::service_path(path)
            })
            .map(okilum_core::vault::note_path)
            .collect();
        if relatives.is_empty() {
            return;
        }
        let mut directories = std::collections::BTreeSet::new();
        for relative in &relatives {
            if let Some(parent) = Path::new(relative).parent() {
                directories.insert(okilum_core::vault::note_path(parent));
            }
        }
        if self.single_file {
            // These are receipts for already complete files, not permission to
            // scan sibling sources or enroll an unexpanded subtree as a vault.
            let mut entries: std::collections::BTreeMap<_, _> = self
                .vault
                .entries
                .iter()
                .map(|entry| (entry.path.clone(), entry.kind))
                .collect();
            for relative in relatives {
                for parent in Path::new(&relative)
                    .ancestors()
                    .skip(1)
                    .take_while(|path| !path.as_os_str().is_empty())
                {
                    entries.insert(okilum_core::vault::note_path(parent), EntryKind::Directory);
                }
                let kind = if relative.to_ascii_lowercase().ends_with(".md") {
                    EntryKind::Markdown
                } else {
                    EntryKind::Attachment
                };
                entries.insert(relative, kind);
            }
            let mut vault = quick_vault(
                &self.vault_root,
                entries
                    .into_iter()
                    .map(|(path, kind)| VaultEntry { path, kind })
                    .collect(),
            );
            vault.unreadable = self.vault.unreadable.clone();
            vault.inventory_complete = vault.unreadable.is_empty();
            self.publish_quick_folder(vault, cx);
        } else {
            self.queue_vault_mutation(
                okilum_core::Changes {
                    directories,
                    ..Default::default()
                },
                cx,
            );
        }
    }

    pub(crate) fn refresh_quick_folders(
        &mut self,
        changes: okilum_core::Changes,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut folders = changes.directories;
        for path in changes.changed.iter().chain(&changes.removed) {
            if let Some(parent) = Path::new(path).parent() {
                folders.insert(okilum_core::vault::note_path(parent));
            }
        }
        if changes.rescan {
            folders.extend(self.quick_folders.iter().cloned());
        }
        self.quick_folders.retain(|folder| {
            folder.is_empty()
                || self.vault.entries.iter().any(|entry| {
                    entry.path == *folder && entry.kind == okilum_core::vault::EntryKind::Directory
                })
        });
        for folder in folders {
            if self.quick_folders.contains(&folder) {
                self.load_quick_folder(folder, cx);
            }
        }
        self.refresh_quick_document(window, cx);
    }

    pub(crate) fn load_quick_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        let refresh = QuickFolderRefresh::begin(self, folder);
        let root = refresh.root.clone();
        let folder = refresh.folder.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { quick_folder(&root, &folder, &[], &Cancellation::default()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.publish_quick_folder_refresh(refresh, result, cx);
            });
        })
        .detach();
    }

    fn publish_quick_folder_refresh(
        &mut self,
        refresh: QuickFolderRefresh,
        result: Result<Vault>,
        cx: &mut Context<Self>,
    ) {
        if !refresh.is_current(self) {
            return;
        }
        match result {
            Ok(vault) => {
                let mut entries: Vec<_> = self
                    .vault
                    .entries
                    .iter()
                    .filter(|entry| {
                        Path::new(&entry.path).parent() != Some(Path::new(&refresh.folder))
                    })
                    .cloned()
                    .collect();
                entries.extend(vault.entries);
                // A removed parent must also discard already-browsed descendants.
                let directories: std::collections::BTreeSet<_> = entries
                    .iter()
                    .filter(|entry| entry.kind == okilum_core::vault::EntryKind::Directory)
                    .map(|entry| Path::new(&entry.path).to_owned())
                    .collect();
                entries.retain(|entry| {
                    Path::new(&entry.path)
                        .ancestors()
                        .skip(1)
                        .take_while(|parent| !parent.as_os_str().is_empty())
                        .all(|parent| directories.contains(parent))
                });
                let mut updated = quick_vault(&refresh.root, entries);
                updated.unreadable = self
                    .vault
                    .unreadable
                    .iter()
                    .filter(|warning| {
                        warning.path.parent() != Some(refresh.root.join(&refresh.folder).as_path())
                    })
                    .cloned()
                    .collect();
                updated.unreadable.extend(vault.unreadable);
                updated.inventory_complete = updated.unreadable.is_empty();
                self.publish_quick_folder(updated, cx);
            }
            Err(error) => {
                self.link_notice = Some(format!("Cannot list folder: {error:#}").into());
                cx.notify();
            }
        }
    }
}

#[cfg(test)]
mod quick_view_tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn folder_reader<'a>(
        cx: &'a mut TestAppContext,
        fixture: &Path,
    ) -> (Entity<Reader>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(fixture.join("notes/start.md")),
                        single_file: true,
                        session_directory: Some(fixture.join("state")),
                        panel_settings_override: Some(fixture.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        visual.run_until_parked();
        (reader.unwrap(), visual)
    }

    fn listing(root: &Path, folder: &str) -> Result<Vault> {
        quick_folder(root, folder, &[], &Cancellation::default())
    }

    #[gpui::test]
    fn quick_folder_newer_listing_wins_over_old_results_and_errors(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("notes");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
        std::fs::write(root.join("old.md"), "# Old").unwrap();
        let (reader, visual) = folder_reader(cx, fixture.path());
        reader.update_in(visual, |r, _, cx| {
            assert!(r.single_file && r.searcher.is_none() && r.index_dir.is_none());
            let old = QuickFolderRefresh::begin(r, String::new());
            let old_listing = listing(&r.vault_root, "");
            let failed = QuickFolderRefresh::begin(r, String::new());
            std::fs::rename(root.join("old.md"), root.join("new.md")).unwrap();
            let newest = QuickFolderRefresh::begin(r, String::new());
            let newest_listing = listing(&r.vault_root, "");
            r.publish_quick_folder_refresh(newest, newest_listing, cx);
            assert!(r.vault.entries.iter().any(|e| e.path == "new.md"));
            r.publish_quick_folder_refresh(old, old_listing, cx);
            r.publish_quick_folder_refresh(failed, Err(anyhow::anyhow!("obsolete error")), cx);
            assert!(r.vault.entries.iter().any(|e| e.path == "new.md"));
            assert!(!r.vault.entries.iter().any(|e| e.path == "old.md"));
            assert!(!r
                .link_notice
                .as_deref()
                .is_some_and(|s| s.contains("obsolete error")));
            // Watcher replacement invalidates an otherwise newest listing too.
            let obsolete_watch = QuickFolderRefresh::begin(r, String::new());
            r.watcher_generation = r.watcher_generation.wrapping_add(1);
            r.publish_quick_folder_refresh(
                obsolete_watch,
                Ok(quick_vault(&r.vault_root, vec![])),
                cx,
            );
            assert!(r.vault.entries.iter().any(|e| e.path == "new.md"));
        });
    }

    #[gpui::test]
    fn quick_folder_removed_parent_invalidates_old_descendant_listing(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("notes");
        std::fs::create_dir_all(root.join("child/nested")).unwrap();
        std::fs::write(root.join("child/nested/old.md"), "# Old").unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
        let (reader, visual) = folder_reader(cx, fixture.path());
        reader.update_in(visual, |r, _, cx| {
            let child = QuickFolderRefresh::begin(r, "child".into());
            r.publish_quick_folder_refresh(child, listing(&r.vault_root, "child"), cx);
            let stale = QuickFolderRefresh::begin(r, "child/nested".into());
            let stale_listing = listing(&r.vault_root, "child/nested");
            std::fs::remove_dir_all(root.join("child")).unwrap();
            let removed = QuickFolderRefresh::begin(r, String::new());
            r.publish_quick_folder_refresh(removed, listing(&r.vault_root, ""), cx);
            assert!(!r.quick_folders.contains("child/nested"));
            // Recreating the same paths must not revive the previous request.
            std::fs::create_dir_all(root.join("child/nested")).unwrap();
            let restored = QuickFolderRefresh::begin(r, String::new());
            r.publish_quick_folder_refresh(restored, listing(&r.vault_root, ""), cx);
            let child = QuickFolderRefresh::begin(r, "child".into());
            r.publish_quick_folder_refresh(child, listing(&r.vault_root, "child"), cx);
            let nested = QuickFolderRefresh::begin(r, "child/nested".into());
            r.publish_quick_folder_refresh(nested, listing(&r.vault_root, "child/nested"), cx);
            r.publish_quick_folder_refresh(stale, stale_listing, cx);
            assert!(r.vault.entries.iter().any(|e| e.path == "child/nested"));
            assert!(!r.vault.entries.iter().any(|e| e.path.ends_with("old.md")));
        });
    }

    #[test]
    fn quick_folder_rejects_traversal_and_redirected_directories() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("notes");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("child/inside.md"), "# Inside").unwrap();
        let root = root.canonicalize().unwrap();
        assert_eq!(listing(&root, "child").unwrap().notes.len(), 1);
        assert!(listing(&root, "child/..").is_err());
        assert!(listing(&root, root.to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("child"), root.join("redirect")).unwrap();
            assert!(listing(&root, "redirect").is_err());
            let outside = fixture.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            std::fs::write(outside.join("private.md"), "# Outside").unwrap();
            assert_eq!(
                listing(&outside.canonicalize().unwrap(), "")
                    .unwrap()
                    .notes
                    .len(),
                1
            );
            std::fs::rename(&root, fixture.path().join("old-notes")).unwrap();
            std::os::unix::fs::symlink(outside, &root).unwrap();
            assert!(
                listing(&root, "").is_err(),
                "a redirected root cannot widen containment"
            );
        }
    }

    #[test]
    fn quick_first_has_no_cache_and_siblings_are_shallow() {
        let directory = std::env::temp_dir().join(format!("okilum-quick-{}", uuid::Uuid::new_v4()));
        let root = directory.join("notes");
        std::fs::create_dir_all(root.join("child")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::create_dir(root.join(".obsidian")).unwrap();
        std::fs::write(
            root.join("start.md"),
            "# Start\n\n![image](picture.png)\n\n[[sibling]]",
        )
        .unwrap();
        std::fs::write(root.join("sibling.md"), "# Sibling").unwrap();
        std::fs::write(root.join("child/deep.md"), "# Deep").unwrap();
        std::fs::write(root.join("picture.png"), b"image").unwrap();
        let cache = directory.join("cache");
        let opts = Opts {
            open_path: Some(root.join("start.md")),
            index_dir: Some(cache.clone()),
            ..Default::default()
        };
        let Event::First {
            intent,
            vault,
            document,
            cache_lease,
            snapshot,
            searcher,
            ..
        } = prepare_first(&opts, &Cancellation::default()).unwrap()
        else {
            panic!("first document");
        };
        assert!(intent.single_file);
        assert_eq!(
            vault.notes.len(),
            1,
            "first publication never enumerates siblings"
        );
        assert!(document.unwrap().1.source.contains("Start"));
        assert!(cache_lease.is_none() && snapshot.is_none() && searcher.is_none());
        let siblings = quick_folder(&root, "", &[], &Cancellation::default()).unwrap();
        assert!(siblings.entries.iter().any(|e| e.path == "child"));
        assert!(siblings.entries.iter().any(|e| e.path == "picture.png"));
        assert!(!siblings.entries.iter().any(|e| e.path == "child/deep.md"));
        assert!(matches!(
            siblings.resolve("sibling"),
            okilum_core::vault::Resolution::Resolved { .. }
        ));
        assert!(matches!(
            siblings.resolve_markdown("child/deep.md", "start.md"),
            okilum_core::vault::Resolution::Resolved { .. }
        ));
        assert!(matches!(
            siblings.resolve_markdown("/child/deep.md", "start.md"),
            okilum_core::vault::Resolution::Resolved { .. }
        ));
        assert_eq!(
            siblings.resolve_asset("picture.png", "start.md"),
            Some(root.join("picture.png"))
        );
        let expanded =
            quick_folder(&root, "child", &siblings.entries, &Cancellation::default()).unwrap();
        assert!(expanded.entries.iter().any(|e| e.path == "child/deep.md"));
        assert!(!cache.exists(), "neither quick phase writes an index");
        let (send, _receive) = async_channel::unbounded();
        let full = Opts {
            vault: Some(root.clone()),
            index_dir: Some(cache.clone()),
            ..Default::default()
        };
        assert!(matches!(
            prepare_rest(&root, &full, &Cancellation::default(), &send).unwrap(),
            Event::Ready {
                searcher: Some(_),
                ..
            }
        ));
        assert!(cache.exists(), "positive full-vault index creation control");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn quick_inventory_preserves_wikilink_ambiguity() {
        use okilum_core::vault::{EntryKind, Resolution, VaultEntry};
        let vault = quick_vault(
            Path::new("/notes"),
            ["one/same.md", "two/same.md"]
                .into_iter()
                .map(|path| VaultEntry {
                    path: path.into(),
                    kind: EntryKind::Markdown,
                })
                .collect(),
        );
        assert!(
            matches!(vault.resolve("same"), Resolution::Ambiguous { candidates } if candidates.len() == 2)
        );
        assert!(
            matches!(vault.resolve("one/same"), Resolution::Resolved { path } if path == "one/same.md")
        );
    }

    #[cfg(unix)]
    #[test]
    fn quick_siblings_keep_usable_entries_when_a_name_is_not_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let root =
            std::env::temp_dir().join(format!("okilum-quick-names-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("valid.md"), "# Valid").unwrap();
        std::fs::write(
            root.join(std::ffi::OsString::from_vec(b"invalid-\xff.md".to_vec())),
            "# Other",
        )
        .unwrap();
        let vault = quick_folder(&root, "", &[], &Cancellation::default()).unwrap();
        assert_eq!(vault.notes.len(), 1);
        assert_eq!(vault.notes[0].path, "valid.md");
        assert_eq!(vault.unreadable.len(), 1);
        assert!(!vault.inventory_complete);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn quick_folder_external_create_delete_updates_browsed_inventory(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("notes");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::create_dir(root.join("unexpanded")).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
        std::fs::write(root.join("child/existing.md"), "# Existing").unwrap();
        std::fs::write(root.join("unexpanded/hidden.md"), "# Hidden").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(root.join("start.md")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.single_file && v.document_ready());
            assert!(v.vault.entries.iter().any(|entry| entry.path == "child"));
            assert!(!v
                .vault
                .entries
                .iter()
                .any(|entry| entry.path == "child/existing.md"));
        });
        // Actual external disk operations; no injected Changes or manual Rescan.
        let expect_paths = |present: &[&str],
                            absent: &[&str],
                            visual: &mut gpui::VisualTestContext| {
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            loop {
                reader.update_in(visual, |v, window, cx| v.poll_vault(window, cx));
                visual.run_until_parked();
                let matches = reader.read_with(visual, |v, _| {
                    present
                        .iter()
                        .all(|p| v.vault.entries.iter().any(|entry| entry.path == *p))
                        && absent
                            .iter()
                            .all(|p| !v.vault.entries.iter().any(|entry| entry.path == *p))
                });
                if matches {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "external folder changes did not reach the quick sidebar: present={present:?}, absent={absent:?}"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        };
        std::fs::write(root.join("external.md"), "# External").unwrap();
        std::fs::write(root.join("image.png"), b"attachment probe").unwrap();
        expect_paths(&["external.md", "image.png"], &[], visual);
        reader.update_in(visual, |v, _, cx| v.load_quick_folder("child".into(), cx));
        visual.run_until_parked();
        // Settle subscription registration before the second external batch.
        expect_paths(&["child/existing.md"], &[], visual);
        std::fs::write(root.join("child/added.txt"), "attachment").unwrap();
        std::fs::remove_file(root.join("external.md")).unwrap();
        std::fs::remove_file(root.join("image.png")).unwrap();
        std::fs::remove_file(root.join("child/existing.md")).unwrap();
        expect_paths(
            &["child/added.txt"],
            &["external.md", "image.png", "child/existing.md"],
            visual,
        );
        std::fs::remove_dir_all(root.join("child")).unwrap();
        expect_paths(&[], &["child", "child/added.txt"], visual);
        reader.read_with(visual, |v, _| {
            assert!(v.single_file && v.index_dir.is_none() && v.searcher.is_none());
            assert!(!v
                .vault
                .entries
                .iter()
                .any(|entry| entry.path == "unexpanded/hidden.md"));
            assert_eq!(v.pane.current_rel, "start.md");
            assert!(v.pane.note_source.contains("# Start"));
        });
    }

    /// #8: in a folder opened with Open folder…, files another application
    /// creates or deletes appear in and leave the tree, Markdown or not,
    /// through the incremental path rather than a full rescan.
    #[gpui::test]
    fn open_folder_lists_external_file_creates_and_deletes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("folder");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
        std::fs::write(root.join("old.txt"), "existing attachment").unwrap();
        let root = root.canonicalize().unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        index_dir: Some(fixture.path().join("cache")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        let settle = |done: &dyn Fn(&Reader) -> bool, visual: &mut gpui::VisualTestContext| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                reader.update_in(visual, |v, window, cx| v.poll_vault(window, cx));
                visual.run_until_parked();
                if reader.read_with(visual, |v, _| done(v)) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "tree rows: {:?}",
                    reader.read_with(visual, |v, _| v
                        .tree
                        .rows
                        .iter()
                        .map(|row| row.path.clone())
                        .collect::<Vec<_>>())
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        };
        settle(
            &|v| {
                !v.single_file
                    && v.watcher.is_some()
                    && v.incremental_state.is_some()
                    && !v.loading.as_ref().is_some_and(|load| load.active)
            },
            visual,
        );
        let generation = reader.read_with(visual, |v, _| {
            assert!(v.tree.rows.iter().any(|row| row.path == "old.txt"));
            v.loading.as_ref().unwrap().generation
        });
        let listed = |v: &Reader, path: &str| v.tree.rows.iter().any(|row| row.path == path);
        // Real disk operations from outside the Reader; no injected Changes.
        // The Markdown create is the positive control that the watcher fired.
        std::fs::write(root.join("external.md"), "# External").unwrap();
        std::fs::write(root.join("report.pdf"), b"pdf from another app").unwrap();
        std::fs::write(root.join("docs/data.csv"), "a,b").unwrap();
        std::fs::remove_file(root.join("old.txt")).unwrap();
        reader.update(visual, |v, _| v.tree.set_expanded("docs", true));
        settle(
            &|v| {
                listed(v, "external.md")
                    && listed(v, "report.pdf")
                    && listed(v, "docs/data.csv")
                    && !listed(v, "old.txt")
            },
            visual,
        );
        std::fs::remove_file(root.join("report.pdf")).unwrap();
        std::fs::remove_file(root.join("docs/data.csv")).unwrap();
        settle(
            &|v| !listed(v, "report.pdf") && !listed(v, "docs/data.csv"),
            visual,
        );
        reader.read_with(visual, |v, _| {
            assert!(listed(v, "external.md") && listed(v, "docs"));
            assert_eq!(
                v.loading.as_ref().unwrap().generation,
                generation,
                "attachment changes are applied without a full rescan"
            );
        });
    }

    #[gpui::test]
    fn window_mode_switch_saves_latest_buffer_and_refuses_conflicts_both_ways(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("notes");
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::create_dir_all(root.join("unopened")).unwrap();
        let path = root.join("nested/start.md");
        std::fs::write(&path, "# Original\n").unwrap();
        std::fs::write(root.join("nested/sibling.md"), "# Sibling\n").unwrap();
        std::fs::write(root.join("unopened/hidden.md"), "# Hidden\n").unwrap();
        cx.update(crate::test_init);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("nested/start.md".into()),
                        session_directory: Some(temp.path().join("state")),
                        cache_base_override: Some(temp.path().join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        for single_file in [false, true] {
            reader.update_in(visual, |r, window, cx| {
                assert_eq!(
                    r.single_file, single_file,
                    "both transition directions exercised"
                );
                if r.pane.editing.is_none() {
                    r.toggle_source(window, cx);
                }
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .set_value("# Latest unsaved buffer\n", window, cx);
            });
            std::fs::write(&path, "# External replacement\n").unwrap();
            reader.update_in(visual, |r, window, cx| r.switch_window_mode(window, cx));
            visual.run_until_parked();
            reader.read_with(visual, |r, cx| {
                assert_eq!(r.single_file, single_file, "conflict blocks mode switch");
                assert!(
                    r.link_notice
                        .as_ref()
                        .is_some_and(|notice| notice.contains("Reload")),
                    "the revision conflict is visible"
                );
                assert_eq!(
                    r.source_text(cx).as_deref(),
                    Some("# Latest unsaved buffer\n")
                );
            });
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "# External replacement\n"
            );
            let editor =
                reader.read_with(visual, |r, _| r.pane.editing.as_ref().unwrap().test_input());
            reader.update_in(visual, |r, window, cx| {
                r.resolve_source(true, window, cx);
                r.pane.editing.as_ref().unwrap().set_value(
                    "# Safely saved latest buffer\n",
                    window,
                    cx,
                );
                r.switch_window_mode(window, cx);
            });
            visual.run_until_parked();
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "# Safely saved latest buffer\n"
            );
            reader.read_with(visual, |r, _| {
                assert_eq!(r.single_file, !single_file);
                assert_eq!(r.pane.current_rel, "nested/start.md");
                assert_eq!(
                    r.pane.editing.as_ref().unwrap().test_input(),
                    editor,
                    "the native editor keeps its caret and viewport owner"
                );
                if !single_file {
                    assert!(r.index_dir.is_none() && r.searcher.is_none());
                    assert!(r
                        .vault
                        .entries
                        .iter()
                        .any(|entry| entry.path == "nested/sibling.md"));
                    assert!(!r
                        .vault
                        .entries
                        .iter()
                        .any(|entry| entry.path == "unopened/hidden.md"));
                }
            });
        }
    }

    #[gpui::test]
    fn window_mode_switch_keeps_typed_preview_entities_in_both_directions(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("notes");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("start.md"), "# Vault positive control\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            reader_open::install(cx);
        });
        for (name, text) in [
            ("plain.txt", "Literal text\n"),
            ("table.csv", "a,b\n1,2\n"),
            ("events.log", "2026-01-01T00:00:00Z INFO event\n"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
            let mut entity = None;
            let (_, visual) = cx.add_window_view(|window, cx| {
                let reader = cx.new(|cx| {
                    Reader::new(
                        Opts {
                            open_path: Some(root.join(name)),
                            single_file: true,
                            session_directory: Some(temp.path().join(name)),
                            cache_base_override: Some(temp.path().join("cache")),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                });
                entity = Some(reader.clone());
                Root::new(reader, window, cx)
            });
            let reader = entity.unwrap();
            visual.run_until_parked();
            let preview_ids = |r: &Reader| {
                let preview = r
                    .pane
                    .file_preview
                    .as_ref()
                    .expect("typed file is displayed");
                (
                    preview.text.as_ref().map(Entity::entity_id),
                    preview.log.as_ref().map(Entity::entity_id),
                    preview.code.as_ref().map(Entity::entity_id),
                )
            };
            let identities = reader.read_with(visual, |r, _| {
                assert!(r.single_file);
                assert_eq!(r.selected_file(), name);
                let identities = preview_ids(r);
                assert!(
                    identities.0.is_some() || identities.1.is_some() || identities.2.is_some(),
                    "positive control: mounted typed viewer"
                );
                identities
            });
            for single_file in [false, true] {
                reader.update_in(visual, |r, window, cx| r.switch_window_mode(window, cx));
                visual.run_until_parked();
                reader.read_with(visual, |r, cx| {
                    assert_eq!(r.single_file, single_file, "{name}: mode actually switches");
                    assert_eq!(r.selected_file(), name);
                    assert_eq!(
                        preview_ids(r),
                        identities,
                        "viewport/filter owners stay alive"
                    );
                    assert_eq!(r.searcher.is_some(), !single_file);
                    let target = if single_file {
                        reader_update_restart::Window::Quick {
                            root: r.vault_root.clone(),
                            note: Some(name.into()),
                        }
                    } else {
                        reader_update_restart::Window::Vault {
                            root: r.vault_root.clone(),
                            note: Some(name.into()),
                        }
                    };
                    assert!(
                        reader_update_restart::capture(cx).contains(&target),
                        "update restart retains the selected typed file and explicit mode"
                    );
                });
            }
        }
    }

    #[gpui::test]
    fn quick_upgrade_preserves_relative_image_and_viewport(cx: &mut TestAppContext) {
        check_quick_upgrade(cx, false);
    }

    #[gpui::test]
    fn quick_upgrade_reconciles_edits_without_losing_image_or_viewport(cx: &mut TestAppContext) {
        check_quick_upgrade(cx, true);
    }

    fn check_quick_upgrade(cx: &mut TestAppContext, edit_during_scan: bool) {
        let directory =
            std::env::temp_dir().join(format!("okilum-upgrade-{}", uuid::Uuid::new_v4()));
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            // The per-window session record carries each window's mode.
            reader_open::install(cx);
            reader_open_windows::install(directory.join("state"), cx);
        });
        let root = directory.join("notes");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("img.png"), b"image resolution fixture").unwrap();
        std::fs::write(root.join("referrer.md"), "# Referrer\n\n[[start]]\n").unwrap();
        std::fs::write(
            root.join("start.md"),
            format!(
                "# Start\n\n![image](./img.png)\n\n{}",
                "Paragraph.\n\n".repeat(80)
            ),
        )
        .unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(root.join("start.md")),
                        session_directory: Some(directory.join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        let (content, source) = reader.read_with(visual, |reader, cx| {
            assert!(reader.single_file);
            assert!(reader.pane.note_source.contains("file://"));
            assert!(reader.pane.note_source.contains("img.png"));
            reader
                .pane
                .content
                .read(cx)
                .list_state()
                .scroll_to(ListOffset {
                    item_ix: 12,
                    offset_in_item: px(3.),
                });
            (reader.pane.content.clone(), reader.pane.note_source.clone())
        });
        assert_eq!(
            crate::reader_history::ReadingHistory::quick_document(&directory.join("state"), &root)
                .unwrap()
                .as_deref(),
            Some("start.md")
        );
        let (release, hold) = async_channel::bounded(1);
        reader.update_in(visual, |reader, window, cx| {
            reader.start_loading(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("start.md".into()),
                    index_dir: Some(directory.join("cache")),
                    preparation_hold: Some(hold),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        for ready in [false, true] {
            if ready {
                if edit_during_scan {
                    let path = root.join("start.md");
                    let raw = std::fs::read_to_string(&path).unwrap();
                    std::fs::write(path, format!("{raw}\nScan edit positive control\n")).unwrap();
                }
                release.try_send(()).unwrap();
                visual.run_until_parked();
                // Source replacement restores its viewport after parser readiness.
                visual.executor().advance_clock(Duration::from_millis(300));
                visual.run_until_parked();
            }
            reader.read_with(visual, |reader, cx| {
                assert!(!reader.single_file);
                assert_eq!(reader.searcher.is_some(), ready);
                if ready && edit_during_scan {
                    assert!(reader
                        .pane
                        .note_source
                        .contains("Scan edit positive control"));
                    assert!(reader.pane.note_source.contains("file://"));
                    assert!(reader.pane.note_source.contains("img.png"));
                } else {
                    assert_eq!(
                        reader.pane.content, content,
                        "upgrade retains the rendered document"
                    );
                    assert_eq!(
                        reader.pane.note_source, source,
                        "relative image survives publication and inventory"
                    );
                }
                let position = reader
                    .pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top();
                assert_eq!(position.item_ix, 12);
                assert_eq!(position.offset_in_item, px(3.));
            });
        }
        assert_eq!(
            crate::reader_history::ReadingHistory::quick_document(&directory.join("state"), &root)
                .unwrap(),
            None,
            "upgrade persists vault mode even when keeping the rendered document"
        );
        reader.update(visual, |reader, cx| reader.sync_sidebar(cx));
        visual.run_until_parked();
        let previous_vault = reader.read_with(visual, |reader, _| {
            assert!(
                !reader.pane.backlinks.is_empty(),
                "positive control: full-vault backlinks"
            );
            assert!(
                reader.inbox_source.is_some(),
                "positive control: full graph retained by Inbox"
            );
            Arc::downgrade(&reader.vault)
        });
        reader.update_in(visual, |reader, window, cx| {
            reader.open_quick_open(false, window, cx);
        });
        visual.run_until_parked();
        visual.simulate_input("single file mode");
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader
                .palette_items()
                .iter()
                .any(|(_, item)| matches!(item, quick_open::PaletteItem::SwitchWindowMode)));
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        reader.read_with(visual, |reader, cx| {
            assert!(reader.single_file && reader.vault.single_file);
            assert!(reader.index_dir.is_none() && reader.searcher.is_none());
            assert!(reader.shared_session.is_none() && reader.incremental_state.is_none());
            assert!(reader.pane.backlinks.is_empty() && reader.pane.backlink_groups.is_empty());
            assert!(reader.backlink_titles.is_empty());
            assert!(reader.inbox.is_empty() && reader.inbox_source.is_none());
            assert_eq!(reader.pane.current_rel, "start.md");
            assert!(reader.pane.note_source.contains("img.png"));
            let position = reader
                .pane
                .content
                .read(cx)
                .list_state()
                .logical_scroll_top();
            assert_eq!(position.item_ix, 12);
            assert_eq!(position.offset_in_item, px(3.));
            assert!(reader
                .vault
                .entries
                .iter()
                .any(|entry| entry.path == "img.png"));
        });
        // #3123: the folder stays a known vault after the downgrade; the
        // window's single-file mode is persisted by its session record, not
        // by demoting the vault to a quick-viewer root.
        assert!(
            crate::reader_history::ReadingHistory::known_vault_roots(&directory.join("state"))
                .unwrap()
                .contains(&root),
            "downgrade keeps the vault known"
        );
        assert_eq!(
            reader_open_windows::load_session_windows(&directory.join("state")),
            [((root.clone(), Some("start.md".to_owned())), true)],
            "downgrade persists single-file mode"
        );
        assert!(
            previous_vault.upgrade().is_none(),
            "downgrade releases the complete predecessor vault graph"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[gpui::test]
    fn quick_reader_navigation_refresh_and_upgrade(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let directory =
            std::env::temp_dir().join(format!("okilum-quick-ui-{}", uuid::Uuid::new_v4()));
        let root = directory.join("notes");
        let cache = directory.join("index");
        let state = directory.join("state");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n\n[[sibling]]").unwrap();
        std::fs::write(root.join("sibling.md"), "# Sibling").unwrap();
        std::fs::write(root.join("child/deep.md"), "# Deep").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(root.join("start.md")),
                        index_dir: Some(cache.clone()),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            assert!(reader.single_file && reader.document_ready());
            assert!(
                reader.index_dir.is_none() && reader.searcher.is_none() && reader.watcher.is_some()
            );
            assert!(reader.vault.entries.iter().any(|e| e.path == "child"));
            assert!(!reader
                .vault
                .entries
                .iter()
                .any(|e| e.path == "child/deep.md"));
            reader.open_note("sibling.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            assert_eq!(reader.pane.current_rel, "sibling.md");
            reader.refresh_inventory(Default::default(), window, cx);
        });
        visual.run_until_parked();
        #[cfg(unix)]
        {
            reader.update_in(visual, |reader, window, cx| {
                reader.toggle_source(window, cx)
            });
            visual.run_until_parked();
            let input = reader.read_with(visual, |reader, _| {
                reader.pane.editing.as_ref().unwrap().test_input()
            });
            input.update_in(visual, |input, window, cx| {
                input.replace_text_in_range(Some(0..0), "edited ", window, cx);
            });
            visual.run_until_parked();
            reader.update_in(visual, |reader, _, cx| assert!(reader.save_source(cx)));
            visual.run_until_parked();
            assert_eq!(
                std::fs::read_to_string(root.join("sibling.md")).unwrap(),
                "edited # Sibling"
            );
        }
        assert!(!cache.exists());
        assert_eq!(
            crate::reader_history::ReadingHistory::quick_document(&state, &root)
                .unwrap()
                .as_deref(),
            Some("sibling.md")
        );
        reader.update_in(visual, |reader, window, cx| {
            assert!(reader.single_file && reader.searcher.is_none());
            reader.start_loading(
                Opts {
                    vault: Some(root.clone()),
                    note: Some(reader.pane.current_rel.clone()),
                    index_dir: Some(cache.clone()),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(!reader.single_file);
            assert!(reader.searcher.is_some());
            assert_eq!(reader.pane.current_rel, "sibling.md");
        });
        assert!(cache.exists());
        assert_eq!(
            crate::reader_history::ReadingHistory::quick_document(&state, &root).unwrap(),
            None
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// #3073: Source is usable before the hidden Reader preview finishes, and
    /// showing it stays inside the 100 ms frame and 1 s open budgets. Read
    /// still waits for that parse. The note is past the synchronous parse
    /// threshold, so a wait would show up as `held`.
    #[gpui::test]
    fn issue3073_saved_source_opens_before_the_hidden_preview_parse(cx: &mut TestAppContext) {
        issue3073_open_surface(cx, Issue3073Surface::SavedSource);
    }

    #[gpui::test]
    fn issue3073_default_edit_opens_before_the_hidden_preview_parse(cx: &mut TestAppContext) {
        issue3073_open_surface(cx, Issue3073Surface::DefaultEdit);
    }

    #[gpui::test]
    fn issue3073_read_mode_still_waits_for_the_hidden_preview_parse(cx: &mut TestAppContext) {
        issue3073_open_surface(cx, Issue3073Surface::Read);
    }

    #[derive(Clone, Copy)]
    enum Issue3073Surface {
        Read,
        SavedSource,
        DefaultEdit,
    }

    fn issue3073_open_surface(cx: &mut TestAppContext, surface: Issue3073Surface) {
        const UI_FRAME_MS: f64 = 100.;
        const USABLE_OPEN_MS: f64 = 1_000.;
        super::source_open_probe::reset();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let body = format!(
            "# Note\n\nSOURCE3073 sentinel\n\n{}",
            "A paragraph long enough that the hidden preview parses off the UI thread.\n"
                .repeat(80)
        );
        assert!(
            body.len() > 4 * 1024,
            "positive control: this note's preview parse is asynchronous"
        );
        std::fs::write(root.join("note.md"), &body).unwrap();
        let root = root.canonicalize().unwrap();
        // The first registration of a folder scans every writer scope the process
        // already holds and syncs the result (tens to hundreds of ms on a loaded
        // host; #3272). It would land inside the timed window below, but this
        // test measures the preview-parse wait, not that registration.
        okilum_write_authority::Authority::for_root(&root).unwrap();
        let directory = fixture.path().join("state");
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            crate::reader_ui_state::install(&directory, cx);
            let saved = crate::reader_ui_state::Layout {
                note: "note.md".into(),
                source: matches!(surface, Issue3073Surface::SavedSource),
                ..crate::reader_ui_state::Layout::default()
            };
            crate::reader_ui_state::record(&root, saved, true, cx);
            if matches!(surface, Issue3073Surface::DefaultEdit) {
                crate::reader_ui_state::set_note_open_mode(
                    crate::reader_ui_state::NoteOpenMode::Edit,
                    cx,
                );
            }
            crate::reader_ui_state::flush(cx);
            crate::reader_ui_state::install(&directory, cx);
        });
        let (_release, hold) = async_channel::bounded(1);
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        preparation_hold: Some(hold),
                        session_directory: Some(directory.clone()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |reader, cx| match surface {
            Issue3073Surface::Read => {
                assert!(
                    super::source_open_probe::held() > 0,
                    "positive control: Read publication waited for the preview"
                );
                assert!(!super::source_open_probe::shown_before_preview());
                assert!(reader.pane.editing.is_none());
                assert!(reader.document_ready());
                assert_eq!(
                    reader.pane.content.read(cx).preparation_status(),
                    Some(Ok(()))
                );
                assert!(reader.pane.note_source.contains("SOURCE3073 sentinel"));
            }
            Issue3073Surface::SavedSource | Issue3073Surface::DefaultEdit => {
                assert_eq!(
                    super::source_open_probe::held(),
                    0,
                    "Source must not wait out the hidden preview parse"
                );
                assert!(
                    super::source_open_probe::shown_before_preview(),
                    "Source is showing while the preview is still parsing"
                );
                let editing = reader.pane.editing.as_ref().expect("Source is usable");
                assert!(
                    editing
                        .input()
                        .read(cx)
                        .value()
                        .contains("SOURCE3073 sentinel"),
                    "the opened note is the one on screen"
                );
                let ui_ms = super::source_open_probe::ui_ms();
                assert!(
                    ui_ms < UI_FRAME_MS,
                    "showing Source took {ui_ms} ms; the UI frame budget is {UI_FRAME_MS} ms"
                );
                assert!(
                    ui_ms < USABLE_OPEN_MS,
                    "showing Source took {ui_ms} ms; the usable-open budget is {USABLE_OPEN_MS} ms"
                );
            }
        });
    }

    #[test]
    fn network_root_unavailable_allows_denied_child_entry_when_notes_loaded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("00-Index.md"), "# Index\n").unwrap();
        let root = dir.path().to_path_buf();
        let mut vault = okilum_core::Vault::from_note_paths(["00-Index.md".into()]);
        vault.root = root.clone();
        vault.unreadable.push(okilum_core::vault::UnreadableEntry {
            path: root,
            operation: "enumerate entry",
            error: "Permission denied (os error 13)".into(),
        });
        assert!(!super::network_root_unavailable(&vault));

        vault.unreadable[0].error = "Input/output error (os error 5)".into();
        assert!(super::network_root_unavailable(&vault));

        vault.unreadable[0].error = "Permission denied (os error 13)".into();
        vault.notes.clear();
        assert!(super::network_root_unavailable(&vault));
    }

    #[test]
    fn network_root_unavailable_rejects_os_error_130_family() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("00-Index.md"), "# Index\n").unwrap();
        let root = dir.path().to_path_buf();
        for error in [
            "Owner died (os error 130)",
            "State not recoverable (os error 131)",
            "Operation not possible due to RF-kill (os error 132)",
            "Memory page has hardware error (os error 133)",
        ] {
            let mut vault = okilum_core::Vault::from_note_paths(["00-Index.md".into()]);
            vault.root = root.clone();
            vault.unreadable.push(okilum_core::vault::UnreadableEntry {
                path: root.clone(),
                operation: "enumerate entry",
                error: error.into(),
            });
            assert!(
                super::network_root_unavailable(&vault),
                "must treat {error} as root unavailable"
            );
        }
    }

    #[test]
    fn network_root_unavailable_detects_revoked_root_after_partial_notes() {
        let dir = tempfile::tempdir().unwrap();
        let missing_root = dir.path().join("revoked-smb-session");
        let mut vault = okilum_core::Vault::from_note_paths(["00-Index.md".into()]);
        vault.root = missing_root.clone();
        vault.unreadable.push(okilum_core::vault::UnreadableEntry {
            path: missing_root,
            operation: "enumerate entry",
            error: "Permission denied (os error 13)".into(),
        });
        assert!(
            super::network_root_unavailable(&vault),
            "revoked/unreadable root must be treated as unavailable even with partial notes"
        );
        assert!(
            super::network_root_unavailable_with_probe(&vault, |_| false),
            "failed root probe must mark vault unavailable"
        );
        assert!(
            !super::network_root_unavailable_with_probe(&vault, |_| true),
            "readable root probe confirms denied child entry only"
        );
    }
}

fn network_root_unavailable(vault: &okilum_core::Vault) -> bool {
    network_root_unavailable_with_probe(vault, probe_root_readable)
}

fn network_root_unavailable_with_probe(
    vault: &okilum_core::Vault,
    mut root_readable: impl FnMut(&Path) -> bool,
) -> bool {
    let mut probed: Option<bool> = None;
    vault.unreadable.iter().any(|item| {
        if item.path != vault.root {
            return false;
        }
        // Linux CIFS/SMB can report EACCES on a denied child entry under `root`
        // with `path == root` during `enumerate entry`. An SMB session revoked
        // mid-readdir after some notes were collected produces the same shape,
        // so probe `vault.root` directly before concluding the share is online.
        let child_denied_during_walk = !vault.notes.is_empty()
            && item.operation == "enumerate entry"
            && is_permission_denied_error(&item.error)
            && *probed.get_or_insert_with(|| root_readable(&vault.root));
        !child_denied_during_walk
    })
}

fn probe_root_readable(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.into_iter().any(|entry| entry.is_ok())
}

fn is_permission_denied_error(error: &str) -> bool {
    error.contains("Permission denied")
        || error.contains("Access is denied")
        || has_exact_os_error(error, 13)
}

fn has_exact_os_error(error: &str, code: i32) -> bool {
    let mut rest = error;
    while let Some(index) = rest.find("os error ") {
        rest = &rest[index + "os error ".len()..];
        let digits_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits_len > 0 && rest[..digits_len].parse::<i32>().ok() == Some(code) {
            return true;
        }
    }
    false
}
