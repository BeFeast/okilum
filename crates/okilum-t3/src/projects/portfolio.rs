//! Read-only portfolio projection for the Projects picker.
//!
//! A goal promotes the T3 projects its `t3:` list names. A goal without that
//! list can also promote a workspace on this machine that lies inside its
//! folder and inside no other goal's folder (rule A4,
//! `docs/projects-picker-fallback.md`). There is no matching by name.
use super::{catalog, picker::T3Entry, Kind, Manager, Project};
use okilum_core::vault_descriptor::{self, Lifecycle};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

const GOALS: &str = "state/dev/portfolio/goals.yaml";
const FOLDER_PREFIX: &str = "portfolio-folder/";
mod binding;
pub use binding::{ManagerBindingEdit, RetainedCreationScopeChanged, RetainedManagerCreation};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Cadence {
    Hot,
    Daily,
    #[default]
    Weekly,
    Parked,
}

impl Cadence {
    pub(super) fn priority(self) -> Option<&'static str> {
        match self {
            Self::Hot => Some("Сейчас"),
            Self::Daily => Some("Активные"),
            Self::Weekly | Self::Parked => None,
        }
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Portfolio {
    projects: BTreeMap<String, Goal>,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct Goal {
    t3: Vec<String>,
    vault: Option<PathBuf>,
    env: Option<String>,
    manager_thread: Option<serde_yaml::Value>,
    cadence: Cadence,
    title: Option<String>,
    #[serde(skip)]
    area: Option<String>,
    #[serde(skip)]
    manager_manifest: Option<Result<catalog::ManagerBinding, String>>,
    /// The declared folder is scratch or archived (rule C1): the goal promotes
    /// no T3 project and its folder-only row appears only in search.
    #[serde(skip)]
    scratch: bool,
    /// `vault:` names a folder that does not resolve inside the vault (rule
    /// C4): deleted, not synced yet, or escaping. The goal promotes nothing.
    #[serde(skip)]
    missing: bool,
    /// The canonical folder `vault:` resolves to inside the vault; the
    /// containment side of rule A4.
    #[serde(skip)]
    real: Option<PathBuf>,
}

impl Portfolio {
    /// Resolve the same goal identity used by the picker. Ambiguous ownership
    /// must not fall through to a different Manager.
    pub fn manager_goal<'a>(
        &'a self,
        entry: &T3Entry,
        local_environment: Option<&str>,
    ) -> Result<Option<(&'a str, Option<&'a str>)>, &'static str> {
        if let Some(slug) = entry.id.strip_prefix(FOLDER_PREFIX) {
            return self
                .projects
                .get_key_value(slug)
                .filter(|(_, goal)| !goal.scratch && !goal.missing)
                .map_or(Ok(None), |(slug, goal)| goal.manager(slug));
        }
        match self.candidates(entry, local_environment).as_slice() {
            [] => Ok(None),
            [slug] => self.projects[*slug].manager(slug),
            _ => Err("More than one portfolio goal lists or contains this T3 project."),
        }
    }

    /// A folder-only goal without a T3 project ID can address its Manager by
    /// thread ID. An explicit project list still uses the normal picker
    /// assignment rules, even when none of its projects is currently visible.
    pub fn folder_manager_scope(&self, id: &str) -> Option<Option<&str>> {
        let goal = self.projects.get(id.strip_prefix(FOLDER_PREFIX)?)?;
        (!goal.scratch && !goal.missing && goal.t3.is_empty()).then_some(goal.env.as_deref())
    }

    pub fn source_present(vault: &Path) -> bool {
        !matches!(std::fs::symlink_metadata(vault.join(GOALS)), Err(error)
            if error.kind() == std::io::ErrorKind::NotFound)
    }

    pub fn manager_manifest(&self, slug: &str) -> Option<&Result<catalog::ManagerBinding, String>> {
        self.projects.get(slug)?.manager_manifest.as_ref()
    }

    pub fn load(vault: &Path) -> Option<Self> {
        let root = vault.canonicalize().ok()?;
        let source = root.join(GOALS).canonicalize().ok()?;
        if !source.starts_with(&root) {
            return None;
        }
        Self::from_source(vault, &root, &std::fs::read_to_string(source).ok()?)
    }

    fn from_source(vault: &Path, root: &Path, source: &str) -> Option<Self> {
        let mut portfolio: Self = serde_yaml::from_str(source).ok()?;
        let dev_areas = Path::new(GOALS)
            .ancestors()
            .nth(2)
            .expect("portfolio has a parent area");
        for (key, goal) in &mut portfolio.projects {
            let declared = goal.vault.take();
            let explicit = declared.is_some();
            let relative = declared.or_else(|| {
                let key = Path::new(key);
                (key.file_name() == Some(key.as_os_str())).then(|| dev_areas.join(key))
            });
            let relative = relative.as_deref();
            let normal = relative.filter(|relative| {
                relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            });
            let real = normal.and_then(|relative| {
                let folder = root.join(relative).canonicalize().ok()?;
                (folder.starts_with(root) && folder.is_dir()).then_some(folder)
            });
            // C1 classifies the declared path, not what is on disk now: a
            // deleted or unsynced scratch folder is still scratch. Only
            // vault-side data counts: the vault-relative path, and lifecycle
            // of the folder (or its nearest existing ancestor) up to the vault
            // root, along the declared path and, when it resolves through a
            // symlink, along the real folder inside the vault as well.
            // The real folder's own vault-relative path counts as well, so a
            // symlink cannot hide a scratch folder behind a plain name.
            goal.scratch = relative.is_some_and(|relative| {
                scratch_path(&relative.to_string_lossy())
                    || normal
                        .is_some_and(|relative| archived_in_vault(&vault.join(relative), vault))
            }) || real.as_deref().is_some_and(|folder| {
                scratch_path(
                    &folder
                        .strip_prefix(root)
                        .unwrap_or(folder)
                        .to_string_lossy(),
                ) || archived_in_vault(folder, root)
            });
            goal.vault = real
                .as_deref()
                .map(|folder| vault.join(folder.strip_prefix(root).expect("checked above")));
            goal.manager_manifest = real.as_deref().and_then(|folder| {
                catalog::ManagerBinding::read(folder)
                    .map_err(|error| format!("{error:#}"))
                    .transpose()
            });
            // C4: a declared folder that is not there is never taken as clean.
            goal.missing = explicit && real.is_none();
            goal.real = real;
            if goal.title.is_none() {
                goal.area = goal
                    .vault
                    .as_deref()
                    .and_then(area_name)
                    .filter(|area| area.eq_ignore_ascii_case(key));
            }
        }
        Some(portfolio)
    }

    pub fn project(
        &self,
        vault: &Path,
        local_environment: Option<&str>,
        mut entries: Vec<T3Entry>,
    ) -> Vec<T3Entry> {
        let listed: Vec<_> = entries
            .iter()
            .map(|entry| self.candidates(entry, local_environment))
            .collect();
        let bindings = assign(&listed);
        for entry in &mut entries {
            entry.cadence = Some(Cadence::Weekly);
        }
        for (&key, bound) in &bindings {
            let goal = &self.projects[key];
            for &index in bound {
                let entry = &mut entries[index];
                entry.cadence = Some(goal.cadence);
                if let Some(title) = &goal.title {
                    let name = std::mem::replace(&mut entry.project.name, title.clone());
                    entry.sort_name.get_or_insert(name);
                }
                // Priority never overrides vault identity: a linked project whose
                // local copy is missing or ambiguous keeps that issue visible
                // instead of borrowing the open vault's folder.
                let unresolved = entry.vault_folder.is_none() && entry.linked_vault_issue.is_none();
                if let (true, Some(folder)) = (unresolved, &goal.vault) {
                    entry.project.folder.clone_from(folder);
                    entry.vault_folder = Some(folder.clone());
                    entry.vault_root = Some(vault.into());
                }
            }
        }
        entries.extend(self.projects.iter().filter_map(|(key, goal)| {
            if bindings.contains_key(key.as_str()) {
                return None;
            }
            let folder = goal.vault.clone()?;
            let title = goal
                .title
                .as_deref()
                .or(goal.area.as_deref())
                .unwrap_or(key);
            Some(T3Entry {
                id: format!("{FOLDER_PREFIX}{key}"),
                peer: None,
                group: catalog::Group::Brain,
                vault_folder: Some(folder.clone()),
                vault_root: Some(vault.into()),
                vault_name: None,
                linked_vault_issue: None,
                workspace_root: None,
                local_workspace: None,
                repository: None,
                project: Project {
                    folder,
                    name: title.into(),
                    kind: Kind::Knowledge,
                    environment: None,
                    manager_project: None,
                    manager: Manager::NotStarted,
                    appearance: Default::default(),
                },
                sort_name: None,
                activity: Default::default(),
                threads: Vec::new(),
                cadence: Some(goal.cadence),
                archived: goal.scratch,
            })
        }));
        entries
    }

    /// The goals `entry` may bind to: the goals whose `t3` list names it, or
    /// when none does, the goals whose folder contains it (rule A4). The
    /// caller binds only a single candidate.
    fn candidates(&self, entry: &T3Entry, local_environment: Option<&str>) -> Vec<&str> {
        let listed = self.listed_by(entry, local_environment);
        if listed.is_empty() {
            self.containing(entry, local_environment)
        } else {
            listed
        }
    }

    /// Rule A4: the goals without a `t3` list whose canonical folder contains
    /// the canonical workspace of a row from this machine, with no scratch or
    /// archived folder in between. `local_workspace` is set only for such
    /// rows; a linked row never matches here. This reads no file: the
    /// evidence was gathered with the snapshot, off the UI thread.
    fn containing(&self, entry: &T3Entry, local_environment: Option<&str>) -> Vec<&str> {
        let Some(workspace) = entry.local_workspace.as_ref() else {
            return Vec::new();
        };
        if entry.archived || entry.peer.is_some() {
            return Vec::new();
        }
        self.projects
            .iter()
            .filter(|(_, goal)| {
                !goal.scratch
                    && !goal.missing
                    && goal.t3.is_empty()
                    && goal
                        .env
                        .as_deref()
                        .is_none_or(|env| Some(env) == local_environment)
                    && goal.real.as_deref().is_some_and(|folder| {
                        workspace.path.starts_with(folder)
                            && !workspace
                                .excluded
                                .iter()
                                .any(|excluded| excluded.starts_with(folder))
                    })
            })
            .map(|(key, _)| key.as_str())
            .collect()
    }

    /// The goals whose `t3` list names `entry` (or its executor project). An
    /// archived entry, a scratch goal and a goal whose declared folder is
    /// missing take part in no binding (rules C1, C2, C4); `env` scopes a goal
    /// to one environment (C3).
    fn listed_by(&self, entry: &T3Entry, local_environment: Option<&str>) -> Vec<&str> {
        if entry.archived {
            return Vec::new();
        }
        let environment = entry
            .peer
            .as_ref()
            .map(|peer| peer.environment_id.as_str())
            .or(local_environment);
        let id = entry
            .project
            .appearance
            .executor_project
            .as_deref()
            .unwrap_or(&entry.id);
        self.projects
            .iter()
            .filter(|(_, goal)| {
                !goal.scratch
                    && !goal.missing
                    && goal
                        .env
                        .as_deref()
                        .is_none_or(|env| Some(env) == environment)
                    && goal.t3.iter().any(|candidate| candidate == id)
            })
            .map(|(key, _)| key.as_str())
            .collect()
    }
}

impl Goal {
    fn manager<'a>(
        &'a self,
        slug: &'a str,
    ) -> Result<Option<(&'a str, Option<&'a str>)>, &'static str> {
        let id = match self.manager_thread.as_ref() {
            None | Some(serde_yaml::Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or("Portfolio manager_thread must be a thread ID.")?,
            ),
        };
        Ok(Some((slug, id)))
    }
}

/// The assignment rule (`docs/projects-picker.md`, "Assignment rule").
/// `listed[i]` names the goals that list (or, by A4, contain) entry `i`. An
/// entry with exactly one such goal binds to it (A1, A4); one with two or
/// more binds to none (A2, and nested goal folders under A4).
/// Returns, per goal, the entries it binds. Activity and input order never
/// take part.
fn assign<'a>(listed: &[Vec<&'a str>]) -> BTreeMap<&'a str, Vec<usize>> {
    let mut bindings: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, goals) in listed.iter().enumerate() {
        if let [key] = goals.as_slice() {
            bindings.entry(key).or_default().push(index);
        }
    }
    bindings
}

fn area_name(folder: &Path) -> Option<String> {
    let source = std::fs::read_to_string(folder.join("@index.md")).ok()?;
    let yaml = okilum_core::properties::frontmatter_block(&source)?;
    let fields: serde_yaml::Mapping = serde_yaml::from_str(yaml).ok()?;
    fields.get("area")?.as_str().map(str::to_owned)
}

pub fn is_folder_entry(id: &str) -> bool {
    id.starts_with(FOLDER_PREFIX)
}

/// A scratch workspace (a `qa-evidence` or `fixture-*` component in its
/// reported path, local or remote) or one whose resolved vault folder is
/// archived or read-only. Lifecycle is read only inside a vault the catalog
/// resolved from the workspace root, never at an unresolved path.
pub fn archived_workspace(root: &str, vault: Option<&catalog::ProjectVault>) -> bool {
    scratch_path(root)
        || vault
            .filter(|vault| vault.from_workspace_root)
            .is_some_and(|vault| archived_in_vault(&vault.folder, &vault.root))
}

/// Rule A4 evidence for a workspace on this machine, read off the UI thread
/// with the picker snapshot and shared by the picker and Manager resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalWorkspace {
    /// The canonical workspace directory, inside the canonical vault.
    pub path: PathBuf,
    /// `path` and its ancestors inside the vault that are scratch, archived
    /// or read-only. A goal folder at or above one of them does not contain
    /// the workspace.
    pub excluded: Vec<PathBuf>,
}

impl LocalWorkspace {
    /// The evidence for `workspace_root` now. `previous` is the evidence of
    /// an earlier snapshot of the same row: kept only while the workspace
    /// still resolves to the same directory, so a removed workspace or a
    /// symlink retargeted elsewhere drops its binding on the next snapshot.
    /// `None` for a relative, missing or out-of-vault workspace.
    pub fn read(workspace_root: &str, vault: &Path, previous: Option<Self>) -> Option<Self> {
        let path = Path::new(workspace_root)
            .is_absolute()
            .then(|| Path::new(workspace_root).canonicalize().ok())
            .flatten()
            .filter(|path| path.is_dir())?;
        if let Some(previous) = previous.filter(|previous| previous.path == path) {
            return Some(previous);
        }
        let root = vault.canonicalize().ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        let excluded = path
            .ancestors()
            .take_while(|parent| parent.starts_with(&root))
            .filter(|parent| {
                parent
                    .file_name()
                    .is_some_and(|name| scratch_path(&name.to_string_lossy()))
                    || archived_folder(parent)
            })
            .map(Path::to_path_buf)
            .collect();
        Some(Self { path, excluded })
    }
}

fn scratch_path(path: &str) -> bool {
    path.split(['/', '\\'])
        .any(|part| part == "qa-evidence" || part.starts_with("fixture-"))
}

/// Whether `folder` or an ancestor up to and including the vault `root` is
/// archived or read-only.
fn archived_in_vault(folder: &Path, root: &Path) -> bool {
    folder
        .ancestors()
        .take_while(|parent| parent.starts_with(root))
        .any(archived_folder)
}

/// Whether `folder` itself is archived or read-only.
fn archived_folder(folder: &Path) -> bool {
    Lifecycle::load(folder) == Lifecycle::Archive
        || vault_descriptor::read(folder).is_some_and(|value| {
            value["read_only"].as_bool() == Some(true)
                || value["lifecycle"]["state"].as_str() == Some("read_only")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn entry(id: &str, root: &str) -> T3Entry {
        T3Entry {
            id: id.into(),
            peer: None,
            group: catalog::Group::Code,
            vault_folder: None,
            vault_root: None,
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: Some(root.into()),
            local_workspace: None,
            repository: None,
            project: Project {
                folder: PathBuf::new(),
                name: id.into(),
                kind: Kind::Code,
                environment: None,
                manager_project: None,
                manager: Manager::NotStarted,
                appearance: Default::default(),
            },
            sort_name: None,
            activity: Default::default(),
            threads: Vec::new(),
            cadence: None,
            archived: false,
        }
    }

    fn remote(mut entry: T3Entry) -> T3Entry {
        entry.peer = Some(crate::ServerIdentity {
            environment_id: "remote".into(),
            label: "Remote".into(),
        });
        entry
    }

    #[test]
    fn binds_explicit_ids_and_shows_folder_rows_for_the_rest() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        for path in [
            "state/dev/portfolio",
            "state/dev/lab",
            "state/dev/fruit",
            "state/homelab",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(
            root.join(GOALS),
            "
projects:
  fruit: {vault: state/dev/fruit, cadence: daily}
  music: {t3: [studio], cadence: hot, title: Music Studio}
  linked: {t3: [shared], env: remote, cadence: hot}
  homelab: {vault: state/homelab, cadence: daily}
  lab: {cadence: hot}
  escape: {vault: ../outside}
",
        )
        .unwrap();
        std::fs::write(
            root.join("state/homelab/@index.md"),
            "---\narea: HomeLab\n---\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let local = entry("shared", "/workspace/other");
        let mut linked = remote(entry("linked/6/remote/shared", "/remote/elsewhere"));
        linked.project.appearance.executor_project = Some("shared".into());
        // Name and folder matches without an ID do not bind (#3593).
        let mut named = entry("checkout", "/work/fruit");
        named.repository = Some("fruit".into());
        let mut inside = entry("inside", &root.join("state/dev/lab/x").to_string_lossy());
        inside.vault_folder = Some(root.join("state/dev/lab/x"));
        let entries = portfolio.project(
            root,
            Some("local"),
            vec![
                entry("studio", "/work/studio"),
                local,
                linked,
                named,
                inside,
            ],
        );
        let by_id = |id: &str| entries.iter().find(|entry| entry.id == id).unwrap();
        assert_eq!(by_id("studio").project.name, "Music Studio");
        assert_eq!(by_id("studio").cadence, Some(Cadence::Hot));
        assert_eq!(by_id("shared").cadence, Some(Cadence::Weekly));
        assert_eq!(by_id("linked/6/remote/shared").cadence, Some(Cadence::Hot));
        assert_eq!(by_id("checkout").cadence, Some(Cadence::Weekly));
        assert_eq!(by_id("inside").cadence, Some(Cadence::Weekly));
        assert_eq!(by_id("portfolio-folder/homelab").project.name, "HomeLab");
        assert_eq!(
            by_id("portfolio-folder/homelab").project.folder,
            root.join("state/homelab")
        );
        assert_eq!(
            by_id("portfolio-folder/fruit").cadence,
            Some(Cadence::Daily)
        );
        assert_eq!(
            by_id("portfolio-folder/lab").project.folder,
            root.join("state/dev/lab")
        );
        assert!(!entries
            .iter()
            .any(|entry| entry.id == "portfolio-folder/escape"));
    }

    #[test]
    fn keeps_linked_vault_issues_when_a_goal_has_a_local_folder() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir_all(root.join("state/dev/portfolio")).unwrap();
        std::fs::create_dir_all(root.join("state/dev/orchard")).unwrap();
        std::fs::write(
            root.join(GOALS),
            "projects:\n  orchard: {t3: [orchard-id, missing], cadence: hot}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let issues = [
            ("orchard-id", catalog::LinkedVaultIssue::AmbiguousCopy),
            ("missing", catalog::LinkedVaultIssue::MissingCopy),
        ];
        let entries = issues
            .iter()
            .map(|&(id, issue)| {
                let mut linked = remote(entry(id, "/remote/vaults/grove/state/dev/orchard"));
                linked.linked_vault_issue = Some(issue);
                linked
            })
            .collect();
        let entries = portfolio.project(root, Some("local"), entries);
        for (id, issue) in issues {
            let linked = entries.iter().find(|entry| entry.id == id).unwrap();
            assert_eq!(linked.cadence, Some(Cadence::Hot), "{id} keeps priority");
            assert_eq!(linked.linked_vault_issue, Some(issue), "{id}");
            assert_eq!(linked.vault_folder, None, "{id}");
            assert_eq!(linked.vault_root, None, "{id}");
            assert_eq!(linked.project.folder, PathBuf::new(), "{id}");
        }
    }

    #[test]
    fn identifies_archive_and_scratch_without_matching_similar_folder_names() {
        let scratch = tempfile::tempdir().unwrap();
        let vault = scratch.path().join("vault");
        let directory = vault.join("nested/project");
        std::fs::create_dir_all(&directory).unwrap();
        let resolved = catalog::ProjectVault {
            root: vault.clone(),
            name: "vault".into(),
            folder: directory.clone(),
            from_workspace_root: true,
        };
        let tracked = catalog::ProjectVault {
            from_workspace_root: false,
            ..resolved.clone()
        };
        let descriptor = vault_descriptor::path(&vault);
        std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
        for content in [
            r#"{"lifecycle":{"state":"archive"}}"#,
            r#"{"lifecycle":{"state":"active","read_only":true}}"#,
            r#"{"read_only":true}"#,
            r#"{"lifecycle":{"state":"read_only"}}"#,
        ] {
            std::fs::write(&descriptor, content).unwrap();
            assert!(archived_workspace("", Some(&resolved)), "{content}");
            // A folder the project only tracks says nothing about its root.
            assert!(!archived_workspace("", Some(&tracked)), "{content}");
        }
        std::fs::write(&descriptor, r#"{"lifecycle":{"state":"active"}}"#).unwrap();
        assert!(!archived_workspace("", Some(&resolved)));
        // A descriptor above the vault root is not vault-side data.
        let outer = vault_descriptor::path(scratch.path());
        std::fs::create_dir_all(outer.parent().unwrap()).unwrap();
        std::fs::write(&outer, r#"{"read_only":true}"#).unwrap();
        assert!(!archived_workspace("", Some(&resolved)));
        assert!(archived_workspace("/build/qa-evidence/screenshot", None));
        assert!(archived_workspace(r"C:\build\fixture-mock\project", None));
        assert!(!archived_workspace("/fixture/qa-evidence-tools", None));
    }

    #[test]
    fn a_goal_in_an_archived_folder_promotes_nothing() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir_all(root.join("state/dev/portfolio")).unwrap();
        let folder = root.join("state/dev/old");
        let descriptor = vault_descriptor::path(&folder);
        std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
        std::fs::write(&descriptor, r#"{"lifecycle":{"state":"archive"}}"#).unwrap();
        std::fs::write(
            root.join(GOALS),
            "projects:\n  old: {vault: state/dev/old, t3: [studio], cadence: hot}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let entries = portfolio.project(root, None, vec![entry("studio", "/work/studio")]);
        let by_id = |id: &str| entries.iter().find(|entry| entry.id == id).unwrap();
        assert_eq!(by_id("studio").cadence, Some(Cadence::Weekly));
        assert!(by_id("portfolio-folder/old").archived_in_picker());
    }

    /// Marks `archive/` archived and links `link` to `archive/orchard`.
    fn archive_with_symlink(root: &Path, link: &str) {
        let descriptor = vault_descriptor::path(&root.join("archive"));
        std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
        std::fs::write(&descriptor, r#"{"lifecycle":{"state":"archive"}}"#).unwrap();
        std::fs::create_dir_all(root.join("archive/orchard")).unwrap();
        let link = root.join(link);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("archive/orchard"), link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(root.join("archive/orchard"), link).unwrap();
    }

    /// Review 105747/1: lifecycle is read along the folder a symlink resolves
    /// to, not only along the declared path.
    #[test]
    fn a_goal_symlinked_into_an_archived_folder_promotes_nothing() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir_all(root.join("state/dev/portfolio")).unwrap();
        archive_with_symlink(root, "state/dev/orchard");
        std::fs::write(
            root.join(GOALS),
            "projects:\n  orchard: {vault: state/dev/orchard, t3: [orch], cadence: hot}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let entries = portfolio.project(root, Some("local"), vec![entry("orch", "/work/orch")]);
        let by_id = |id: &str| entries.iter().find(|entry| entry.id == id).unwrap();
        assert_eq!(by_id("orch").cadence, Some(Cadence::Weekly));
        assert_eq!(by_id("orch").project.name, "orch");
        let folder = by_id("portfolio-folder/orchard");
        assert!(folder.archived_in_picker());
        let mut model =
            super::super::picker::PickerModel::new(root.into(), Default::default(), Vec::new());
        model.refresh_t3(entries.clone(), Vec::new(), Vec::new(), None);
        let ids = |model: &super::super::picker::PickerModel| {
            model
                .groups()
                .into_iter()
                .flat_map(|group| group.rows)
                .filter_map(|row| row.key.t3_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&model), ["orch"], "archived folder row only in search");
        model.set_query("orchard");
        assert_eq!(ids(&model), ["portfolio-folder/orchard"]);
    }

    #[test]
    fn parked_projects_in_activity_are_search_only() {
        use super::super::picker::{Order, PickerModel};

        let mut parked = entry("parked", "/work/parked");
        parked.cadence = Some(Cadence::Parked);
        let active = entry("active", "/work/active");
        let mut model = PickerModel::new(PathBuf::new(), Default::default(), Vec::new());
        model.refresh_t3(vec![parked, active], Vec::new(), Vec::new(), None);
        model.set_order(Order::Activity);
        let ids = |model: &PickerModel| {
            model
                .groups()
                .into_iter()
                .flat_map(|group| group.rows)
                .filter_map(|row| row.key.t3_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&model), ["active"]);
        model.set_query("parked");
        assert_eq!(ids(&model), ["parked"]);
    }

    /// Review 105747/2: a portfolio whose goal binds nothing leaves the
    /// ordinary sections and the palette's first five rows as on main.
    #[test]
    fn a_portfolio_that_binds_nothing_keeps_the_ordinary_order() {
        use super::super::picker::{Order, PickerModel, T3Thread};
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir_all(root.join("state/dev/portfolio")).unwrap();
        std::fs::write(
            root.join(GOALS),
            "projects: {offline: {t3: [offline-id], cadence: hot}}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let entries: Vec<_> = ["A", "B", "C", "D", "E", "F"]
            .into_iter()
            .map(|name| {
                let mut entry = entry(&name.to_lowercase(), &format!("/work/{name}"));
                entry.project.name = name.into();
                if name == "F" {
                    let at = "2026-12-04T09:00:00Z".parse().unwrap();
                    entry.activity.last_activity_at = Some(at);
                    entry.threads.push(T3Thread {
                        id: "thread-f".into(),
                        title: "Dated work".into(),
                        status: "running".into(),
                        settled: false,
                        last_activity_at: Some(at),
                    });
                }
                entry
            })
            .collect();
        let projected = portfolio.project(root, Some("local"), entries.clone());
        let listing = |entries: Vec<T3Entry>, order: Order| {
            let mut model = PickerModel::new(root.into(), Default::default(), Vec::new());
            model.refresh_t3(entries, Vec::new(), Vec::new(), None);
            model.set_order(order);
            let groups: Vec<_> = model
                .groups()
                .into_iter()
                .map(|group| {
                    let ids: Vec<_> = group.rows.into_iter().filter_map(|r| r.key.t3_id).collect();
                    (group.label, ids)
                })
                .collect();
            // The command palette's empty query: the first five distinct rows.
            let mut seen = std::collections::BTreeSet::new();
            let palette: Vec<_> = groups
                .iter()
                .flat_map(|(_, ids)| ids.iter().cloned())
                .filter(|id| seen.insert(id.clone()))
                .take(5)
                .collect();
            (groups, palette)
        };
        for order in [Order::Groups, Order::Activity] {
            assert_eq!(
                listing(projected.clone(), order),
                listing(entries.clone(), order),
                "{order:?}"
            );
        }
        let (groups, palette) = listing(projected, Order::Groups);
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(
            groups,
            [("Code".to_string(), ids(&["a", "b", "c", "d", "e", "f"]))]
        );
        assert_eq!(palette, ["a", "b", "c", "d", "e"]);
    }

    /// Review 105831/1: a weekly goal's title relabels its project but leaves
    /// the ordinary and linked order, and the palette's first five, as on main.
    #[test]
    fn a_portfolio_title_keeps_the_ordinary_order() {
        use super::super::picker::{LinkedGroup, PickerModel};
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        std::fs::create_dir_all(root.join("state/dev/portfolio")).unwrap();
        std::fs::write(
            root.join(GOALS),
            "projects: {rename-f: {t3: [f], cadence: weekly, title: \"0 F\"}}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let six = |linked: bool| -> Vec<T3Entry> {
            ["A", "B", "C", "D", "E", "F"]
                .into_iter()
                .map(|name| {
                    let mut entry = entry(&name.to_lowercase(), &format!("/work/{name}"));
                    entry.project.name = name.into();
                    if linked {
                        remote(entry)
                    } else {
                        entry
                    }
                })
                .collect()
        };
        let listing = |entries: Vec<T3Entry>, linked: bool| {
            let mut model = PickerModel::new(root.into(), Default::default(), Vec::new());
            let peers = if linked {
                vec![LinkedGroup {
                    identity: crate::ServerIdentity {
                        environment_id: "remote".into(),
                        label: "Remote".into(),
                    },
                    error: None,
                }]
            } else {
                Vec::new()
            };
            model.refresh_t3(entries, Vec::new(), peers, None);
            let groups: Vec<_> = model
                .groups()
                .into_iter()
                .map(|group| {
                    let rows: Vec<_> = group
                        .rows
                        .into_iter()
                        .filter_map(|row| row.key.t3_id.map(|id| (id, row.project.name)))
                        .collect();
                    (group.label, rows)
                })
                .collect();
            let mut seen = std::collections::BTreeSet::new();
            let palette: Vec<_> = groups
                .iter()
                .flat_map(|(_, rows)| rows.iter().map(|(id, _)| id.clone()))
                .filter(|id| seen.insert(id.clone()))
                .take(5)
                .collect();
            (groups, palette)
        };
        for (linked, label) in [(false, "Code"), (true, "Remote")] {
            let projected = portfolio.project(root, Some("local"), six(linked));
            let (groups, palette) = listing(projected, linked);
            let row = |id: &str, title: &str| (id.to_string(), title.to_string());
            assert_eq!(
                groups,
                [(
                    label.to_string(),
                    vec![
                        row("a", "A"),
                        row("b", "B"),
                        row("c", "C"),
                        row("d", "D"),
                        row("e", "E"),
                        row("f", "0 F"),
                    ]
                )],
                "{label}"
            );
            assert_eq!(palette, ["a", "b", "c", "d", "e"], "{label}");
            assert_eq!(listing(six(linked), linked).1, palette, "{label}");
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Row {
        Absent,
        Shown,
        Archived,
    }

    struct Case {
        rule: &'static str,
        goals: &'static [(&'static str, &'static str)],
        entries: fn(&Path) -> Vec<T3Entry>,
        bound: &'static [(&'static str, Option<&'static str>)],
        rows: &'static [(&'static str, Row)],
    }

    /// One row per line of the rule table in `docs/projects-picker.md`.
    const CASES: &[Case] = &[
        Case {
            rule: "A1 an explicit ID binds; one goal can list several projects",
            goals: &[("orchard", "t3: [studio, studio-2]")],
            entries: |_| {
                vec![
                    entry("studio", "/work/a"),
                    entry("studio-2", "/work/b"),
                    entry("unlisted", "/work/c"),
                ]
            },
            bound: &[
                ("studio", Some("orchard")),
                ("studio-2", Some("orchard")),
                ("unlisted", None),
            ],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "A2 an ID listed by two goals binds neither; the others still bind",
            goals: &[("orchard", "t3: [shared, studio]"), ("lab", "t3: [shared]")],
            entries: |_| vec![entry("shared", "/work/a"), entry("studio", "/work/b")],
            bound: &[("shared", None), ("studio", Some("orchard"))],
            rows: &[("orchard", Row::Absent), ("lab", Row::Shown)],
        },
        Case {
            rule: "A3 a name or folder match without an ID does not bind (#3593)",
            goals: &[
                ("orchard", "vault: state/dev/orchard"),
                ("fruit", "vault: state/dev/fruit"),
            ],
            entries: |v| {
                let mut named = entry("checkout", "/work/orchard");
                named.repository = Some("orchard".into());
                let inside = v.join("state/dev/fruit/tools");
                let mut contained = entry("contained", &inside.to_string_lossy());
                contained.vault_folder = Some(inside);
                contained.project.folder = contained.vault_folder.clone().unwrap();
                vec![named, contained]
            },
            bound: &[("checkout", None), ("contained", None)],
            rows: &[("orchard", Row::Shown), ("fruit", Row::Shown)],
        },
        Case {
            rule: "C1 a scratch goal promotes no explicit ID",
            goals: &[("repro", "vault: qa-evidence/repro, t3: [studio]")],
            entries: |_| vec![entry("studio", "/work/studio")],
            bound: &[("studio", None)],
            rows: &[("repro", Row::Archived)],
        },
        Case {
            rule: "C1 a scratch goal does not block another goal listing the same ID",
            goals: &[
                ("repro", "vault: qa-evidence/repro, t3: [studio]"),
                ("lab", "t3: [studio]"),
            ],
            entries: |_| vec![entry("studio", "/work/studio"), entry("else", "/work/x")],
            bound: &[("studio", Some("lab")), ("else", None)],
            rows: &[("repro", Row::Archived), ("lab", Row::Absent)],
        },
        Case {
            rule: "C1 a deleted scratch folder still promotes no explicit ID (105564/1)",
            goals: &[("repro", "vault: qa-evidence/repro-gone, t3: [studio]")],
            entries: |_| vec![entry("studio", "/work/studio")],
            bound: &[("studio", None)],
            rows: &[("repro", Row::Absent)],
        },
        Case {
            rule: "C1 a folder symlinked into an archived folder promotes nothing (105747/1)",
            goals: &[("orchard", "vault: state/dev/linked-orchard, t3: [orch]")],
            entries: |_| vec![entry("orch", "/work/orch")],
            bound: &[("orch", None)],
            rows: &[("orchard", Row::Archived)],
        },
        Case {
            rule: "C4 a missing declared folder promotes nothing and blocks nothing",
            goals: &[
                ("orchard", "vault: state/dev/orchard-gone, t3: [studio]"),
                ("lab", "t3: [studio]"),
            ],
            entries: |_| vec![entry("studio", "/work/studio"), entry("else", "/work/x")],
            bound: &[("studio", Some("lab")), ("else", None)],
            rows: &[("orchard", Row::Absent), ("lab", Row::Absent)],
        },
        Case {
            rule: "C2 an archived project neither binds nor blocks",
            goals: &[("orchard", "t3: [old, live]"), ("lab", "t3: [old]")],
            entries: |_| {
                let mut old = entry("old", "/build/qa-evidence/orchard");
                old.archived = true;
                vec![old, entry("live", "/work/orchard")]
            },
            bound: &[("old", None), ("live", Some("orchard"))],
            rows: &[("orchard", Row::Absent), ("lab", Row::Shown)],
        },
        Case {
            rule: "C3 env scopes a goal to one environment",
            goals: &[("lab", "t3: [shared], env: remote")],
            entries: |_| {
                let mut linked = remote(entry("linked/6/remote/shared", "/remote/x"));
                linked.project.appearance.executor_project = Some("shared".into());
                vec![entry("shared", "/work/x"), linked]
            },
            bound: &[("shared", None), ("linked/6/remote/shared", Some("lab"))],
            rows: &[("lab", Row::Absent)],
        },
        Case {
            rule: "B1 a resolved or unresolvable vault keeps its own folder (105130)",
            goals: &[(
                "orchard",
                "vault: state/dev/orchard, t3: [resolved, ambiguous, plain]",
            )],
            entries: |v| {
                let mut resolved = entry("resolved", "/work/r");
                resolved.vault_folder = Some(v.join("state/dev/lab"));
                let mut ambiguous = remote(entry("ambiguous", "/remote/a"));
                ambiguous.linked_vault_issue = Some(catalog::LinkedVaultIssue::AmbiguousCopy);
                vec![resolved, ambiguous, entry("plain", "/work/p")]
            },
            bound: &[
                ("resolved", Some("orchard")),
                ("ambiguous", Some("orchard")),
                ("plain", Some("orchard")),
            ],
            rows: &[("orchard", Row::Absent)],
        },
    ];

    #[test]
    fn assignment_rule_table() {
        let scratch = tempfile::tempdir().unwrap();
        let vault = scratch.path().join("vault");
        let root = vault.as_path();
        for path in [
            "state/dev/portfolio",
            "state/dev/orchard",
            "state/dev/fruit/tools",
            "state/dev/lab",
            "qa-evidence/repro",
            "archive/orchard",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        archive_with_symlink(root, "state/dev/linked-orchard");
        // Every case runs, so a regression names all the rows it breaks.
        let failed: Vec<_> = CASES
            .iter()
            .filter(|case| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check_case(root, case)))
                    .is_err()
            })
            .map(|case| case.rule)
            .collect();
        assert!(failed.is_empty(), "failing rule rows: {failed:#?}");
    }

    fn check_case(root: &Path, case: &Case) {
        let goals: String = case
            .goals
            .iter()
            .map(|(key, spec)| format!("  {key}: {{{spec}, cadence: hot, title: '@{key}'}}\n"))
            .collect();
        std::fs::write(root.join(GOALS), format!("projects:\n{goals}")).unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        // Activity and input order never decide: run every permutation.
        for (reverse, newest_first) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let mut input = (case.entries)(root);
            if reverse {
                input.reverse();
            }
            let count = input.len();
            for (position, entry) in input.iter_mut().enumerate() {
                let day = if newest_first {
                    count - position
                } else {
                    position + 1
                };
                entry.activity.last_activity_at =
                    Some(format!("2026-12-{day:02}T10:00:00Z").parse().unwrap());
            }
            let before = input.clone();
            let output = portfolio.project(root, Some("local"), input);
            let context = format!(
                "{} (reverse {reverse}, newest first {newest_first})",
                case.rule
            );
            let by_id = |id: &str| output.iter().find(|entry| entry.id == id);
            for &(id, goal) in case.bound {
                let entry = by_id(id).unwrap();
                let original = before.iter().find(|entry| entry.id == id).unwrap();
                assert_eq!(entry.archived, original.archived, "{id}: {context}");
                match goal {
                    Some(key) => {
                        assert_eq!(entry.project.name, format!("@{key}"), "{id}: {context}");
                        assert_eq!(entry.cadence, Some(Cadence::Hot), "{id}: {context}");
                        let folder = portfolio.projects[key].vault.clone();
                        let takes = original.vault_folder.is_none()
                            && original.linked_vault_issue.is_none()
                            && folder.is_some();
                        let expected = if takes {
                            folder
                        } else {
                            original.vault_folder.clone()
                        };
                        assert_eq!(entry.vault_folder, expected, "{id}: {context}");
                    }
                    None => {
                        assert_eq!(entry.project.name, id, "{id}: {context}");
                        assert_eq!(entry.cadence, Some(Cadence::Weekly), "{id}: {context}");
                        assert_eq!(entry.vault_folder, original.vault_folder, "{id}: {context}");
                        assert_eq!(
                            entry.project.folder, original.project.folder,
                            "{id}: {context}"
                        );
                    }
                }
            }
            for &(key, row) in case.rows {
                let actual = match by_id(&format!("{FOLDER_PREFIX}{key}")) {
                    None => Row::Absent,
                    Some(entry) if entry.archived_in_picker() => Row::Archived,
                    Some(entry) => {
                        assert_eq!(entry.cadence, Some(Cadence::Hot), "{key}: {context}");
                        Row::Shown
                    }
                };
                assert_eq!(actual, row, "row {key}: {context}");
            }
        }
    }
}
