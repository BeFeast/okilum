//! Explicit duplicate windows share one watcher, mutable graph baseline and
//! search index. Workers belong to the session, so closing a window cannot
//! abandon an in-flight batch or its watcher.
use super::*;
use std::sync::Mutex;

type Baseline = okilum_core::vault::warm::incremental::State;

#[derive(Clone)]
struct Published {
    vault: Arc<Vault>,
    searcher: Arc<Searcher>,
    tasks: Arc<okilum_core::tasks::Index>,
    view_query: Option<reader_view_query::Index>,
    workbench: Arc<okilum_core::workbench::Index>,
    #[cfg(any(unix, windows))]
    candidates: Option<Arc<okilum_core::link_rewrite::CandidateIndex>>,
    titles: Arc<std::collections::HashMap<String, String>>,
    version: u64,
    service_version: u64,
    sources: Arc<reader_publication::Sources>,
    reconciled: bool,
    path_moves: reader_path_moves::Plan,
    warnings: Vec<okilum_core::vault::UnreadableEntry>,
    network: bool,
    limited_external_refresh: bool,
}

pub(crate) struct Session {
    published: Published,
    outside_notes: Option<OutsideNoteSnapshot>,
    state: Option<Baseline>,
    watcher: Option<VaultWatcher>,
    network_poll_unavailable: bool,
    pending: okilum_core::Changes,
    busy: bool,
    reload: bool,
    force_source_read: bool,
    reload_owner: Option<WeakEntity<Reader>>,
    index: Option<PathBuf>,
    // Pin the cache for every window and all outstanding workers.
    lease: Option<Arc<reader_cache::Lease>>,
    #[cfg(any(test, feature = "reader-test-support"))]
    pub(crate) hold: Option<async_channel::Receiver<()>>,
}

pub(crate) type Shared = Arc<Mutex<Session>>;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) fn with_worker_baseline_detached(session: &Shared, f: impl FnOnce()) {
    let state = session
        .lock()
        .unwrap()
        .state
        .take()
        .expect("published baseline");
    f();
    session.lock().unwrap().state = Some(state);
}

fn merge(into: &mut okilum_core::Changes, changes: okilum_core::Changes) {
    into.metadata.extend(changes.metadata);
    into.changed.extend(changes.changed);
    into.removed.extend(changes.removed);
    into.directories.extend(changes.directories);
    into.rescan |= changes.rescan;
    into.language_policy |= changes.language_policy;
}

impl Reader {
    pub(crate) fn share_session(&mut self) -> Option<Shared> {
        if let Some(session) = &self.shared_session {
            return Some(session.clone());
        }
        if self.single_file
            || self.loading.as_ref().is_some_and(|load| load.active)
            || self.watcher_poll_active
            || self.incremental_active
            || self.incremental_initializing
        {
            return None;
        }
        let searcher = self.searcher.clone()?;
        let state = self.incremental_state.take()?;
        let session = Arc::new(Mutex::new(Session {
            published: Published {
                network: self.loading.as_ref().is_some_and(|load| load.network),
                limited_external_refresh: self
                    .loading
                    .as_ref()
                    .is_some_and(|load| load.limited_external_refresh),
                vault: self.vault.clone(),
                searcher,
                tasks: self.tasks_index.clone().unwrap_or_default(),
                view_query: self.view_query_index.clone(),
                workbench: self.workbench.clone(),
                #[cfg(any(unix, windows))]
                candidates: self.move_index.clone(),
                titles: self.backlink_titles.clone(),
                version: 1,
                service_version: 0,
                sources: Arc::default(),
                reconciled: false,
                path_moves: Default::default(),
                warnings: self
                    .loading
                    .as_ref()
                    .map(|load| load.warnings.clone())
                    .unwrap_or_default(),
            },
            state: Some(state),
            outside_notes: self.outside_notes.clone(),
            watcher: self.watcher.take(),
            network_poll_unavailable: self
                .loading
                .as_ref()
                .is_some_and(|load| load.network_poll_unavailable),
            pending: std::mem::take(&mut self.deferred_vault_changes),
            busy: false,
            reload: false,
            force_source_read: false,
            reload_owner: None,
            index: self.index_dir.clone(),
            lease: self.cache_lease.clone(),
            #[cfg(any(test, feature = "reader-test-support"))]
            hold: None,
        }));
        self.shared_version = 1;
        self.shared_session = Some(session.clone());
        Some(session)
    }

    pub(crate) fn attach_session(
        &mut self,
        session: Shared,
        (note, landing): (String, Option<okilum_core::deep_link::Position>),
        explicit_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        {
            let shared = session.lock().unwrap();
            self.vault_root = shared.published.vault.root.clone();
            self.index_dir = shared.index.clone();
            self.cache_lease = shared.lease.clone();
            self.outside_notes = shared.outside_notes.clone();
        }
        self.shared_session = Some(session);
        self.sync_shared_session(window, cx);
        // Preserve explicit intent through the shared-session restore lifecycle.
        if let Some(load) = &mut self.loading {
            load.opts.note = Some(note.clone());
        }
        reader_open::register(cx.entity().downgrade(), self.vault_root.clone(), cx);
        if let Some(landing) = landing {
            self.open_link(&note, landing, window, cx);
        } else if explicit_selection {
            self.open_selected_note(&note, None, None, window, cx);
        } else {
            self.open_note(&note, None, window, cx);
        }
        // Markdown restores after asynchronous publication; previews/empty views
        // are ready synchronously. The store restore is idempotent per root.
        if note.is_empty() || self.pane.file_preview.is_some() {
            self.window_opened(Some(self.selected_file()), cx);
            self.restore_ui_state(window, cx);
        }
    }

    fn sync_shared_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.shared_session else {
            return;
        };
        let published = {
            let shared = session.lock().unwrap();
            if self.shared_version == shared.published.version {
                return;
            }
            shared.published.clone()
        };
        let publish_started = std::time::Instant::now();
        if self.shared_service_version != published.service_version {
            self.shared_service_version = published.service_version;
            self.refresh_service_metadata(window, cx);
        }
        #[cfg(any(test, feature = "reader-test-support"))]
        let _work = reader_editor::work::scope();
        if self.loading.is_none() {
            self.loading = Some(reader_loading::Loading {
                #[cfg(any(target_os = "macos", test))]
                cloud_download: None,
                generation: 0,
                cancellation: Default::default(),
                phase: "Ready".into(),
                active: false,
                published: true,
                warm: true,
                show_progress: false,
                warm_progress_scheduled: false,
                opts: Opts {
                    vault: Some(self.vault_root.clone()),
                    index_dir: self.index_dir.clone(),
                    session_directory: self.session_directory.clone(),
                    ..Default::default()
                },
                warnings: Vec::new(),
                network: false,
                limited_external_refresh: false,
                network_waiting: false,
                network_poll_unavailable: false,
                progress_revision: 0,
                replaced_root: None,
                failure: None,
            });
        }
        if let Some(load) = self.loading.as_mut().filter(|load| !load.active) {
            load.network = published.network;
            load.limited_external_refresh = published.limited_external_refresh;
            load.warnings = published.warnings;
        }
        self.source_publication_epoch = self.source_publication_epoch.wrapping_add(1);
        let previous_version = self.shared_version;
        self.shared_version = published.version;
        let graph_changed = !Arc::ptr_eq(&self.vault, &published.vault)
            || self.vault_publication_revision != published.vault.publication_identity();
        self.vault_publication_revision = published.vault.publication_identity();
        self.vault = published.vault;
        self.searcher = Some(published.searcher);
        self.tasks_index = Some(published.tasks);
        if let Some(view_query) = published.view_query {
            self.publish_view_query(view_query, cx);
        }
        self.publish_workbench(published.workbench, cx);
        #[cfg(any(unix, windows))]
        {
            self.move_index = published.candidates;
            self.reminder_tick(cx);
        }
        self.set_backlinks(self.vault.backlinks(self.selected_file()), false);
        self.quick_open.inventory = Some(Arc::new(self.vault.notes.clone()));
        self.sync_tree();
        self.backlink_titles = published.titles.clone();
        reader_drawing::invalidate(&self.vault_root, cx);
        self.invalidate_links();
        self.sync_layout_search(window, cx);
        self.refresh_quick_open(cx);
        let source = published.sources.get(&self.pane.current_rel);
        let source_changed =
            published.reconciled || source.is_some_and(|source| source.version > previous_version);
        if !self.apply_live_moves(&published.path_moves, window, cx)
            && !self.pane.current_rel.is_empty()
            && (source_changed || graph_changed)
        {
            self.reconcile_source_publication(
                published.sources.get(&self.pane.current_rel),
                graph_changed,
                window,
                cx,
            );
        }
        self.refresh_link_preparation(cx);
        if graph_changed {
            self.refresh_link_complete(window, cx);
        }
        if let Some(trace) = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.diagnostics.as_ref())
        {
            trace.event("shared_ui_publish", serde_json::json!({"duration_ms":publish_started.elapsed().as_secs_f64()*1000.,"version":self.shared_version}));
        }
        cx.notify();
    }

    pub(crate) fn publish_shared_ready(
        &mut self,
        sources: Arc<reader_publication::Sources>,
        path_moves: reader_path_moves::Plan,
    ) {
        let Some(session) = &self.shared_session else {
            return;
        };
        let Some(state) = self.incremental_state.take() else {
            return;
        };
        let Some(searcher) = self.searcher.clone() else {
            return;
        };
        let mut shared = session.lock().unwrap();
        shared.state = Some(state);
        shared.watcher = self.watcher.take();
        shared.network_poll_unavailable = false;
        shared.published = Published {
            network: self.loading.as_ref().is_some_and(|load| load.network),
            limited_external_refresh: self
                .loading
                .as_ref()
                .is_some_and(|load| load.limited_external_refresh),
            vault: self.vault.clone(),
            searcher,
            tasks: self.tasks_index.clone().unwrap_or_default(),
            view_query: self.view_query_index.clone(),
            workbench: self.workbench.clone(),
            #[cfg(any(unix, windows))]
            candidates: self.move_index.clone(),
            titles: self.backlink_titles.clone(),
            version: shared.published.version.wrapping_add(1),
            service_version: shared.published.service_version,
            sources,
            reconciled: true,
            path_moves,
            warnings: self
                .loading
                .as_ref()
                .map(|load| load.warnings.clone())
                .unwrap_or_default(),
        };
        shared.busy = false;
        shared.reload = false;
        shared.reload_owner = None;
        self.shared_version = shared.published.version;
    }

    pub(crate) fn finish_shared_refresh_error(&mut self) {
        if let Some(session) = &self.shared_session {
            let mut shared = session.lock().unwrap();
            shared.busy = false;
            shared.reload = false;
            shared.reload_owner = None;
        }
    }

    pub(crate) fn queue_shared_reconcile(
        &mut self,
        changes: okilum_core::Changes,
        force_source_read: bool,
    ) {
        let mut shared = self.shared_session.as_ref().unwrap().lock().unwrap();
        merge(&mut shared.pending, changes);
        shared.pending.rescan = true;
        shared.force_source_read |= force_source_read;
    }

    pub(crate) fn poll_shared_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_shared_session(window, cx);
        let session = self.shared_session.as_ref().unwrap().clone();
        let mut shared = session.lock().unwrap();
        self.update_network_poll_availability(shared.network_poll_unavailable, cx);
        merge(
            &mut shared.pending,
            std::mem::take(&mut self.deferred_vault_changes),
        );
        if let Some(owner) = &shared.reload_owner {
            let alive = if owner.entity_id() == cx.entity_id() {
                self.loading.as_ref().is_some_and(|load| load.active)
                    || self.incremental_initializing
            } else {
                owner.upgrade().is_some_and(|reader| {
                    let reader = reader.read(cx);
                    cx.windows().contains(&reader.reader_window)
                        && (reader.loading.as_ref().is_some_and(|load| load.active)
                            || reader.incremental_initializing)
                })
            };
            if !alive {
                shared.busy = false;
                shared.reload = true;
                shared.reload_owner = None;
            }
        }
        if shared.busy {
            return;
        }
        if shared.reload || shared.pending.rescan {
            shared.busy = true;
            shared.reload_owner = Some(cx.entity().downgrade());
            if !shared.pending.metadata.is_empty() {
                shared.published.service_version = shared.published.service_version.wrapping_add(1);
                shared.published.version = shared.published.version.wrapping_add(1);
            }
            let pending = std::mem::take(&mut shared.pending);
            let force_source_read = std::mem::take(&mut shared.force_source_read);
            drop(shared);
            self.refresh_inventory_unshared(
                okilum_core::Changes {
                    rescan: true,
                    ..pending
                },
                force_source_read,
                window,
                cx,
            );
            return;
        }
        let Some(mut state) = shared.state.take() else {
            return;
        };
        let mut watcher = shared.watcher.take();
        let mut changes = std::mem::take(&mut shared.pending);
        let previous = shared.published.clone();
        let navigation = self.navigation_paths();
        let state_directory = self.session_directory.clone();
        let index = shared.index.clone();
        #[cfg(any(test, feature = "reader-test-support"))]
        let hold = shared.hold.take();
        shared.busy = true;
        drop(shared);
        cx.background_executor()
            .spawn(async move {
                #[cfg(any(test, feature = "reader-test-support"))]
                if let Some(hold) = hold {
                    let _ = hold.recv().await;
                }
                if let Some(observed) = watcher.as_mut().and_then(VaultWatcher::poll) {
                    merge(&mut changes, observed);
                }
                let poll_unavailable = watcher
                    .as_ref()
                    .and_then(VaultWatcher::polling_status)
                    .is_some_and(|status| status.unavailable);
                let result = if changes.is_empty() {
                    Ok(None)
                } else if changes.rescan || changes.bulk_topology() {
                    Err(anyhow::anyhow!("Vault topology needs reconciliation"))
                } else {
                    update(
                        &mut state,
                        previous,
                        &changes,
                        index.as_deref(),
                        state_directory.as_deref(),
                        navigation,
                    )
                    .map(Some)
                };
                let mut shared = session.lock().unwrap();
                shared.watcher = watcher;
                shared.network_poll_unavailable = poll_unavailable;
                shared.state = Some(state);
                match result {
                    Ok(Some(mut published)) => {
                        published.version = shared.published.version.wrapping_add(1);
                        shared.published = published;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        diagnostic_error!("Shared vault needs reconciliation: {error:#}");
                        shared.reload = true;
                        merge(&mut shared.pending, changes);
                    }
                }
                shared.busy = false;
            })
            .detach();
    }
}

fn update(
    state: &mut Baseline,
    mut published: Published,
    changes: &okilum_core::Changes,
    index: Option<&Path>,
    state_directory: Option<&Path>,
    navigation: Vec<String>,
) -> anyhow::Result<Published> {
    published.path_moves = Default::default();
    if !changes.metadata.is_empty() {
        published.service_version = published.service_version.wrapping_add(1);
        if changes.notes_empty() {
            return Ok(published);
        }
    }
    let mut note_changes = changes.clone();
    note_changes.metadata.clear();
    let batch = state.apply(&note_changes, &mut |_, _| Ok(()))?;
    if batch.topology_changed || changes.archive_cutover() {
        published.path_moves = reader_path_moves::live_plan(
            &state.vault,
            state_directory,
            navigation,
            changes.archive_cutover(),
        );
    }
    let view_query = reader_view_query::update_index(
        published.view_query.take(),
        &state.vault,
        &state.snapshot,
        &batch,
        &note_changes,
    );
    published.reconciled = false;
    let mut tasks = (*published.tasks).clone();
    for path in &batch.removed {
        tasks.remove(path);
        Arc::make_mut(&mut published.titles).remove(path);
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
            Arc::make_mut(&mut published.titles).insert(
                path.clone(),
                display_title_source(&raw).unwrap_or_else(|| title.clone()),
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
        if !published.searcher.is_session() {
            // Under the cache, not the system temp folder (#933).
            let forked = match index {
                Some(index) => published.searcher.fork_session_in(&index.join("sessions")),
                None => published.searcher.fork_session(),
            };
            published.searcher =
                Arc::new(forked.map_err(|error| error.context("Fork the search session"))?);
        }
        published
            .searcher
            .update_snapshot_batch(&state.vault, &documents, &removed)?;
    }
    // Cache failures never discard a valid in-memory update. Startup validates
    // the canonical source revisions before reusing an older checkpoint.
    if let Some(index) = index {
        if let Err(error) = persist(
            state,
            &published.searcher,
            index,
            !batch.affected.is_empty(),
        ) {
            diagnostic_error!("Shared vault cache checkpoint failed: {error:#}");
        }
    }
    if !published.vault.publish_semantics(&state.vault) {
        published.vault = Arc::new(state.vault.clone());
    }
    let sources = Arc::make_mut(&mut published.sources);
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
            sources.insert(
                path.clone(),
                reader_publication::Source::new(raw, verified, published.version.wrapping_add(1)),
            );
        }
    }
    published.tasks = Arc::new(tasks);
    let mut workbench = (*published.workbench).clone();
    reader_workbench::update_index(
        &mut workbench,
        &state.snapshot,
        &view_query,
        &batch.removed,
        &batch.changed,
    );
    published.workbench = Arc::new(workbench);
    published.view_query = Some(view_query);
    #[cfg(any(unix, windows))]
    {
        published.candidates = Some(state.candidates.clone());
    }
    Ok(published)
}

fn persist(
    state: &mut Baseline,
    searcher: &Searcher,
    index: &Path,
    search_changed: bool,
) -> anyhow::Result<()> {
    reader_loading::validate_external_cache(index, &state.vault.root)?;
    if search_changed {
        use sha2::{Digest, Sha256};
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

#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) fn has_native_watcher(session: &Shared) -> bool {
    session.lock().unwrap().watcher.is_some()
}
