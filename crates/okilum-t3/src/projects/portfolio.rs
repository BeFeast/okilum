//! Read-only portfolio projection for the Projects picker.
use super::{catalog, picker::T3Entry, Kind, Manager, Project};
use okilum_core::vault_descriptor::{self, Lifecycle};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

const GOALS: &str = "state/dev/portfolio/goals.yaml";
const FOLDER_PREFIX: &str = "portfolio-folder/";
/// Match tier, folder depth for a containment match, and whether the
/// key also names the entry (a tie-break within a tier).
type MatchRank = (u8, usize, bool);
const EXPLICIT: u8 = 3;
const CONTAINED: u8 = 2;
const NAMED: u8 = 1;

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
    cadence: Cadence,
    title: Option<String>,
    #[serde(skip)]
    area: Option<String>,
    /// The declared folder is scratch or archived (rule C1): the goal promotes
    /// no T3 project and its folder-only row appears only in search.
    #[serde(skip)]
    scratch: bool,
    /// `vault:` names a folder that does not resolve inside the vault (rule
    /// C4): deleted, not synced yet, or escaping. The goal promotes nothing.
    #[serde(skip)]
    missing: bool,
    /// The canonical folder, for workspace containment (T2).
    #[serde(skip)]
    real: Option<PathBuf>,
}

impl Portfolio {
    pub fn load(vault: &Path) -> Option<Self> {
        let root = vault.canonicalize().ok()?;
        let source = root.join(GOALS).canonicalize().ok()?;
        if !source.starts_with(&root) {
            return None;
        }
        let mut portfolio: Self =
            serde_yaml::from_str(&std::fs::read_to_string(source).ok()?).ok()?;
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
            // C1 classifies the declared path, not what is on disk now: a
            // deleted or unsynced scratch folder is still scratch. The lexical
            // part sees only the vault-relative path, so a vault that itself
            // sits under a scratch path does not archive every goal; lifecycle
            // comes from the folder or its nearest existing ancestor.
            goal.scratch = relative.is_some_and(|relative| {
                archived_workspace(
                    &relative.to_string_lossy(),
                    normal.map(|relative| vault.join(relative)).as_deref(),
                )
            });
            goal.real = normal.and_then(|relative| {
                let folder = root.join(relative).canonicalize().ok()?;
                (folder.starts_with(&root) && folder.is_dir()).then_some(folder)
            });
            goal.vault = goal
                .real
                .as_deref()
                .map(|folder| vault.join(folder.strip_prefix(&root).expect("checked above")));
            // C4: a declared folder that is not there is never taken as clean.
            goal.missing = explicit && goal.real.is_none();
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
        let ranks: Vec<_> = entries
            .iter()
            .map(|entry| self.ranks(entry, local_environment))
            .collect();
        let bindings = assign(&ranks);
        for entry in &mut entries {
            entry.cadence = Some(Cadence::Weekly);
        }
        for (&key, bound) in &bindings {
            let goal = &self.projects[key];
            for &index in bound {
                let entry = &mut entries[index];
                entry.cadence = Some(goal.cadence);
                if let Some(title) = &goal.title {
                    entry.project.name.clone_from(title);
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
                workspace_vault_folder: None,
                workspace_real_root: None,
                repository: None,
                repository_name: None,
                project: Project {
                    folder,
                    name: title.into(),
                    kind: Kind::Knowledge,
                    environment: None,
                    manager_project: None,
                    manager: Manager::NotStarted,
                    appearance: Default::default(),
                },
                activity: Default::default(),
                threads: Vec::new(),
                cadence: Some(goal.cadence),
                archived: goal.scratch,
            })
        }));
        entries
    }

    /// Every goal `entry` matches, with its rank. An archived entry, a scratch
    /// goal and a goal whose declared folder is missing take part in no match
    /// (rules C1, C2, C4); `env` scopes a goal to one environment (C3).
    fn ranks(&self, entry: &T3Entry, local_environment: Option<&str>) -> Vec<(&str, MatchRank)> {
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
        // T1 names the folder where the workspace really lives (T2-S): a
        // symlink's own name says nothing, and a root that does not resolve
        // has no folder name to match.
        let root = entry
            .workspace_real_root
            .as_deref()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let named = |key: &str| {
            [
                entry.repository_name.as_deref(),
                entry.repository.as_deref(),
                Some(root.as_str()),
            ]
            .into_iter()
            .flatten()
            .filter_map(|path| path.trim_end_matches('/').rsplit('/').next())
            .any(|name| name.trim_end_matches(".git").eq_ignore_ascii_case(key))
        };
        self.projects
            .iter()
            .filter(|(_, goal)| {
                !goal.scratch
                    && !goal.missing
                    && goal
                        .env
                        .as_deref()
                        .is_none_or(|env| Some(env) == environment)
            })
            .filter_map(|(key, goal)| {
                let name_match = named(key);
                // T2 compares real paths: the catalog's canonical workspace
                // folder against the canonical goal folder. A workspace opened
                // through a symlink counts where its target lives, and one the
                // catalog could not resolve is no T2 match. A tracked folder
                // alone cannot establish a workspace-root match.
                let workspace_match = goal.real.as_ref().filter(|folder| {
                    entry
                        .workspace_vault_folder
                        .as_ref()
                        .is_some_and(|path| path.starts_with(folder))
                });
                let rank = if goal.t3.iter().any(|candidate| candidate == id) {
                    (EXPLICIT, 0, name_match)
                } else if let Some(folder) = workspace_match {
                    (CONTAINED, folder.components().count(), name_match)
                } else if name_match {
                    (NAMED, 0, true)
                } else {
                    return None;
                };
                Some((key.as_str(), rank))
            })
            .collect()
    }
}

/// The assignment rule, in one place (`docs/projects-picker.md`, "Assignment
/// rule"). `ranks[i]` lists the goals entry `i` matches. Returns, per goal, the
/// entries it binds. Activity and input order never take part.
fn assign<'a>(ranks: &[Vec<(&'a str, MatchRank)>]) -> BTreeMap<&'a str, Vec<usize>> {
    // A1: an entry competes only for its strongest goals. With one, it is a
    // clear candidate; with several, it blocks each of them and binds none.
    let mut contenders: BTreeMap<&str, Vec<(usize, MatchRank, bool)>> = BTreeMap::new();
    for (index, goals) in ranks.iter().enumerate() {
        let Some(best) = goals.iter().map(|&(_, rank)| rank).max() else {
            continue;
        };
        let strongest: Vec<_> = goals.iter().filter(|&&(_, rank)| rank == best).collect();
        let clear = strongest.len() == 1;
        for &&(key, rank) in &strongest {
            contenders
                .entry(key)
                .or_default()
                .push((index, rank, clear));
        }
    }
    contenders
        .into_iter()
        .filter_map(|(key, contenders)| {
            let best = contenders.iter().map(|&(_, rank, _)| rank).max()?;
            let bound: Vec<_> = if best.0 == EXPLICIT {
                // A2: every clear explicit candidate binds; one goal may name
                // several T3 projects.
                contenders
                    .iter()
                    .filter(|&&(_, rank, clear)| rank.0 == EXPLICIT && clear)
                    .map(|&(index, ..)| index)
                    .collect()
            } else {
                // A3: a fallback binds only a single, clear strongest candidate.
                let top: Vec<_> = contenders
                    .iter()
                    .filter(|&&(_, rank, _)| rank == best)
                    .collect();
                match top.as_slice() {
                    [&(index, _, true)] => vec![index],
                    _ => Vec::new(),
                }
            };
            (!bound.is_empty()).then_some((key, bound))
        })
        .collect()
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

/// Every input the picker derives from a T3 workspace path, behind one gate
/// (`docs/projects-picker.md`, "Local filesystem precondition"). The reported
/// path is looked up on this machine only when the workspace is local: the
/// main connection's server runs on this machine. Any other workspace (the main
/// connection to a server on another machine, or a linked project) is looked up
/// only as a resolved local copy of a known vault; otherwise its vault folder
/// (T2), lifecycle (C2) and real root come from nothing but the reported path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspacePaths {
    pub vault: Option<catalog::ProjectVault>,
    pub linked_vault_issue: Option<catalog::LinkedVaultIssue>,
    /// The workspace's own vault folder, for containment (T2).
    pub workspace_vault_folder: Option<PathBuf>,
    /// The path whose folder name T1 matches (T1, T1-S, T1-R).
    pub workspace_real_root: Option<PathBuf>,
    /// A scratch or archived workspace (C2).
    pub archived: bool,
}

impl WorkspacePaths {
    pub fn resolve(
        vault: &Path,
        known_vaults: &[PathBuf],
        project: &crate::Project,
        local: bool,
    ) -> Self {
        let root = project.workspace_root.as_str();
        let (resolved, linked_vault_issue, real_root) = if local {
            (
                catalog::resolve_vault(vault, known_vaults, project),
                None,
                // A symlink's own name does not count, and a root that does
                // not resolve has no name.
                Path::new(root).canonicalize().ok(),
            )
        } else {
            let (resolved, issue) =
                match catalog::resolve_linked_vault(vault, known_vaults, project) {
                    Ok(resolved) => (resolved, None),
                    Err(issue) => (None, Some(issue)),
                };
            // This machine cannot resolve the server's path.
            (resolved, issue, Some(PathBuf::from(root)))
        };
        let workspace_vault_folder = resolved
            .as_ref()
            .filter(|resolved| resolved.from_workspace_root)
            .map(|resolved| resolved.folder.clone());
        let lifecycle = workspace_vault_folder
            .as_deref()
            .or_else(|| local.then(|| Path::new(root)));
        Self {
            archived: archived_workspace(root, lifecycle),
            vault: resolved,
            linked_vault_issue,
            workspace_vault_folder,
            workspace_real_root: real_root,
        }
    }
}

/// Classify scratch roots lexically, including remote paths. Lifecycle comes
/// from `local_workspace` only, which [`WorkspacePaths`] passes for a local
/// workspace or a resolved local vault copy.
fn archived_workspace(root: &str, local_workspace: Option<&Path>) -> bool {
    root.split(['/', '\\'])
        .any(|part| part == "qa-evidence" || part.starts_with("fixture-"))
        || local_workspace.is_some_and(|path| {
            [Some(path), path.canonicalize().ok().as_deref()]
                .into_iter()
                .flatten()
                .flat_map(Path::ancestors)
                .filter(|parent| parent.is_absolute())
                .any(|parent| {
                    Lifecycle::load(parent) == Lifecycle::Archive
                        || vault_descriptor::read(parent).is_some_and(|value| {
                            value["read_only"].as_bool() == Some(true)
                                || value["lifecycle"]["state"].as_str() == Some("read_only")
                        })
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, root: &str) -> T3Entry {
        T3Entry {
            id: id.into(),
            peer: None,
            group: catalog::Group::Code,
            vault_folder: None,
            vault_root: None,
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: Some(root.into()),
            workspace_vault_folder: None,
            // Taken as already resolved; `local` resolves a real path.
            workspace_real_root: Some(root.into()),
            repository: None,
            repository_name: None,
            project: Project {
                folder: PathBuf::new(),
                name: id.into(),
                kind: Kind::Code,
                environment: None,
                manager_project: None,
                manager: Manager::NotStarted,
                appearance: Default::default(),
            },
            activity: Default::default(),
            threads: Vec::new(),
            cadence: None,
            archived: false,
        }
    }

    #[test]
    fn matches_id_then_most_specific_workspace_then_repository_or_root_name() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        for path in [
            "state/dev/portfolio",
            "state/dev/lab",
            "state/dev/fruit/tools",
            "state/homelab",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(
            root.join(GOALS),
            "
projects:
  grove: {vault: state, cadence: hot}
  fruit: {vault: state/dev/fruit, cadence: daily}
  tools: {vault: state/dev/fruit/tools, cadence: parked}
  music: {t3: [studio], cadence: hot, title: Music Studio}
  linked: {t3: [shared], env: remote, cadence: hot}
  repo: {cadence: parked}
  root-name: {cadence: daily}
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
        let workspace = inside(root, "state/dev/fruit/tools/subproject");
        let studio = entry("studio", &workspace);
        let folder = local(root, "in-folder", &workspace);
        let mut repo = entry("checkout", "/work/feature-branch");
        repo.repository = Some("Repository label".into());
        repo.repository_name = Some("repo".into());
        let local = entry("shared", "/workspace/other");
        let mut remote = entry("linked/6/remote/shared", "/remote/elsewhere");
        remote.project.appearance.executor_project = Some("shared".into());
        remote.peer = Some(crate::ServerIdentity {
            environment_id: "remote".into(),
            label: "Remote".into(),
        });
        let mut linked_folder = entry("resolved-copy", "/remote/vaults/grove/state/dev/fruit");
        linked_folder.peer.clone_from(&remote.peer);
        linked_folder.workspace_vault_folder = root.join("state/dev/fruit").canonicalize().ok();
        let mut tracked = entry("tracked-only", "/work/unrelated");
        tracked.vault_folder = Some(root.join("state/dev/fruit"));
        let entries = portfolio.project(
            root,
            Some("local"),
            vec![
                studio,
                folder,
                repo,
                local,
                remote,
                linked_folder,
                tracked,
                entry("another", r"C:\work\root-name"),
            ],
        );
        let by_id = |id: &str| entries.iter().find(|entry| entry.id == id).unwrap();
        assert_eq!(by_id("studio").project.name, "Music Studio");
        assert_eq!(by_id("in-folder").cadence, Some(Cadence::Parked));
        assert_eq!(by_id("portfolio-folder/homelab").project.name, "HomeLab");
        assert_eq!(by_id("checkout").cadence, Some(Cadence::Parked));
        assert_eq!(by_id("shared").cadence, Some(Cadence::Weekly));
        assert_eq!(by_id("linked/6/remote/shared").cadence, Some(Cadence::Hot));
        assert_eq!(by_id("resolved-copy").cadence, Some(Cadence::Daily));
        assert_eq!(by_id("tracked-only").cadence, Some(Cadence::Weekly));
        assert_eq!(by_id("another").cadence, Some(Cadence::Daily));
        assert_eq!(
            by_id("portfolio-folder/homelab").project.folder,
            root.join("state/homelab")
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
            "projects:\n  orchard: {t3: [orchard-id, missing], cadence: hot}\n  grove: {vault: state/dev/orchard, cadence: daily}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let peer = Some(crate::ServerIdentity {
            environment_id: "remote".into(),
            label: "Remote".into(),
        });
        let issues = [
            ("orchard-id", catalog::LinkedVaultIssue::AmbiguousCopy),
            ("by-name", catalog::LinkedVaultIssue::AmbiguousCopy),
            ("missing", catalog::LinkedVaultIssue::MissingCopy),
        ];
        let entries = issues
            .iter()
            .map(|&(id, issue)| {
                let mut linked = entry(id, "/remote/vaults/grove/state/dev/orchard");
                linked.peer.clone_from(&peer);
                linked.linked_vault_issue = Some(issue);
                if id == "by-name" {
                    linked.workspace_root = Some("/remote/vaults/grove".into());
                    linked.workspace_real_root = Some("/remote/vaults/grove".into());
                }
                linked
            })
            .collect();
        let entries = portfolio.project(root, Some("local"), entries);
        for (id, issue) in issues {
            let linked = entries.iter().find(|entry| entry.id == id).unwrap();
            assert_ne!(linked.cadence, Some(Cadence::Weekly), "{id} keeps priority");
            assert_eq!(linked.linked_vault_issue, Some(issue), "{id}");
            assert_eq!(linked.vault_folder, None, "{id}");
            assert_eq!(linked.vault_root, None, "{id}");
            assert_eq!(linked.project.folder, PathBuf::new(), "{id}");
        }
    }

    #[test]
    fn identifies_archive_and_scratch_without_matching_similar_folder_names() {
        let vault = tempfile::tempdir().unwrap();
        let directory = vault.path().join("nested/project");
        std::fs::create_dir_all(&directory).unwrap();
        let descriptor = vault_descriptor::path(vault.path());
        std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
        for content in [
            r#"{"lifecycle":{"state":"archive"}}"#,
            r#"{"lifecycle":{"state":"active","read_only":true}}"#,
            r#"{"read_only":true}"#,
            r#"{"lifecycle":{"state":"read_only"}}"#,
        ] {
            std::fs::write(&descriptor, content).unwrap();
            assert!(archived_workspace("", Some(&directory)));
        }
        std::fs::write(&descriptor, r#"{"lifecycle":{"state":"active"}}"#).unwrap();
        assert!(!archived_workspace("", Some(&directory)));
        assert!(archived_workspace("/build/qa-evidence/screenshot", None));
        assert!(archived_workspace(r"C:\build\fixture-mock\project", None));
        assert!(!archived_workspace("/fixture/qa-evidence-tools", None));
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

    fn named(mut entry: T3Entry, repository: &str) -> T3Entry {
        entry.repository_name = Some(repository.into());
        entry
    }

    fn remote(mut entry: T3Entry) -> T3Entry {
        entry.peer = Some(crate::ServerIdentity {
            environment_id: "remote".into(),
            label: "Remote".into(),
        });
        entry
    }

    /// Creates `folder` in the vault and returns its path.
    fn inside(vault: &Path, folder: &str) -> String {
        let path = vault.join(folder);
        std::fs::create_dir_all(&path).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// A T3 project at `root` with every path input built by
    /// [`WorkspacePaths::resolve`], the gate `path_work` uses, and copied into
    /// the entry the way `path_work` copies it.
    fn resolved(vault: &Path, id: &str, root: &str, local: bool) -> T3Entry {
        let project = crate::Project {
            id: id.into(),
            workspace_root: root.into(),
            ..Default::default()
        };
        let paths = WorkspacePaths::resolve(vault, &[], &project, local);
        let mut entry = entry(id, root);
        entry.vault_folder = paths.vault.as_ref().map(|v| v.folder.clone());
        entry.vault_root = paths.vault.as_ref().map(|v| v.root.clone());
        entry.vault_name = paths.vault.as_ref().map(|v| v.name.clone());
        entry.project.folder = entry.vault_folder.clone().unwrap_or_default();
        entry.linked_vault_issue = paths.linked_vault_issue;
        entry.workspace_vault_folder = paths.workspace_vault_folder;
        entry.workspace_real_root = paths.workspace_real_root;
        entry.archived = paths.archived;
        entry
    }

    /// A project on the main T3 connection to a server on this machine.
    fn local(vault: &Path, id: &str, root: &str) -> T3Entry {
        let server = crate::Environment::new("t3", "http://127.0.0.1:3773").unwrap();
        resolved(vault, id, root, server.on_this_machine())
    }

    /// A project on the main T3 connection when that server is another
    /// machine: its root exists only there and is kept as the server reports
    /// it, even when this machine has something at the same path.
    fn served(vault: &Path, id: &str, root: &str) -> T3Entry {
        let server = crate::Environment::new("t3", "https://t3.example.com").unwrap();
        resolved(vault, id, root, server.on_this_machine())
    }

    /// `folder` in the vault is a symlink to a plain directory `target` beside
    /// the vault. Without symlinks the path is absent, which must not bind either.
    fn linked_out(vault: &Path, folder: &str, target: &str) -> String {
        let link = vault.join(folder);
        let target = vault.with_file_name("outside").join(target);
        std::fs::create_dir_all(&target).unwrap();
        #[cfg(unix)]
        if link.symlink_metadata().is_err() {
            std::os::unix::fs::symlink(&target, &link).unwrap();
        }
        link.to_string_lossy().into_owned()
    }

    /// One row per line of the rule table in `docs/projects-picker.md`.
    const CASES: &[Case] = &[
        Case {
            rule: "A2 explicit IDs bind every listed project",
            goals: &[("music", "t3: [studio, studio-2]")],
            entries: |_| vec![entry("studio", "/work/a"), entry("studio-2", "/work/b")],
            bound: &[("studio", Some("music")), ("studio-2", Some("music"))],
            rows: &[],
        },
        Case {
            rule: "T3 > T2: an explicit ID beats a containing folder",
            goals: &[
                ("music", "t3: [studio]"),
                ("fruit", "vault: state/dev/fruit"),
            ],
            entries: |v| {
                vec![
                    local(v, "studio", &inside(v, "state/dev/fruit/x")),
                    local(v, "other", &inside(v, "state/dev/fruit/y")),
                ]
            },
            bound: &[("studio", Some("music")), ("other", Some("fruit"))],
            rows: &[("fruit", Row::Absent)],
        },
        Case {
            rule: "T2 depth: the closest containing folder wins",
            goals: &[
                ("fruit", "vault: state/dev/fruit"),
                ("tools", "vault: state/dev/fruit/tools"),
            ],
            entries: |v| vec![local(v, "deep", &inside(v, "state/dev/fruit/tools/sub"))],
            bound: &[("deep", Some("tools"))],
            rows: &[("fruit", Row::Shown), ("tools", Row::Absent)],
        },
        Case {
            rule: "T2 > T1: containment beats a name match",
            goals: &[
                ("fruit", "vault: state/dev/fruit"),
                ("orchard", "vault: state/dev/orchard"),
            ],
            entries: |v| {
                vec![named(
                    local(v, "x", &inside(v, "state/dev/fruit/x")),
                    "orchard",
                )]
            },
            bound: &[("x", Some("fruit"))],
            rows: &[("orchard", Row::Shown)],
        },
        Case {
            rule: "T1 a single name match binds",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |_| vec![entry("a", "/work/orchard"), entry("b", "/work/else")],
            bound: &[("a", Some("orchard")), ("b", None)],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "tie-break: inside a tier, also matching the name wins",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |v| {
                vec![
                    named(local(v, "a", &inside(v, "state/dev/orchard/a")), "orchard"),
                    local(v, "b", &inside(v, "state/dev/orchard/b")),
                ]
            },
            bound: &[("a", Some("orchard")), ("b", None)],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "A3 goal-side tie: two equal name matches stay unbound (105408/1)",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |_| {
                vec![
                    named(entry("local", "/work/orchard"), "orchard"),
                    remote(entry("linked", "/remote/src/orchard")),
                ]
            },
            bound: &[("local", None), ("linked", None)],
            rows: &[("orchard", Row::Shown)],
        },
        Case {
            rule: "A3 goal-side tie: two equal containment matches stay unbound",
            goals: &[("fruit", "vault: state/dev/fruit")],
            entries: |v| {
                vec![
                    local(v, "a", &inside(v, "state/dev/fruit/a")),
                    local(v, "b", &inside(v, "state/dev/fruit/b")),
                ]
            },
            bound: &[("a", None), ("b", None)],
            rows: &[("fruit", Row::Shown)],
        },
        Case {
            rule: "A1 entry-side tie: one project naming two goals binds neither",
            goals: &[
                ("orchard", "vault: state/dev/orchard"),
                ("orchard-mirror", "vault: state/dev/orchard-mirror"),
            ],
            entries: |_| vec![named(entry("a", "/work/orchard"), "orchard-mirror")],
            bound: &[("a", None)],
            rows: &[("orchard", Row::Shown), ("orchard-mirror", Row::Shown)],
        },
        Case {
            rule: "A1+A3 a tied project still blocks the goal (105450/1)",
            goals: &[
                ("orchard", "vault: state/dev/orchard"),
                ("orchard-mirror", ""),
            ],
            entries: |_| {
                vec![
                    named(entry("a", "/work/orchard"), "orchard-mirror"),
                    entry("b", "/remote/src/orchard"),
                ]
            },
            bound: &[("a", None), ("b", None)],
            rows: &[("orchard", Row::Shown)],
        },
        Case {
            rule: "A3 a clear stronger candidate beats a weaker tied one",
            goals: &[
                ("orchard", "vault: state/dev/orchard"),
                ("orchard-mirror", ""),
            ],
            entries: |v| {
                vec![
                    named(entry("a", "/work/orchard"), "orchard-mirror"),
                    local(v, "b", &inside(v, "state/dev/orchard/b")),
                ]
            },
            bound: &[("a", None), ("b", Some("orchard"))],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "A4 no re-run: a tied project is not reassigned to the goal left over",
            goals: &[
                ("orchard", "vault: state/dev/orchard"),
                ("orchard-mirror", "vault: state/dev/orchard-mirror"),
            ],
            entries: |v| {
                vec![
                    named(entry("a", "/work/orchard"), "orchard-mirror"),
                    local(v, "b", &inside(v, "state/dev/orchard/b")),
                ]
            },
            bound: &[("a", None), ("b", Some("orchard"))],
            rows: &[("orchard", Row::Absent), ("orchard-mirror", Row::Shown)],
        },
        Case {
            rule: "A2 an explicit ID listed by two goals binds neither; the others still bind",
            goals: &[("music", "t3: [shared, studio]"), ("radio", "t3: [shared]")],
            entries: |_| vec![entry("shared", "/work/a"), entry("studio", "/work/b")],
            bound: &[("shared", None), ("studio", Some("music"))],
            rows: &[],
        },
        Case {
            rule: "C1 a scratch goal promotes no name match (105450/2)",
            goals: &[("repro", "vault: qa-evidence/repro")],
            entries: |_| vec![entry("checkout", "/work/repro")],
            bound: &[("checkout", None)],
            rows: &[("repro", Row::Archived)],
        },
        Case {
            rule: "C1 a scratch goal promotes no explicit ID or contained workspace (105408/2)",
            goals: &[("repro", "vault: qa-evidence/repro, t3: [named-id]")],
            entries: |v| {
                let mut contained = local(v, "contained", &inside(v, "qa-evidence/repro"));
                contained.archived = true;
                vec![entry("named-id", "/work/x"), contained]
            },
            bound: &[("named-id", None), ("contained", None)],
            rows: &[("repro", Row::Archived)],
        },
        Case {
            rule: "C1 a scratch goal does not block another goal",
            goals: &[
                ("repro", "vault: qa-evidence/repro"),
                ("lab", "vault: state/dev/lab"),
            ],
            entries: |_| vec![named(entry("checkout", "/work/repro"), "lab")],
            bound: &[("checkout", Some("lab"))],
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
            rule: "C4 a missing declared folder promotes nothing and blocks nothing",
            goals: &[
                ("orchard", "vault: state/dev/orchard-gone, t3: [studio]"),
                ("lab", "vault: state/dev/lab"),
            ],
            entries: |_| {
                vec![
                    entry("studio", "/work/studio"),
                    named(entry("checkout", "/work/orchard"), "lab"),
                ]
            },
            bound: &[("studio", None), ("checkout", Some("lab"))],
            rows: &[("orchard", Row::Absent), ("lab", Row::Absent)],
        },
        Case {
            rule: "T2 a symlinked workspace counts where its target lives (105564/2)",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |v| {
                vec![local(
                    v,
                    "checkout",
                    &linked_out(v, "state/dev/orchard/checkout", "checkout"),
                )]
            },
            bound: &[("checkout", None)],
            rows: &[("orchard", Row::Shown)],
        },
        Case {
            rule: "T1-S a symlink named after the goal is no name match (105596/1)",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |v| {
                vec![named(
                    local(
                        v,
                        "unrelated",
                        &linked_out(v, "state/dev/orchard/orchard", "unrelated"),
                    ),
                    "unrelated",
                )]
            },
            bound: &[("unrelated", None)],
            rows: &[("orchard", Row::Shown)],
        },
        Case {
            rule: "T1-R a remote server's workspace matches by its reported folder (105626/1)",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |v| {
                // The path exists only on the server, not on this machine.
                let reported = v.with_file_name("server-only").join("orchard");
                vec![
                    served(v, "planning", &reported.to_string_lossy()),
                    served(v, "else", "/work/else"),
                ]
            },
            bound: &[("planning", Some("orchard")), ("else", None)],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "P-C2 a remote server's workspace takes no lifecycle from this machine (105649/1)",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |v| {
                // Absent here, under a local folder that holds an unrelated
                // read-only vault descriptor.
                let workspaces = v.with_file_name("srv-archive").join("workspaces");
                let descriptor = vault_descriptor::path(&workspaces);
                std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
                std::fs::write(descriptor, r#"{"read_only": true}"#).unwrap();
                let reported = workspaces.join("orchard");
                vec![
                    served(v, "planning", &reported.to_string_lossy()),
                    served(v, "else", "/work/else"),
                ]
            },
            bound: &[("planning", Some("orchard")), ("else", None)],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "P-T2 a remote server's workspace is not resolved through a local symlink (105649/2)",
            goals: &[
                ("orchard", "vault: state/dev/orchard"),
                ("studio", "vault: state/dev/studio"),
            ],
            entries: |v| {
                // The same path here is a symlink into another goal's folder.
                let workspaces = v.with_file_name("srv-link").join("workspaces");
                let reported = workspaces.join("orchard");
                std::fs::create_dir_all(&workspaces).unwrap();
                #[cfg(unix)]
                if reported.symlink_metadata().is_err() {
                    std::os::unix::fs::symlink(v.join("state/dev/studio"), &reported).unwrap();
                }
                vec![
                    served(v, "planning", &reported.to_string_lossy()),
                    served(v, "else", "/work/else"),
                ]
            },
            bound: &[("planning", Some("orchard")), ("else", None)],
            rows: &[("orchard", Row::Absent), ("studio", Row::Shown)],
        },
        Case {
            rule: "T2 a workspace path that does not resolve is no containment match",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |v| {
                let gone = v.join("state/dev/orchard/gone");
                vec![local(v, "gone", &gone.to_string_lossy())]
            },
            bound: &[("gone", None)],
            rows: &[("orchard", Row::Shown)],
        },
        Case {
            rule: "C2 an archived project neither binds nor blocks",
            goals: &[("orchard", "vault: state/dev/orchard")],
            entries: |_| {
                let mut old = entry("old", "/build/qa-evidence/orchard");
                old.archived = true;
                vec![old, entry("live", "/work/orchard")]
            },
            bound: &[("old", None), ("live", Some("orchard"))],
            rows: &[("orchard", Row::Absent)],
        },
        Case {
            rule: "C3 env scopes a goal to one environment",
            goals: &[("linked", "t3: [shared], env: remote")],
            entries: |_| {
                let mut linked = remote(entry("linked/6/remote/shared", "/remote/x"));
                linked.project.appearance.executor_project = Some("shared".into());
                vec![entry("shared", "/work/x"), linked]
            },
            bound: &[("shared", None), ("linked/6/remote/shared", Some("linked"))],
            rows: &[],
        },
        Case {
            rule: "B1 a resolved or unresolvable vault keeps its own folder",
            goals: &[(
                "orchard",
                "vault: state/dev/orchard, t3: [resolved, ambiguous]",
            )],
            entries: |v| {
                let mut resolved = entry("resolved", "/work/r");
                resolved.vault_folder = Some(v.join("state/dev/lab"));
                let mut ambiguous = remote(entry("ambiguous", "/remote/a"));
                ambiguous.linked_vault_issue = Some(catalog::LinkedVaultIssue::AmbiguousCopy);
                vec![resolved, ambiguous]
            },
            bound: &[
                ("resolved", Some("orchard")),
                ("ambiguous", Some("orchard")),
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
            "state/dev/orchard-mirror",
            "state/dev/fruit/tools",
            "state/dev/lab",
            "state/dev/studio",
            "qa-evidence/repro",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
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
            .map(|(key, spec)| {
                let spec = if spec.is_empty() {
                    String::new()
                } else {
                    format!("{spec}, ")
                };
                format!("  {key}: {{{spec}cadence: hot, title: '@{key}'}}\n")
            })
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
