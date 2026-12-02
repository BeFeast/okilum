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
        if thread.is_settled() {
            return;
        }
        match thread.effective_status() {
            "running" => self.running += 1,
            "waiting" => self.waiting += 1,
            "failed" => self.failed += 1,
            _ => {}
        }
    }

    pub fn count(&self) -> usize {
        self.running + self.waiting + self.failed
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

/// Classification follows the workspace root. A Code project can still
/// track a folder in this vault.
pub fn group(vault: &Path, project: &Project) -> Group {
    if project.pinned_at.is_some() {
        Group::Pinned
    } else if is_brain(vault, project) {
        Group::Brain
    } else {
        Group::Code
    }
}

pub fn is_brain(vault: &Path, project: &Project) -> bool {
    inside(vault, Path::new(&project.workspace_root))
}

pub fn vault_folder(vault: &Path, project: &Project) -> Option<PathBuf> {
    let existing = |path: &Path| {
        if !inside(vault, path) {
            return None;
        }
        let folder = path.canonicalize().ok()?;
        (folder.is_dir() && inside(vault, &folder)).then_some(folder)
    };
    existing(Path::new(&project.workspace_root)).or_else(|| {
        project
            .tracked_folders
            .iter()
            .flatten()
            .find_map(|folder| existing(Path::new(&folder.path)))
    })
}

fn inside(vault: &Path, path: &Path) -> bool {
    path.strip_prefix(vault).is_ok_and(|relative| {
        relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    })
}
