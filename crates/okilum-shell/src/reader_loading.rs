//! Progressive Reader preparation. Workers own data, never GPUI entities.
use super::*;
use anyhow::{bail, Context as _, Result};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) use reader_cache::validate_external_cache;

const MAX_MEMORY_SEARCH_BYTES: usize = 128 * 1024 * 1024;

/// How long a history write waits out another window's write before the
/// failure is shown (#1325); writes take milliseconds.
const HISTORY_LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);
use loading_ui::{warm_phase_needs_progress, warm_publish_needs_progress};
use okilum_shell_kit::load_failure::{Action, LoadFailure, LOCATION_UNAVAILABLE};
use okilum_shell_text::reader_loading_ui as loading_ui;
use okilum_shell_viewers::reader_folder_listing::{preparation_warning, quick_vault};

/// Fixture entry points of `tests/reader.rs` (`reader_loading`) (epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
pub(crate) mod preload;

pub(super) struct SessionRecord {
    pub(super) root: PathBuf,
    pub(super) document: String,
    pub(super) single_file: bool,
    pub(super) cache: Option<PathBuf>,
    pub(super) cache_lease: Option<Arc<reader_cache::Lease>>,
    pub(super) diagnostics: Option<reader_diagnostics::Trace>,
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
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
    /// The error behind `phase`, for as long as `phase` shows its summary.
    pub failure: Option<LoadFailure>,
}
impl Loading {
    fn fail(&mut self, failure: LoadFailure) {
        self.phase = failure.summary.clone();
        self.failure = Some(failure);
    }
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
    /// The document was ready before the window opened (#4107).
    preloaded: bool,
}

/// How long a new window's first draw waits for its prepared note (#3563).
/// The worker usually sends it a few milliseconds after the Reader starts;
/// a slower preparation keeps the placeholder frame.
const FIRST_DOCUMENT_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The same for a document prepared before its window: only the parse and the
/// publication remain (#4107).
const PRELOADED_DOCUMENT_WAIT: std::time::Duration = std::time::Duration::from_millis(30);

// A few events per load go through one channel; none is stored in bulk.
#[allow(clippy::large_enum_variant)]
pub enum Event {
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
        /// The file tree of a cached inventory, sorted off the UI thread (#4107).
        tree: Option<Box<reader_tree::Listing>>,
        quick_open_inventory: Option<Vec<okilum_core::vault::Note>>,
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
    /// Now rows built before the vault is ready (#4107).
    Now(okilum_shell_text::now_workbench_ui::Early),
    Failed(LoadFailure, Option<PathBuf>),
}

/// What the options ask for; an empty path for the last vault.
fn requested_path(opts: &Opts) -> PathBuf {
    opts.open_path
        .clone()
        .unwrap_or_else(|| match (&opts.vault, &opts.note) {
            (Some(root), Some(note)) => root.join(note),
            (Some(root), None) => root.clone(),
            _ => PathBuf::new(),
        })
}

/// `root` is the prepared folder, once the first document is published. `logged`
/// is the failure this attempt retries: the log already has it.
fn failed(opts: &Opts, root: Option<&Path>, logged: Option<&str>, error: &anyhow::Error) -> Event {
    let requested = requested_path(opts);
    let action = Action::of(&requested, opts.vault.as_deref(), root, opts.single_file);
    let failure = LoadFailure::new(action, error);
    if logged != Some(&failure.details) {
        let root = root.or(opts.vault.as_deref()).unwrap_or(&requested);
        reader_diagnostics::record_failure(root, opts.session_directory.as_deref(), error);
    }
    Event::Failed(failure, okilum_write_authority::replaced_root(error))
}

/// Given a source snapshot as soon as one exists: before the search data, the
/// saved snapshot and the other indexes, none of which Now's rows need.
type EarlyNow<'a> = &'a dyn Fn(&okilum_core::vault::warm::Snapshot);

#[cfg(all(feature = "reader-test-support", not(test)))]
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
        vault,
        tree,
        ..
    } = &mut event
    {
        if !intent.single_file && vault.inventory_scanned && tree.is_none() {
            *tree = Some(Box::new(reader_tree::Listing::new(&vault.entries)));
        }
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
        tree: None,
        quick_open_inventory: None,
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
        tree: None,
        quick_open_inventory: None,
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
        tree: None,
        quick_open_inventory: None,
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

pub(super) use okilum_shell_viewers::reader_startup_data::now_start_note;

fn prepare_first_existing_document(
    opts: &Opts,
    cancel: &Cancellation,
    last_document: impl FnOnce(&Path) -> Result<Option<String>>,
) -> Result<Event> {
    cancel.check()?;
    let root = opts.vault.as_deref();
    let path = requested_path(opts);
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
            tree: None,
            quick_open_inventory: None,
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
    let warm = candidate_root
        .as_ref()
        .and_then(|root| preload::take(root, &reader_open::cache_path_for(root, opts).ok()?));
    if let Some(trace) = &opts.diagnostics {
        trace.event(
            "startup_vault_taken",
            serde_json::json!({ "used": warm.is_some() }),
        );
    }
    let (warm, warm_vault, tree, quick_open_inventory) = match warm {
        Some(warm) => {
            scoped_opts.cache_lease = warm.lease;
            (
                Some(warm.snapshot),
                Some(warm.vault),
                Some(warm.tree),
                Some(warm.quick_open_inventory),
            )
        }
        None => (None, None, None, None),
    };
    if opts.index_dir.is_none() {
        if let Some(root) = &candidate_root {
            scoped_opts.cache_lease = acquire_cache_lease(root, &scoped_opts);
        }
    }
    let opts = &scoped_opts;
    let snapshot = warm.or_else(|| candidate_root.as_ref().and_then(|root| {
        let base = reader_open::cache_path_for(root, opts)
            .ok()?;
        validate_external_cache(&base, root).ok()?;
        let _phase = opts.diagnostics.as_ref().map(|trace| trace.phase("startup_snapshot_load"));
        let result = okilum_core::vault::warm::StartupSnapshot::load(&base, root);
        if let Some(trace) = &opts.diagnostics {
            trace.event("warm_cache", serde_json::json!({ "found": result.is_ok(), "reason": result.as_ref().err().map(|error| format!("{error:#}")), "startup_bytes": std::fs::metadata(base.join("reader-startup.json")).ok().map(|m| m.len()), "source_bank_bytes": std::fs::metadata(base.join(okilum_core::vault::warm::SNAPSHOT_FILE)).ok().map(|m| m.len()) }));
        }
        result.ok()
    }));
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
    #[cfg(any(test, feature = "reader-test-support"))]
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
    let mut vault = warm_vault
        .or_else(|| snapshot.as_ref().map(|snapshot| snapshot.vault()))
        .unwrap_or_else(|| {
            Vault::before_inventory(
                &intent.root,
                selected.iter().filter(|rel| !rel.is_empty()).cloned(),
            )
        });
    vault.root = intent.root.clone();
    drop(inventory_phase);
    let quick_open_inventory = vault.inventory_scanned.then(|| {
        quick_open_inventory.unwrap_or_else(|| {
            let _phase = opts
                .diagnostics
                .as_ref()
                .map(|trace| trace.phase("cached_quick_open_inventory"));
            okilum_core::quick_open::inventory(vault.notes.iter().cloned(), &vault.entries)
        })
    });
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
                                ));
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
        tree,
        quick_open_inventory,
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

#[cfg(all(feature = "reader-test-support", not(test)))]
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
    early_now: EarlyNow,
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
        early_now,
    )
}

/// The source bank of the last session, for a vault whose cache is usable.
fn load_source_bank(root: &Path, opts: &Opts) -> Option<okilum_core::vault::warm::Snapshot> {
    let base = reader_open::cache_path_for(root, opts).ok()?;
    validate_external_cache(&base, root).ok()?;
    load_source_bank_at(&base, root, opts)
}

fn load_source_bank_at(
    base: &Path,
    root: &Path,
    opts: &Opts,
) -> Option<okilum_core::vault::warm::Snapshot> {
    let _phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("reconcile_source_bank_load"));
    let loaded = okilum_core::vault::warm::Snapshot::load_checked(base, root);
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
}

#[cfg(all(feature = "reader-test-support", not(test)))]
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

#[cfg(all(feature = "reader-test-support", not(test)))]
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
        &|_| {},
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
    early_now: EarlyNow,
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
    let mut previous = if disk_search {
        previous.or_else(|| load_source_bank_at(&base, root, opts))
    } else {
        None
    };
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
        if !stats.graph_reused || !stats.affected.is_empty() || stats.read > 0 {
            early_now(&snapshot);
        }
        #[cfg(any(test, feature = "reader-test-support"))]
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
        let root_unavailable = published.network_root_unavailable();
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
    #[cfg(any(test, feature = "reader-test-support"))]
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
        #[cfg(any(test, feature = "reader-test-support"))]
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
    tree: Option<Box<reader_tree::Listing>>,
    quick_open_inventory: Option<Vec<okilum_core::vault::Note>>,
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

#[cfg(any(test, feature = "reader-test-support"))]
mod source_open_probe {
    use std::cell::Cell;

    thread_local! {
        static HELD: Cell<u32> = const { Cell::new(0) };
        static SHOWN_BEFORE_PREVIEW: Cell<bool> = const { Cell::new(false) };
        static UI_MS: Cell<f64> = const { Cell::new(f64::NAN) };
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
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

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn held() -> u32 {
        HELD.with(|held| held.get())
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn shown_before_preview() -> bool {
        SHOWN_BEFORE_PREVIEW.with(|shown| shown.get())
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn ui_ms() -> f64 {
        UI_MS.with(|ui_ms| ui_ms.get())
    }
}

impl Reader {
    pub(super) fn stage_document_content(
        &self,
        rel: &str,
        document: &prepared_links::PreparedDocument,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let configured = reader_plugins(
            self.vault_root.clone(),
            TextView::markdown("prepared-reader-configuration", ""),
            cx.entity().downgrade(),
            self.sel_format,
            Arc::default(),
            &self.pane.link_identities,
            !self.single_file
                && reader_features::enabled(reader_features::Feature::Agents, cx)
                && okilum_core::agent_imports::is_agent_document(rel),
        );
        let _phase = self.loading.as_ref().and_then(|load| {
            load.opts
                .diagnostics
                .as_ref()
                .map(|trace| trace.phase("text_state_stage"))
        });
        cx.new(|cx| {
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
        })
    }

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
        tree: Option<Box<reader_tree::Listing>>,
        quick_open_inventory: Option<Vec<okilum_core::vault::Note>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((rel, document)) = document else {
            // A terminal candidate result is not a publication. Keep every
            // field of the previously usable Reader, including its watcher.
            self.stop_loading("This folder contains no readable Markdown documents.", cx);
            drop(published);
            cx.notify();
            return;
        };
        let content = self.stage_document_content(&rel, &document, cx);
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
            tree,
            quick_open_inventory,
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
            #[cfg(any(test, feature = "reader-test-support"))]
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
            self.stop_loading(error, cx);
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
        self.tree_listing = pending
            .tree
            .map(|listing| (Arc::downgrade(&self.vault), listing));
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
        self.quick_open.inventory = pending.quick_open_inventory.map(Arc::new);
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
        crate::reader_instance::drop_window_flight_handle(self.reader_window, cx);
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
            #[cfg(any(test, feature = "reader-test-support"))]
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
        let opening = (pending.log.as_ref().map(|log| log.rel.clone()))
            .or_else(|| plain_file.clone())
            .unwrap_or_else(|| self.selected_file().to_owned());
        let first_link = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.landing.clone())
            .filter(|_| !preserve_document);
        if let Some(note) = self.pane.queued_open_note.take() {
            // The Retry stands for the note it repeats, not for another one that
            // was asked for meanwhile and replaces it once prepared (#4278).
            if note != opening && self.loading.as_ref().is_some_and(|load| load.opts.retry) {
                self.window_opened(None, cx);
            }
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
        // A preview can fail, or a queued note can take its place.
        let shown = self.selected_file() == opening;
        self.window_opened(shown.then_some(&opening), cx);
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
    /// Its stored place, or a still-pending landing that the user has not
    /// scrolled away from, remains authoritative.
    pub(super) fn retained_document_position(&self, cx: &App) -> reader_ui_state::Position {
        self.pane
            .navigation
            .pending_landing
            .filter(|_| {
                let navigation = &self.pane.query_navigation;
                !navigation.scrolled(&self.pane.content, cx)
            })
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
            .unwrap_or_else(|| self.pane.place(cx))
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
                            // An inventory update can resolve images while the user is
                            // navigating the same note. Keep its outline available at
                            // publication instead of briefly installing an empty one.
                            if !html
                                && document.canonical_source.is_some()
                                && document.canonical_source == previous_canonical
                            {
                                document.outline = Some(
                                    std::panic::catch_unwind(|| {
                                        crate::note_outline(&document.source)
                                    })
                                    .unwrap_or_else(|_| {
                                        diagnostic_error!("Note outline preparation panicked");
                                        Vec::new()
                                    }),
                                );
                            }
                            Ok(Some(document))
                        }
                    })
                    .await;
            // Keep the current list (and its scroll position) live until the
            // presentation of the same source is ready. In particular, a
            // heading clicked during preparation must win over the old top.
            let replacement = result
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .filter(|doc| !html && doc.outline.is_some() && doc.canonical_source.is_some());
            let staged = if let Some(document) = replacement {
                let staged = this
                    .update(cx, |this, cx| {
                        if !this.pane.owns(navigation)
                            || !this.pane.holds_navigation(navigation)
                            || this.pane.note_canonical_source != document.canonical_source
                            || this.pane.navigation.reconciliation_generation != reconciliation
                            || this.pane.editing.is_some()
                        {
                            return None;
                        }
                        let content = this.stage_document_content(&rel, document, cx);
                        let (signal, ready) = async_channel::bounded(1);
                        let observer = cx.observe(&content, move |_, state, cx| {
                            if state.read(cx).preparation_status().is_some() {
                                let _ = signal.try_send(());
                            }
                        });
                        let pending = content.read(cx).preparation_status().is_none();
                        Some((content, observer, pending.then_some(ready)))
                    })
                    .ok()
                    .flatten();
                if let Some((content, _observer, ready)) = staged {
                    if let Some(ready) = ready {
                        let _ = ready.recv().await;
                    }
                    Some(content)
                } else {
                    None
                }
            } else {
                None
            };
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
                    let source = result.as_ref().ok();
                    let stays =
                        this.home_page_stays(source.and_then(|doc| doc.canonical_source.as_ref()));
                    let request = prepared_links::DocumentRequest {
                        rel,
                        jump: None,
                        heading: None,
                        history_index: Some(this.pane.navigation.history_ix),
                        restore_position: (!stays).then_some(position),
                    };
                    // A watcher refresh updates the retained document, not the
                    // user's project surface. Explicit note navigation still leaves the dashboard.
                    let dashboard_visible = this.project_navigation.dashboard_visible;
                    if let Some(content) = staged {
                        this.accept_prepared_document_using(
                            request,
                            result,
                            Some(content),
                            window,
                            cx,
                        );
                        #[cfg(any(unix, windows))]
                        this.refresh_agent_proposals(cx);
                    } else {
                        this.accept_prepared_document(request, result, window, cx);
                    }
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
                if result.is_ok() {
                    okilum_shell_kit::storage_failure::saved("history");
                }
                if let Err(error) = result {
                    if okilum_shell_kit::storage_failure::report("history", &error) {
                        diagnostic_error!("Reading history could not be saved: {error:#}");
                        continue;
                    }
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

    fn stop_loading(&mut self, phase: impl Into<String>, cx: &mut Context<Self>) {
        if let Some(load) = &mut self.loading {
            load.phase = phase.into();
            load.active = false;
            load.opts.cache_lease = None;
            load.cancellation.cancel();
        }
        crate::reader_instance::drop_window_flight_handle(self.reader_window, cx);
    }

    pub(crate) fn cancel_loading(&mut self, cx: &mut Context<Self>) {
        if self.loading.as_ref().is_some_and(|l| l.active) {
            self.pane.pending_open_document = None;
            self.stop_loading("Preparation cancelled", cx);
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
        // A refresh keeps the shown Now rows until it has newer ones (#4107).
        self.workbench_current = false;
        if refresh.is_none() {
            self.workbench_ready = None;
        }
        let early_now = self.workbench_ready.is_none();
        self.workbench_pending = self.workbench_pending.wrapping_add(1);
        self.incremental_initializing = false;
        self.incremental_active = false;
        #[cfg(any(unix, windows))]
        {
            self.move_index = None;
        }
        if refresh.is_none() && self.loading.is_some() {
            reader_startup::unopened::loads_again(self.reader_window, cx);
        }
        // Supersession is not terminal session failure: the replacement still
        // owns the intent to publish. Explicit Cancel uses cancel_loading.
        if let Some(load) = &self.loading {
            load.cancellation.cancel();
            // Failed, cancelled or superseded: a later load is not how the
            // window opened, unless it is a Retry of the same one. A published
            // one has already been counted.
            if !opts.retry {
                self.window_opened(None, cx);
            }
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
        let logged = (self.loading.as_mut())
            .and_then(|load| load.failure.take())
            .map(|failure| failure.details);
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
            failure: None,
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
        let preloaded = !refresh_worker && preload::ready(&opts);
        // Folders open in a quick viewer's tree stay listed over a Retry.
        let browsed = (refresh_worker && self.single_file).then(|| self.quick_folders.clone());
        let live_navigation = refresh_worker.then(|| self.navigation_paths());
        let archive_cutover = refresh
            .as_ref()
            .is_some_and(okilum_core::Changes::archive_cutover);
        let executor = cx.background_executor().clone();
        cx.background_executor()
            .spawn(async move {
                let mut opts = opts;
                let mut prepared_root = None;
                opts.publication_vault = publication_vault;
                let result = async {
                    #[cfg(any(test, feature = "reader-test-support"))]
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
                    prepared_root = Some(root.clone());
                    cancel.check()?;
                    if prepare_preferences {
                        // First usable publication never waits for preference I/O.
                        // This is the existing worker, not a second scan/job.
                        #[cfg(any(test, feature = "reader-test-support"))]
                        if let Some(hold) = &opts.panel_preferences_hold {
                            let _ = hold.recv().await;
                        }
                        cancel.check()?;
                        #[cfg(any(test, feature = "reader-test-support"))]
                        let path = match &opts.panel_settings_override {
                            Some(path) => reader_layout::settings_path_at(&root, path.clone()),
                            None => reader_layout::settings_path(&root),
                        };
                        #[cfg(not(any(test, feature = "reader-test-support")))]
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
                        let own: std::collections::BTreeSet<String> = opts.note.as_deref()
                            .and_then(|note| Path::new(note).parent())
                            .into_iter().flat_map(|parent| parent.ancestors())
                            .map(okilum_core::vault::note_path)
                            .chain(std::iter::once(String::new())).collect();
                        let browsed = browsed.into_iter().flatten()
                            .filter(|folder| std::fs::read_dir(root.join(folder)).is_ok());
                        let folders: std::collections::BTreeSet<String> = own.iter().cloned().chain(browsed).collect();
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
                    let (rows, stop) = (send.clone(), cancel.clone());
                    let early = okilum_shell_text::now_workbench_ui::EarlyRows::new(
                        &root, executor, opts.diagnostics.clone(),
                        move || stop.check().is_ok(),
                        move |early| rows.try_send(Event::Now(early)).is_ok(),
                    );
                    let early_now = |snapshot: &_| {
                        if early_now {
                            early.build(snapshot);
                        }
                    };
                    let previous = if refresh_worker {
                        previous
                    } else {
                        previous.or_else(|| load_source_bank(&root, &opts))
                    };
                    if let Some(saved) = &previous {
                        early_now(saved);
                    }
                    #[cfg(any(test, feature = "reader-test-support"))]
                    if let Some(hold) = &opts.preparation_hold {
                        hold.recv()
                            .await
                            .map_err(|_| anyhow::anyhow!("Test hold closed"))?;
                        cancel.check()?;
                    }
                    let mut ready = prepare_rest_with_snapshot(&root, &opts, &cancel, &send, previous, &early_now)
                        .with_context(|| {
                            format!("Prepare vault {}", okilum_core::vault::display_path(&root))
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
                        let _ = send.send_blocking(failed(&opts, prepared_root.as_deref(), logged.as_deref(), &error));
                    }
                }
            })
            .detach();
        self.first_receiver = (!refresh_worker).then(|| FirstReceiver {
            generation,
            receive: receive.clone(),
            preloaded,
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
        // GPUI's test scheduler times out a blocking wait at random; tests
        // keep the asynchronous publication they were written against.
        if super::reader_window_state::unit_test_defaults(cx) {
            self.first_receiver = None;
            return;
        }
        // A vault still loading outlasts this wait on macOS: a link's window
        // stood 100 ms longer and drew its placeholder anyway (#3797).
        if cfg!(target_os = "macos")
            && self
                .loading
                .as_ref()
                .is_some_and(|load| !load.opts.single_file)
        {
            // Even a prepared note stays out of this draw and follows in the
            // next one: drawing it first made both later on an M4 (#4107).
            self.first_receiver = self.first_receiver.take().filter(|first| first.preloaded);
            return;
        }
        self.stage_first_within(FIRST_DOCUMENT_WAIT, window, cx);
    }

    /// The first draw is done. A prepared note that stayed out of it is
    /// published at the start of the next frame, after that frame's earlier
    /// callbacks: AppKit still orders the window in and activates the app
    /// then, and queued tasks wait ~90 ms for it (#4107).
    pub(crate) fn stage_first_after_draw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.first_receiver.is_none() {
            return;
        }
        let reader = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = reader.update(cx, |reader, cx| {
                reader.stage_first_within(PRELOADED_DOCUMENT_WAIT, window, cx);
            });
        });
    }

    fn stage_first_within(
        &mut self,
        wait: std::time::Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(FirstReceiver {
            generation,
            receive,
            ..
        }) = self.first_receiver.take()
        else {
            return;
        };
        // The queued delivery came first.
        if self.document_ready() || self.pane.pending_open_document.is_some() {
            return;
        }
        let started = std::time::Instant::now();
        let deadline = started + wait;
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
                tree,
                quick_open_inventory,
            } => {
                if let Some(trace) = &self.loading.as_ref().unwrap().opts.diagnostics {
                    trace.event("first_event_received", serde_json::json!({}));
                }
                self.loading.as_mut().unwrap().opts.cache_lease = cache_lease;
                self.stage_first_document(
                    intent,
                    vault,
                    document,
                    searcher,
                    published,
                    log,
                    path_moves,
                    tree,
                    quick_open_inventory,
                    window,
                    cx,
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
                    load.phase = LOCATION_UNAVAILABLE.into();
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
                let index_trace = self
                    .loading
                    .as_ref()
                    .and_then(|load| load.opts.diagnostics.clone());
                let (rows, accepted_rows) = async_channel::bounded(1);
                let index_task = cx.background_executor().spawn(async move {
                    let _phase = index_trace
                        .as_ref()
                        .map(|trace| trace.phase("ready_indexes_build"));
                    let tasks = reader_tasks::from_snapshot(&move_snapshot);
                    let projects =
                        Arc::new(okilum_core::projects::Index::from_snapshot(&move_snapshot));
                    let view_query = reader_view_query::load_index(&state_vault, &move_snapshot);
                    let workbench = reader_workbench::from_snapshot(
                        &move_snapshot,
                        &state_vault.root,
                        &view_query,
                    );
                    // Now does not wait for the slower update baseline (#4107).
                    let _ = rows.try_send(workbench);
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
                    (state, tasks, projects, view_query, sources, {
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
                    let accepted = |this: &Self| {
                        this.vault_root == index_root
                            && this.incremental_epoch == epoch
                            && this.loading.as_ref().map(|load| load.generation) == generation
                    };
                    if let Ok(workbench) = accepted_rows.recv().await {
                        let _ = this.update(cx, |this, cx| {
                            if accepted(this) {
                                this.publish_workbench(workbench, cx);
                            }
                        });
                    }
                    let (state, tasks, projects, view_query, sources, candidates) =
                        index_task.await;
                    let _ = this.update(cx, |this, cx| {
                        if accepted(this) {
                            this.tasks_index = Some(tasks);
                            this.projects = projects;
                            this.publish_view_query(view_query, cx);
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
            Event::Now(early) => self.show_early_workbench(early, cx),
            Event::Failed(mut failure, replaced_root) => {
                self.loading.as_mut().unwrap().active = false;
                let load = self.loading.as_mut().unwrap();
                load.replaced_root = replaced_root;
                if load.replaced_root.is_some() {
                    failure.summary = "Vault folder changed. Re-attach it to continue.".into();
                } else if load.network {
                    load.network_waiting = true;
                    failure = failure.of_loaded_network_vault();
                }
                load.fail(failure);
                load.opts.cache_lease = None;
                crate::reader_instance::drop_window_flight_handle(self.reader_window, cx);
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
            reader_startup::unopened::loads_again(self.reader_window, cx);
            let rebind = cx.background_executor().spawn(async move {
                let result = okilum_write_authority::Authority::rebind_replaced_root(&root);
                let result = result.map(drop);
                let result = result.map_err(|error| LoadFailure::reattaching(&root, error));
                (root, result)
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
                        Err(failure) => {
                            let load = this.loading.as_mut().unwrap();
                            load.fail(failure);
                            // The refusal names what to finish; the user may re-attach again.
                            load.replaced_root = Some(root);
                            let w = this.reader_window;
                            crate::reader_instance::drop_window_flight_handle(w, cx);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }
        let mut opts = load.opts.clone();
        if load.published && self.single_file && !load.active {
            // List the folder and watch it again: the watcher starts only with
            // a listing, so relisting alone would leave the error (#4348).
            opts.vault = Some(self.vault_root.clone());
            opts.open_path = None;
            opts.note = Some(self.pane.current_rel.clone()).filter(|note| !note.is_empty());
            opts.single_file = true;
            self.start_preparation(opts, Some(okilum_core::Changes::default()), window, cx);
        } else if load.published {
            self.refresh_inventory(okilum_core::Changes::default(), window, cx);
        } else {
            opts.retry = true;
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

    fn loading_phase(&self) -> Option<loading_ui::Phase> {
        self.loading
            .as_ref()
            .filter(|load| {
                if load.active {
                    load.show_progress || load.network_waiting
                } else {
                    load.phase != "Ready"
                }
            })
            .map(|load| loading_ui::Phase {
                active: load.active,
                warm: load.warm,
                network_waiting: load.network_waiting,
                phase: load.phase.clone(),
                details: load
                    .failure
                    .as_ref()
                    .filter(|failure| failure.summary == load.phase)
                    .map(|failure| failure.details.clone()),
                replaced_root: load.replaced_root.is_some(),
            })
    }

    pub(crate) fn render_loading(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // docs/design/reader.md §Status text: idle states say nothing; only
        // active loading and failures are visible.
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
        let rescan = self
            .loading
            .as_ref()
            .filter(|load| {
                !load.active
                    && !load.network_waiting
                    && (load.network
                        || load.limited_external_refresh
                        || load
                            .warnings
                            .iter()
                            .any(|warning| warning.operation.starts_with("watch vault")))
            })
            .map(|load| {
                load.network
                    && !load
                        .warnings
                        .iter()
                        .any(|warning| warning.operation.starts_with("watch vault"))
            });
        let cloud_pending = reader_diagnostics::cloud_status(self.vault.cloud_placeholders.len())
            .map(|status| {
                loading_ui::cloud_pending_row(
                    status,
                    cx,
                    #[cfg(target_os = "macos")]
                    Some(loading_ui::CloudDownloadProps {
                        active: self
                            .loading
                            .as_ref()
                            .and_then(|load| load.cloud_download.as_ref())
                            .is_some_and(|batch| batch.active),
                        tooltip: reader_icloud::KEEP_DOWNLOADED.into(),
                        on_download: Rc::new(
                            cx.listener(|this, _, _, cx| this.download_all_icloud(cx)),
                        ),
                    }),
                )
            });
        loading_ui::loading_toolbar_shell(
            cloud_pending,
            loading_ui::LoadingStatus {
                issue_count,
                warning_count,
                network_waiting,
                network_poll_unavailable,
                rescan,
                phase: self.loading_phase(),
                on_show_unreadable: Rc::new(cx.listener(|this, _, window, cx| {
                    this.show_unreadable_items(window, cx);
                })),
                on_rescan: Rc::new(cx.listener(|this, _, window, cx| {
                    this.refresh_inventory_with_read(
                        okilum_core::Changes::default(),
                        true,
                        window,
                        cx,
                    );
                })),
                on_cancel: Rc::new(cx.listener(|this, _, _, cx| this.cancel_loading(cx))),
                on_retry: Rc::new(
                    cx.listener(|this, _, window, cx| this.retry_loading(window, cx)),
                ),
            },
            cx,
        )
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
                                Some(format!("{}{error:#}", reader_toast::FOLDER_NOTICE).into());
                        }
                    }
                }
                if updated {
                    this.tree.refresh_from_vault(&root, &this.vault, None);
                    if let Some(path) = reveal.as_deref() {
                        if this.tree.reveal(path).is_some() {
                            if this
                                .tree
                                .cursor_index()
                                .map(|ix| &this.tree.rows[ix])
                                .is_some_and(|row| {
                                    row.kind == okilum_core::vault::EntryKind::Directory
                                        && !row.expanded
                                })
                            {
                                this.expand_tree_folder(path, true, cx);
                            }
                            if let Some(index) = this.tree.cursor_index() {
                                this.scroll_tree_to(index);
                            }
                        }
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
                #[cfg(any(test, feature = "reader-test-support"))]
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
                // A successful listing ends every occurrence for this folder.
                let mut errors = std::mem::take(&mut self.quick_folder_errors);
                if self.clear_window_notice(|shown| {
                    errors
                        .iter()
                        .any(|(folder, notice)| *folder == refresh.folder && shown == notice)
                }) {
                    cx.notify();
                }
                errors.retain(|(folder, _)| *folder != refresh.folder);
                self.quick_folder_errors = errors;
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
                let notice: reader_toast::Notice =
                    format!("{}{error:#}", reader_toast::FOLDER_NOTICE).into();
                // The new notice replaces the active pane's. Keep an older
                // occurrence only while the other pane still shows it.
                let other = self
                    .split
                    .as_ref()
                    .and_then(|split| split.other.notice.as_ref());
                self.quick_folder_errors
                    .retain(|(_, notice)| Some(notice) == other);
                self.quick_folder_errors
                    .push((refresh.folder, notice.clone()));
                self.link_notice = Some(notice);
                cx.notify();
            }
        }
    }
}
