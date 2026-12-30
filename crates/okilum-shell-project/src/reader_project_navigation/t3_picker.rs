//! Owns one live directory for the app's selected T3 connection.
use super::*;
use okilum_t3::projects::{
    catalog,
    picker::T3Entry,
    portfolio::{self, Portfolio},
};
use okilum_t3::stream::{CancelSubscription, StreamError};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

mod dashboard;
mod linked;
mod manager;
mod reading;
#[cfg(test)]
mod snapshot_tests;
pub use dashboard::{
    close_t3_dashboard_chat, has_t3_dashboard_manager, hides_t3_dashboard_manager,
    inbox_manager_button, note_t3_dashboard_rules_saved, open_t3_dashboard_topic,
    open_t3_project_in_desktop, render_t3_dashboard, render_t3_dashboard_manager,
    reset_t3_dashboard, sync_t3_dashboard_manager, sync_t3_dashboard_vault, viewing_t3_dashboard,
};

/// Why [`picker_origin`] has no T3 to read, as opposed to a failed read.
const NO_CONNECTION: &str = "Choose a T3 connection in Settings";

#[derive(Default, PartialEq)]
struct Snapshot {
    entries: Vec<T3Entry>,
    projects: BTreeMap<String, okilum_t3::Project>,
    local_managers: BTreeSet<String>,
    manager_bindings: manager::Bindings,
    threads: BTreeMap<String, okilum_t3::stream::shell::Thread>,
}

#[derive(Default)]
pub struct Directory {
    pub entries: Vec<T3Entry>,
    pub error: Option<String>,
    pub active_id: Option<String>,
    active_origin: Option<String>,
    // The root keeps its vault dashboard while the T3 directory is offline.
    vault_dashboard: Option<T3Entry>,
    active_vault_dashboard: bool,
    /// The name of the vault's Пульт when `.okilum/vault.json` sets
    /// `start.dashboard` (#3582): the title bar, Projects and Quick Open
    /// offer it only then.
    pub start_dashboard: Option<String>,
    portfolio: Option<Portfolio>,
    portfolio_loaded: bool,
    portfolio_invalid: bool,
    manager_drafts: dashboard::ManagerDrafts,
    portfolio_load: Option<Task<()>>,
    portfolio_entries: Option<Vec<T3Entry>>,
    selected_portfolio_folder: Option<T3Entry>,
    folder_manager_entry: Option<T3Entry>,
    folder_manager_error: Option<&'static str>,
    projects: BTreeMap<String, okilum_t3::Project>,
    local_managers: BTreeSet<String>,
    manager_bindings: manager::Bindings,
    threads: BTreeMap<String, okilum_t3::stream::shell::Thread>,
    client: Option<Arc<okilum_t3::stream::NativeClient>>,
    identity: Option<okilum_t3::ServerIdentity>,
    dashboard: dashboard::Dashboard,
    topic_replies: Option<Entity<dashboard::TopicReplies>>,
    topic_replies_observation: Option<Subscription>,
    /// A control-plane topic link that arrived before the project list.
    pending_topic: Option<String>,
    rules_reread: dashboard::RulesReread,
    linked: BTreeMap<String, linked::Machine>,
    linked_discovery_error: Option<String>,
    linked_loading: bool,
    /// Linked computers whose first read on this connection still runs.
    linked_pending: BTreeSet<String>,
    shell_loaded: bool,
    /// The current connection has read all threads once. `threads` itself also
    /// holds the rows of the connection before it (#4266).
    threads_read: bool,
    /// The last attempt to read the primary T3's projects or threads failed.
    threads_failed: bool,
    /// Projects of the primary T3 whose thread list could not be read, by
    /// T3's project id. The rows known from before stay in `threads`.
    thread_errors: BTreeMap<String, String>,
    linked_retry: Option<futures::channel::mpsc::Sender<()>>,
    linked_worker: Option<Task<()>>,
    pub loading: bool,
    epoch: u64,
    worker: Option<Task<()>>,
    finished: bool,
    origin: Option<String>,
    gateway: Option<(String, Arc<dyn okilum_t3::ManagerGateway>)>,
    connection_changes: Option<Subscription>,
    #[cfg(native_manager)]
    pairing_changes: Option<Subscription>,
    cancel: Option<CancelSubscription>,
}

impl Directory {
    /// The vault's Пульт is on screen.
    pub fn viewing_vault_dashboard(&self) -> bool {
        self.active_vault_dashboard && self.active_id.is_some()
    }

    pub fn active_workspace_view(
        &self,
        name: &str,
    ) -> Option<okilum_shell_kit::reader_ui_state::WorkspaceView> {
        use okilum_shell_kit::reader_ui_state::WorkspaceView;
        self.active_id.as_ref().map(|id| {
            if self.active_vault_dashboard {
                WorkspaceView::VaultDashboard { name: name.into() }
            } else {
                WorkspaceView::T3Project {
                    id: id.clone(),
                    origin: self.active_origin.clone(),
                }
            }
        })
    }

    pub fn workspace_project_available(
        &self,
        id: &str,
        origin: Option<&str>,
        vault: &Path,
    ) -> bool {
        self.origin.as_deref() == origin
            && self
                .entry(id)
                .is_some_and(|entry| entry.vault_root.as_deref().is_none_or(|root| root == vault))
    }

    pub fn uses_local_manager(&self) -> bool {
        self.active_id.as_ref().is_none_or(|id| {
            (self.portfolio_loaded || self.portfolio_load.is_none())
                && self.local_managers.contains(id)
                && self
                    .entry(id)
                    .is_some_and(|entry| matches!(self.portfolio_manager(entry), Ok(None)))
        })
    }

    pub fn gateway_for(&self, project: &Project) -> Option<Arc<dyn okilum_t3::ManagerGateway>> {
        let id = project.appearance.executor_project.as_ref()?;
        let (alias, gateway) = self.gateway.as_ref()?;
        (project.environment.as_ref() == Some(alias)
            && self.entries.iter().any(|entry| &entry.id == id))
        .then(|| gateway.clone())
    }

    pub fn stop(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.worker.take();
        self.linked_worker.take();
        self.linked_retry.take();
        self.linked.clear();
        self.linked_discovery_error = None;
        self.linked_loading = false;
        self.linked_pending.clear();
        self.shell_loaded = false;
        self.folder_manager_entry = None;
        self.folder_manager_error = None;
        self.gateway = None;
        self.client = None;
        self.identity = None;
        self.portfolio_load.take();
        self.dashboard = Default::default();
        self.topic_replies = None;
        self.topic_replies_observation = None;
        self.clear_activity();
        self.loading = false;
    }

    /// Stops the T3 connection but keeps what the dashboard read from the
    /// vault and the rows of every computer: a reconnect must not blank its
    /// cards (#4233, #4266). They count as unread until the new read is in.
    fn stop_for_reconnect(&mut self) {
        let vault = std::mem::take(&mut self.dashboard).vault_part();
        let mut linked = std::mem::take(&mut self.linked);
        for machine in linked.values_mut() {
            machine.stop_loading();
        }
        self.stop();
        self.dashboard = vault;
        self.linked_pending = linked.keys().cloned().collect();
        self.linked = linked;
    }

    /// Drops every row of the connected T3 and its linked computers, before
    /// another server, or none, is read.
    fn forget_server(&mut self) {
        self.origin = None;
        self.entries.clear();
        self.projects.clear();
        self.local_managers.clear();
        self.manager_bindings.clear();
        self.threads.clear();
        self.thread_errors.clear();
        self.threads_read = false;
        self.threads_failed = false;
        self.linked.clear();
        self.linked_pending.clear();
        self.linked_discovery_error = None;
        // The vault's Пульт stays open without its T3 project.
        if self.active_vault_dashboard && self.active_id.is_some() {
            self.active_id = Some(VAULT_DASHBOARD_ID.to_owned());
        }
    }

    /// The known threads of `projects`, to show until they are read again.
    fn known_threads(
        &self,
        projects: &BTreeMap<String, okilum_t3::Project>,
    ) -> BTreeMap<String, okilum_t3::stream::shell::Thread> {
        self.threads
            .iter()
            .filter(|(_, thread)| {
                projects
                    .get(&thread.project_id)
                    .is_some_and(catalog::visible)
            })
            .map(|(id, thread)| (id.clone(), thread.clone()))
            .collect()
    }

    fn clear_activity(&mut self) {
        for entry in &mut self.entries {
            entry.activity = Default::default();
        }
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn resume_t3_picker_after_pairing<H: Host>(host: &mut H, cx: &mut Context<H>) {
    // Restoring a Manager panel also emits NativeConnected. Leave an
    // existing picker stream alone when the user selects a project.
    if host.navigation().t3.finished {
        ensure_t3_picker(host, cx);
    }
}

fn restart_t3_picker<H: Host>(host: &mut H, cx: &mut Context<H>) {
    if host.navigation().t3.worker.is_some() {
        host.navigation_mut().t3.stop_for_reconnect();
        ensure_t3_picker(host, cx);
    }
}

pub(super) fn retry_t3_picker<H: Host>(host: &mut H, cx: &mut Context<H>) {
    host.navigation_mut().t3.stop_for_reconnect();
    dashboard::retry_vault(host, cx);
    ensure_t3_picker(host, cx);
}

pub fn ensure_t3_picker<H: Host>(host: &mut H, cx: &mut Context<H>) {
    if host.is_single_file() || !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    load_portfolio(host, cx);
    if host.navigation().t3.worker.is_some() && !host.navigation().t3.finished {
        return;
    }
    if host.navigation().t3.connection_changes.is_none() {
        host.navigation_mut().t3.connection_changes = Some(
            cx.observe_global::<reader_t3_settings::Connection>(|host: &mut H, cx| {
                let chosen = &cx.global::<reader_t3_settings::Connection>().origin;
                let directory = &mut host.navigation_mut().t3;
                if chosen.is_some() && *chosen != directory.origin {
                    directory.forget_server();
                }
                restart_t3_picker(host, cx);
            }),
        );
    }
    #[cfg(native_manager)]
    if host.navigation().t3.pairing_changes.is_none() {
        host.navigation_mut().t3.pairing_changes = Some(
            reader_t3_settings::manager::observe_pairing(cx, |host: &mut H, origin, cx| {
                if host.navigation().t3.origin.as_deref() == Some(origin) {
                    restart_t3_picker(host, cx);
                }
            }),
        );
    }
    {
        let t3 = &mut host.navigation_mut().t3;
        t3.finished = false;
        // A new worker reads everything again: until then nothing is known to
        // be complete.
        t3.threads_read = false;
        t3.threads_failed = false;
        t3.thread_errors.clear();
        t3.loading = t3.entries.is_empty();
    }
    sync_projects_picker(host, cx);
    let epoch = host.navigation().t3.epoch;
    let vault = host.vault_root().to_path_buf();
    let state = host.session_directory().map(Path::to_path_buf);
    let open_vaults = host.open_vault_roots(cx);
    let access = reader_features::access(reader_features::Feature::Agents, cx);
    let worker = cx.spawn(async move |this, cx| {
        let origin_state = state.clone();
        let origin = cx
            .background_executor()
            .spawn(async move { picker_origin(origin_state.as_deref()) })
            .await;
        let result: anyhow::Result<()> = async {
            let environment = match origin {
                Ok(environment) => environment,
                Err(error) => {
                    this.update(cx, |host, _| {
                        let directory = &mut host.navigation_mut().t3;
                        if directory.epoch == epoch && error.to_string() == NO_CONNECTION {
                            directory.forget_server();
                        }
                    })?;
                    return Err(error);
                }
            };
            this.update(cx, |host, cx| {
                let changed = {
                    let directory = &mut host.navigation_mut().t3;
                    if directory.epoch == epoch
                        && directory.origin.as_ref() != Some(&environment.origin())
                    {
                        directory.forget_server();
                        directory.origin = Some(environment.origin());
                        directory.loading = true;
                        true
                    } else {
                        false
                    }
                };
                let directory = &host.navigation().t3;
                if let (true, None, Some(state)) =
                    (directory.epoch == epoch, &directory.topic_replies, &state)
                {
                    let outbox =
                        cx.new(|cx| dashboard::TopicReplies::new(state, &environment, &vault, cx));
                    let observation = cx.observe(&outbox, |_, _, cx| cx.notify());
                    let directory = &mut host.navigation_mut().t3;
                    directory.topic_replies = Some(outbox);
                    directory.topic_replies_observation = Some(observation);
                }
                if changed {
                    sync_projects_picker(host, cx);
                    host.refresh_palette_sections(cx);
                }
            })?;
            #[cfg(any(test, feature = "test-support"))]
            let fixture = if let Some(probe) = t3_probe::sweep().await {
                probe
                    .connect(&environment.alias, &environment.origin())
                    .or_else(|| {
                        let token = probe.token.clone()?;
                        Some(Arc::new(
                            okilum_t3::McpGateway::new(environment.clone(), Some(token))
                                .unwrap()
                                .with_access(access.clone()),
                        )
                            as Arc<dyn okilum_t3::ManagerGateway>)
                    })
            } else {
                None
            };
            #[cfg(not(any(test, feature = "test-support")))]
            let fixture = None;
            let alias = environment.alias.clone();
            let primary = RowOrigin::Primary {
                this_machine: environment.is_loopback(),
            };
            let gateway = this
                .update(cx, |_, cx| {
                    picker_gateway(environment, fixture, access.clone(), cx)
                })?
                .await?;
            this.update(cx, |host, cx| {
                let directory = &mut host.navigation_mut().t3;
                if directory.epoch == epoch {
                    directory.gateway = Some((alias.clone(), gateway.clone()));
                    linked::start_linked_picker(host, epoch, gateway.clone(), access.clone(), cx);
                }
            })?;
            let source = gateway.clone();
            let (projects, client, identity) = cx
                .background_executor()
                .spawn(async move {
                    (
                        source.picker_projects(),
                        source.project_stream_client(),
                        source.server_identity().ok(),
                    )
                })
                .await;
            let mut refresh_identity = identity.is_none();
            let client = client.map(|client| client.map(Arc::new));
            this.update(cx, |host, _| {
                let directory = &mut host.navigation_mut().t3;
                if directory.epoch == epoch {
                    directory.identity = identity;
                    directory.client = client.as_ref().ok().and_then(Clone::clone);
                }
            })?;
            let mut catalog = catalog::Catalog::default();
            // One live directory reuses its per-project path work (#3447).
            let mut paths = PathCache::default();
            if let Ok(projects) = projects.as_ref() {
                catalog.replace_projects(projects.clone());
                // This list has no threads yet: keep the known ones (#4266).
                catalog.threads = this.update(cx, |host, _| {
                    host.navigation().t3.known_threads(&catalog.projects)
                })?;
                let rows = make_snapshot_cached(
                    cx.background_executor(),
                    Some(&alias),
                    &vault,
                    state.clone(),
                    open_vaults.clone(),
                    &catalog,
                    &primary,
                    &mut paths,
                )
                .await;
                this.update(cx, |host, cx| {
                    publish_t3_picker(host, epoch, Some(rows), None, cx)
                })?;
            }
            let Some(client) = client? else {
                let projects = projects?;
                // MCP-only connections have a one-time summary from t3_thread_list.
                // A native connection gets the same directory in one shell snapshot.
                let mut threads = std::mem::take(&mut catalog.threads);
                let errors;
                (catalog.threads, errors) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut errors = BTreeMap::new();
                        for project in projects.into_iter().filter(catalog::visible) {
                            let rows = if access.allowed() {
                                gateway.picker_threads(&project.id)
                            } else {
                                Err(okilum_t3::GatewayError::NotConnected)
                            };
                            match rows {
                                Ok(rows) => {
                                    threads.retain(
                                        |_, thread: &mut okilum_t3::stream::shell::Thread| {
                                            thread.project_id != project.id
                                        },
                                    );
                                    threads.extend(rows.into_iter().map(|row| {
                                        let thread = summary_thread(row, &project.id);
                                        (thread.id.clone(), thread)
                                    }));
                                }
                                Err(error) => {
                                    errors.insert(project.id, linked::one_line(&error));
                                }
                            }
                        }
                        (threads, errors)
                    })
                    .await;
                let rows = make_snapshot_cached(
                    cx.background_executor(),
                    Some(&alias),
                    &vault,
                    state.clone(),
                    open_vaults.clone(),
                    &catalog,
                    &primary,
                    &mut paths,
                )
                .await;
                this.update(cx, |host, cx| {
                    let directory = &mut host.navigation_mut().t3;
                    if directory.epoch == epoch {
                        directory.threads_read = true;
                        directory.thread_errors = errors;
                    }
                    publish_t3_picker(
                        host,
                        epoch,
                        Some(rows),
                        Some("Pair Okilum with T3 to receive live project updates".into()),
                        cx,
                    )
                })?;
                return Ok(());
            };
            // If the initial list failed transiently, the authoritative
            // shell snapshot can still populate the directory.
            if let Err(error) = projects {
                this.update(cx, |host, cx| {
                    publish_t3_picker(host, epoch, None, Some(error.to_string()), cx)
                })?;
            }
            let mut failures = 0u32;
            while access.allowed() {
                let connection = client.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { connection.subscribe_shell() })
                    .await;
                let error = match result {
                    Ok(mut stream) => {
                        let cancel = stream.cancellation()?;
                        let accepted = this.update(cx, |host, _| {
                            let directory = &mut host.navigation_mut().t3;
                            if directory.epoch != epoch {
                                return false;
                            }
                            directory.cancel = Some(cancel);
                            true
                        })?;
                        if !accepted {
                            return Ok(());
                        }
                        if refresh_identity {
                            let source = gateway.clone();
                            if let Ok(identity) = cx
                                .background_executor()
                                .spawn(async move { source.server_identity() })
                                .await
                            {
                                this.update(cx, |host, cx| {
                                    let directory = &mut host.navigation_mut().t3;
                                    if directory.epoch == epoch {
                                        directory.dashboard.update_local_identity(&identity, cx);
                                        directory.identity = Some(identity);
                                        refresh_t3_picker(host, cx);
                                    }
                                })?;
                            }
                        }
                        let mut first_batch = true;
                        loop {
                            let (returned, updates, result) = cx
                                .background_executor()
                                .spawn(async move {
                                    let mut updates = Vec::new();
                                    let result = stream.receive(|batch| {
                                        updates = batch.to_vec();
                                        Ok(())
                                    });
                                    (stream, updates, result)
                                })
                                .await;
                            if let Err(error) = result {
                                break error;
                            }
                            stream = returned;
                            failures = 0;
                            if catalog.apply(updates) {
                                let rows = make_snapshot_cached(
                                    cx.background_executor(),
                                    Some(&alias),
                                    &vault,
                                    state.clone(),
                                    open_vaults.clone(),
                                    &catalog,
                                    &primary,
                                    &mut paths,
                                )
                                .await;
                                this.update(cx, |host, cx| {
                                    let directory = &mut host.navigation_mut().t3;
                                    if directory.epoch == epoch {
                                        directory.shell_loaded = true;
                                        directory.threads_read = true;
                                    }
                                    publish_t3_picker(host, epoch, Some(rows), None, cx)
                                })?;
                            }
                            if first_batch {
                                first_batch = false;
                                this.update(cx, |host, cx| {
                                    set_topic_reply_connection(host, epoch, Some(&client), cx);
                                })?;
                            }
                            if !access.allowed() {
                                return Ok(());
                            }
                        }
                    }
                    Err(error) => error,
                };
                this.update(cx, |host, cx| {
                    set_topic_reply_connection(host, epoch, None, cx);
                })?;
                if matches!(
                    error,
                    StreamError::Expired
                        | StreamError::PairingRequired
                        | StreamError::MissingReadPermission
                        | StreamError::WrongOrigin
                ) {
                    return Err(error.into());
                }
                this.update(cx, |host, cx| {
                    publish_t3_picker(host, epoch, None, Some(error.to_string()), cx)
                })?;
                refresh_identity = true;
                failures = failures.saturating_add(1);
                cx.background_executor()
                    .timer(Duration::from_secs(u64::from(failures.min(6)) * 2))
                    .await;
            }
            Ok(())
        }
        .await;
        let _ = this.update(cx, |host, cx| {
            let directory = &mut host.navigation_mut().t3;
            if directory.epoch == epoch {
                directory.finished = true;
                directory.cancel.take();
                if let Err(error) = result {
                    publish_t3_picker(host, epoch, None, Some(error.to_string()), cx);
                }
            }
        });
    });
    host.navigation_mut().t3.worker = Some(worker);
}

fn load_portfolio<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let directory = &host.navigation().t3;
    if directory.portfolio_load.is_some() {
        return;
    }
    let epoch = directory.epoch;
    let root = host.vault_root().to_path_buf();
    host.navigation_mut().t3.portfolio_load = Some(cx.spawn(async move |this, cx| {
        let (portfolio, invalid) = cx
            .background_executor()
            .spawn(async move {
                let portfolio = Portfolio::load(&root);
                let invalid = portfolio.is_none() && Portfolio::source_present(&root);
                (portfolio, invalid)
            })
            .await;
        let _ = this.update(cx, |host, cx| {
            let directory = &mut host.navigation_mut().t3;
            if directory.epoch != epoch {
                return;
            }
            directory.portfolio_load.take();
            let changed = !directory.portfolio_loaded
                || directory.portfolio_invalid != invalid
                || directory.portfolio != portfolio;
            directory.portfolio_loaded = true;
            directory.portfolio_invalid = invalid;
            if changed {
                directory.portfolio = portfolio;
                refresh_t3_picker(host, cx);
            }
        });
    }));
}

impl Directory {
    pub(super) fn update_portfolio_entries(&mut self, vault: &Path) {
        self.portfolio_entries = self.portfolio.as_ref().map(|portfolio| {
            portfolio.project(
                vault,
                self.identity
                    .as_ref()
                    .map(|identity| identity.environment_id.as_str()),
                self.all_entries().cloned().collect(),
            )
        });
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn fixture_t3_projects<H: Host>(host: &mut H, projects: &[(&str, &str)], cx: &mut Context<H>) {
    use okilum_t3::projects::Kind;
    let vault_root = host.vault_root().to_path_buf();
    let entries = projects
        .iter()
        .map(|(name, relative)| {
            let folder = vault_root.join(relative);
            T3Entry {
                id: name.to_string(),
                peer: None,
                group: catalog::Group::Brain,
                vault_folder: Some(folder.clone()),
                vault_root: Some(vault_root.clone()),
                vault_name: None,
                linked_vault_issue: None,
                workspace_root: Some(folder.to_string_lossy().into_owned()),
                local_workspace: None,
                sort_name: None,
                cadence: None,
                archived: false,
                repository: None,
                activity: Default::default(),
                threads: Vec::new(),
                project: Project {
                    folder,
                    name: name.to_string(),
                    kind: Kind::Knowledge,
                    environment: None,
                    manager_project: None,
                    manager: okilum_t3::projects::Manager::NotStarted,
                    appearance: Default::default(),
                },
            }
        })
        .collect();
    let t3 = &mut host.navigation_mut().t3;
    t3.entries = entries;
    t3.local_managers = projects.iter().map(|(name, _)| (*name).into()).collect();
    t3.worker = Some(Task::ready(()));
    sync_projects_picker(host, cx);
}

const VAULT_DASHBOARD_ID: &str = "vault-dashboard/";

/// Reads `start.dashboard` off the UI thread and keeps the Пульт's name, so
/// the title bar, Projects and Quick Open can offer it (#3582).
pub fn load_vault_dashboard_name<H: Host>(host: &mut H, cx: &mut Context<H>) {
    if host.is_single_file() || !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    let root = host.vault_root().to_path_buf();
    cx.spawn(async move |this, cx| {
        let read_root = root.clone();
        let name = cx
            .background_executor()
            .spawn(
                async move { okilum_core::vault_descriptor::start_project_dashboard(&read_root) },
            )
            .await;
        let _ = this.update(cx, |host: &mut H, cx| {
            if host.vault_root() == root && host.navigation().t3.start_dashboard != name {
                host.navigation_mut().t3.start_dashboard = name;
                cx.notify();
            }
        });
    })
    .detach();
}

/// Opens the vault's Пульт from anywhere: the title-bar button, the
/// OpenVaultDashboard shortcut, Projects, Quick Open and `okilum://dashboard`
/// (#3582). The descriptor is read again, so a just-added `start.dashboard`
/// works without a restart. The open note stays as it was: leaving the
/// Пульт shows it again.
pub fn open_vault_dashboard<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    if host.is_single_file() {
        return;
    }
    if !reader_features::enabled(reader_features::Feature::Agents, cx) {
        host.set_link_notice("The Dashboard is part of Agents; turn on Agents in Settings.".into());
        cx.notify();
        return;
    }
    host.cancel_workspace_restore();
    let root = host.vault_root().to_path_buf();
    let generation = host.navigation().generation;
    cx.spawn_in(window, async move |this, cx| {
        let read_root = root.clone();
        let name = cx
            .background_executor()
            .spawn(async move { okilum_core::vault_descriptor::start_project_dashboard(&read_root) })
            .await;
        let _ = this.update_in(cx, |host: &mut H, window, cx| {
            if host.vault_root() != root || host.navigation().generation != generation {
                return;
            }
            host.navigation_mut().t3.start_dashboard.clone_from(&name);
            match name {
                Some(name) => {
                    host.close_project_switcher(window, cx);
                    start_vault_dashboard(host, name, window, cx);
                }
                None => host.set_link_notice(
                    "This vault has no Dashboard: set \"start\": {\"dashboard\": true} in .okilum/vault.json."
                        .into(),
                ),
            }
            cx.notify();
        });
    })
    .detach();
}

pub fn start_vault_dashboard<H: Host>(
    host: &mut H,
    name: String,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if host.is_single_file() || !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    let root = host.vault_root().to_path_buf();
    let t3 = &mut host.navigation_mut().t3;
    let target = t3
        .entries
        .iter()
        .find(|entry| entry.vault_folder.as_deref() == Some(&root))
        .map(|entry| entry.id.clone())
        .unwrap_or_else(|| VAULT_DASHBOARD_ID.to_owned());
    t3.vault_dashboard = Some(T3Entry {
        id: VAULT_DASHBOARD_ID.to_owned(),
        peer: None,
        group: catalog::Group::Brain,
        vault_folder: Some(root.clone()),
        vault_root: Some(root.clone()),
        vault_name: None,
        linked_vault_issue: None,
        workspace_root: Some(root.to_string_lossy().into_owned()),
        local_workspace: None,
        sort_name: None,
        cadence: None,
        archived: false,
        repository: None,
        activity: Default::default(),
        threads: Vec::new(),
        project: Project {
            folder: root,
            name,
            kind: okilum_t3::projects::Kind::Knowledge,
            environment: None,
            manager_project: None,
            manager: okilum_t3::projects::Manager::NotStarted,
            appearance: Default::default(),
        },
    });
    enter_t3_project(host, &target, window, cx);
    host.navigation_mut().t3.active_vault_dashboard = true;
    ensure_t3_picker(host, cx);
}

pub fn enter_t3_project<H: Host>(host: &mut H, id: &str, window: &mut Window, cx: &mut Context<H>) {
    if !reader_features::enabled(reader_features::Feature::Agents, cx) {
        return;
    }
    let other_vault = {
        let nav = host.navigation();
        let Some(entry) = nav.t3.entry(id) else {
            return;
        };
        entry
            .vault_root
            .as_ref()
            .filter(|root| root.as_path() != host.vault_root())
            .cloned()
    };
    if let Some(root) = other_vault {
        host.close_project_switcher(window, cx);
        release_picker_focus(host, window, cx);
        host.open_project_vault(root, window, cx);
        return;
    }
    let project = {
        let nav = host.navigation_mut();
        let Some(entry) = nav.t3.entry(id) else {
            return;
        };
        let project = entry.project.clone();
        nav.t3.selected_portfolio_folder = portfolio::is_folder_entry(id).then(|| entry.clone());
        nav.t3.folder_manager_entry = None;
        nav.generation = nav.generation.wrapping_add(1);
        nav.t3.active_id = Some(id.to_owned());
        nav.t3.active_origin.clone_from(&nav.t3.origin);
        nav.t3.active_vault_dashboard = false;
        nav.t3.dashboard = Default::default();
        project
    };
    host.finish_enter_t3_project(project, window, cx);
    sync_t3_dashboard_manager(host, cx);
}

pub fn enter_t3_project_thread<H: Host>(
    host: &mut H,
    id: &str,
    thread_id: &str,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    enter_t3_project(host, id, window, cx);
    dashboard::open_dashboard_thread(host, thread_id, cx);
}

fn publish_t3_picker<H: Host>(
    host: &mut H,
    epoch: u64,
    snapshot: Option<Snapshot>,
    error: Option<String>,
    cx: &mut Context<H>,
) {
    {
        let directory = &mut host.navigation_mut().t3;
        if directory.epoch != epoch {
            return;
        }
        directory.loading = false;
        directory.threads_failed = snapshot.is_none() && error.is_some();
        if let Some(snapshot) = snapshot {
            directory.entries = snapshot.entries;
            directory.projects = snapshot.projects;
            directory.local_managers = snapshot.local_managers;
            directory.manager_bindings = snapshot.manager_bindings;
            directory.threads = snapshot.threads;
        } else if error.is_some() {
            for entry in &mut directory.entries {
                entry.activity = catalog::Activity {
                    last_activity_at: entry.activity.last_activity_at,
                    ..Default::default()
                };
            }
        }
        directory.error = error;
    }
    let root = host.vault_root();
    let directory = &host.navigation().t3;
    if let Some(active) = directory.active_id.as_deref() {
        if active == VAULT_DASHBOARD_ID {
            let connected = directory
                .entries
                .iter()
                .find(|entry| entry.vault_folder.as_deref() == Some(root))
                .map(|entry| entry.id.clone());
            if let Some(id) = connected {
                host.navigation_mut().t3.active_id = Some(id);
            }
        }
    }
    refresh_t3_picker(host, cx);
    dashboard::open_pending_topic(host, cx);
}

fn refresh_t3_picker<H: Host>(host: &mut H, cx: &mut Context<H>) {
    sync_projects_picker(host, cx);
    {
        let nav = host.navigation_mut();
        let active_entry = nav.t3.active_entry();
        if let (Some(active), Some(entry)) = (&mut nav.active, active_entry) {
            active.name.clone_from(&entry.project.name);
            active
                .appearance
                .icon
                .clone_from(&entry.project.appearance.icon);
            active
                .appearance
                .logo
                .clone_from(&entry.project.appearance.logo);
        }
    }
    host.refresh_palette_sections(cx);
    sync_t3_dashboard_manager(host, cx);
    cx.notify();
}

fn set_topic_reply_connection<H: Host>(
    host: &H,
    epoch: u64,
    client: Option<&Arc<okilum_t3::stream::NativeClient>>,
    cx: &mut Context<H>,
) {
    let directory = &host.navigation().t3;
    if let (true, Some(outbox)) = (directory.epoch == epoch, &directory.topic_replies) {
        let target = client.cloned().zip(directory.identity.clone());
        outbox.update(cx, |outbox, cx| outbox.connect(target, cx));
    }
}

pub(crate) fn picker_origin(state: Option<&Path>) -> anyhow::Result<okilum_t3::Environment> {
    if let Some(origin) = project::prefill_app_browser_origin(state)? {
        return okilum_t3::Environment::new("app", &origin);
    }
    if let Some(state) = state {
        let connections = project::browser_connections(state, &[])?;
        if let Some((alias, origin)) = connections
            .first_key_value()
            .filter(|(_, origin)| connections.values().all(|other| other == *origin))
        {
            return okilum_t3::Environment::new(alias, origin);
        }
    }
    anyhow::bail!(NO_CONNECTION);
}

pub(crate) fn picker_gateway(
    environment: okilum_t3::Environment,
    fixture: Option<Arc<dyn okilum_t3::ManagerGateway>>,
    access: okilum_t3::NetworkAccess,
    cx: &App,
) -> Task<anyhow::Result<Arc<dyn okilum_t3::ManagerGateway>>> {
    if let Some(gateway) = fixture {
        return Task::ready(Ok(gateway));
    }
    #[cfg(debug_assertions)]
    if let Some(secret) = project::credentials::verify_native_secret(&environment) {
        return cx.background_executor().spawn(async move {
            let token = okilum_t3::stream::NativeToken::from_secret(&environment, &secret)?;
            let gateway = okilum_t3::SessionGateway::native(environment.clone(), Some(token))?
                .with_access(access.clone());
            let mcp = okilum_t3::McpGateway::new(
                environment,
                Some(project::credentials::verify_mcp_token()),
            )?
            .with_access(access);
            Ok(
                Arc::new(okilum_t3::PairedGateway::new(gateway, Arc::new(mcp)))
                    as Arc<dyn okilum_t3::ManagerGateway>,
            )
        });
    }
    if reader_t3_settings::signed_out(&environment.origin(), cx) {
        return Task::ready(Err(anyhow::anyhow!("Sign in to T3 in Settings")));
    }
    let mcp = reader_t3_settings::gateway(&environment, cx);
    restore_gateway(environment, mcp, access, cx)
}

/// How long per-project path work may be reused while the project rows stay
/// the same. A changed row is redone at once; this only bounds how late an
/// edited `project.yaml` (manager binding) or logo file is noticed.
const PATH_CACHE_TTL: Duration = Duration::from_secs(30);

/// The per-project part of a snapshot that touches the file system: vault
/// resolution (canonicalize), known vault history, the manager binding and
/// the local logo. Shell-stream thread updates leave the project rows as
/// they are, so one live directory reuses it between events (#3447).
#[derive(Default)]
struct PathCache {
    refreshed: Option<std::time::Instant>,
    inputs: Option<(Vec<PathBuf>, Option<PathBuf>)>,
    known_vaults: Vec<PathBuf>,
    rows: BTreeMap<String, (okilum_t3::Project, PathWork)>,
}

#[derive(Clone)]
struct PathWork {
    /// T3's own project id: the key of activity, threads and bindings.
    project_id: String,
    /// A linked peer's row date: its recency when no thread reports one.
    peer_updated_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The entry without its activity and threads.
    entry: T3Entry,
    local_manager: bool,
    binding: Option<Result<catalog::ManagerBinding, String>>,
}

impl PathCache {
    fn fresh(&self, inputs: &(Vec<PathBuf>, Option<PathBuf>)) -> bool {
        self.inputs.as_ref() == Some(inputs)
            && self
                .refreshed
                .is_some_and(|at| at.elapsed() < PATH_CACHE_TTL)
    }
}

/// Where the rows of one snapshot come from. Only rows from a T3 server on
/// this machine carry workspace evidence for automatic portfolio matching
/// (`docs/projects-picker-fallback.md`).
#[derive(Clone, Debug)]
enum RowOrigin {
    /// The primary connection; `this_machine` when its host is loopback.
    Primary {
        this_machine: bool,
    },
    Linked(okilum_t3::ServerIdentity),
}

impl RowOrigin {
    fn peer(&self) -> Option<&okilum_t3::ServerIdentity> {
        match self {
            Self::Primary { .. } => None,
            Self::Linked(identity) => Some(identity),
        }
    }
}

async fn make_snapshot(
    executor: &gpui::BackgroundExecutor,
    alias: Option<&str>,
    vault: &Path,
    state: Option<PathBuf>,
    open_vaults: Vec<PathBuf>,
    catalog: &catalog::Catalog,
    origin: &RowOrigin,
) -> Snapshot {
    make_snapshot_cached(
        executor,
        alias,
        vault,
        state,
        open_vaults,
        catalog,
        origin,
        &mut PathCache::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn make_snapshot_cached(
    executor: &gpui::BackgroundExecutor,
    alias: Option<&str>,
    vault: &Path,
    state: Option<PathBuf>,
    open_vaults: Vec<PathBuf>,
    catalog: &catalog::Catalog,
    origin: &RowOrigin,
    paths: &mut PathCache,
) -> Snapshot {
    let threads = catalog.threads.clone();
    let project_map = catalog.projects.clone();
    let projects = catalog
        .projects
        .values()
        .filter(|project| catalog::visible(project))
        .cloned()
        .collect::<Vec<_>>();
    let mut project_activity = catalog.activity();
    let mut project_threads: BTreeMap<String, Vec<okilum_t3::projects::picker::T3Thread>> =
        BTreeMap::new();
    for thread in threads.values() {
        let last_activity_at = [thread.updated_at.as_deref(), thread.settled_at.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|date| date.with_timezone(&chrono::Utc))
            .max();
        project_threads
            .entry(thread.project_id.clone())
            .or_default()
            .push(okilum_t3::projects::picker::T3Thread {
                id: thread.id.clone(),
                title: thread.title.clone(),
                status: thread.effective_status().to_owned(),
                settled: thread.is_settled(),
                last_activity_at,
            });
    }
    for list in project_threads.values_mut() {
        list.sort_by_cached_key(|thread| {
            (
                std::cmp::Reverse(thread.last_activity_at),
                thread.settled,
                thread.title.to_lowercase(),
                thread.id.clone(),
            )
        });
    }
    let vault = vault.to_owned();
    let alias = alias.map(str::to_owned);
    let origin = origin.clone();
    let inputs = (open_vaults, state);
    let mut cache = std::mem::take(paths);
    if !cache.fresh(&inputs) {
        cache = PathCache::default();
    }
    let (cache, works) = executor
        .spawn(async move {
            if cache.refreshed.is_none() {
                let (open_vaults, state) = &inputs;
                let mut known_vaults = open_vaults.clone();
                if let Some(dir) = state.as_deref() {
                    if let Ok(history) =
                        okilum_shell_kit::reader_history::ReadingHistory::known_vault_roots(dir)
                    {
                        for root in history {
                            if !known_vaults.contains(&root) {
                                known_vaults.push(root);
                            }
                        }
                    }
                }
                cache.known_vaults = known_vaults;
                cache.refreshed = Some(std::time::Instant::now());
                cache.inputs = Some(inputs);
            }
            let mut rows = BTreeMap::new();
            let works = projects
                .into_iter()
                .map(|row| {
                    let work = reuse_or_redo(
                        cache.rows.remove(&row.id),
                        &vault,
                        &cache.known_vaults,
                        alias.as_deref(),
                        &origin,
                        &row,
                    );
                    rows.insert(row.id.clone(), (row, work.clone()));
                    work
                })
                .collect::<Vec<_>>();
            cache.rows = rows;
            (cache, works)
        })
        .await;
    *paths = cache;
    let mut local_managers = BTreeSet::new();
    let mut manager_bindings = BTreeMap::new();
    let entries = works
        .into_iter()
        .map(|work| {
            let mut entry = work.entry;
            let id = work.project_id;
            if work.local_manager {
                local_managers.insert(id.clone());
            }
            if let Some(binding) = work.binding {
                manager_bindings.insert(id.clone(), binding);
            }
            entry.activity = project_activity.remove(&id).unwrap_or_default();
            if entry.activity.last_activity_at.is_none() {
                entry.activity.last_activity_at = work.peer_updated_at;
            }
            entry.threads = project_threads.remove(&id).unwrap_or_default();
            entry
        })
        .collect();
    Snapshot {
        local_managers,
        manager_bindings,
        entries,
        projects: project_map,
        threads,
    }
}

/// The path work for `row`: the cached work while the row is unchanged, with
/// its rule A4 workspace evidence checked against the file system again, so
/// a workspace removed or retargeted since stops matching at once.
fn reuse_or_redo(
    cached: Option<(okilum_t3::Project, PathWork)>,
    vault: &Path,
    known_vaults: &[PathBuf],
    alias: Option<&str>,
    origin: &RowOrigin,
    row: &okilum_t3::Project,
) -> PathWork {
    match cached {
        Some((cached, mut work)) if &cached == row => {
            work.entry.local_workspace =
                local_workspace(vault, origin, row, work.entry.local_workspace.take());
            work
        }
        _ => path_work(vault, known_vaults, alias, origin, row),
    }
}

/// Rule A4 evidence: only a workspace on this machine, canonical, so a
/// symlink counts where its files live (`docs/projects-picker-fallback.md`).
fn local_workspace(
    vault: &Path,
    origin: &RowOrigin,
    row: &okilum_t3::Project,
    previous: Option<portfolio::LocalWorkspace>,
) -> Option<portfolio::LocalWorkspace> {
    matches!(origin, RowOrigin::Primary { this_machine: true })
        .then(|| portfolio::LocalWorkspace::read(&row.workspace_root, vault, previous))
        .flatten()
}

/// The file-system work for one T3 project row; see [`PathCache`].
fn path_work(
    vault: &Path,
    known_vaults: &[PathBuf],
    alias: Option<&str>,
    origin: &RowOrigin,
    row: &okilum_t3::Project,
) -> PathWork {
    let peer = origin.peer();
    let (resolved, linked_vault_issue) = if peer.is_none() {
        (catalog::resolve_vault(vault, known_vaults, row), None)
    } else {
        match catalog::resolve_linked_vault(vault, known_vaults, row) {
            Ok(resolved) => (resolved, None),
            Err(issue) => (None, Some(issue)),
        }
    };
    let archived = portfolio::archived_workspace(&row.workspace_root, resolved.as_ref());
    // Display above and below stays the same for every origin.
    let local_workspace = local_workspace(vault, origin, row, None);
    let folder = resolved.as_ref().map(|v| v.folder.clone());
    let vault_root = resolved.as_ref().map(|v| v.root.clone());
    let vault_name = resolved.as_ref().map(|v| v.name.clone());
    let in_current_vault = vault_root.as_deref() == Some(vault);
    let mut local_manager = false;
    let mut binding = None;
    if let Some(folder) = folder.as_deref() {
        match catalog::ManagerBinding::read(folder) {
            Ok(Some(found)) => {
                local_manager =
                    peer.is_none() && in_current_vault && manager::uses_native_view(folder, &found);
                binding = Some(Ok(found));
            }
            Ok(None) => {}
            Err(error) => binding = Some(Err(format!("{error:#}"))),
        }
    }
    let group = catalog::group_for_vault(row, resolved.as_ref());
    let kind = if group == catalog::Group::Brain
        || resolved.as_ref().is_some_and(|v| v.from_workspace_root)
    {
        okilum_t3::projects::Kind::Knowledge
    } else {
        okilum_t3::projects::Kind::Code
    };
    let relative = folder
        .as_deref()
        .zip(vault_root.as_deref())
        .and_then(|(folder, root)| folder.strip_prefix(root).ok())
        .map(okilum_core::vault::note_path)
        .unwrap_or_default();
    let logo = if row.project_icon.is_some() {
        None
    } else if peer.is_some() {
        resolved
            .as_ref()
            .filter(|vault| vault.from_workspace_root)
            .and_then(|vault| okilum_t3::projects::icon::linked_t3_logo(&vault.folder, row))
    } else {
        okilum_t3::projects::icon::t3_logo(
            folder.as_deref().unwrap_or(Path::new(&row.workspace_root)),
            &relative,
            row,
        )
    };
    let row = row.clone();
    let workspace_root = row.workspace_root.clone();
    PathWork {
        project_id: row.id.clone(),
        peer_updated_at: peer
            .and(row.updated_at.as_deref())
            .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
            .map(|date| date.with_timezone(&chrono::Utc)),
        local_manager,
        binding,
        entry: T3Entry {
            sort_name: None,
            activity: Default::default(),
            threads: Vec::new(),
            repository: row
                .repository_identity
                .and_then(|identity| identity.display_name),
            id: match peer {
                Some(identity) => linked::project_key(&identity.environment_id, &row.id),
                None => row.id.clone(),
            },
            peer: peer.cloned(),
            group,
            vault_folder: folder.clone(),
            vault_root,
            vault_name,
            linked_vault_issue,
            workspace_root: Some(workspace_root.clone()),
            local_workspace,
            cadence: None,
            archived,
            project: Project {
                folder: folder.unwrap_or_default(),
                name: row.title,
                kind,
                environment: alias.map(str::to_owned),
                manager_project: None,
                manager: okilum_t3::projects::Manager::NotStarted,
                appearance: okilum_t3::projects::Appearance {
                    icon: row.project_icon,
                    logo,
                    executor_project: Some(row.id),
                    source_checkout: peer.is_none().then_some(workspace_root),
                },
            },
        },
    }
}

fn summary_thread(
    row: okilum_t3::ThreadSummary,
    project_id: &str,
) -> okilum_t3::stream::shell::Thread {
    okilum_t3::stream::shell::Thread {
        id: row.thread_id,
        project_id: project_id.to_owned(),
        title: row.title,
        status: row.status,
        active_run_id: row.active_run_id,
        activity_run_status: row.activity_run_status,
        // MCP reports a combined count for requests that need the user.
        has_pending_user_input: row.has_pending_user_input
            || row.pending_request_count.is_some_and(|count| count > 0),
        has_pending_approvals: row.has_pending_approvals,
        pending_background_tasks: row.pending_background_tasks.unwrap_or_default(),
        latest_run_id: row.latest_run_id,
        settled: row.settled,
        pinned: row.pinned,
        settled_at: row.settled_at,
        parent_thread_id: row.parent_thread_id,
        created_at: row.created_at,
        updated_at: Some(row.updated_at),
        model: Some(row.model),
        pull_requests: row.pull_requests.map(|prs| {
            prs.into_iter()
                .filter_map(|pr| serde_json::from_value(pr).ok())
                .collect()
        }),
        linked_pull_request: row
            .linked_pull_request
            .and_then(|pr| serde_json::from_value(pr).ok()),
        ..Default::default()
    }
}
