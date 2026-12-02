//! Shared presentation model for the title-bar picker and command palette.
//! Discovery, manifest parsing and live manager checks stay in `projects`.
use super::catalog;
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
    Linked(String),
    /// `Order::Activity`: `true` for dated projects, `false` for undated.
    Activity(bool),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowKey {
    pub group: GroupKey,
    pub folder: PathBuf,
    pub t3_id: Option<String>,
}
#[derive(Clone, Debug)]
pub struct Row {
    pub key: RowKey,
    pub project: Project,
    pub t3: Option<T3Entry>,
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

/// A picker entry projected from the T3 catalog in the context of this vault.
#[derive(Clone, Debug, PartialEq)]
pub struct T3Entry {
    pub id: String,
    pub peer: Option<crate::ServerIdentity>,
    pub group: catalog::Group,
    pub vault_folder: Option<PathBuf>,
    pub vault_root: Option<PathBuf>,
    pub vault_name: Option<String>,
    pub repository: Option<String>,
    pub project: Project,
    pub activity: catalog::Activity,
}

impl T3Entry {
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
        entries.sort_by_cached_key(|entry| (entry.project.name.to_lowercase(), entry.id.clone()));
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

    fn t3_groups(&self, entries: &[T3Entry]) -> Vec<Group> {
        let matches = |entry: &T3Entry| {
            let location = entry.vault_location(&self.vault).unwrap_or_default();
            let haystack = format!(
                "{} {} {} {}",
                entry.project.name,
                location,
                entry.repository.as_deref().unwrap_or_default(),
                entry.group_label()
            )
            .to_lowercase();
            self.filter.matches(entry.project.kind)
                && self
                    .query
                    .split_whitespace()
                    .all(|word| haystack.contains(&word.to_lowercase()))
        };
        let row = |entry: &T3Entry, group| Row {
            key: RowKey {
                group,
                folder: PathBuf::new(),
                t3_id: Some(entry.id.clone()),
            },
            project: entry.project.clone(),
            t3: Some(entry.clone()),
            domain: entry.group_label().into(),
            location: entry
                .vault_location(&self.vault)
                .unwrap_or_else(|| "без vault".into()),
            manager: ManagerIndicator::NotStarted,
            manager_detail: None,
        };
        // The title-bar popover lists every project once (01.12 mockup):
        // no Recent section that repeats Pinned rows.
        let mut groups = Vec::new();
        if self.order == Order::Activity {
            return self.activity_groups(entries, &matches, &row);
        }
        for group in catalog::Group::ALL {
            let label = group.label();
            let key = GroupKey::Domain(label.into());
            let collapsed = self.query.trim().is_empty() && self.collapsed.contains(label);
            let matching = entries
                .iter()
                .filter(|entry| entry.peer.is_none() && entry.group == group && matches(entry));
            let count = matching.clone().count();
            if count > 0 {
                groups.push(Group {
                    key: key.clone(),
                    label: label.into(),
                    count,
                    collapsed,
                    rows: if collapsed {
                        Vec::new()
                    } else {
                        matching.map(|entry| row(entry, key.clone())).collect()
                    },
                    problems: Vec::new(),
                    unavailable: None,
                });
            }
        }
        for linked in &self.linked {
            let identity = &linked.identity;
            let key = GroupKey::Linked(identity.environment_id.clone());
            let rows: Vec<_> = entries
                .iter()
                .filter(|entry| entry.peer.as_ref() == Some(identity) && matches(entry))
                .map(|entry| row(entry, key.clone()))
                .collect();
            let unreachable_matches = linked.error.is_some()
                && self
                    .query
                    .split_whitespace()
                    .all(|word| identity.label.to_lowercase().contains(&word.to_lowercase()));
            let unfiltered = self.query.trim().is_empty() && self.filter == KindFilter::All;
            if !rows.is_empty() || unreachable_matches || unfiltered {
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

    fn activity_groups(
        &self,
        entries: &[T3Entry],
        matches: &dyn Fn(&T3Entry) -> bool,
        row: &dyn Fn(&T3Entry, GroupKey) -> Row,
    ) -> Vec<Group> {
        let mut matching: Vec<_> = entries.iter().filter(|entry| matches(entry)).collect();
        matching.sort_by_cached_key(|entry| {
            (
                Reverse(entry.activity.last_activity_at),
                entry.project.name.to_lowercase(),
            )
        });
        [(true, "Recent activity"), (false, "No activity date")]
            .into_iter()
            .filter_map(|(dated, label)| {
                let key = GroupKey::Activity(dated);
                let rows: Vec<_> = matching
                    .iter()
                    .filter(|entry| entry.activity.last_activity_at.is_some() == dated)
                    .map(|entry| row(entry, key.clone()))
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
        let relative = project
            .folder
            .strip_prefix(&self.vault)
            .unwrap_or(Path::new(""));
        let haystack = format!(
            "{} {} {}",
            project.name,
            relative.display(),
            kind_label(project.kind)
        )
        .to_lowercase();
        self.query
            .split_whitespace()
            .all(|word| haystack.contains(&word.to_lowercase()))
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
            let haystack = format!("{name} {}", relative.display()).to_lowercase();
            if !self
                .query
                .split_whitespace()
                .all(|word| haystack.contains(&word.to_lowercase()))
            {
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
            },
            project: project.clone(),
            t3: None,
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

#[cfg(test)]
mod tests;
