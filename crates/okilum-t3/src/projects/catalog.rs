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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerBinding {
    pub thread_id: String,
    pub project_id: Option<String>,
}

impl ManagerBinding {
    /// Dashboards need only the explicit Manager pointer, including knowledge
    /// areas without the executor settings required by the legacy native view.
    pub fn read(folder: &Path) -> anyhow::Result<Option<Self>> {
        let Some(document) = crate::area_files::read(folder, "project")? else {
            return Ok(None);
        };
        let manager = &document.value["t3"]["manager"];
        let thread = &manager["thread_id"];
        if thread.is_null() || thread.as_str().is_some_and(|id| id.trim().is_empty()) {
            return Ok(None);
        }
        let thread_id = crate::projects::thread_id(
            thread
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Manager thread id must be a string"))?,
        )?;
        let project_id = manager["project_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        Ok(Some(Self {
            thread_id,
            project_id,
        }))
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkedVaultIssue {
    MissingCopy,
    AmbiguousCopy,
}

impl LinkedVaultIssue {
    pub fn label(self) -> &'static str {
        match self {
            Self::MissingCopy => "No local vault copy",
            Self::AmbiguousCopy => "Multiple local vault copies",
        }
    }
}

/// Linked T3 catalogs supply absolute workspace and tracked paths, but do
/// not send a vault ID. Match the vault directory name and the entire path
/// inside it. The absolute path itself counts only inside a known local vault.
pub fn resolve_linked_vault(
    current_vault: &Path,
    known_vaults: &[PathBuf],
    project: &Project,
) -> Result<Option<ProjectVault>, LinkedVaultIssue> {
    let known = canonical_known_vaults(current_vault, known_vaults);
    let candidates = std::iter::once((project.workspace_root.as_str(), true)).chain(
        project
            .tracked_folders
            .iter()
            .flatten()
            .map(|tracked| (tracked.path.as_str(), false)),
    );
    let mut missing = false;
    for (candidate, from_workspace_root) in candidates {
        let candidate = candidate.replace('\\', "/");
        if candidate.split('/').any(|part| matches!(part, "." | "..")) {
            continue;
        }
        let path = Path::new(&candidate);
        // Accept an exact path only inside an already known local vault.
        if let Some((root, relative)) = known
            .iter()
            .filter_map(|root| {
                path.strip_prefix(root)
                    .ok()
                    .map(|relative| (root, relative))
            })
            .max_by_key(|(root, _)| root.as_os_str().len())
            .or_else(|| known_vault_through_symlink(&known, path))
        {
            if let Some(folder) = local_linked_folder(root, relative) {
                return Ok(Some(ProjectVault {
                    name: vault_display_name(root),
                    root: root.clone(),
                    folder,
                    from_workspace_root,
                }));
            }
            missing = true;
        }
        // A recognized vaults/<name> prefix also lets a remote-only
        // project distinguish a missing local copy from an ordinary repo.
        let absolute = candidate.starts_with('/')
            || (candidate
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && candidate.get(1..3) == Some(":/"));
        let Some((_, tail)) = candidate.split_once("/vaults/").filter(|_| absolute) else {
            continue;
        };
        let tail = tail.trim_end_matches('/');
        let (name, relative) = tail.split_once('/').unwrap_or((tail, ""));
        if name.is_empty() {
            continue;
        }
        missing = true;
        let relative = Path::new(relative);
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            continue;
        }
        let mut matches = known
            .iter()
            .filter(|root| root.file_name().is_some_and(|base| base == name))
            .filter_map(|root| local_linked_folder(root, relative).map(|folder| (root, folder)));
        if let Some((root, folder)) = matches.next() {
            if matches.next().is_some() {
                return Err(LinkedVaultIssue::AmbiguousCopy);
            }
            return Ok(Some(ProjectVault {
                name: vault_display_name(root),
                root: root.clone(),
                folder,
                from_workspace_root,
            }));
        }
    }
    if missing {
        return Err(LinkedVaultIssue::MissingCopy);
    }
    Ok(None)
}

/// The known vault that `path` enters through a symlink above the vault, and
/// the rest of `path` inside it. Vault roots are canonical, while T3 keeps the
/// spelling a project was added with (`/var/…` for `/private/var/…`, #4378).
///
/// Only resolves directory names, from the top, and stops at the first one
/// missing on this machine. A symlink that leaves the vault ends the search
/// inside it, so it cannot select another vault; [`local_linked_folder`]
/// then refuses the folder.
fn known_vault_through_symlink<'k, 'p>(
    known: &'k [PathBuf],
    path: &'p Path,
) -> Option<(&'k PathBuf, &'p Path)> {
    // Resolving `//server/share` would contact that server on Windows.
    if !path.is_absolute() || path.to_string_lossy().starts_with("//") {
        return None;
    }
    let mut ancestors: Vec<&Path> = path.ancestors().collect();
    ancestors.reverse();
    let mut found: Option<(&PathBuf, &Path)> = None;
    for ancestor in ancestors {
        let Ok(real) = ancestor.canonicalize() else {
            break;
        };
        if found.is_some_and(|(root, _)| !inside(root, &real)) {
            break;
        }
        if let Some(root) = known.iter().find(|root| **root == real) {
            found = Some((root, path.strip_prefix(ancestor).ok()?));
        }
    }
    found
}

fn local_linked_folder(root: &Path, relative: &Path) -> Option<PathBuf> {
    if !inside(Path::new(""), relative) {
        return None;
    }
    let folder = root.join(relative).canonicalize().ok()?;
    (inside(root, &folder) && folder.is_dir()).then_some(folder)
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
    } else if vault.is_some_and(|resolved| resolved.from_workspace_root)
        || obsidian_icloud_root(Path::new(&project.workspace_root)).is_some()
    {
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
/// `.obsidian/` markers, or when it is inside Obsidian’s iCloud container.
/// Never reads note content or scans subdirectories.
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
    let root = folder
        .ancestors()
        .find(|dir| has_vault_marker(dir))
        .or_else(|| obsidian_icloud_root(candidate))?
        .canonicalize()
        .ok()?;
    inside(&root, &folder).then_some((root, folder))
}

/// Obsidian uses one directory per vault beneath this iCloud container.
fn obsidian_icloud_root(path: &Path) -> Option<&Path> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    path.ancestors().find(|ancestor| {
        ancestor.parent().is_some_and(|parent| {
            parent.ends_with("Library/Mobile Documents/iCloud~md~obsidian/Documents")
        })
    })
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
mod linked_vault_tests {
    use super::*;
    use crate::types::TrackedFolder;

    #[test]
    fn obsidian_icloud_workspace_is_brain_even_without_a_local_marker() {
        let scratch = tempfile::tempdir().unwrap();
        let vault = scratch.path().join("vault");
        let icloud = scratch
            .path()
            .join("Library/Mobile Documents/iCloud~md~obsidian/Documents/Old Notebook");
        let area = icloud.join("Music");
        std::fs::create_dir_all(&area).unwrap();
        let mut project = Project {
            workspace_root: area.display().to_string(),
            ..Default::default()
        };

        let resolved = resolve_vault(&vault, &[], &project).unwrap();
        assert_eq!(resolved.root, icloud.canonicalize().unwrap());
        assert!(resolved.from_workspace_root);
        assert_eq!(group_for_vault(&project, Some(&resolved)), Group::Brain);

        project.workspace_root = icloud.join("Unhydrated").display().to_string();
        assert!(resolve_vault(&vault, &[], &project).is_none());
        assert_eq!(group_for_vault(&project, None), Group::Brain);

        project.workspace_root = scratch.path().join("code").display().to_string();
        assert_eq!(group_for_vault(&project, None), Group::Code);
    }

    #[test]
    fn linked_vault_maps_workspace_roots_and_tracked_folders_between_hosts() {
        let scratch = tempfile::tempdir().unwrap();
        let vault = scratch.path().join("Users/fixture/vaults/grove");
        let folder = vault.join("state/dev/karaoke");
        std::fs::create_dir_all(&folder).unwrap();
        let peer_root = "/home/fixture/vaults/grove/state/dev/karaoke";
        let mut project = Project {
            workspace_root: peer_root.into(),
            ..Default::default()
        };
        assert!(resolve_vault(&vault, &[], &project).is_none());
        let resolved = resolve_linked_vault(&vault, &[], &project)
            .unwrap()
            .unwrap();
        assert_eq!(resolved.folder, folder.canonicalize().unwrap());
        assert!(resolved.from_workspace_root);

        project.workspace_root = "/home/fixture/src/karaoke".into();
        project.tracked_folders = Some(vec![TrackedFolder {
            path: peer_root.into(),
        }]);
        let other_vault = scratch.path().join("other");
        std::fs::create_dir_all(&other_vault).unwrap();
        let resolved = resolve_linked_vault(&other_vault, std::slice::from_ref(&vault), &project)
            .unwrap()
            .unwrap();
        assert_eq!(resolved.folder, folder.canonicalize().unwrap());
        assert!(!resolved.from_workspace_root);
        assert_eq!(
            resolve_linked_vault(&other_vault, &[], &project),
            Err(LinkedVaultIssue::MissingCopy)
        );

        let second_copy = scratch.path().join("backup/grove");
        std::fs::create_dir_all(second_copy.join("state/dev/karaoke")).unwrap();
        assert_eq!(
            resolve_linked_vault(&vault, &[second_copy], &project),
            Err(LinkedVaultIssue::AmbiguousCopy)
        );
    }

    #[cfg(unix)]
    #[test]
    fn peer_vault_paths_cannot_follow_a_local_symlink_outside_the_vault() {
        let scratch = tempfile::tempdir().unwrap();
        let vault = scratch.path().join("grove");
        std::fs::create_dir(&vault).unwrap();
        std::os::unix::fs::symlink(scratch.path(), vault.join("outside")).unwrap();
        for path in [
            vault.join("outside").to_string_lossy().into_owned(),
            "/home/fixture/vaults/grove/outside".into(),
        ] {
            let project = Project {
                workspace_root: path,
                ..Default::default()
            };
            assert_eq!(
                resolve_linked_vault(&vault, &[], &project),
                Err(LinkedVaultIssue::MissingCopy)
            );
        }
    }

    /// The app keeps vault roots canonical, while T3 reports the path as the
    /// project was added, perhaps through a symlinked parent (#4378).
    #[cfg(unix)]
    #[test]
    fn linked_paths_through_a_symlinked_parent_reach_the_known_vault() {
        let scratch = tempfile::tempdir().unwrap();
        let base = scratch.path().canonicalize().unwrap();
        let vault = base.join("real/grove");
        std::fs::create_dir_all(vault.join("notes")).unwrap();
        std::fs::create_dir_all(base.join("real/code")).unwrap();
        std::fs::create_dir_all(base.join("real/second/notes")).unwrap();
        let link = |to: &str, at: &str| {
            std::os::unix::fs::symlink(base.join(to), base.join(at)).unwrap();
        };
        link("real", "alias");
        link("real/code", "real/grove/outside");
        link("real/second", "real/grove/second");
        let known = [base.join("real/second")];
        let resolve = |path: &str| {
            let project = Project {
                workspace_root: base.join(path).display().to_string(),
                ..Default::default()
            };
            resolve_linked_vault(&vault, &known, &project)
                .map(|found| found.map(|found| (found.root, found.folder)))
        };
        for spelled in ["real", "alias"] {
            let at = |tail: &str| resolve(&format!("{spelled}/{tail}"));
            assert_eq!(
                at("grove/notes"),
                Ok(Some((vault.clone(), vault.join("notes")))),
                "{spelled}"
            );
            for unavailable in [
                "grove/removed",
                "grove/outside",
                "grove/outside/deeper",
                // Another known vault, but reached by leaving this one.
                "grove/second",
                "grove/second/notes",
            ] {
                assert_eq!(
                    at(unavailable),
                    Err(LinkedVaultIssue::MissingCopy),
                    "{spelled}/{unavailable}"
                );
            }
            // Controls: folders outside every known vault stay unlinked.
            assert_eq!(at("code"), Ok(None), "{spelled}");
            assert_eq!(at("removed"), Ok(None), "{spelled}");
        }
    }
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
