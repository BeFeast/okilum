//! Shared presentation model for the title-bar picker and command palette.
//! Discovery, manifest parsing and live manager checks stay in `projects`.
use super::{
    catalog,
    portfolio::{self, Cadence},
};
use super::{Discovery, Kind, Manager, Project, Status};
use okilum_core::vault_conventions::Folders;
use std::sync::Arc;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

pub const RECENT_LIMIT: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    All,
    Code,
    Knowledge,
    Hybrid,
}
impl KindFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Code, Self::Knowledge, Self::Hybrid];
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Code => "Code",
            Self::Knowledge => "Knowledge",
            Self::Hybrid => "Hybrid",
        }
    }
    fn matches(self, kind: Kind) -> bool {
        self == Self::All
            || matches!(
                (self, kind),
                (Self::Code, Kind::Code)
                    | (Self::Knowledge, Kind::Knowledge)
                    | (Self::Hybrid, Kind::Hybrid)
            )
    }
}
/// How the T3 picker lists projects: by group or by most recent activity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    Groups,
    Activity,
}
impl Order {
    pub const ALL: [Self; 2] = [Self::Groups, Self::Activity];
    pub fn label(self) -> &'static str {
        match self {
            Self::Groups => "Groups",
            Self::Activity => "By activity",
        }
    }
}
pub fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Code => "code",
        Kind::Knowledge => "knowledge",
        Kind::Hybrid => "hybrid",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerIndicator {
    Running,
    NotStarted,
    Idle,
    Checking,
    Unreachable,
}
impl ManagerIndicator {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Manager running",
            Self::NotStarted => "Manager not started",
            Self::Idle => "Manager idle",
            Self::Checking => "Checking manager…",
            Self::Unreachable => "Manager unreachable",
        }
    }
}
/// What a row shows after the project's name (#1520). Only what needs
/// attention or explains activity; an idle, unstarted or still-checking
/// manager, and a T3 that is merely not connected, show nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowStatus {
    /// The manager agent is working right now. The text is the tooltip.
    Active(String),
    /// `ops/project.yaml` needs fixing. The text is the tooltip.
    Problem(String),
}
/// A manager thread without the T3 environment or project that owns it can
/// never be reached: the manifest itself is incomplete.
pub fn manifest_problem(project: &Project) -> Option<String> {
    if !matches!(project.manager, Manager::Thread(_)) {
        return None;
    }
    let missing = match (&project.environment, &project.manager_project) {
        (Some(_), Some(_)) => return None,
        (None, Some(_)) => "t3.environment",
        (Some(_), None) => "the manager's project_id",
        (None, None) => "t3.environment and the manager's project_id",
    };
    Some(format!(
        "Project manifest names a manager thread but not {missing}"
    ))
}
/// A status is valid only for the manager pointer used by that live listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerObservation {
    pub manager: Manager,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupKey {
    Recent,
    Domain(String),
    Priority(Cadence),
    Linked(String),
    /// `Order::Activity`: `true` for dated projects, `false` for undated.
    Activity(bool),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowKey {
    pub group: GroupKey,
    pub folder: PathBuf,
    pub t3_id: Option<String>,
    pub thread_id: Option<String>,
}
#[derive(Clone, Debug)]
pub struct Row {
    pub key: RowKey,
    pub project: Project,
    pub t3: Option<T3Entry>,
    /// Present when this row matched a thread title during search; selecting it
    /// opens the project directly to this thread.
    pub matched_thread: Option<T3Thread>,
    pub domain: String,
    /// Human breadcrumbs distinguish identical names without exposing absolute paths.
    pub location: String,
    pub manager: ManagerIndicator,
    /// Live reason behind the manager state, if the listing gave one.
    pub manager_detail: Option<String>,
}
impl Row {
    pub fn status(&self) -> Option<RowStatus> {
        if let Some(problem) = manifest_problem(&self.project) {
            return Some(RowStatus::Problem(problem));
        }
        (self.manager == ManagerIndicator::Running).then(|| {
            RowStatus::Active(match &self.manager_detail {
                Some(detail) => format!("Manager agent is working · {detail}"),
                None => "Manager agent is working".into(),
            })
        })
    }
}
/// A folder with a manifest that cannot be read. It is shown as a muted row
/// in its own domain; the full reason lives in the row's tooltip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub folder: PathBuf,
    pub name: String,
    pub location: String,
    pub detail: String,
}
#[derive(Clone, Debug)]
pub struct Group {
    pub key: GroupKey,
    pub label: String,
    /// Matching projects, including those hidden by collapse.
    pub count: usize,
    pub collapsed: bool,
    pub rows: Vec<Row>,
    pub problems: Vec<Problem>,
    pub unavailable: Option<String>,
}

/// A T3 thread belonging to a project, used for thread-title search in the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T3Thread {
    pub id: String,
    pub title: String,
    pub status: String,
    pub settled: bool,
    pub last_activity_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// A picker entry projected from the T3 catalog in the context of this vault.
#[derive(Clone, Debug, PartialEq)]
pub struct T3Entry {
    pub id: String,
    pub peer: Option<crate::ServerIdentity>,
    pub group: catalog::Group,
    pub vault_folder: Option<PathBuf>,
    pub vault_root: Option<PathBuf>,
    pub vault_name: Option<String>,
    pub linked_vault_issue: Option<catalog::LinkedVaultIssue>,
    pub workspace_root: Option<String>,
    /// The canonical workspace directory and its lifecycle evidence, only
    /// for a row from a T3 server on this machine (a loopback primary
    /// connection) whose workspace exists inside this vault. Direct remote and linked rows leave it empty. Only automatic
    /// portfolio matching reads it (rule A4, #3593).
    pub local_workspace: Option<super::portfolio::LocalWorkspace>,
    /// The portfolio cadence; `None` when the open vault has no portfolio.
    pub cadence: Option<Cadence>,
    /// A scratch workspace or one in an archived or read-only vault.
    pub archived: bool,
    pub repository: Option<String>,
    pub project: Project,
    /// The T3 project name when a portfolio title replaced `project.name`.
    /// The sections keep main's order by sorting on it; the title only labels.
    pub sort_name: Option<String>,
    pub activity: catalog::Activity,
    pub threads: Vec<T3Thread>,
}

impl T3Entry {
    pub fn archived_in_picker(&self) -> bool {
        self.archived && self.cadence.is_some()
    }

    pub fn group_label(&self) -> &str {
        self.peer
            .as_ref()
            .map_or(self.group.label(), |peer| &peer.label)
    }

    /// Human-readable vault location for this entry relative to the currently
    /// open `current_vault`, or `None` when the project has no vault.
    pub fn vault_location(&self, current_vault: &Path) -> Option<String> {
        let folder = self.vault_folder.as_deref()?;
        let vault_root = self.vault_root.as_deref().unwrap_or(current_vault);
        let relative = folder.strip_prefix(vault_root).ok()?;
        let inner = okilum_core::vault::note_path(relative);
        if vault_root == current_vault {
            if inner.is_empty() {
                Some(
                    self.vault_name
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .unwrap_or("Vault")
                        .to_owned(),
                )
            } else {
                Some(inner)
            }
        } else {
            let name = self
                .vault_name
                .as_deref()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    vault_root
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .filter(|name| !name.is_empty())
                })
                .unwrap_or_else(|| "Vault".into());
            if inner.is_empty() {
                Some(name)
            } else {
                Some(format!("{name}/{inner}"))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LinkedGroup {
    pub identity: crate::ServerIdentity,
    pub error: Option<String>,
}

pub struct PickerModel {
    vault: PathBuf,
    folders: Arc<Folders>,
    projects: Vec<Project>,
    errors: Vec<(PathBuf, String)>,
    query: String,
    filter: KindFilter,
    order: Order,
    collapsed: BTreeSet<String>,
    recent: Vec<PathBuf>,
    observations: BTreeMap<PathBuf, ManagerObservation>,
    t3: Option<Vec<T3Entry>>,
    recent_t3: Vec<String>,
    linked: Vec<LinkedGroup>,
    connection_error: Option<String>,
}
impl PickerModel {
    /// `recent` is most-recent-first, scoped to this vault. It records confirmed
    /// opens, not mere selection requests. The host owns preference persistence.
    pub fn new(vault: PathBuf, discovery: Discovery, recent: Vec<PathBuf>) -> Self {
        let folders = Folders::load(&vault);
        Self::new_with_folders(vault, discovery, recent, folders)
    }

    pub fn new_with_folders(
        vault: PathBuf,
        discovery: Discovery,
        recent: Vec<PathBuf>,
        folders: Arc<Folders>,
    ) -> Self {
        let mut model = Self {
            vault,
            folders,
            projects: Vec::new(),
            errors: Vec::new(),
            query: String::new(),
            filter: KindFilter::All,
            order: Order::Groups,
            collapsed: BTreeSet::new(),
            recent,
            observations: BTreeMap::new(),
            t3: None,
            recent_t3: Vec::new(),
            linked: Vec::new(),
            connection_error: None,
        };
        model.refresh(discovery);
        model
    }
    pub fn refresh(&mut self, discovery: Discovery) {
        self.errors = discovery.errors;
        self.projects.clear();
        let mut seen = BTreeSet::new();
        for project in discovery.projects {
            if domain(&self.vault, &self.folders, &project.folder).is_none() {
                self.errors
                    .push((project.folder, "Project is outside this vault".into()));
            } else if seen.insert(project.folder.clone()) {
                self.projects.push(project);
            }
        }
        self.projects.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.folder.cmp(&b.folder))
        });
    }
    pub fn refresh_t3(
        &mut self,
        mut entries: Vec<T3Entry>,
        recent: Vec<String>,
        mut linked: Vec<LinkedGroup>,
        error: Option<String>,
    ) {
        entries.sort_by_cached_key(|entry| {
            let name = entry.sort_name.as_deref().unwrap_or(&entry.project.name);
            (name.to_lowercase(), entry.id.clone())
        });
        self.t3 = Some(entries);
        self.recent_t3 = recent;
        linked.sort_by_cached_key(|group| {
            (
                group.identity.label.to_lowercase(),
                group.identity.environment_id.clone(),
            )
        });
        self.linked = linked;
        self.connection_error = error;
    }

    pub fn is_t3(&self) -> bool {
        self.t3.is_some()
    }

    pub fn connection_error(&self) -> Option<&str> {
        self.connection_error.as_deref()
    }

    fn t3_project_haystack(&self, entry: &T3Entry) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(10);
        parts.push(entry.project.name.clone());
        if let Some(location) = entry.vault_location(&self.vault) {
            parts.push(location);
        }
        if let Some(vault_name) = entry.vault_name.as_deref() {
            parts.push(vault_name.to_owned());
        }
        if let Some(folder) = entry.vault_folder.as_deref() {
            if let Ok(relative) = folder.strip_prefix(&self.vault) {
                if !relative.as_os_str().is_empty() {
                    parts.push(relative.to_string_lossy().into_owned());
                }
                if let Some(vault_name) = self.vault.file_name() {
                    parts.push(vault_name.to_string_lossy().into_owned());
                }
            }
            if let Some(folder_name) = folder.file_name() {
                parts.push(folder_name.to_string_lossy().into_owned());
            }
        }
        let root = entry.workspace_root.as_deref().or(entry
            .project
            .appearance
            .source_checkout
            .as_deref());
        if let Some(root) = root {
            parts.push(root.to_owned());
            parts.push(path_segments(root));
        }
        if let Some(repository) = entry.repository.as_deref() {
            parts.push(repository.to_owned());
        }
        parts.push(entry.group_label().to_owned());
        if entry.archived_in_picker() {
            parts.push("archived".into());
        }
        okilum_core::vault::fold_search(&parts.join(" "))
    }

    fn t3_matches(&self, entry: &T3Entry, words: &[String]) -> Vec<Option<T3Thread>> {
        if !self.filter.matches(entry.project.kind) {
            return Vec::new();
        }
        if words.is_empty() {
            return if entry.archived_in_picker() {
                Vec::new()
            } else {
                vec![None]
            };
        }
        let project_haystack = self.t3_project_haystack(entry);
        if words.iter().all(|word| project_haystack.contains(word)) {
            return vec![None];
        }
        entry
            .threads
            .iter()
            .filter(|thread| {
                let title = okilum_core::vault::fold_search(&thread.title);
                words
                    .iter()
                    .all(|word| title.contains(word) || project_haystack.contains(word))
                    && words.iter().any(|word| title.contains(word))
            })
            .cloned()
            .map(Some)
            .collect()
    }

    fn t3_row(&self, entry: &T3Entry, group: GroupKey, matched_thread: Option<T3Thread>) -> Row {
        Row {
            key: RowKey {
                group,
                folder: PathBuf::new(),
                t3_id: Some(entry.id.clone()),
                thread_id: matched_thread.as_ref().map(|thread| thread.id.clone()),
            },
            project: entry.project.clone(),
            t3: Some(entry.clone()),
            matched_thread,
            domain: entry.group_label().into(),
            location: entry
                .vault_location(&self.vault)
                .or_else(|| entry.linked_vault_issue.map(|issue| issue.label().into()))
                .unwrap_or_else(|| "без vault".into()),
            manager: ManagerIndicator::NotStarted,
            manager_detail: None,
        }
    }

    fn t3_groups(&self, entries: &[T3Entry]) -> Vec<Group> {
        let words = query_words(&self.query);
        // The title-bar popover lists every project once (01.12 mockup):
        // no Recent section that repeats Pinned rows.
        let mut groups = Vec::new();
        if self.order == Order::Activity {
            return self.activity_groups(entries, &words);
        }
        let portfolio = entries.iter().any(|entry| entry.cadence.is_some());
        let in_rest = |entry: &T3Entry| {
            entry.group == catalog::Group::Pinned
                || (entry.cadence.and_then(Cadence::priority).is_none()
                    && (entry.cadence != Some(Cadence::Parked) || !words.is_empty()))
        };
        let mut add_domain = |key: GroupKey, label: &str, rows: Vec<Row>| {
            let count = rows.len();
            if count > 0 {
                let collapsed = words.is_empty() && self.collapsed.contains(label);
                groups.push(Group {
                    key,
                    label: label.into(),
                    count,
                    collapsed,
                    rows: if collapsed { Vec::new() } else { rows },
                    problems: Vec::new(),
                    unavailable: None,
                });
            }
        };
        for group in catalog::Group::ALL {
            let label = group.label();
            add_domain(
                GroupKey::Domain(label.into()),
                label,
                self.t3_section_rows(
                    entries.iter().filter(|entry| {
                        entry.peer.is_none() && entry.group == group && in_rest(entry)
                    }),
                    &words,
                    &GroupKey::Domain(label.into()),
                    // Ordinary sections keep main's order with or without a
                    // portfolio; only priority groups sort by activity.
                    false,
                ),
            );
            if group == catalog::Group::Pinned {
                for cadence in [Cadence::Hot, Cadence::Daily] {
                    let label = cadence.priority().expect("priority cadence");
                    let key = GroupKey::Priority(cadence);
                    add_domain(
                        key.clone(),
                        label,
                        self.t3_section_rows(
                            entries.iter().filter(|entry| {
                                entry.group != catalog::Group::Pinned
                                    && entry.cadence == Some(cadence)
                            }),
                            &words,
                            &key,
                            true,
                        ),
                    );
                }
            }
        }
        for linked in &self.linked {
            let identity = &linked.identity;
            let key = GroupKey::Linked(identity.environment_id.clone());
            let peer_entries = entries
                .iter()
                .filter(|entry| entry.peer.as_ref() == Some(identity));
            let unfiltered = words.is_empty() && self.filter == KindFilter::All;
            let show_empty = unfiltered && (!portfolio || peer_entries.clone().next().is_none());
            let rows = self.t3_section_rows(
                peer_entries.filter(|entry| in_rest(entry)),
                &words,
                &key,
                false,
            );
            if !rows.is_empty() || self.link_failure_matches(linked, &words) || show_empty {
                groups.push(Group {
                    key,
                    label: identity.label.clone(),
                    count: rows.len(),
                    collapsed: false,
                    rows,
                    problems: Vec::new(),
                    unavailable: linked.error.clone(),
                });
            }
        }
        groups
    }

    fn t3_section_rows<'a>(
        &self,
        entries: impl Iterator<Item = &'a T3Entry>,
        words: &[String],
        key: &GroupKey,
        by_activity: bool,
    ) -> Vec<Row> {
        let mut matching = self.matching_t3(entries, words);
        if by_activity {
            matching.sort_by_cached_key(activity_sort_key);
        }
        matching
            .into_iter()
            .map(|(entry, thread)| self.t3_row(entry, key.clone(), thread))
            .collect()
    }

    fn matching_t3<'a>(
        &self,
        entries: impl Iterator<Item = &'a T3Entry>,
        words: &[String],
    ) -> Vec<(&'a T3Entry, Option<T3Thread>)> {
        entries
            .flat_map(|entry| {
                self.t3_matches(entry, words)
                    .into_iter()
                    .map(move |thread| (entry, thread))
            })
            .collect()
    }

    fn link_failure_matches(&self, linked: &LinkedGroup, words: &[String]) -> bool {
        let label = okilum_core::vault::fold_search(&linked.identity.label);
        linked.error.is_some() && words.iter().all(|word| label.contains(word))
    }

    fn activity_groups(&self, entries: &[T3Entry], words: &[String]) -> Vec<Group> {
        let mut matching = self.matching_t3(
            entries.iter().filter(|entry| {
                !portfolio::is_folder_entry(&entry.id)
                    && (entry.cadence != Some(Cadence::Parked) || !words.is_empty())
            }),
            words,
        );
        matching.sort_by_cached_key(activity_sort_key);
        [(true, "Recent activity"), (false, "No activity date")]
            .into_iter()
            .filter_map(|(dated, label)| {
                let key = GroupKey::Activity(dated);
                let rows: Vec<_> = matching
                    .iter()
                    .filter(|(entry, matched_thread)| {
                        activity_at(entry, matched_thread).is_some() == dated
                    })
                    .map(|(entry, matched_thread)| {
                        self.t3_row(entry, key.clone(), matched_thread.clone())
                    })
                    .collect();
                (!rows.is_empty()).then(|| Group {
                    key,
                    label: label.into(),
                    count: rows.len(),
                    collapsed: false,
                    rows,
                    problems: Vec::new(),
                    unavailable: None,
                })
            })
            .chain(
                self.linked
                    .iter()
                    .filter(|linked| self.link_failure_matches(linked, words))
                    .map(|linked| Group {
                        key: GroupKey::Linked(linked.identity.environment_id.clone()),
                        label: linked.identity.label.clone(),
                        count: 0,
                        collapsed: false,
                        rows: Vec::new(),
                        problems: Vec::new(),
                        unavailable: linked.error.clone(),
                    }),
            )
            .collect()
    }

    pub fn order(&self) -> Order {
        self.order
    }
    pub fn set_order(&mut self, order: Order) {
        self.order = order;
    }

    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
    }
    pub fn filter(&self) -> KindFilter {
        self.filter
    }
    pub fn set_filter(&mut self, filter: KindFilter) {
        self.filter = filter;
    }
    pub fn errors(&self) -> &[(PathBuf, String)] {
        &self.errors
    }
    pub fn recent(&self) -> &[PathBuf] {
        &self.recent
    }
    /// Unchanged observations need no UI work. A changed status can update
    /// dots without disturbing grouped results, selection or scroll position.
    pub fn set_observations(
        &mut self,
        observations: BTreeMap<PathBuf, ManagerObservation>,
    ) -> bool {
        if self.observations == observations {
            return false;
        }
        self.observations = observations;
        true
    }
    pub fn manager_indicator(&self, folder: &Path) -> Option<ManagerIndicator> {
        self.project(folder).map(|project| self.indicator(project))
    }
    pub fn manager_detail(&self, folder: &Path) -> Option<String> {
        let project = self.project(folder)?;
        let observation = self
            .observations
            .get(folder)
            .filter(|o| o.manager == project.manager)?;
        match &observation.status {
            Status::Unreachable(reason) | Status::NotRunning(reason) | Status::Running(reason) => {
                Some(reason.clone())
            }
            _ => None,
        }
    }
    pub fn toggle_domain(&mut self, domain: &str) {
        // Searching reveals matching rows; clearing restores the user's collapse state.
        if self.query.trim().is_empty() && !self.collapsed.remove(domain) {
            self.collapsed.insert(domain.to_owned());
        }
    }
    pub fn project(&self, folder: &Path) -> Option<&Project> {
        self.projects.iter().find(|p| p.folder == folder)
    }
    /// Call only after the host has successfully activated the selected project.
    pub fn record_opened(&mut self, folder: &Path) -> bool {
        if self.project(folder).is_none() {
            return false;
        }
        self.recent.retain(|p| p != folder);
        self.recent.insert(0, folder.to_owned());
        self.recent.truncate(32);
        true
    }
    fn indicator(&self, project: &Project) -> ManagerIndicator {
        if project.manager == Manager::NotStarted {
            return ManagerIndicator::NotStarted;
        }
        let Some(observation) = self
            .observations
            .get(&project.folder)
            .filter(|o| o.manager == project.manager)
        else {
            return ManagerIndicator::Checking;
        };
        match &observation.status {
            Status::Running(_) => ManagerIndicator::Running,
            Status::NotStarted | Status::Missing | Status::Settled => ManagerIndicator::NotStarted,
            Status::NotRunning(_) => ManagerIndicator::Idle,
            Status::Unreachable(_) => ManagerIndicator::Unreachable,
        }
    }
    fn matches(&self, project: &Project) -> bool {
        if !self.filter.matches(project.kind) {
            return false;
        }
        let words = query_words(&self.query);
        if words.is_empty() {
            return true;
        }
        let relative = project
            .folder
            .strip_prefix(&self.vault)
            .unwrap_or(Path::new(""));
        let folder_name = project
            .folder
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let vault_name = self
            .vault
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let haystack = okilum_core::vault::fold_search(&format!(
            "{} {} {} {} {}",
            project.name,
            relative.display(),
            folder_name,
            vault_name,
            kind_label(project.kind)
        ));
        words.iter().all(|word| haystack.contains(word))
    }
    fn location(&self, folder: &Path) -> String {
        folder
            .strip_prefix(&self.vault)
            .unwrap_or(Path::new(""))
            .parent()
            .unwrap_or(Path::new(""))
            .components()
            .filter_map(|c| {
                if let Component::Normal(s) = c {
                    Some(s.to_string_lossy().into_owned())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(" › ")
    }
    /// Problems are listed under their domain (external paths under "Vault")
    /// for the unfiltered kind view; their kind is unknown.
    fn problems(&self) -> BTreeMap<String, Vec<Problem>> {
        let mut result = BTreeMap::<String, Vec<Problem>>::new();
        if self.filter != KindFilter::All {
            return result;
        }
        for (folder, detail) in &self.errors {
            let name = folder
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let location = self.location(folder);
            let relative = folder.strip_prefix(&self.vault).unwrap_or(folder);
            let haystack =
                okilum_core::vault::fold_search(&format!("{name} {}", relative.display()));
            let words = query_words(&self.query);
            if !words.iter().all(|word| haystack.contains(word)) {
                continue;
            }
            result
                .entry(domain(&self.vault, &self.folders, folder).unwrap_or_else(|| "Vault".into()))
                .or_default()
                .push(Problem {
                    folder: folder.clone(),
                    name,
                    location,
                    detail: detail.clone(),
                });
        }
        result
    }
    fn row(&self, project: &Project, group: GroupKey) -> Row {
        let location = self.location(&project.folder);
        Row {
            key: RowKey {
                group,
                folder: project.folder.clone(),
                t3_id: None,
                thread_id: None,
            },
            project: project.clone(),
            t3: None,
            matched_thread: None,
            domain: domain(&self.vault, &self.folders, &project.folder).expect("validated project"),
            location,
            manager: self.indicator(project),
            manager_detail: self.manager_detail(&project.folder),
        }
    }
    pub fn groups(&self) -> Vec<Group> {
        if let Some(entries) = &self.t3 {
            return self.t3_groups(entries);
        }
        let mut groups = Vec::new();
        let mut seen = BTreeSet::new();
        let recent: Vec<_> = self
            .recent
            .iter()
            .filter(|p| seen.insert(*p))
            .filter_map(|p| self.project(p))
            .filter(|p| self.matches(p))
            .take(RECENT_LIMIT)
            .map(|p| self.row(p, GroupKey::Recent))
            .collect();
        if !recent.is_empty() {
            groups.push(Group {
                key: GroupKey::Recent,
                label: "Recent".into(),
                count: recent.len(),
                collapsed: false,
                rows: recent,
                problems: Vec::new(),
                unavailable: None,
            });
        }
        let mut domains = BTreeMap::<String, Vec<&Project>>::new();
        for project in self.projects.iter().filter(|p| self.matches(p)) {
            domains
                .entry(
                    domain(&self.vault, &self.folders, &project.folder).expect("validated project"),
                )
                .or_default()
                .push(project);
        }
        let mut problems = self.problems();
        for label in problems.keys() {
            domains.entry(label.clone()).or_default();
        }
        let mut domains: Vec<_> = domains.into_iter().collect();
        domains.sort_by(|(a, _), (b, _)| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
        for (label, projects) in domains {
            let key = GroupKey::Domain(label.clone());
            let collapsed = self.query.trim().is_empty() && self.collapsed.contains(&label);
            let problems = problems.remove(&label).unwrap_or_default();
            groups.push(Group {
                key: key.clone(),
                count: projects.len() + problems.len(),
                problems: if collapsed { Vec::new() } else { problems },
                unavailable: None,
                collapsed,
                rows: if collapsed {
                    Vec::new()
                } else {
                    projects
                        .into_iter()
                        .map(|p| self.row(p, key.clone()))
                        .collect()
                },
                label,
            });
        }
        groups
    }
}

/// Manifest discovery owns project identity. The descriptor supplies the area label.
fn domain(vault: &Path, folders: &Folders, folder: &Path) -> Option<String> {
    let relative = folder.strip_prefix(vault).ok()?;
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    if !folders.is_legacy() {
        let path = okilum_core::vault::note_path(relative);
        return Some(
            folders
                .layout()
                .and_then(|layout| layout.area_for_path(&path))
                .unwrap_or("—")
                .into(),
        );
    }
    match relative.components().next() {
        Some(Component::Normal(name)) => Some(name.to_string_lossy().into_owned()),
        None => Some("Vault".into()),
        _ => None,
    }
}

fn activity_at(
    entry: &T3Entry,
    matched_thread: &Option<T3Thread>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    matched_thread
        .as_ref()
        .and_then(|thread| thread.last_activity_at)
        .or(entry.activity.last_activity_at)
}

fn activity_sort_key(
    (entry, matched_thread): &(&T3Entry, Option<T3Thread>),
) -> (
    Reverse<Option<chrono::DateTime<chrono::Utc>>>,
    String,
    String,
) {
    (
        Reverse(activity_at(entry, matched_thread)),
        entry.project.name.to_lowercase(),
        matched_thread
            .as_ref()
            .map(|thread| thread.title.to_lowercase())
            .unwrap_or_default(),
    )
}

fn query_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(okilum_core::vault::fold_search)
        .filter(|word| !word.is_empty())
        .collect()
}

fn path_segments(path: &str) -> String {
    path.split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests;
