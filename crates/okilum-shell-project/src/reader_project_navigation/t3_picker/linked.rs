//! Linked catalogs use the connected T3 server's forwarding tools. This T3
//! protocol only streams the local shell and individual linked threads.
use super::*;
use futures::{stream::FuturesUnordered, StreamExt};
use okilum_t3::{
    projects::picker::LinkedGroup, GatewayError, LinkStatus, LinkedEnvironment, ManagerGateway,
    NetworkAccess,
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(4);

// Keep the persisted local IDs intact and scope peer rows by environment.
// Length-prefix the environment so delimiters in either ID cannot alias.
const LINKED_PREFIX: &str = "linked/";
pub(super) fn project_key(environment: &str, project: &str) -> String {
    format!(
        "{LINKED_PREFIX}{}/{environment}/{project}",
        environment.len()
    )
}

#[derive(PartialEq)]
pub(super) struct Machine {
    group: LinkedGroup,
    snapshot: Snapshot,
    thread_error: Option<String>,
}

impl Directory {
    fn all_entries(&self) -> impl Iterator<Item = &T3Entry> {
        self.entries.iter().chain(
            self.linked
                .values()
                .flat_map(|machine| &machine.snapshot.entries),
        )
    }

    pub(in crate::reader_project_navigation) fn picker_entries(&self) -> Vec<T3Entry> {
        self.all_entries().cloned().collect()
    }

    pub(in crate::reader_project_navigation) fn linked_groups(&self) -> Vec<LinkedGroup> {
        self.linked
            .values()
            .map(|machine| machine.group.clone())
            .collect()
    }

    pub fn has_entries(&self) -> bool {
        self.all_entries().next().is_some()
    }

    pub(super) fn thread_error(&self, entry: &T3Entry) -> Option<&str> {
        let peer = entry.peer.as_ref()?;
        self.linked
            .get(&peer.environment_id)?
            .thread_error
            .as_deref()
    }

    pub(super) fn entry(&self, id: &str) -> Option<&T3Entry> {
        self.all_entries().find(|entry| entry.id == id)
    }

    pub fn active_is_linked(&self) -> bool {
        self.active_id
            .as_deref()
            .is_some_and(|id| id.starts_with(LINKED_PREFIX))
    }

    pub(super) fn active_entry(&self) -> Option<&T3Entry> {
        self.entry(self.active_id.as_deref()?)
    }

    fn peer_snapshot(&self, entry: &T3Entry) -> Option<&Snapshot> {
        let peer = entry.peer.as_ref()?;
        self.linked
            .get(&peer.environment_id)
            .map(|machine| &machine.snapshot)
    }

    pub(super) fn manager_binding(
        &self,
        entry: &T3Entry,
    ) -> Option<&Result<catalog::ManagerBinding, String>> {
        let bindings = if entry.peer.is_some() {
            &self.peer_snapshot(entry)?.manager_bindings
        } else {
            &self.manager_bindings
        };
        bindings.get(raw_project_id(entry))
    }

    pub(super) fn thread_for(
        &self,
        entry: &T3Entry,
        thread_id: &str,
    ) -> Option<&okilum_t3::stream::shell::Thread> {
        let threads = if entry.peer.is_some() {
            &self.peer_snapshot(entry)?.threads
        } else {
            &self.threads
        };
        threads.get(thread_id)
    }

    pub(super) fn project_for(&self, entry: &T3Entry) -> Option<&okilum_t3::Project> {
        self.peer_snapshot(entry)
            .map_or(&self.projects, |snapshot| &snapshot.projects)
            .get(raw_project_id(entry))
    }

    pub(super) fn threads_for<'a>(
        &'a self,
        entry: &'a T3Entry,
    ) -> impl Iterator<Item = &'a okilum_t3::stream::shell::Thread> {
        let project_id = raw_project_id(entry);
        self.peer_snapshot(entry)
            .map_or(&self.threads, |snapshot| &snapshot.threads)
            .values()
            .filter(move |thread| thread.project_id == project_id)
    }
}

pub(super) fn raw_project_id(entry: &T3Entry) -> &str {
    entry
        .project
        .appearance
        .executor_project
        .as_deref()
        .unwrap_or(&entry.id)
}

#[derive(Clone)]
struct Vaults {
    current: PathBuf,
    state: Option<PathBuf>,
    open: Vec<PathBuf>,
}

pub(super) fn start_linked_picker<H: Host>(
    host: &mut H,
    epoch: u64,
    gateway: Arc<dyn ManagerGateway>,
    access: NetworkAccess,
    cx: &mut Context<H>,
) {
    let vaults = Vaults {
        current: host.vault_root().to_path_buf(),
        state: host.session_directory().map(Path::to_path_buf),
        open: host.open_vault_roots(cx),
    };
    let worker = cx.spawn(async move |this, cx| {
        let executor = cx.background_executor().clone();
        let mut initial = true;
        while access.allowed() {
            let Ok(visible) = this.update(cx, |host, _| {
                host.navigation().section == Section::Projects
                    || host.project_picker_open()
                    || (viewing_t3_dashboard(host) && host.navigation().t3.active_is_linked())
            }) else {
                return;
            };
            if !visible && !initial {
                executor.timer(REFRESH_INTERVAL).await;
                continue;
            }
            initial = false;
            let source = gateway.clone();
            let links = executor
                .spawn(async move { source.linked_environments() })
                .await;
            match links {
                Ok(links) => {
                    let active = this.update(cx, |host, _| {
                        let directory = &host.navigation().t3;
                        directory.active_entry().and_then(|entry| {
                            let peer = entry.peer.as_ref()?;
                            Some((
                                peer.environment_id.clone(),
                                raw_project_id(entry).to_owned(),
                            ))
                        })
                    });
                    let Ok(active) = active else {
                        return;
                    };
                    let mut pending = FuturesUnordered::new();
                    for link in links {
                        let source = gateway.clone();
                        let selected = active
                            .as_ref()
                            .filter(|(id, _)| id == &link.identity.environment_id)
                            .map(|(_, id)| id.clone());
                        let vaults = vaults.clone();
                        let executor = executor.clone();
                        let access = access.clone();
                        pending.push(async move {
                            read_machine(&executor, source, link, selected, vaults, &access).await
                        });
                    }
                    let mut machines = BTreeMap::new();
                    while let Some(machine) = pending.next().await {
                        machines.insert(machine.group.identity.environment_id.clone(), machine);
                    }
                    if this
                        .update(cx, |host, cx| {
                            let directory = &mut host.navigation_mut().t3;
                            if directory.epoch != epoch || directory.linked == machines {
                                return;
                            }
                            directory.linked = machines;
                            refresh_t3_picker(host, cx);
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                Err(GatewayError::NotConnected | GatewayError::Unsupported { .. }) => return,
                Err(error) => {
                    if this
                        .update(cx, |host, cx| {
                            let directory = &mut host.navigation_mut().t3;
                            if directory.epoch != epoch || directory.linked.is_empty() {
                                return;
                            }
                            for machine in directory.linked.values_mut() {
                                machine.group.error = Some(error.to_string());
                                machine.snapshot = Snapshot::default();
                                machine.thread_error = None;
                            }
                            refresh_t3_picker(host, cx);
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
            executor.timer(REFRESH_INTERVAL).await;
        }
    });
    host.navigation_mut().t3.linked_worker = Some(worker);
}

async fn read_machine(
    executor: &gpui::BackgroundExecutor,
    gateway: Arc<dyn ManagerGateway>,
    link: LinkedEnvironment,
    selected: Option<String>,
    vaults: Vaults,
    access: &NetworkAccess,
) -> Machine {
    let identity = link.identity;
    let result = if link.status == LinkStatus::Reachable {
        let id = identity.environment_id.clone();
        let access = access.clone();
        executor
            .spawn(async move {
                let projects = gateway.linked_projects(&id)?;
                let mut catalog = catalog::Catalog::default();
                catalog.replace_projects(projects);
                let mut thread_error = None;
                let project_ids: Vec<String> = catalog
                    .projects
                    .values()
                    .filter(|project| catalog::visible(project))
                    .map(|project| project.id.clone())
                    .collect();
                for project_id in project_ids {
                    if !access.allowed() {
                        break;
                    }
                    match gateway.linked_project_threads(&id, &project_id) {
                        Ok(rows) => {
                            for row in rows {
                                let thread = summary_thread(row, &project_id);
                                catalog.threads.insert(thread.id.clone(), thread);
                            }
                        }
                        Err(error) => {
                            if selected.as_deref() == Some(project_id.as_str()) {
                                thread_error = Some(error.to_string());
                            }
                        }
                    }
                }
                Ok((catalog, thread_error))
            })
            .await
            .map_err(|error: GatewayError| match error {
                GatewayError::NotConnected
                | GatewayError::NotPaired { .. }
                | GatewayError::Expired
                | GatewayError::Revoked => {
                    "Sign in to T3 MCP in Settings to load linked projects".into()
                }
                other => other.to_string(),
            })
    } else if link.status == LinkStatus::Expired {
        Err("Link expired".into())
    } else {
        Err(link
            .last_error
            .unwrap_or_else(|| "Machine unreachable".into()))
    };

    let (snapshot, error, thread_error) = match result {
        Ok((catalog, thread_error)) => {
            let snapshot = make_snapshot(
                executor,
                None,
                &vaults.current,
                vaults.state,
                vaults.open,
                &catalog,
                Some(identity.clone()),
            )
            .await;
            (snapshot, None, thread_error)
        }
        Err(error) => {
            let reason = error.split_whitespace().collect::<Vec<_>>().join(" ");
            (Snapshot::default(), Some(reason), None)
        }
    };
    Machine {
        group: LinkedGroup { identity, error },
        snapshot,
        thread_error,
    }
}
