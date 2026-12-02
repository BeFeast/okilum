//! Project and thread projections for one authenticated T3 environment.
use crate::{
    stream::shell::{Thread, Update},
    Project,
};
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub running: usize,
    pub waiting: usize,
    pub failed: usize,
    pub last_activity_at: Option<DateTime<Utc>>,
}

impl Activity {
    fn record(&mut self, thread: &Thread) {
        // T3 updates updatedAt on new messages. A settled thread still
        // contributes to recency even though it no longer has a live status.
        let latest = [thread.updated_at.as_deref(), thread.settled_at.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|date| date.with_timezone(&Utc))
            .max();
        self.last_activity_at = self.last_activity_at.max(latest);
        // The same predicates as the project dashboard: «waiting» means a
        // pending user input or approval; a thread waiting on its subagents
        // is running, and subagent threads are not counted as running.
        if thread.needs_user() {
            self.waiting += 1;
        } else if thread.is_failed() {
            self.failed += 1;
        } else if thread.is_active() && thread.parent().is_none() {
            self.running += 1;
        }
    }

    pub fn count(&self) -> usize {
        self.running + self.waiting + self.failed
    }

    /// The one state a project row shows, with the number of threads in that
    /// state, so the label and the number agree.
    pub fn headline(&self) -> Option<(State, usize)> {
        [
            (State::Failed, self.failed),
            (State::Waiting, self.waiting),
            (State::Running, self.running),
        ]
        .into_iter()
        .find(|(_, count)| *count > 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Failed,
    Waiting,
    Running,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Waiting => "waiting for you",
            Self::Running => "running",
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    pub projects: BTreeMap<String, Project>,
    pub threads: BTreeMap<String, Thread>,
}

impl Catalog {
    pub fn replace_projects(&mut self, projects: Vec<Project>) {
        self.projects = projects.into_iter().map(|p| (p.id.clone(), p)).collect();
    }

    pub fn apply(&mut self, updates: Vec<Update>) -> bool {
        let mut changed = false;
        for update in updates {
            match update {
                Update::Projects(projects) => {
                    self.replace_projects(projects);
                    changed = true;
                }
                Update::Project(project) => {
                    self.projects.insert(project.id.clone(), *project);
                    changed = true;
                }
                Update::RepositoryIdentities(rows) => {
                    for row in rows {
                        if let Some(project) = self.projects.get_mut(&row.id).filter(|project| {
                            project.workspace_root == row.workspace_root
                                && project.repository_identity != row.repository_identity
                        }) {
                            project.repository_identity = row.repository_identity;
                            changed = true;
                        }
                    }
                }
                Update::Snapshot(threads) => {
                    self.threads = threads
                        .into_iter()
                        .filter(visible_thread)
                        .map(|t| (t.id.clone(), t))
                        .collect();
                    changed = true;
                }
                Update::Thread(thread, true) if visible_thread(&thread) => {
                    if self.threads.get(&thread.id) != Some(thread.as_ref()) {
                        self.threads.insert(thread.id.clone(), *thread);
                        changed = true;
                    }
                }
                Update::Thread(thread, _) => {
                    changed |= self.threads.remove(&thread.id).is_some();
                }
                Update::RemoveThread(id) => {
                    changed |= self.threads.remove(&id).is_some();
                }
                Update::RemoveProject(id) => {
                    changed |= self.projects.remove(&id).is_some();
                    self.threads.retain(|_, t| t.project_id != id);
                }
                Update::Synchronized | Update::Unchanged => {}
            }
        }
        changed
    }

    pub fn activity(&self) -> BTreeMap<String, Activity> {
        let mut activity: BTreeMap<String, Activity> = BTreeMap::new();
        for thread in self.threads.values() {
            activity
                .entry(thread.project_id.clone())
                .or_default()
                .record(thread);
        }
        activity
    }
}

fn visible_thread(thread: &Thread) -> bool {
    thread.archived_at.is_none() && thread.deleted_at.is_none()
}

pub fn visible(project: &Project) -> bool {
    project.archived_at.is_none() && project.deleted_at.is_none()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Pinned,
    Brain,
    Code,
}

impl Group {
    pub const ALL: [Self; 3] = [Self::Pinned, Self::Brain, Self::Code];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pinned => "Pinned",
            Self::Brain => "Brain",
            Self::Code => "Code",
        }
    }
}

/// The vault containing a T3 project's folder: either the currently open vault,
/// another known vault, or a folder marked with `.okilum/` or `.obsidian/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectVault {
    pub root: PathBuf,
    pub name: String,
    pub folder: PathBuf,
    pub from_workspace_root: bool,
}

/// Classification follows the workspace root. A Code project can still
/// track a folder in a vault.
pub fn group(vault: &Path, project: &Project) -> Group {
    if project.pinned_at.is_some() {
        Group::Pinned
    } else if is_brain(vault, project) {
        Group::Brain
    } else {
        Group::Code
    }
}

pub fn group_for_vault(project: &Project, vault: Option<&ProjectVault>) -> Group {
    if project.pinned_at.is_some() {
        Group::Pinned
    } else if vault.is_some_and(|resolved| resolved.from_workspace_root) {
        Group::Brain
    } else {
        Group::Code
    }
}

pub fn is_brain(vault: &Path, project: &Project) -> bool {
    inside(vault, Path::new(&project.workspace_root))
}

pub fn vault_folder(vault: &Path, project: &Project) -> Option<PathBuf> {
    resolve_vault(vault, &[], project).map(|resolved| resolved.folder)
}

/// Resolve which vault (if any) a T3 project belongs to.
///
/// Checks `project.workspace_root` first, then `project.tracked_folders`.
/// A path belongs to a vault when it is (or is inside) `current_vault`, any
/// vault in `known_vaults`, or an ancestor directory with `.okilum/` or
/// `.obsidian/` markers. Never reads note content or scans subdirectories.
pub fn resolve_vault(
    current_vault: &Path,
    known_vaults: &[PathBuf],
    project: &Project,
) -> Option<ProjectVault> {
    let known = canonical_known_vaults(current_vault, known_vaults);
    if let Some((root, folder)) = resolve_path_vault(&known, Path::new(&project.workspace_root)) {
        return Some(ProjectVault {
            name: vault_display_name(&root),
            root,
            folder,
            from_workspace_root: true,
        });
    }
    project
        .tracked_folders
        .iter()
        .flatten()
        .find_map(|tracked| resolve_path_vault(&known, Path::new(&tracked.path)))
        .map(|(root, folder)| ProjectVault {
            name: vault_display_name(&root),
            root,
            folder,
            from_workspace_root: false,
        })
}

fn canonical_known_vaults(current_vault: &Path, known_vaults: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::with_capacity(known_vaults.len() + 1);
    for root in std::iter::once(current_vault).chain(known_vaults.iter().map(PathBuf::as_path)) {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        if !roots.contains(&canonical) {
            roots.push(canonical);
        }
    }
    roots
}

fn resolve_path_vault(known: &[PathBuf], candidate: &Path) -> Option<(PathBuf, PathBuf)> {
    let folder = candidate.canonicalize().ok()?;
    if !folder.is_dir() {
        return None;
    }
    if let Some(root) = known
        .iter()
        .filter(|root| inside(root, &folder))
        .max_by_key(|root| root.as_os_str().len())
    {
        return Some((root.clone(), folder));
    }
    folder
        .ancestors()
        .find(|dir| has_vault_marker(dir))
        .map(|root| (root.to_path_buf(), folder.clone()))
}

fn has_vault_marker(dir: &Path) -> bool {
    dir.join(".okilum").is_dir() || dir.join(".obsidian").is_dir()
}

fn vault_display_name(root: &Path) -> String {
    if let Some(name) = okilum_core::vault_descriptor::read(root)
        .and_then(|value| {
            value
                .get("name")?
                .as_str()
                .map(str::trim)
                .map(str::to_owned)
        })
        .filter(|name| !name.is_empty())
    {
        return name;
    }
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Vault".into())
}

fn inside(vault: &Path, path: &Path) -> bool {
    path.strip_prefix(vault).is_ok_and(|relative| {
        relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    })
}

#[cfg(test)]
mod activity_tests {
    use super::{Activity, State, Thread};
    use crate::stream::shell::BackgroundTask;

    fn thread(id: &str, status: &str) -> Thread {
        Thread {
            id: id.into(),
            project_id: "p".into(),
            title: id.into(),
            status: status.into(),
            ..Default::default()
        }
    }

    fn activity(threads: &[Thread]) -> Activity {
        let mut activity = Activity::default();
        for thread in threads {
            activity.record(thread);
        }
        activity
    }

    #[test]
    fn manager_waiting_on_subagents_is_running_not_waiting_for_you() {
        let mut manager = thread("manager", "running");
        manager.pending_background_tasks = vec![BackgroundTask {
            kind: Some("subagent".into()),
            awaited: Some(true),
        }];
        assert_eq!(manager.effective_status(), "waiting", "control");
        let mut child = thread("child", "running");
        child.parent_thread_id = Some("manager".into());
        let activity = activity(&[manager, child]);
        assert_eq!(activity.waiting, 0);
        assert_eq!(activity.running, 1, "the subagent thread is not counted");
        assert_eq!(activity.headline(), Some((State::Running, 1)));
    }

    #[test]
    fn waiting_for_you_counts_only_user_input_or_approval() {
        let mut input = thread("input", "waiting");
        input.has_pending_user_input = true;
        let mut approval = thread("approval", "waiting");
        approval.has_pending_approvals = true;
        let activity = activity(&[
            input,
            approval,
            thread("busy", "running"),
            thread("queued", "queued"),
            thread("done", "completed"),
        ]);
        assert_eq!((activity.waiting, activity.running), (2, 2));
        assert_eq!(
            activity.headline(),
            Some((State::Waiting, 2)),
            "the number is the number of threads waiting, not of all live ones"
        );
    }

    #[test]
    fn failed_headline_counts_failed_threads_only() {
        let mut settled = thread("old", "failed");
        settled.settled = true;
        let activity = activity(&[
            thread("a", "failed"),
            thread("b", "failed"),
            thread("busy", "running"),
            settled,
        ]);
        assert_eq!(activity.headline(), Some((State::Failed, 2)));
        assert_eq!(Activity::default().headline(), None);
    }
}
