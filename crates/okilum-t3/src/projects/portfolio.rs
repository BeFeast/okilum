//! Read-only portfolio projection for the Projects picker.
use super::{catalog, picker::T3Entry, Kind, Manager, Project};
use okilum_core::vault_descriptor::{self, Lifecycle};
use serde::Deserialize;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

const GOALS: &str = "state/dev/portfolio/goals.yaml";
const FOLDER_PREFIX: &str = "portfolio-folder/";
type MatchRank = (u8, usize, bool);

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
            let relative = goal.vault.take().or_else(|| {
                let key = Path::new(key);
                (key.file_name() == Some(key.as_os_str())).then(|| dev_areas.join(key))
            });
            goal.vault = relative.and_then(|relative| {
                if !relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                {
                    return None;
                }
                let folder = root.join(relative).canonicalize().ok()?;
                let relative = folder.strip_prefix(&root).ok()?;
                folder.is_dir().then(|| vault.join(relative))
            });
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
        let mut matches: Vec<_> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                if entry.archived {
                    return None;
                }
                let (key, goal, rank) = self.find_goal(entry, local_environment)?;
                Some((index, key, goal, rank))
            })
            .collect();
        // Activity never decides a match: an activity update must not move a
        // portfolio project to another T3 project.
        matches.sort_by(|a, b| {
            (Reverse(a.3), &entries[a.0].id).cmp(&(Reverse(b.3), &entries[b.0].id))
        });
        for entry in &mut entries {
            entry.cadence = Some(Cadence::Weekly);
        }

        let mut candidates: BTreeMap<&str, Vec<(usize, &Goal, MatchRank)>> = BTreeMap::new();
        for (index, key, goal, rank) in matches {
            candidates
                .entry(key.as_str())
                .or_default()
                .push((index, goal, rank));
        }
        let mut matched = BTreeSet::new();
        for (key, candidates) in candidates {
            let best = candidates[0].2;
            let bound: Vec<_> = candidates
                .into_iter()
                .take_while(|&(_, _, rank)| match best.0 {
                    3 => rank.0 == 3,
                    _ => rank == best,
                })
                .collect();
            // Several explicit T3 IDs may represent one portfolio project.
            // A fallback binds only a single strongest T3 match; equally
            // ranked fallbacks stay unbound until the goal names a T3 ID.
            if best.0 != 3 && bound.len() > 1 {
                continue;
            }
            matched.insert(key);
            for (index, goal, _) in bound {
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
            if matched.contains(key.as_str()) {
                return None;
            }
            let folder = goal.vault.clone()?;
            // The same scratch/archive classification as a T3 workspace rooted
            // in this folder; the lexical part sees only the vault-relative path.
            let relative = folder.strip_prefix(vault).unwrap_or(&folder);
            let archived = archived_workspace(&relative.to_string_lossy(), Some(&folder));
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
                archived,
            })
        }));
        entries
    }

    fn find_goal(
        &self,
        entry: &T3Entry,
        local_environment: Option<&str>,
    ) -> Option<(&String, &Goal, MatchRank)> {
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
        let root = entry
            .workspace_root
            .as_deref()
            .unwrap_or_default()
            .replace('\\', "/");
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
                goal.env
                    .as_deref()
                    .is_none_or(|env| Some(env) == environment)
            })
            .filter_map(|(key, goal)| {
                let name_match = named(key);
                // A tracked folder alone cannot establish a workspace-root match.
                let workspace_match = goal.vault.as_ref().filter(|folder| {
                    Path::new(&root).starts_with(folder)
                        || entry
                            .workspace_vault_folder
                            .as_ref()
                            .is_some_and(|path| path.starts_with(folder))
                });
                let rank = if goal.t3.iter().any(|candidate| candidate == id) {
                    (3, 0, name_match)
                } else if let Some(folder) = workspace_match {
                    (2, folder.components().count(), name_match)
                } else if name_match {
                    (1, 0, true)
                } else {
                    return None;
                };
                Some((key, goal, rank))
            })
            .fold(None, |best, (key, goal, rank)| match best {
                Some((previous, _)) if previous > rank => best,
                Some((previous, _)) if previous == rank => Some((rank, None)),
                _ => Some((rank, Some((key, goal, rank)))),
            })
            .and_then(|(_, matched)| matched)
    }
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

/// Classify scratch roots lexically, including remote paths. Lifecycle is
/// available for a local workspace or a resolved local copy of a linked vault.
pub fn archived_workspace(root: &str, local_workspace: Option<&Path>) -> bool {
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
        let workspace = root.join("state/dev/fruit/tools/subproject");
        let studio = entry("studio", workspace.to_str().unwrap());
        let folder = entry("in-folder", workspace.to_str().unwrap());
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
        linked_folder.workspace_vault_folder = Some(root.join("state/dev/fruit"));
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
    fn leaves_equally_ranked_fallback_matches_unbound_whatever_their_activity() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        for path in [
            "state/dev/portfolio",
            "state/dev/orchard",
            "state/dev/fruit",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(
            root.join(GOALS),
            "projects:\n  orchard: {vault: state/dev/orchard, cadence: hot}\n  fruit: {vault: state/dev/fruit, cadence: daily}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let fruit = root.join("state/dev/fruit");
        let candidates = |newest: &str| {
            let mut local = entry("local-orchard", "/work/orchard");
            local.repository_name = Some("orchard".into());
            let mut linked = entry("linked-orchard", "/remote/src/orchard");
            linked.peer = Some(crate::ServerIdentity {
                environment_id: "remote".into(),
                label: "Remote".into(),
            });
            let a = entry("fruit-a", fruit.join("a").to_str().unwrap());
            let b = entry("fruit-b", fruit.join("b").to_str().unwrap());
            let mut entries = vec![local, linked, a, b];
            for entry in &mut entries {
                let date = if entry.id.ends_with(newest) {
                    "2026-12-04T10:00:00Z"
                } else {
                    "2026-12-01T10:00:00Z"
                };
                entry.activity.last_activity_at = Some(date.parse().unwrap());
            }
            portfolio.project(root, Some("local"), entries)
        };
        // Swap which candidate is newest: neither run may bind a winner.
        for newest in ["local-orchard", "linked-orchard", "fruit-a", "fruit-b"] {
            let entries = candidates(newest);
            let by_id = |id: &str| entries.iter().find(|entry| entry.id == id).unwrap();
            for id in ["local-orchard", "linked-orchard", "fruit-a", "fruit-b"] {
                let entry = by_id(id);
                assert_eq!(
                    entry.cadence,
                    Some(Cadence::Weekly),
                    "{id}, newest {newest}"
                );
                assert_eq!(entry.vault_folder, None, "{id}, newest {newest}");
                assert_eq!(
                    entry.project.folder,
                    PathBuf::new(),
                    "{id}, newest {newest}"
                );
            }
            let orchard = by_id("portfolio-folder/orchard");
            assert_eq!(orchard.cadence, Some(Cadence::Hot));
            assert_eq!(orchard.project.folder, root.join("state/dev/orchard"));
            assert_eq!(by_id("portfolio-folder/fruit").project.folder, fruit);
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

    #[test]
    fn a_folder_only_portfolio_row_keeps_the_archive_classification() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        for path in ["state/dev/portfolio", "qa-evidence/repro", "state/dev/lab"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(
            root.join(GOALS),
            "projects:\n  repro: {vault: qa-evidence/repro, cadence: hot}\n  lab: {cadence: hot}\n",
        )
        .unwrap();
        let portfolio = Portfolio::load(root).unwrap();
        let workspace = root.join("qa-evidence/repro");
        let mut scratch = entry("repro-workspace", workspace.to_str().unwrap());
        scratch.archived = archived_workspace(workspace.to_str().unwrap(), Some(&workspace));
        assert!(scratch.archived);
        let entries = portfolio.project(root, Some("local"), vec![scratch]);
        let by_id = |id: &str| entries.iter().find(|entry| entry.id == id).unwrap();
        assert!(by_id("repro-workspace").archived_in_picker());
        for (id, archived) in [
            ("portfolio-folder/repro", true),
            ("portfolio-folder/lab", false),
        ] {
            let row = by_id(id);
            assert_eq!(row.cadence, Some(Cadence::Hot), "{id}");
            assert_eq!(row.archived_in_picker(), archived, "{id}");
        }
    }
}
