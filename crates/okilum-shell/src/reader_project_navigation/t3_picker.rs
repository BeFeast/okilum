//! Owns one live directory for the app's selected T3 connection.
use super::*;
use okilum_t3::projects::{catalog, picker::T3Entry};
use okilum_t3::stream::{CancelSubscription, StreamError};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

mod dashboard;
mod linked;

#[derive(Default, PartialEq)]
struct Snapshot {
    entries: Vec<T3Entry>,
    projects: BTreeMap<String, okilum_t3::Project>,
    local_views: BTreeSet<String>,
    threads: BTreeMap<String, okilum_t3::stream::shell::Thread>,
}

#[derive(Default)]
pub(crate) struct Directory {
    pub(crate) entries: Vec<T3Entry>,
    pub(crate) error: Option<String>,
    pub(crate) active_id: Option<String>,
    pub(crate) show_dashboard: bool,
    projects: BTreeMap<String, okilum_t3::Project>,
    local_views: BTreeSet<String>,
    threads: BTreeMap<String, okilum_t3::stream::shell::Thread>,
    client: Option<Arc<okilum_t3::stream::NativeClient>>,
    identity: Option<okilum_t3::ServerIdentity>,
    dashboard: dashboard::Dashboard,
    linked: BTreeMap<String, linked::Machine>,
    linked_worker: Option<Task<()>>,
    pub(super) loading: bool,
    epoch: u64,
    worker: Option<Task<()>>,
    finished: bool,
    origin: Option<String>,
    gateway: Option<(String, Arc<dyn okilum_t3::ManagerGateway>)>,
    connection_changes: Option<Subscription>,
    cancel: Option<CancelSubscription>,
}

impl Directory {
    pub(super) fn permits_local_views(&self) -> bool {
        self.active_id
            .as_ref()
            .is_none_or(|id| self.local_views.contains(id))
    }

    pub(super) fn gateway_for(
        &self,
        project: &Project,
    ) -> Option<Arc<dyn okilum_t3::ManagerGateway>> {
        let id = project.appearance.executor_project.as_ref()?;
        let (alias, gateway) = self.gateway.as_ref()?;
        (project.environment.as_ref() == Some(alias)
            && self.entries.iter().any(|entry| &entry.id == id))
        .then(|| gateway.clone())
    }

    pub(crate) fn stop(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.worker.take();
        self.linked_worker.take();
        self.linked.clear();
        self.gateway = None;
        self.client = None;
        self.identity = None;
        self.dashboard = Default::default();
        self.clear_activity();
        self.loading = false;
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

impl Reader {
    pub(crate) fn resume_t3_picker_after_pairing(&mut self, cx: &mut Context<Self>) {
        // Restoring a Manager panel also emits NativeConnected. Leave an
        // existing picker stream alone when the user selects a project.
        if self.project_navigation.t3.finished {
            self.ensure_t3_picker(cx);
        }
    }

    fn restart_t3_picker(&mut self, cx: &mut Context<Self>) {
        if self.project_navigation.t3.worker.is_some() {
            self.project_navigation.t3.stop();
            self.ensure_t3_picker(cx);
        }
    }

    pub(super) fn ensure_t3_picker(&mut self, cx: &mut Context<Self>) {
        if self.single_file
            || !reader_features::enabled(reader_features::Feature::Agents, cx)
            || (self.project_navigation.t3.worker.is_some() && !self.project_navigation.t3.finished)
        {
            return;
        }
        if self.project_navigation.t3.connection_changes.is_none() {
            self.project_navigation.t3.connection_changes = Some(
                cx.observe_global::<reader_t3_settings::Connection>(|reader, cx| {
                    reader.restart_t3_picker(cx);
                }),
            );
        }
        self.project_navigation.t3.finished = false;
        self.project_navigation.t3.loading = self.project_navigation.t3.entries.is_empty();
        self.sync_projects_picker(cx);
        let epoch = self.project_navigation.t3.epoch;
        let vault = self.vault_root.clone();
        let state = self.session_directory.clone();
        let access = reader_features::access(reader_features::Feature::Agents, cx);
        self.project_navigation.t3.worker = Some(cx.spawn(async move |this, cx| {
            let origin = cx
                .background_executor()
                .spawn(async move { picker_origin(state.as_deref()) })
                .await;
            let result: anyhow::Result<()> = async {
                let environment = origin?;
                this.update(cx, |reader, cx| {
                    let directory = &mut reader.project_navigation.t3;
                    if directory.epoch == epoch
                        && directory.origin.as_ref() != Some(&environment.origin())
                    {
                        directory.origin = Some(environment.origin());
                        directory.entries.clear();
                        directory.projects.clear();
                        directory.local_views.clear();
                        directory.threads.clear();
                        reader.sync_projects_picker(cx);
                        reader.refresh_palette_sections(cx);
                    }
                })?;
                #[cfg(test)]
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
                #[cfg(not(test))]
                let fixture = None;
                let alias = environment.alias.clone();
                let gateway = this
                    .update(cx, |_, cx| {
                        picker_gateway(environment, fixture, access.clone(), cx)
                    })?
                    .await?;
                this.update(cx, |reader, cx| {
                    let directory = &mut reader.project_navigation.t3;
                    if directory.epoch == epoch {
                        directory.gateway = Some((alias.clone(), gateway.clone()));
                        reader.start_linked_picker(epoch, gateway.clone(), access.clone(), cx);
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
                let client = client.map(|client| client.map(Arc::new));
                this.update(cx, |reader, _| {
                    let directory = &mut reader.project_navigation.t3;
                    if directory.epoch == epoch {
                        directory.identity = identity;
                        directory.client = client.as_ref().ok().and_then(Clone::clone);
                    }
                })?;
                let mut catalog = catalog::Catalog::default();
                if let Ok(projects) = projects.as_ref() {
                    catalog.replace_projects(projects.clone());
                    let rows = make_snapshot(
                        cx.background_executor(),
                        Some(&alias),
                        &vault,
                        &catalog,
                        None,
                    )
                    .await;
                    this.update(cx, |reader, cx| {
                        reader.publish_t3_picker(epoch, Some(rows), None, cx)
                    })?;
                }
                let Some(client) = client? else {
                    let projects = projects?;
                    // MCP-only connections have a one-time summary from t3_thread_list.
                    // A native connection gets the same directory in one shell snapshot.
                    catalog.threads = cx
                        .background_executor()
                        .spawn(async move {
                            let mut threads = std::collections::BTreeMap::new();
                            for project in projects.into_iter().filter(catalog::visible) {
                                if !access.allowed() {
                                    break;
                                }
                                for row in gateway.list_threads(&project.id).unwrap_or_default() {
                                    let thread = summary_thread(row, &project.id);
                                    threads.insert(thread.id.clone(), thread);
                                }
                            }
                            threads
                        })
                        .await;
                    let rows = make_snapshot(
                        cx.background_executor(),
                        Some(&alias),
                        &vault,
                        &catalog,
                        None,
                    )
                    .await;
                    this.update(cx, |reader, cx| {
                        reader.publish_t3_picker(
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
                    this.update(cx, |reader, cx| {
                        reader.publish_t3_picker(epoch, None, Some(error.to_string()), cx)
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
                            let accepted = this.update(cx, |reader, _| {
                                let directory = &mut reader.project_navigation.t3;
                                if directory.epoch != epoch {
                                    return false;
                                }
                                directory.cancel = Some(cancel);
                                true
                            })?;
                            if !accepted {
                                return Ok(());
                            }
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
                                    let rows = make_snapshot(
                                        cx.background_executor(),
                                        Some(&alias),
                                        &vault,
                                        &catalog,
                                        None,
                                    )
                                    .await;
                                    this.update(cx, |reader, cx| {
                                        reader.publish_t3_picker(epoch, Some(rows), None, cx)
                                    })?;
                                }
                                if !access.allowed() {
                                    return Ok(());
                                }
                            }
                        }
                        Err(error) => error,
                    };
                    if matches!(
                        error,
                        StreamError::Expired
                            | StreamError::PairingRequired
                            | StreamError::MissingReadPermission
                            | StreamError::WrongOrigin
                    ) {
                        return Err(error.into());
                    }
                    this.update(cx, |reader, cx| {
                        reader.publish_t3_picker(epoch, None, Some(error.to_string()), cx)
                    })?;
                    failures = failures.saturating_add(1);
                    cx.background_executor()
                        .timer(Duration::from_secs(u64::from(failures.min(6)) * 2))
                        .await;
                }
                Ok(())
            }
            .await;
            let _ = this.update(cx, |reader, cx| {
                let directory = &mut reader.project_navigation.t3;
                if directory.epoch == epoch {
                    directory.finished = true;
                    directory.cancel.take();
                    if let Err(error) = result {
                        reader.publish_t3_picker(epoch, None, Some(error.to_string()), cx);
                    }
                }
            });
        }));
    }

    #[cfg(test)]
    pub(crate) fn fixture_t3_projects(
        &mut self,
        projects: &[(&str, &str)],
        cx: &mut Context<Self>,
    ) {
        use okilum_t3::projects::Kind;
        self.project_navigation.t3.entries = projects
            .iter()
            .map(|(name, relative)| {
                let folder = self.vault_root.join(relative);
                T3Entry {
                    id: name.to_string(),
                    peer: None,
                    group: catalog::Group::Brain,
                    vault_folder: Some(folder.clone()),
                    repository: None,
                    activity: Default::default(),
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
        self.project_navigation.t3.local_views =
            projects.iter().map(|(name, _)| (*name).into()).collect();
        self.project_navigation.t3.worker = Some(Task::ready(()));
        self.sync_projects_picker(cx);
    }

    pub(crate) fn enter_t3_project(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return;
        }
        let directory = &mut self.project_navigation.t3;
        let Some(entry) = directory.entry(id) else {
            return;
        };
        let project = entry.project.clone();
        self.project_navigation.generation = self.project_navigation.generation.wrapping_add(1);
        directory.active_id = Some(id.to_owned());
        directory.show_dashboard = true;
        directory.dashboard = Default::default();
        self.cancel_workspace_restore();
        self.finish_enter_vault_project(project, window, cx);
        self.sync_t3_dashboard_manager(cx);
    }

    fn publish_t3_picker(
        &mut self,
        epoch: u64,
        snapshot: Option<Snapshot>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let directory = &mut self.project_navigation.t3;
        if directory.epoch != epoch {
            return;
        }
        directory.loading = false;
        if let Some(snapshot) = snapshot {
            directory.entries = snapshot.entries;
            directory.projects = snapshot.projects;
            directory.local_views = snapshot.local_views;
            directory.threads = snapshot.threads;
        } else if error.is_some() {
            directory.clear_activity();
        }
        directory.error = error;
        self.refresh_t3_picker(cx);
    }

    fn refresh_t3_picker(&mut self, cx: &mut Context<Self>) {
        let directory = &self.project_navigation.t3;
        let active_entry = directory
            .active_id
            .as_deref()
            .and_then(|id| directory.entry(id));
        if let (Some(active), Some(entry)) = (&mut self.project_navigation.active, active_entry) {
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
        self.sync_projects_picker(cx);
        self.refresh_palette_sections(cx);
        self.sync_t3_dashboard_manager(cx);
        cx.notify();
    }
}

fn picker_origin(state: Option<&Path>) -> anyhow::Result<okilum_t3::Environment> {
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
    anyhow::bail!("Choose a T3 connection in Settings");
}

fn picker_gateway(
    environment: okilum_t3::Environment,
    fixture: Option<Arc<dyn okilum_t3::ManagerGateway>>,
    access: okilum_t3::NetworkAccess,
    cx: &App,
) -> Task<anyhow::Result<Arc<dyn okilum_t3::ManagerGateway>>> {
    if let Some(gateway) = fixture {
        return Task::ready(Ok(gateway));
    }
    #[cfg(debug_assertions)]
    if let Some(origin) = std::env::var("OKILUM_VERIFY_T3_ORIGIN")
        .ok()
        .filter(|origin| environment.host() == "127.0.0.1" && environment.origin() == *origin)
    {
        return cx.background_executor().spawn(async move {
            let secret = serde_json::to_vec(&serde_json::json!({
                "origin": origin, "access_token": "verify-fixture",
                "expires_at": 4_000_000_000u64, "scope": "orchestration:read",
            }))?;
            let token = okilum_t3::stream::NativeToken::from_secret(&environment, &secret)?;
            let gateway = okilum_t3::SessionGateway::native(environment.clone(), Some(token))?
                .with_access(access.clone());
            let mcp = okilum_t3::McpGateway::new(
                environment,
                Some(okilum_t3::StoredToken {
                    access_token: "verify-fixture".into(),
                    expires_at: 4_000_000_000,
                    scope: "orchestration:read".into(),
                    client_id: "fixture".into(),
                }),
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

async fn make_snapshot(
    executor: &gpui::BackgroundExecutor,
    alias: Option<&str>,
    vault: &Path,
    catalog: &catalog::Catalog,
    peer: Option<okilum_t3::ServerIdentity>,
) -> Snapshot {
    let threads = catalog.threads.clone();
    let project_map = catalog.projects.clone();
    let projects = catalog
        .projects
        .values()
        .filter(|project| catalog::visible(project))
        .cloned()
        .collect::<Vec<_>>();
    let mut counts = catalog.activity();
    let vault = vault.to_owned();
    let alias = alias.map(str::to_owned);
    let (entries, local_views) = executor
        .spawn(async move {
            let mut local_views = BTreeSet::new();
            let entries = projects
                .into_iter()
                .map(|row| {
                    let folder = catalog::vault_folder(&vault, &row);
                    if let Some(folder) = folder.as_ref().filter(|_| peer.is_none()) {
                        // Plain folders need only the T3 dashboard and Files.
                        // Preserve legacy views for registered vault projects.
                        if !matches!(
                            okilum_t3::area_files::preferred_path(folder, "project"),
                            Ok(None)
                        ) {
                            local_views.insert(row.id.clone());
                        }
                    }
                    let group = catalog::group(&vault, &row);
                    let kind = if catalog::is_brain(&vault, &row) {
                        okilum_t3::projects::Kind::Knowledge
                    } else {
                        okilum_t3::projects::Kind::Code
                    };
                    let relative = folder
                        .as_deref()
                        .and_then(|folder| folder.strip_prefix(&vault).ok())
                        .map(okilum_core::vault::note_path)
                        .unwrap_or_default();
                    let logo = if peer.is_none() && row.project_icon.is_none() {
                        okilum_t3::projects::icon::t3_logo(
                            folder.as_deref().unwrap_or(Path::new(&row.workspace_root)),
                            &relative,
                            &row,
                        )
                    } else {
                        None
                    };
                    T3Entry {
                        activity: counts.remove(&row.id).unwrap_or_default(),
                        repository: row
                            .repository_identity
                            .and_then(|identity| identity.display_name),
                        id: match &peer {
                            Some(identity) => {
                                linked::project_key(&identity.environment_id, &row.id)
                            }
                            None => row.id.clone(),
                        },
                        peer: peer.clone(),
                        group,
                        vault_folder: folder.clone(),
                        project: Project {
                            folder: folder.unwrap_or_default(),
                            name: row.title,
                            kind,
                            environment: alias.clone(),
                            manager_project: None,
                            manager: okilum_t3::projects::Manager::NotStarted,
                            appearance: okilum_t3::projects::Appearance {
                                icon: row.project_icon,
                                logo,
                                executor_project: Some(row.id),
                                source_checkout: peer.is_none().then_some(row.workspace_root),
                            },
                        },
                    }
                })
                .collect();
            (entries, local_views)
        })
        .await;
    Snapshot {
        local_views,
        entries,
        projects: project_map,
        threads,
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
        latest_run_id: row.latest_run_id,
        settled: row.settled,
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
