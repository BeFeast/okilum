//! Linked catalogs use the connected T3 server's forwarding tools. This T3
//! protocol only streams the local shell and individual linked threads.
use super::*;
use futures::{
    channel::mpsc,
    future::{select, Either},
    pin_mut,
    stream::FuturesUnordered,
    StreamExt,
};
use okilum_t3::{
    projects::picker::LinkedGroup, GatewayError, LinkStatus, LinkedEnvironment, ManagerGateway,
    NetworkAccess, ServerIdentity,
};

pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(4);
const MAX_DISCOVERY_BACKOFF: Duration = Duration::from_secs(60);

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
    loading_projects: BTreeSet<String>,
}

impl Directory {
    pub(super) fn all_entries(&self) -> impl Iterator<Item = &T3Entry> {
        self.entries.iter().chain(
            self.linked
                .values()
                .flat_map(|machine| &machine.snapshot.entries),
        )
    }

    /// Group the already-loaded snapshots once by environment and project.
    pub(super) fn dashboard_threads(
        &self,
    ) -> BTreeMap<&str, Vec<&okilum_t3::stream::shell::Thread>> {
        let mut groups = BTreeMap::new();
        let snapshots = std::iter::once((&self.entries, &self.threads)).chain(
            self.linked
                .values()
                .map(|machine| (&machine.snapshot.entries, &machine.snapshot.threads)),
        );
        for (entries, threads) in snapshots {
            let ids: BTreeMap<_, _> = entries
                .iter()
                .map(|entry| (raw_project_id(entry), entry.id.as_str()))
                .collect();
            for thread in threads.values() {
                if let Some(&id) = ids.get(thread.project_id.as_str()) {
                    groups.entry(id).or_insert_with(Vec::new).push(thread);
                }
            }
        }
        groups
    }

    pub(in crate::reader_project_navigation) fn picker_entries(&self) -> Vec<T3Entry> {
        self.portfolio_entries
            .clone()
            .unwrap_or_else(|| self.all_entries().cloned().collect())
    }

    pub(in crate::reader_project_navigation) fn linked_groups(&self) -> Vec<LinkedGroup> {
        self.linked
            .values()
            .map(|machine| machine.group.clone())
            .chain(self.linked_discovery_error.iter().map(|error| LinkedGroup {
                identity: ServerIdentity {
                    environment_id: String::new(),
                    label: "Linked environments".into(),
                },
                error: Some(error.clone()),
            }))
            .collect()
    }

    pub fn has_entries(&self) -> bool {
        self.portfolio_entries.as_ref().map_or_else(
            || self.all_entries().next().is_some(),
            |entries| entries.iter().any(|entry| !entry.archived_in_picker()),
        )
    }

    /// The linked computers' part of [`Self::threads_complete`]. Before their
    /// worker starts, the state of the connection covers them.
    pub(super) fn linked_complete(&self) -> Option<bool> {
        let loading = self.linked_loading
            || !self.linked_pending.is_empty()
            || self
                .linked
                .values()
                .any(|machine| !machine.loading_projects.is_empty());
        if loading && self.linked_worker.is_some() {
            return None;
        }
        Some(
            self.linked_discovery_error.is_none()
                && self
                    .linked
                    .values()
                    .all(|machine| machine.group.error.is_none()),
        )
    }

    /// [`Self::project_threads_complete`] for `entry` on a linked computer.
    /// Its threads arrive apart from the primary T3's, so only a connection
    /// that never reached the linked computers decides for them.
    pub(super) fn peer_threads_complete(&self, environment: &str, entry: &T3Entry) -> Option<bool> {
        if self.linked_worker.is_none() && !self.primary_threads_complete()? {
            return Some(false);
        }
        let pending = self.linked_worker.is_some() && self.linked_pending.contains(environment);
        match self.linked.get(environment) {
            _ if pending || self.linked_project_loading(entry) => None,
            Some(machine) => Some(machine.group.error.is_none()),
            None if self.linked_loading => None,
            None => Some(false),
        }
    }

    pub(super) fn linked_error(&self, environment: &str) -> Option<&str> {
        self.linked.get(environment)?.group.error.as_deref()
    }

    pub(super) fn linked_project_loading(&self, entry: &T3Entry) -> bool {
        entry.peer.as_ref().is_some_and(|peer| {
            self.linked
                .get(&peer.environment_id)
                .is_some_and(|machine| machine.loading_projects.contains(raw_project_id(entry)))
        })
    }

    pub(in crate::reader_project_navigation) fn retry_linked(&mut self) -> bool {
        self.linked_retry.as_mut().is_some_and(|retry| {
            retry
                .try_send(())
                .map_or_else(|error| error.is_full(), |()| true)
        })
    }

    pub(super) fn entry(&self, id: &str) -> Option<&T3Entry> {
        if let Some(entries) = &self.portfolio_entries {
            entries.iter().find(|entry| entry.id == id).or_else(|| {
                self.selected_portfolio_folder
                    .as_ref()
                    .filter(|entry| entry.id == id)
            })
        } else {
            self.all_entries().find(|entry| entry.id == id).or_else(|| {
                self.selected_portfolio_folder
                    .as_ref()
                    .filter(|entry| entry.id == id)
            })
        }
        .or_else(|| self.vault_dashboard.as_ref().filter(|entry| entry.id == id))
    }

    pub fn active_is_linked(&self) -> bool {
        self.active_id
            .as_deref()
            .is_some_and(|id| id.starts_with(LINKED_PREFIX))
    }

    pub(super) fn active_entry(&self) -> Option<&T3Entry> {
        let id = self.active_id.as_deref()?;
        self.folder_manager_entry
            .as_ref()
            .filter(|entry| entry.id == id)
            .or_else(|| self.entry(id))
    }

    pub(super) fn peer_snapshot(&self, entry: &T3Entry) -> Option<&Snapshot> {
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

    #[cfg(test)]
    pub(super) fn insert_linked_for_test(
        &mut self,
        identity: ServerIdentity,
        entries: Vec<T3Entry>,
        threads: BTreeMap<String, okilum_t3::stream::shell::Thread>,
    ) {
        let env_id = identity.environment_id.clone();
        self.linked.insert(
            env_id,
            Machine {
                group: LinkedGroup {
                    identity,
                    error: None,
                },
                snapshot: Snapshot {
                    entries,
                    threads,
                    ..Default::default()
                },
                loading_projects: BTreeSet::new(),
            },
        );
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
    let (retry, mut retries) = mpsc::channel(1);
    host.navigation_mut().t3.linked_retry = Some(retry);
    host.navigation_mut().t3.linked_loading = true;
    let worker = cx.spawn(async move |this, cx| {
        let executor = cx.background_executor().clone();
        let mut initial = true;
        let mut backoff = REFRESH_INTERVAL;
        let mut forced = false;
        loop {
            let Ok(visible) = this.update(cx, |host, _| {
                host.navigation().section == Section::Projects
                    || host.project_picker_open()
                    || (viewing_t3_dashboard(host)
                        && (host.navigation().t3.active_is_linked()
                            || host
                                .navigation()
                                .t3
                                .active_id
                                .as_deref()
                                .is_some_and(portfolio::is_folder_entry)
                            || host.navigation().t3.active_entry().is_some_and(|entry| {
                                entry.vault_folder.as_deref() == Some(host.vault_root())
                            })))
            }) else {
                return;
            };
            let mut delay = REFRESH_INTERVAL;
            if initial || forced || visible || backoff > REFRESH_INTERVAL {
                let first_scan = initial;
                initial = false;
                let source = gateway.clone();
                let links = if access.allowed() {
                    executor
                        .spawn(async move { source.linked_environments() })
                        .await
                } else {
                    Err(GatewayError::NotConnected)
                };
                match links {
                    Ok(links) => {
                        backoff = REFRESH_INTERVAL;
                        if this
                            .update(cx, |host, cx| {
                                let directory = &mut host.navigation_mut().t3;
                                if directory.epoch != epoch {
                                    return;
                                }
                                let had_error = directory.linked_discovery_error.take().is_some();
                                let count = directory.linked.len();
                                directory.linked.retain(|id, _| {
                                    links.iter().any(|link| link.identity.environment_id == *id)
                                });
                                let waiting = directory.linked_pending.len();
                                directory.expect_linked(&links);
                                if had_error
                                    || count != directory.linked.len()
                                    || waiting != directory.linked_pending.len()
                                {
                                    refresh_t3_picker(host, cx);
                                }
                            })
                            .is_err()
                        {
                            return;
                        }
                        let mut pending = FuturesUnordered::new();
                        for link in links {
                            pending.push(refresh_machine(
                                this.clone(),
                                cx.clone(),
                                epoch,
                                gateway.clone(),
                                link,
                                vaults.clone(),
                                access.clone(),
                            ));
                        }
                        while pending.next().await.is_some() {}
                    }
                    Err(error) => {
                        if this
                            .update(cx, |host, cx| {
                                let directory = &mut host.navigation_mut().t3;
                                if directory.epoch == epoch
                                    && directory.fail_linked_discovery(error)
                                {
                                    refresh_t3_picker(host, cx);
                                }
                            })
                            .is_err()
                        {
                            return;
                        }
                        (delay, backoff) = discovery_retry(backoff);
                    }
                }
                if first_scan
                    && this
                        .update(cx, |host, cx| {
                            let directory = &mut host.navigation_mut().t3;
                            if directory.epoch == epoch && directory.linked_loading {
                                directory.linked_loading = false;
                                refresh_t3_picker(host, cx);
                            }
                        })
                        .is_err()
                {
                    return;
                }
            }
            let timer = executor.timer(delay);
            let retry = retries.next();
            pin_mut!(timer, retry);
            forced = match select(retry, timer).await {
                Either::Left((Some(()), _)) => true,
                Either::Left((None, _)) => return,
                Either::Right(_) => false,
            };
        }
    });
    host.navigation_mut().t3.linked_worker = Some(worker);
}

pub(super) fn discovery_retry(backoff: Duration) -> (Duration, Duration) {
    (backoff, (backoff * 2).min(MAX_DISCOVERY_BACKOFF))
}

impl Directory {
    fn fail_linked_discovery(&mut self, error: GatewayError) -> bool {
        if matches!(error, GatewayError::Unsupported { .. }) {
            // A T3 server without environment links has none to show; that is
            // not a failure, so it adds no "Linked environments" error group.
            let changed = self.linked_discovery_error.take().is_some() || !self.linked.is_empty();
            self.linked.clear();
            self.linked_pending.clear();
            return changed;
        }
        let error = failure_reason(error);
        if self.linked.is_empty() {
            if self.linked_discovery_error.as_ref() == Some(&error) {
                return false;
            }
            self.linked_discovery_error = Some(error);
            return true;
        }
        let mut changed = !std::mem::take(&mut self.linked_pending).is_empty();
        for machine in self.linked.values_mut() {
            changed |= machine.fail(&error);
        }
        changed
    }

    /// After a discovery: the computers in `links` that have not been read.
    fn expect_linked(&mut self, links: &[LinkedEnvironment]) {
        let known = |id: &String| self.linked.contains_key(id) && !self.linked_pending.contains(id);
        self.linked_pending = links
            .iter()
            .map(|link| &link.identity.environment_id)
            .filter(|id| !known(id))
            .cloned()
            .collect();
    }
}

impl Machine {
    /// Its read stopped with the connection.
    pub(super) fn stop_loading(&mut self) {
        self.loading_projects.clear();
    }

    /// Names the failure and keeps the rows known before it, like a failed
    /// read of the primary T3. Whether anything changed.
    fn fail(&mut self, error: &str) -> bool {
        if self.group.error.as_deref() == Some(error) && self.loading_projects.is_empty() {
            return false;
        }
        self.group.error = Some(error.to_owned());
        self.loading_projects.clear();
        for entry in &mut self.snapshot.entries {
            entry.activity = catalog::Activity {
                last_activity_at: entry.activity.last_activity_at,
                ..Default::default()
            };
        }
        true
    }
}

fn failure_reason(error: GatewayError) -> String {
    match error {
        GatewayError::NotConnected
        | GatewayError::NotPaired { .. }
        | GatewayError::Expired
        | GatewayError::Revoked
        | GatewayError::InvalidCredential => {
            "Sign in to T3 MCP in Settings to load linked projects".into()
        }
        other => one_line(&other),
    }
}

pub(super) fn one_line(error: &GatewayError) -> String {
    let text = error.to_string();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn refresh_machine<H: Host>(
    this: gpui::WeakEntity<H>,
    mut cx: gpui::AsyncApp,
    epoch: u64,
    gateway: Arc<dyn ManagerGateway>,
    link: LinkedEnvironment,
    vaults: Vaults,
    access: NetworkAccess,
) {
    let identity = link.identity;
    let id = &identity.environment_id;
    let executor = cx.background_executor().clone();
    let projects = match link.status {
        LinkStatus::Reachable => {
            let source = gateway.clone();
            let id = id.clone();
            let access = access.clone();
            executor
                .spawn(async move {
                    if access.allowed() {
                        source.linked_projects(&id).map_err(failure_reason)
                    } else {
                        Err(failure_reason(GatewayError::NotConnected))
                    }
                })
                .await
        }
        LinkStatus::Expired => Err("Link expired".into()),
        LinkStatus::Unreachable => Err(link
            .last_error
            .unwrap_or_else(|| "Machine unreachable".into())),
    };
    let machine = |snapshot, loading_projects: BTreeSet<String>| Machine {
        group: LinkedGroup {
            identity: identity.clone(),
            error: None,
        },
        snapshot,
        loading_projects,
    };
    let publish = |machine: Machine, cx: &mut gpui::AsyncApp| {
        this.update(cx, |host, cx| {
            let directory = &mut host.navigation_mut().t3;
            if directory.epoch != epoch {
                return;
            }
            let read = machine.loading_projects.is_empty() && directory.linked_pending.remove(id);
            let changed = directory.linked.get(id) != Some(&machine);
            if changed {
                directory.linked.insert(id.clone(), machine);
            }
            if read || changed {
                refresh_t3_picker(host, cx);
            }
        })
    };
    let fail = |error: String, cx: &mut gpui::AsyncApp| {
        let _ = this.update(cx, |host, cx| {
            let directory = &mut host.navigation_mut().t3;
            if directory.epoch != epoch {
                return;
            }
            let read = directory.linked_pending.remove(id);
            let failed = directory
                .linked
                .entry(id.clone())
                .or_insert_with(|| machine(Snapshot::default(), BTreeSet::new()))
                .fail(&error);
            if read || failed {
                refresh_t3_picker(host, cx);
            }
        });
    };
    let projects = match projects {
        Ok(projects) => projects,
        Err(error) => {
            fail(error, &mut cx);
            return;
        }
    };
    let mut catalog = catalog::Catalog::default();
    catalog.replace_projects(projects);
    let Ok(loading_projects) = this.update(&mut cx, |host, _| {
        let previous = host.navigation().t3.linked.get(id);
        if let Some(machine) = previous {
            catalog.threads = machine.snapshot.threads.clone();
            catalog.threads.retain(|_, thread| {
                catalog
                    .projects
                    .get(&thread.project_id)
                    .is_some_and(catalog::visible)
            });
        }
        catalog
            .projects
            .values()
            .filter(|project| {
                catalog::visible(project)
                    && previous.is_none_or(|machine| {
                        !machine
                            .snapshot
                            .projects
                            .get(&project.id)
                            .is_some_and(catalog::visible)
                    })
            })
            .map(|project| project.id.clone())
            .collect::<BTreeSet<_>>()
    }) else {
        return;
    };
    let snapshot = async |catalog: &catalog::Catalog| {
        make_snapshot(
            &executor,
            None,
            &vaults.current,
            vaults.state.clone(),
            vaults.open.clone(),
            catalog,
            &RowOrigin::Linked(identity.clone()),
        )
        .await
    };
    if !loading_projects.is_empty() {
        let initial = snapshot(&catalog).await;
        if publish(machine(initial, loading_projects), &mut cx).is_err() {
            return;
        }
    }
    if catalog.projects.values().any(catalog::visible) {
        let id = id.clone();
        let threads = executor
            .spawn(async move {
                if access.allowed() {
                    gateway.linked_threads(&id)
                } else {
                    Err(GatewayError::NotConnected)
                }
            })
            .await;
        match threads {
            Ok(rows) => {
                catalog.threads = rows
                    .into_iter()
                    .filter_map(|row| {
                        let project = catalog.projects.get(row.project_id.as_deref()?)?;
                        catalog::visible(project).then(|| {
                            let thread = summary_thread(row, &project.id);
                            (thread.id.clone(), thread)
                        })
                    })
                    .collect();
            }
            Err(error) => {
                fail(failure_reason(error), &mut cx);
                return;
            }
        }
    }
    let final_snapshot = snapshot(&catalog).await;
    let _ = publish(machine(final_snapshot, BTreeSet::new()), &mut cx);
}

#[cfg(test)]
mod tests {
    use super::{discovery_retry, Directory, Duration, GatewayError, REFRESH_INTERVAL};

    #[test]
    fn not_connected_publishes_a_first_discovery_error_and_keeps_retrying() {
        let mut directory = Directory::default();
        let mut backoff = REFRESH_INTERVAL;
        for expected_seconds in [4, 8, 16, 32, 60, 60] {
            assert_eq!(
                directory.fail_linked_discovery(GatewayError::NotConnected),
                expected_seconds == 4,
            );
            let groups = directory.linked_groups();
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].identity.label, "Linked environments");
            assert!(groups[0].error.as_deref().unwrap().contains("Sign in"));
            let delay;
            (delay, backoff) = discovery_retry(backoff);
            assert_eq!(delay, Duration::from_secs(expected_seconds));
        }
    }

    #[test]
    fn a_server_without_environment_links_shows_no_linked_group() {
        let mut directory = Directory::default();
        assert!(directory.fail_linked_discovery(GatewayError::NotConnected));
        assert_eq!(directory.linked_groups().len(), 1);
        let unsupported = || GatewayError::Unsupported {
            tool: "t3_environment_links".into(),
        };
        assert!(directory.fail_linked_discovery(unsupported()));
        assert!(directory.linked_groups().is_empty());
        assert!(!directory.fail_linked_discovery(unsupported()));
        assert!(directory.linked_groups().is_empty());
    }
}
