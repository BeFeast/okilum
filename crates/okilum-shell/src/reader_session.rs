//! Explicit duplicate windows share one watcher, mutable graph baseline and
//! search index. Workers belong to the session, so closing a window cannot
//! abandon an in-flight batch or its watcher.
use super::*;
use okilum_shell_kit::reader_session::{merge_changes, persist_checkpoint, PublishedNotes};
use std::sync::Mutex;

type Baseline = okilum_core::vault::warm::incremental::State;

#[derive(Clone)]
struct Published {
    notes: PublishedNotes,
    view_query: Option<reader_view_query::Index>,
    workbench: Arc<okilum_core::workbench::Index>,
    #[cfg(any(unix, windows))]
    candidates: Option<Arc<okilum_core::link_rewrite::CandidateIndex>>,
    version: u64,
    service_version: u64,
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
                notes: PublishedNotes {
                    vault: self.vault.clone(),
                    searcher,
                    tasks: self.tasks_index.clone().unwrap_or_default(),
                    titles: self.backlink_titles.clone(),
                    sources: Arc::default(),
                },
                view_query: self.view_query_index.clone(),
                workbench: self.workbench.clone(),
                #[cfg(any(unix, windows))]
                candidates: self.move_index.clone(),
                version: 1,
                service_version: 0,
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
            self.vault_root = shared.published.notes.vault.root.clone();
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
        let graph_changed = !Arc::ptr_eq(&self.vault, &published.notes.vault)
            || self.vault_publication_revision != published.notes.vault.publication_identity();
        self.vault_publication_revision = published.notes.vault.publication_identity();
        self.vault = published.notes.vault;
        self.searcher = Some(published.notes.searcher);
        self.tasks_index = Some(published.notes.tasks);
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
        self.backlink_titles = published.notes.titles.clone();
        reader_drawing::invalidate(&self.vault_root, cx);
        self.invalidate_links();
        self.sync_layout_search(window, cx);
        self.refresh_quick_open(cx);
        let source = published.notes.sources.get(&self.pane.current_rel);
        let source_changed =
            published.reconciled || source.is_some_and(|source| source.version > previous_version);
        if !self.apply_live_moves(&published.path_moves, window, cx)
            && !self.pane.current_rel.is_empty()
            && (source_changed || graph_changed)
        {
            self.reconcile_source_publication(
                published.notes.sources.get(&self.pane.current_rel),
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
            notes: PublishedNotes {
                vault: self.vault.clone(),
                searcher,
                tasks: self.tasks_index.clone().unwrap_or_default(),
                titles: self.backlink_titles.clone(),
                sources,
            },
            view_query: self.view_query_index.clone(),
            workbench: self.workbench.clone(),
            #[cfg(any(unix, windows))]
            candidates: self.move_index.clone(),
            version: shared.published.version.wrapping_add(1),
            service_version: shared.published.service_version,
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
        merge_changes(&mut shared.pending, changes);
        shared.pending.rescan = true;
        shared.force_source_read |= force_source_read;
    }

    pub(crate) fn poll_shared_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_shared_session(window, cx);
        let session = self.shared_session.as_ref().unwrap().clone();
        let mut shared = session.lock().unwrap();
        self.update_network_poll_availability(shared.network_poll_unavailable, cx);
        merge_changes(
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
                    merge_changes(&mut changes, observed);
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
                        merge_changes(&mut shared.pending, changes);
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
    published.notes.update_indexes(state, &batch, index)?;
    // Cache failures never discard a valid in-memory update. Startup validates
    // the canonical source revisions before reusing an older checkpoint.
    if let Some(index) = index {
        let checkpoint = reader_loading::validate_external_cache(index, &state.vault.root)
            .and_then(|()| {
                persist_checkpoint(
                    state,
                    &published.notes.searcher,
                    index,
                    !batch.affected.is_empty(),
                )
            });
        if let Err(error) = checkpoint {
            diagnostic_error!("Shared vault cache checkpoint failed: {error:#}");
        }
    }
    published
        .notes
        .publish_sources(state, &batch, published.version.wrapping_add(1));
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

#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) fn has_native_watcher(session: &Shared) -> bool {
    session.lock().unwrap().watcher.is_some()
}
