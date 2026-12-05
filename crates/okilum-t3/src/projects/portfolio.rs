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
    /// The folder is scratch or archived (rule C1): the goal promotes no T3
    /// project and its folder-only row appears only in search.
    #[serde(skip)]
    scratch: bool,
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
            // The lexical part sees only the vault-relative path, so a vault that
            // itself sits under a scratch path does not archive every goal.
            goal.scratch = goal.vault.as_deref().is_some_and(|folder| {
                let relative = folder.strip_prefix(vault).unwrap_or(folder);
                archived_workspace(&relative.to_string_lossy(), Some(folder))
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

    /// Every goal `entry` matches, with its rank. An archived entry and a
    /// scratch goal take part in no match (rule C1, C2); `env` scopes a goal to
    /// one environment (C3).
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
                !goal.scratch
                    && goal
                        .env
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

    fn inside(vault: &Path, folder: &str) -> String {
        vault.join(folder).to_string_lossy().into_owned()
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
                    entry("studio", &inside(v, "state/dev/fruit/x")),
                    entry("other", &inside(v, "state/dev/fruit/y")),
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
            entries: |v| vec![entry("deep", &inside(v, "state/dev/fruit/tools/sub"))],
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
                    entry("x", &inside(v, "state/dev/fruit/x")),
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
                    named(entry("a", &inside(v, "state/dev/orchard/a")), "orchard"),
                    entry("b", &inside(v, "state/dev/orchard/b")),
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
                    entry("a", &inside(v, "state/dev/fruit/a")),
                    entry("b", &inside(v, "state/dev/fruit/b")),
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
                    entry("b", &inside(v, "state/dev/orchard/b")),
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
                    entry("b", &inside(v, "state/dev/orchard/b")),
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
                let mut contained = entry("contained", &inside(v, "qa-evidence/repro"));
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
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        for path in [
            "state/dev/portfolio",
            "state/dev/orchard",
            "state/dev/orchard-mirror",
            "state/dev/fruit/tools",
            "state/dev/lab",
            "qa-evidence/repro",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        for case in CASES {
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
            for (reverse, newest_first) in
                [(false, false), (false, true), (true, false), (true, true)]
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
                            assert_eq!(
                                entry.vault_folder, original.vault_folder,
                                "{id}: {context}"
                            );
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
}
