//! Vault-wide project discovery. Manifests and role registries remain canonical;
//! discovery never creates a thread or writes to the vault.
pub mod catalog;
pub mod create;
pub mod icon;
pub mod local_binding;
pub mod local_manager;
pub mod picker;
pub mod portfolio;
pub mod vault_folder;
pub mod waiting;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Code,
    Knowledge,
    Hybrid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Manager {
    NotStarted,
    Thread(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub folder: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub environment: Option<String>,
    pub manager_project: Option<String>,
    pub manager: Manager,
    pub appearance: Appearance,
}

/// What the project's icon is made of (#1627), read with the manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Appearance {
    /// `icon:` in project.yaml: the manual icon of a project without a T3
    /// counterpart.
    pub icon: Option<icon::ProjectIcon>,
    /// A logo or app icon in the project's own folder.
    pub logo: Option<PathBuf>,
    /// `t3.executor.project_id` (or `t3.executor_project_id`): the T3
    /// project that is this project.
    pub executor_project: Option<String>,
    /// `execution.source_checkout`: the repository checkout on the T3 host,
    /// which is the workspace root of the repo's T3 project.
    pub source_checkout: Option<String>,
}

#[derive(Clone, Default, Debug)]
pub struct Discovery {
    pub projects: Vec<Project>,
    /// A broken manifest must stay visible, without suppressing healthy projects.
    pub errors: Vec<(PathBuf, String)>,
}

/// `ops/project.yaml` names a `kind` that is not a project kind (for example
/// the Dev intake `operating-area`). Discovery skips such folders quietly.
#[derive(Debug)]
pub struct NotAProject(pub String);
impl std::fmt::Display for NotAProject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}` is not a project kind", self.0)
    }
}
impl std::error::Error for NotAProject {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    NotStarted,
    Running(String),
    NotRunning(String),
    Settled,
    Missing,
    Unreachable(String),
}
impl Status {
    pub fn restartable(&self) -> bool {
        matches!(self, Self::NotStarted | Self::Settled | Self::Missing)
    }
    pub fn label(&self) -> String {
        match self {
            Self::NotStarted | Self::Settled | Self::Missing => "Manager не запущен".into(),
            Self::Running(status) => format!("Running · {status}"),
            Self::NotRunning(status) => format!("Not running · {status}"),
            Self::Unreachable(error) => format!("Unreachable · {error}"),
        }
    }
}

/// One live listing per environment/project, shared across area rows.
pub fn statuses(
    projects: &[Project],
    gateways: &std::collections::BTreeMap<String, std::sync::Arc<dyn crate::ManagerGateway>>,
) -> std::collections::BTreeMap<PathBuf, Status> {
    observe(projects, gateways).0
}

/// [`statuses`] plus each project's latest T3 activity (Unix seconds): the
/// newest `updatedAt` of its manager thread and of the threads that manager
/// started, read from the same listing. A project whose listing failed or
/// whose manager is not listed has no entry.
pub fn observe(
    projects: &[Project],
    gateways: &std::collections::BTreeMap<String, std::sync::Arc<dyn crate::ManagerGateway>>,
) -> (
    std::collections::BTreeMap<PathBuf, Status>,
    std::collections::BTreeMap<PathBuf, u64>,
) {
    let mut activity = std::collections::BTreeMap::new();
    let mut listings = std::collections::BTreeMap::<
        (String, String),
        std::result::Result<Vec<crate::ThreadSummary>, String>,
    >::new();
    let mut result = std::collections::BTreeMap::new();
    for project in projects {
        let state = match &project.manager {
            Manager::NotStarted => Status::NotStarted,
            Manager::Thread(thread) => {
                match project
                    .environment
                    .as_ref()
                    .zip(project.manager_project.as_ref())
                {
                    None => {
                        Status::Unreachable("T3 environment or project is not configured".into())
                    }
                    Some((alias, id)) => {
                        let listing =
                            listings
                                .entry((alias.clone(), id.clone()))
                                .or_insert_with(|| {
                                    let gateway = gateways.get(alias).ok_or_else(|| {
                                        "Connect to T3 to read manager status".to_owned()
                                    })?;
                                    gateway.list_threads(id).map_err(|e| e.to_string())
                                });
                        if let Ok(threads) = &*listing {
                            if let Some(at) = thread_activity(threads, thread) {
                                activity.insert(project.folder.clone(), at);
                            }
                        }
                        match listing {
                            Err(error) => Status::Unreachable(error.clone()),
                            Ok(threads) => match threads.iter().find(|t| &t.thread_id == thread) {
                                None => Status::Missing,
                                Some(thread) if thread.settled => Status::Settled,
                                Some(thread)
                                    if matches!(
                                        thread.status.as_str(),
                                        "running" | "preparing" | "queued" | "starting" | "waiting"
                                    ) =>
                                {
                                    Status::Running(thread.status.clone())
                                }
                                Some(thread) => Status::NotRunning(thread.status.clone()),
                            },
                        }
                    }
                }
            }
        };
        result.insert(project.folder.clone(), state);
    }
    (result, activity)
}

/// The newest `updatedAt` of `manager` and the threads it started.
pub fn thread_activity(threads: &[crate::ThreadSummary], manager: &str) -> Option<u64> {
    threads
        .iter()
        .filter(|thread| {
            thread.thread_id == manager || thread.parent_thread_id.as_deref() == Some(manager)
        })
        .filter_map(|thread| {
            chrono::DateTime::parse_from_rfc3339(&thread.updated_at)
                .ok()
                .and_then(|at| u64::try_from(at.timestamp()).ok())
        })
        .max()
}

impl Project {
    /// Native fallback for knowledge projects intentionally has no executor
    /// binding. Empty internal executor/model defaults are never actionable.
    pub fn native_binding(&self) -> Result<Option<crate::manifest::AreaBinding>> {
        let document = crate::area_files::read(&self.folder, "project")?
            .context("Area has no project manifest")?
            .value;
        if self.kind != Kind::Knowledge && document["t3"].get("executor").is_some() {
            let mut binding = crate::manifest::AreaBinding::read(&self.folder)?;
            if let Some(binding) = &mut binding {
                binding.manager.thread_id = match &self.manager {
                    Manager::Thread(id) => Some(id.clone()),
                    Manager::NotStarted => None,
                };
            }
            return Ok(binding);
        }
        let Some(environment) = self.environment.clone() else {
            return Ok(None);
        };
        ensure!(
            document["t3"]["schema_version"].as_u64() == Some(1),
            "unsupported T3 schema version"
        );
        let _: crate::manifest::ManagerBinding =
            serde_yaml::from_value(document["t3"]["manager"].clone())?;
        ensure!(
            !environment.is_empty()
                && environment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
            "invalid T3 environment alias"
        );
        let empty_model = || crate::ModelSelection {
            instance_id: String::new(),
            model: String::new(),
            options: Vec::new(),
        };
        Ok(Some(crate::manifest::AreaBinding {
            schema_version: 1,
            environment,
            manager: crate::manifest::ManagerBinding {
                project_id: self.manager_project.clone(),
                thread_id: match &self.manager {
                    Manager::Thread(id) => Some(id.clone()),
                    Manager::NotStarted => None,
                },
                workspace_mode: crate::manifest::WorkspaceMode::Local,
            },
            executor: crate::manifest::ExecutorBinding {
                project_id: String::new(),
            },
            default_models: crate::manifest::DefaultModels {
                manager: empty_model(),
                executor: empty_model(),
            },
        }))
    }

    pub fn read(folder: &Path) -> Result<Self> {
        Self::read_at_boundary(folder, || Ok(()))
    }

    fn read_at_boundary(
        folder: &Path,
        after_manifest: impl FnOnce() -> Result<()>,
    ) -> Result<Self> {
        let layout = crate::service_layout::ServiceLayout::resolve(folder)?;
        if let Ok(metadata) = std::fs::symlink_metadata(layout.path("thread-ids.md")?) {
            ensure!(
                metadata.is_file(),
                "Manager registry must be a regular file, not a symlink"
            );
        }
        let document = crate::area_files::read(folder, "project")?
            .context("Area has no project.toml or project.yaml")?;
        let doc = &document.value;
        after_manifest()?;
        let text = |value: &serde_yaml::Value| value.as_str().map(str::to_owned);
        let kind = match doc.get("kind") {
            Some(value @ serde_yaml::Value::String(kind)) => {
                serde_yaml::from_value::<Kind>(value.clone())
                    .map_err(|_| NotAProject(kind.clone()))?
            }
            Some(value) => serde_yaml::from_value(value.clone()).context("invalid project kind")?,
            None => {
                if doc.get("repo").is_some_and(|v| !v.is_null()) {
                    Kind::Code
                } else {
                    Kind::Knowledge
                }
            }
        };
        let manifest_manager = &doc["t3"]["manager"];
        // A present role registry is authoritative, including explicit not-started.
        let registry_path = layout.path("thread-ids.md")?;
        let registry_source = match std::fs::read_to_string(&registry_path) {
            Ok(source) => Some(source),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context("cannot read manager registry"),
        };
        let manager = match &registry_source {
            Some(registry) => manager_role(registry)
                .with_context(|| format!("Check Manager registry {}", registry_path.display()))?,
            None => match manifest_manager.get("thread_id").and_then(|v| v.as_str()) {
                Some(id) => Manager::Thread(thread_id(id)?),
                None => Manager::NotStarted,
            },
        };
        layout.check_current()?;
        ensure!(
            document.layout == layout
                && crate::service_layout::regular_bytes(&document.path)?
                    == document.source.as_bytes(),
            "Project manifest changed while reading; reload"
        );
        ensure!(
            std::fs::read_to_string(&registry_path).ok() == registry_source,
            "Manager registry changed while reading; reload"
        );
        Ok(Self {
            folder: folder.to_owned(),
            name: text(&doc["name"])
                .or_else(|| text(&doc["slug"]))
                .unwrap_or_else(|| {
                    folder
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                }),
            kind,
            environment: text(&doc["t3"]["environment"]),
            manager_project: text(&manifest_manager["project_id"]),
            manager,
            appearance: Appearance {
                icon: doc.get("icon").and_then(icon::ProjectIcon::from_yaml),
                logo: icon::find_logo(folder),
                executor_project: text(&doc["t3"]["executor"]["project_id"])
                    .or_else(|| text(&doc["t3"]["executor_project_id"]))
                    .filter(|id| !id.is_empty()),
                source_checkout: text(&doc["execution"]["source_checkout"])
                    .filter(|root| !root.trim().is_empty()),
            },
        })
    }
}

/// The one source range used for both role reads and lossless replacements.
/// Fenced examples cannot become operational registry rows.
fn manager_cells(source: &str) -> Result<Vec<std::ops::Range<usize>>> {
    let mut found = Vec::new();
    let mut fenced = false;
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced && line.trim_start().starts_with('|') {
            let pipes: Vec<_> = line.match_indices('|').map(|(index, _)| index).collect();
            if pipes.len() >= 2 && line[pipes[0] + 1..pipes[1]].trim() == "Manager" {
                let end = pipes.get(2).context("Manager row has no thread cell")?;
                found.push(offset + pipes[1] + 1..offset + end);
            }
        }
        offset += line.len();
    }
    ensure!(
        !found.is_empty(),
        "Manager role is missing from thread-ids.md"
    );
    Ok(found)
}

/// Exact role + leading inline-code id; links and historical IDs elsewhere in
/// the cell cannot select a thread. Several Manager rows (for example a
/// machine-read mirror table) are one role when they all name the same
/// thread; differing threads are explicit ambiguity and select nothing.
pub fn manager_role(registry: &str) -> Result<Manager> {
    let mut selected: Option<(usize, Manager)> = None;
    for range in manager_cells(registry)? {
        let line = registry[..range.start]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        let cell = registry[range].trim();
        let manager = if cell == "— (not started)" {
            Manager::NotStarted
        } else {
            let parse = || -> Result<Manager> {
                let value = cell
                    .strip_prefix('`')
                    .context("Manager cell must start with an inline-code thread id")?;
                let (id, _) = value
                    .split_once('`')
                    .context("unterminated Manager thread id")?;
                Ok(Manager::Thread(thread_id(id)?))
            };
            parse().with_context(|| {
                format!(
                    "Manager row, line {line}: start the thread cell with the current thread ID in backticks, then any title or link. Expected: | Manager | `mcp:<thread-id>` … |"
                )
            })?
        };
        match &selected {
            None => selected = Some((line, manager)),
            Some((_, first)) if *first == manager => {}
            Some((first_line, first)) => anyhow::bail!(
                "more than one Manager role; no thread selected: line {first_line} names {}, line {line} names {}. Keep one thread ID in every Manager row",
                describe_manager(first),
                describe_manager(&manager)
            ),
        }
    }
    selected
        .map(|(_, manager)| manager)
        .context("Manager role is missing from thread-ids.md")
}

fn describe_manager(manager: &Manager) -> String {
    match manager {
        Manager::Thread(id) => format!("`{id}`"),
        Manager::NotStarted => "not started".to_owned(),
    }
}

/// Replace every current Manager cell (all name the same thread), preserving
/// all unrelated source bytes.
pub fn register_manager(source: &str, expected: &Manager, id: &str) -> Result<String> {
    thread_id(id)?;
    ensure!(
        &manager_role(source)? == expected,
        "Manager role changed; retain the created thread and reconcile explicitly"
    );
    let mut updated = source.to_owned();
    for cell in manager_cells(source)?.into_iter().rev() {
        updated.replace_range(cell, &format!(" `{id}` "));
    }
    Ok(updated)
}

/// Whether an inline-code token is shaped like a T3 thread id: an `mcp:` or
/// `thread:` namespaced id, or a bare UUID. Other inline code in a cell
/// (model names, paths, commands) is prose.
pub(crate) fn looks_like_thread_id(token: &str) -> bool {
    let uuid = token.len() == 36
        && token.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    token.starts_with("mcp:") || token.starts_with("thread:") || uuid
}

/// T3 UI UUIDs and namespaced MCP ids, including `mcp:launch:<hex>`.
/// Each namespace segment is nonempty and contains only route-safe characters.
pub(crate) fn thread_id(id: &str) -> Result<String> {
    let suffix = id.strip_prefix("mcp:").unwrap_or(id);
    ensure!(
        !suffix.is_empty()
            && suffix.len() <= 128
            && suffix.split(':').all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            }),
        "invalid Manager thread id"
    );
    Ok(id.to_owned())
}

/// Walk every domain, excluding symlinks and vault service directories. Never
/// follow a project manifest outside the canonical vault through a symlink.
pub fn discover(vault: &Path) -> Discovery {
    let mut result = Discovery::default();
    let mut pending = vec![vault.to_owned()];
    while let Some(folder) = pending.pop() {
        let present = match crate::service_layout::ServiceLayout::resolve(&folder) {
            Ok(layout) => layout.preferred("project").is_ok_and(|path| path.is_some()),
            Err(error) => {
                result.errors.push((folder.clone(), format!("{error:#}")));
                false
            }
        };
        if present {
            let read = Project::read(&folder);
            match read {
                Ok(project) => result.projects.push(project),
                Err(e) if e.is::<NotAProject>() => {}
                Err(e) => result.errors.push((folder.clone(), format!("{e:#}"))),
            }
        }
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) => {
                result.errors.push((folder, e.to_string()));
                continue;
            }
        };
        for entry in entries {
            match entry {
                Ok(entry) => match entry.file_type() {
                    Ok(kind)
                        if kind.is_dir()
                            && !matches!(
                                entry.file_name().to_str(),
                                Some(
                                    ".git"
                                        | ".obsidian"
                                        | ".trash"
                                        | ".stfolder"
                                        | ".stversions"
                                        | ".okilum-index"
                                        | ".okilum"
                                        | "node_modules"
                                )
                            ) =>
                    {
                        pending.push(entry.path())
                    }
                    Ok(_) => {}
                    Err(e) => result.errors.push((entry.path(), e.to_string())),
                },
                Err(e) => result.errors.push((folder.clone(), e.to_string())),
            }
        }
    }
    result
        .projects
        .sort_by(|a, b| a.name.cmp(&b.name).then(a.folder.cmp(&b.folder)));
    result
}

/// Public T3 descriptor: browser login stays inside WKWebView and does not
/// require copying cookies or obtaining an MCP bearer token first.
pub fn browser_identity(environment: &crate::Environment) -> Result<crate::ServerIdentity> {
    let http = crate::network::builder(&environment.origin(), std::time::Duration::from_secs(15))?
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let url = url::Url::parse(&environment.origin())?.join("/.well-known/t3/environment")?;
    http.get(url)
        .send()?
        .error_for_status()?
        .json()
        .context("T3 environment descriptor is unreadable")
}

/// Browser route, distinct from the desktop t3code: deep link.
pub fn manager_url(
    environment: &crate::Environment,
    identity: &crate::ServerIdentity,
    thread: &str,
) -> Result<url::Url> {
    thread_id(thread)?;
    ensure!(
        !identity.environment_id.is_empty(),
        "T3 environment identity is missing"
    );
    let mut url = url::Url::parse(&environment.origin())?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid T3 origin"))?
        .push(&identity.environment_id)
        .push(thread);
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_activity_is_the_newest_manager_or_child_update() {
        let thread = |id: &str, parent: Option<&str>, at: &str| {
            serde_json::from_value::<crate::ThreadSummary>(serde_json::json!({
                "threadId": id, "title": "t", "status": "completed",
                "latestRunId": null, "providerInstanceId": "p", "model": "m",
                "runtimeMode": "full-access", "linkedPullRequest": null,
                "pullRequests": null, "parentThreadId": parent, "updatedAt": at,
            }))
            .unwrap()
        };
        let threads = [
            thread("mcp:manager", None, "2026-11-20T10:00:00Z"),
            thread(
                "mcp:child",
                Some("mcp:manager"),
                "2026-11-24T21:00:00+02:00",
            ),
            thread("mcp:other", None, "2026-11-25T00:00:00Z"),
            thread("mcp:broken", Some("mcp:manager"), "not a time"),
        ];
        assert_eq!(
            thread_activity(&threads, "mcp:manager"),
            Some(1_795_546_800),
            "the child's update is the newest; unrelated threads do not count"
        );
        assert_eq!(thread_activity(&threads, "mcp:missing"), None);
    }

    #[test]
    fn service2772_registry_read_refuses_location_switch_instead_of_manifest_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let context = temp.path();
        std::fs::create_dir(context.join("ops")).unwrap();
        std::fs::write(
            context.join("ops/project.yaml"),
            "name: Synthetic\nkind: knowledge\nt3:\n  manager: {thread_id: 'mcp:manifest'}\n",
        )
        .unwrap();
        std::fs::write(
            context.join("ops/thread-ids.md"),
            "| Manager | `mcp:authoritative` |\n",
        )
        .unwrap();
        assert_eq!(
            Project::read(context).unwrap().manager,
            Manager::Thread("mcp:authoritative".into())
        );
        let mut fired = false;
        let result = Project::read_at_boundary(context, || {
            fired = true;
            crate::service_layout::migration::Plan::preview(context)?.apply(true)?;
            Ok(())
        });
        assert!(fired);
        assert!(
            result.is_err(),
            "a location switch cannot downgrade registry authority"
        );
        assert_eq!(
            Project::read(context).unwrap().manager,
            Manager::Thread("mcp:authoritative".into())
        );
    }

    const LAUNCHED_MANAGER: &str =
        "mcp:launch:13099777befea3a4729bea16bc252db454294b4b5da5e221eec148a17a4ba965";
    const LAUNCHED_CLOCK_MANAGER: &str =
        "mcp:launch:0bb8517fa1a266d825f5af536bb6eb8db71673df1a8738f856fbd153c3c8dc75";

    #[test]
    fn launched_manager_ids_discover_register_and_route_without_losing_the_namespace() {
        let vault = std::env::temp_dir().join(format!("okilum-launch-id-{}", uuid::Uuid::new_v4()));
        for (name, id, registry) in [
            ("okilum", LAUNCHED_MANAGER, true),
            ("dremla", LAUNCHED_CLOCK_MANAGER, true),
            ("tx10-clock", LAUNCHED_CLOCK_MANAGER, false),
        ] {
            let ops = vault.join(name).join("ops");
            std::fs::create_dir_all(&ops).unwrap();
            std::fs::write(
                ops.join("project.yaml"),
                format!("name: {name}\nkind: knowledge\nt3:\n  schema_version: 1\n  environment: maestro\n  manager: {{project_id: brain, thread_id: '{id}', workspace_mode: local}}\n"),
            )
            .unwrap();
            if registry {
                let source = "# Registry\r\n| Manager | — (not started) | today |\r\n| UI | `mcp:ui` | unchanged |\r\n";
                let updated = register_manager(source, &Manager::NotStarted, id).unwrap();
                assert_eq!(
                    updated,
                    source.replace("— (not started)", &format!("`{id}`"))
                );
                std::fs::write(ops.join("thread-ids.md"), updated).unwrap();
            }
        }
        let discovered = discover(&vault);
        assert!(discovered.errors.is_empty(), "{:?}", discovered.errors);
        assert_eq!(discovered.projects.len(), 3);
        let environment = crate::Environment::new("maestro", "https://example.com").unwrap();
        let identity = crate::ServerIdentity {
            environment_id: "environment-1".into(),
            label: "test".into(),
        };
        for project in discovered.projects {
            let expected = if project.name == "okilum" {
                LAUNCHED_MANAGER
            } else {
                LAUNCHED_CLOCK_MANAGER
            };
            assert_eq!(project.manager, Manager::Thread(expected.into()));
            assert_eq!(
                project
                    .native_binding()
                    .unwrap()
                    .unwrap()
                    .manager
                    .thread_id
                    .as_deref(),
                Some(expected),
            );
            let browser = manager_url(&environment, &identity, expected).unwrap();
            assert_eq!(browser.path(), format!("/environment-1/{expected}"));
            assert!(browser.query().is_none() && browser.fragment().is_none());
            let desktop = url::Url::parse(&identity.thread_url(expected)).unwrap();
            assert_eq!(desktop.scheme(), "t3code");
            assert_eq!(desktop.host_str(), Some("threads"));
            assert_eq!(desktop.path(), format!("/environment-1/{expected}"));
            assert!(desktop.fragment().is_none());
            assert!(desktop.query().is_none());
        }
        std::fs::remove_dir_all(vault).unwrap();
    }

    #[test]
    fn manager_ids_reject_route_escapes_and_empty_namespace_segments() {
        let environment = crate::Environment::new("test", "https://example.com").unwrap();
        let identity = crate::ServerIdentity {
            environment_id: "environment-1".into(),
            label: "test".into(),
        };
        for invalid in [
            "",
            "mcp:",
            ":launch:abc",
            "mcp::abc",
            "mcp:launch:",
            "mcp:launch::abc",
            "mcp:launch:abc/def",
            "mcp:launch:..",
            "mcp:launch:a.b",
            "mcp:launch:abc%2Fdef",
            "mcp:launch:abc?x=y",
            "mcp:launch:abc#fragment",
            "mcp:launch:abc def",
            "mcp:launch:abc\t",
            "mcp:launch:abc\n",
            "mcp:launch:abc\\def",
        ] {
            assert!(thread_id(invalid).is_err(), "{invalid:?}");
            assert!(
                manager_role(&format!("| Manager | `{invalid}` |")).is_err(),
                "{invalid:?}"
            );
            assert!(
                register_manager(
                    "| Manager | — (not started) |",
                    &Manager::NotStarted,
                    invalid
                )
                .is_err(),
                "{invalid:?}"
            );
            assert!(
                manager_url(&environment, &identity, invalid).is_err(),
                "{invalid:?}"
            );
        }
        assert!(thread_id(&format!("mcp:launch:{}", "a".repeat(129))).is_err());
        for valid in [
            LAUNCHED_MANAGER,
            "mcp:2b650343-3ba8-4a69-9a80-d3da9a05254b",
            "2b650343-3ba8-4a69-9a80-d3da9a05254b",
        ] {
            assert_eq!(thread_id(valid).unwrap(), valid);
        }
    }

    #[test]
    fn fenced_example_before_registry_never_receives_the_operational_id() {
        let source = "# Format example\r\n```markdown\r\n| Manager | `mcp:example` |\r\n```\r\n\r\n# Current registry\r\n| Manager | — (not started) | today |\r\n";
        assert_eq!(manager_role(source).unwrap(), Manager::NotStarted);
        let updated = register_manager(source, &Manager::NotStarted, "mcp:created").unwrap();
        assert_eq!(updated, source.replace("— (not started)", "`mcp:created`"));
        assert_eq!(
            manager_role(&updated).unwrap(),
            Manager::Thread("mcp:created".into())
        );
        assert!(updated.contains("| Manager | `mcp:example` |"));
    }

    #[test]
    fn browser_route_uses_the_configured_origin_and_server_environment() {
        let env = crate::Environment::new("test", "https://example.com").unwrap();
        let identity = crate::ServerIdentity {
            environment_id: "environment-1".into(),
            label: "test".into(),
        };
        assert_eq!(
            manager_url(&env, &identity, "mcp:manager")
                .unwrap()
                .as_str(),
            "https://example.com/environment-1/mcp:manager"
        );
        assert!(manager_url(&env, &identity, "../escape").is_err());
    }

    #[test]
    fn registration_preserves_other_cells_and_crlf_and_rejects_a_changed_role() {
        let source = "# Registry\r\n| Manager | — (not started) | today |\r\n| UI | `mcp:ui` | unchanged |\r\n";
        assert_eq!(
            register_manager(source, &Manager::NotStarted, "mcp:new").unwrap(),
            source.replace("— (not started)", "`mcp:new`")
        );
        assert!(register_manager(source, &Manager::Thread("mcp:other".into()), "mcp:new").is_err());
    }

    #[test]
    fn role_is_exact_current_and_unambiguous() {
        let registry = "| UI | `mcp:old` |\n| Manager | `mcp:current` [title](t3-thread://v1/mcp:current), previous `mcp:old` |";
        assert_eq!(
            manager_role(registry).unwrap(),
            Manager::Thread("mcp:current".into())
        );
        assert_eq!(
            manager_role("| Manager | — (not started) |").unwrap(),
            Manager::NotStarted
        );
        for bad in [
            "| Manager | [mcp:wrong](url) |",
            "| Manager | `mcp:one` |\n| Manager | `mcp:two` |",
            "| Former Manager | `mcp:old` |",
            "```\n| Manager | `mcp:example` |\n```",
            "| Manager | `mcp:../escape` |",
        ] {
            assert!(manager_role(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn identical_manager_rows_are_one_role_and_differing_ones_are_reported() {
        let mirrored = "| Роль | Thread |\n|---|---|\n| Manager | `mcp:launch:aaaa` «Synthetic» |\n| UI | `mcp:ui` |\n\nMirror:\n\n| Роль | Thread | С |\n|---|---|---|\n| Manager | `mcp:launch:aaaa` · [Synthetic](t3-thread://v2/env/mcp:launch:aaaa), `codex` | 01.01 |\n";
        assert_eq!(
            manager_role(mirrored).unwrap(),
            Manager::Thread("mcp:launch:aaaa".into())
        );
        // A rotation rewrites every Manager row, so the mirror cannot go stale.
        let rotated = register_manager(
            mirrored,
            &Manager::Thread("mcp:launch:aaaa".into()),
            "mcp:launch:bbbb",
        )
        .unwrap();
        assert!(!rotated.contains("mcp:launch:aaaa"), "{rotated}");
        assert_eq!(
            manager_role(&rotated).unwrap(),
            Manager::Thread("mcp:launch:bbbb".into())
        );
        let differing = mirrored.replace(
            "| Manager | `mcp:launch:aaaa` ·",
            "| Manager | `mcp:launch:zzzz` ·",
        );
        let error = format!("{:#}", manager_role(&differing).unwrap_err());
        for required in [
            "more than one Manager role",
            "line 3",
            "line 10",
            "`mcp:launch:aaaa`",
            "`mcp:launch:zzzz`",
        ] {
            assert!(error.contains(required), "{required}: {error}");
        }
        // A project with differing Manager rows is a visible discovery problem row.
        let fixture =
            std::env::temp_dir().join(format!("okilum-manager-dup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(fixture.join("P/ops")).unwrap();
        std::fs::write(
            fixture.join("P/ops/project.yaml"),
            "name: P\nkind: knowledge\n",
        )
        .unwrap();
        std::fs::write(fixture.join("P/ops/thread-ids.md"), mirrored).unwrap();
        assert_eq!(discover(&fixture).projects.len(), 1);
        std::fs::write(fixture.join("P/ops/thread-ids.md"), &differing).unwrap();
        let discovered = discover(&fixture);
        assert!(discovered.projects.is_empty());
        assert!(
            discovered.errors[0]
                .1
                .contains("more than one Manager role"),
            "{:?}",
            discovered.errors
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn malformed_manager_cell_names_the_registry_row_and_expected_form() {
        let fixture =
            std::env::temp_dir().join(format!("okilum-registry-hint-{}", uuid::Uuid::new_v4()));
        let folder = fixture.join("Synthetic project");
        let ops = folder.join("ops");
        std::fs::create_dir_all(&ops).unwrap();
        std::fs::write(
            ops.join("project.yaml"),
            "name: Synthetic\nkind: knowledge\n",
        )
        .unwrap();
        let registry = "# Synthetic registry 🧠\r\n\r\n```markdown\r\n| Manager | `mcp:example` |\r\n```\r\n| Role | Thread |\r\n| --- | --- |\r\n| Manager | [Current manager](t3-thread://example) |\r\n";
        let path = ops.join("thread-ids.md");
        std::fs::write(&path, registry).unwrap();
        let error = Project::read(&folder).unwrap_err();
        let detail = format!("{error:#}");
        assert!(
            detail
                .replace('\\', "/")
                .contains(&path.to_string_lossy().replace('\\', "/")),
            "{detail}"
        );
        assert!(detail.contains("Manager row, line 8"), "{detail}");
        assert!(
            detail.contains("current thread ID in backticks"),
            "{detail}"
        );
        assert!(
            detail.contains("| Manager | `mcp:<thread-id>` … |"),
            "{detail}"
        );
        assert!(
            detail.contains("must start with an inline-code thread id"),
            "{detail}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), registry.as_bytes());
        let corrected = registry.replace(
            "[Current manager](t3-thread://example)",
            "`mcp:current` [Current manager](t3-thread://example)",
        );
        assert_eq!(
            manager_role(&corrected).unwrap(),
            Manager::Thread("mcp:current".into())
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn discovered_registry_errors_keep_actionable_context_and_healthy_projects() {
        let fixture = std::env::temp_dir().join(format!(
            "okilum-registry-discovery-{}",
            uuid::Uuid::new_v4()
        ));
        let broken = fixture.join("Проект with spaces");
        let healthy = fixture.join("Healthy");
        for folder in [&broken, &healthy] {
            std::fs::create_dir_all(folder.join("ops")).unwrap();
            std::fs::write(
                folder.join("ops/project.yaml"),
                "name: Synthetic\nkind: knowledge\n",
            )
            .unwrap();
        }
        // Component by component: the message shows the platform's separator.
        let path = broken.join("ops").join("thread-ids.md");
        for (cell, cause) in [
            (
                "[Manager](t3-thread://example)",
                "must start with an inline-code thread id",
            ),
            ("`mcp:current", "unterminated Manager thread id"),
            ("`mcp:invalid id`", "invalid Manager thread id"),
        ] {
            let registry = format!(
                "# Registry 🧠\r\n\r\n```markdown\r\n| Manager | `mcp:example` |\r\n```\r\n| Role | Thread |\r\n| --- | --- |\r\n| Manager | {cell} |\r\n"
            );
            std::fs::write(&path, &registry).unwrap();
            let discovered = discover(&fixture);
            assert_eq!(discovered.projects.len(), 1, "{cell}");
            assert_eq!(discovered.projects[0].folder, healthy);
            assert_eq!(discovered.errors.len(), 1, "{cell}");
            let (folder, detail) = &discovered.errors[0];
            assert_eq!(folder, &broken);
            for required in [
                path.to_str().unwrap(),
                "Manager row, line 8",
                "current thread ID in backticks",
                "| Manager | `mcp:<thread-id>` … |",
                cause,
            ] {
                assert!(detail.contains(required), "{cell}: {detail}");
            }
            assert_eq!(std::fs::read(&path).unwrap(), registry.as_bytes());
        }
        std::fs::write(
            &path,
            "| Role | Thread |\n| --- | --- |\n| Manager | `mcp:current` [Manager](t3-thread://example) |\n",
        )
        .unwrap();
        let discovered = discover(&fixture);
        assert!(discovered.errors.is_empty(), "{:?}", discovered.errors);
        assert_eq!(discovered.projects.len(), 2);
        assert_eq!(
            discovered
                .projects
                .iter()
                .find(|p| p.folder == broken)
                .unwrap()
                .manager,
            Manager::Thread("mcp:current".into())
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn discovery_crosses_domains_and_keeps_broken_projects_visible() {
        let vault = std::env::temp_dir().join(format!("okilum-projects-{}", uuid::Uuid::new_v4()));
        let write = |folder: &str, source: &str| {
            let path = vault.join(folder).join("ops");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("project.yaml"), source).unwrap();
        };
        write("Music/Areas/Studio", "name: Studio\nkind: knowledge\nt3:\n  schema_version: 1\n  environment: maestro\n  manager: {project_id: brain, thread_id: null, workspace_mode: local}\n");
        write(
            "Dev/Areas/App",
            "name: App\nrepo: {name: app}\nt3:\n  manager: {thread_id: 'mcp:stale'}\n",
        );
        std::fs::write(
            vault.join("Dev/Areas/App/ops/thread-ids.md"),
            "| Manager | `mcp:rotated` |\n",
        )
        .unwrap();
        write("Life/Projects/Plan", "name: Plan\n");
        write("HomeLab/Projects/Broken", "kind: [code]\n");
        // A non-project area kind (Dev intake) is skipped without an error.
        write("Dev/Areas/intake", "name: Intake\nkind: operating-area\n");
        std::fs::create_dir_all(vault.join("Dev/Areas/NotAProject")).unwrap();
        let result = discover(&vault);
        assert_eq!(result.projects.len(), 3);
        assert_eq!(result.errors.len(), 1);
        let app = &result.projects[0];
        assert_eq!(app.kind, Kind::Code);
        assert_eq!(app.manager, Manager::Thread("mcp:rotated".into()));
        assert_eq!(result.projects[1].kind, Kind::Knowledge);
        let studio = &result.projects[2];
        assert_eq!(studio.kind, Kind::Knowledge);
        assert_eq!(studio.manager, Manager::NotStarted);
        assert_eq!(studio.manager_project.as_deref(), Some("brain"));
        let binding = studio.native_binding().unwrap().unwrap();
        assert!(binding.executor.project_id.is_empty());
        assert_eq!(binding.manager.project_id.as_deref(), Some("brain"));
        assert!(binding.manager.thread_id.is_none());
        // An authoritative explicit empty row overrides the old manifest id.
        std::fs::write(
            vault.join("Dev/Areas/App/ops/thread-ids.md"),
            "| Manager | — (not started) |\n",
        )
        .unwrap();
        assert_eq!(
            Project::read(&app.folder).unwrap().manager,
            Manager::NotStarted
        );
        std::fs::remove_dir_all(vault).unwrap();
    }

    #[test]
    fn a_plain_t3_uuid_is_a_valid_manager_id_and_non_project_kinds_are_skipped() {
        let vault = std::env::temp_dir().join(format!("okilum-projects-{}", uuid::Uuid::new_v4()));
        let write = |folder: &str, source: &str| {
            let path = vault.join(folder).join("ops");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("project.yaml"), source).unwrap();
        };
        // Grisaille: a manager thread created in the T3 UI has no `mcp:` prefix.
        write(
            "Dev/Areas/grisaille",
            "slug: grisaille\nrepo: {name: grisaille}\nt3:\n  schema_version: 1\n  environment: maestro\n  manager: {project_id: \"b912c7ad\", thread_id: \"b0728fed-73e6-45c2-9c61-a96f7df467f8\", workspace_mode: local}\n",
        );
        write(
            "Dev/Areas/intake",
            "slug: intake\nkind: operating-area # not a product\n",
        );
        write(
            "Dev/Areas/bad-id",
            "t3:\n  manager: {thread_id: 'mcp:../x'}\n",
        );
        let result = discover(&vault);
        assert_eq!(
            result
                .projects
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["grisaille"]
        );
        assert_eq!(
            result.projects[0].manager,
            Manager::Thread("b0728fed-73e6-45c2-9c61-a96f7df467f8".into())
        );
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].0.ends_with("Dev/Areas/bad-id"));
        assert!(Project::read(&vault.join("Dev/Areas/intake"))
            .unwrap_err()
            .is::<NotAProject>());
        // Registry rows, registration and the browser route take plain ids too.
        assert_eq!(
            manager_role("| Manager | `0f6c2e1a-1b2c-4d5e-8f90-123456789abc` |").unwrap(),
            Manager::Thread("0f6c2e1a-1b2c-4d5e-8f90-123456789abc".into())
        );
        let source = "| Manager | — (not started) |\n";
        assert!(register_manager(source, &Manager::NotStarted, "abc-123").is_ok());
        for bad in ["", "mcp:", "a b", "x/y", "../x", "mcp:a`b"] {
            assert!(thread_id(bad).is_err(), "{bad:?} must be rejected");
        }
        std::fs::remove_dir_all(vault).unwrap();
    }
}
