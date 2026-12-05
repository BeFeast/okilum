use super::*;

struct Vault(PathBuf);
impl Vault {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("okilum-picker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn manifest(&self, relative: &str, source: &str) -> PathBuf {
        let folder = self.0.join(relative);
        std::fs::create_dir_all(folder.join("ops")).unwrap();
        std::fs::write(folder.join("ops/project.yaml"), source).unwrap();
        folder
    }
    fn model(&self, recent: Vec<PathBuf>) -> PickerModel {
        PickerModel::new(self.0.clone(), super::super::discover(&self.0), recent)
    }
}
impl Drop for Vault {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn manifests_group_by_domain_across_para_and_keep_parser_kind_defaults() {
    let vault = Vault::new();
    vault.manifest(
        "Dev/Areas/Editor",
        "name: Editor\nrepo: {full_name: example/editor}\n",
    );
    vault.manifest("Music/Areas/Studio", "name: Studio\n");
    vault.manifest("Music/Projects/Album", "name: Album\nkind: hybrid\n");
    vault.manifest("HomeLab/Projects/Mesh", "name: Mesh\nkind: knowledge\n");
    let model = vault.model(Vec::new());
    let groups = model.groups();
    assert_eq!(
        groups
            .iter()
            .map(|g| (g.label.as_str(), g.count))
            .collect::<Vec<_>>(),
        [("Dev", 1), ("HomeLab", 1), ("Music", 2)]
    );
    assert_eq!(groups[0].rows[0].project.kind, Kind::Code);
    assert_eq!(groups[2].rows[0].project.name, "Album");
    assert_eq!(groups[2].rows[1].project.kind, Kind::Knowledge);
}

#[test]
fn recents_are_most_recent_first_bounded_and_distinct_from_domain_rows() {
    let vault = Vault::new();
    let alpha = vault.manifest("Dev/Areas/A", "name: alpha\n");
    let beta = vault.manifest("Dev/Areas/B", "name: Beta\n");
    let gamma = vault.manifest("Music/Projects/G", "name: Gamma\n");
    let mut model = vault.model(vec![
        gamma.clone(),
        beta.clone(),
        gamma.clone(),
        vault.0.join("missing"),
    ]);
    let groups = model.groups();
    assert_eq!(groups[0].label, "Recent");
    assert_eq!(
        groups[0]
            .rows
            .iter()
            .map(|r| r.project.name.as_str())
            .collect::<Vec<_>>(),
        ["Gamma", "Beta"]
    );
    assert_eq!(
        groups[1]
            .rows
            .iter()
            .map(|r| r.project.name.as_str())
            .collect::<Vec<_>>(),
        ["alpha", "Beta"]
    );
    assert_ne!(groups[0].rows[1].key, groups[1].rows[1].key);
    assert!(!model.record_opened(&vault.0.join("unknown")));
    assert!(model.record_opened(&alpha));
    assert_eq!(model.recent()[0], alpha);
    assert_eq!(model.groups()[0].rows[0].project.name, "alpha");
    for i in 0..8 {
        vault.manifest(&format!("Life/Projects/{i}"), &format!("name: Item{i}\n"));
    }
    model.refresh(super::super::discover(&vault.0));
    for i in 0..8 {
        assert!(model.record_opened(&vault.0.join(format!("Life/Projects/{i}"))));
    }
    assert_eq!(model.groups()[0].rows.len(), RECENT_LIMIT);
    assert!(
        model.groups()[0]
            .rows
            .iter()
            .map(|r| &r.key.folder)
            .collect::<BTreeSet<_>>()
            .len()
            == RECENT_LIMIT
    );
}

#[test]
fn search_and_kind_filter_apply_to_recents_and_every_domain() {
    let vault = Vault::new();
    let studio = vault.manifest("Music/Areas/Studio", "name: Студия\nkind: knowledge\n");
    vault.manifest("Music/Projects/Album", "name: Album\nkind: hybrid\n");
    vault.manifest("Dev/Areas/Editor", "name: Editor\nkind: code\n");
    let mut model = vault.model(vec![studio]);
    model.set_query("MUSIC студ");
    assert_eq!(model.groups().len(), 2);
    assert_eq!(model.groups()[1].rows[0].project.name, "Студия");
    model.set_filter(KindFilter::Hybrid);
    assert!(model.groups().is_empty());
    model.set_query("music projects");
    let groups = model.groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].rows[0].project.name, "Album");
    model.set_query("  ");
    model.set_filter(KindFilter::Code);
    assert_eq!(model.groups()[0].label, "Dev");
}

#[test]
fn search_reveals_collapsed_matches_and_restores_the_preference() {
    let vault = Vault::new();
    vault.manifest("Dev/Areas/Editor", "name: Editor\n");
    let mut model = vault.model(Vec::new());
    model.toggle_domain("Dev");
    assert!(model.groups()[0].collapsed);
    assert!(model.groups()[0].rows.is_empty());
    assert_eq!(model.groups()[0].count, 1);
    model.set_query("editor");
    assert!(!model.groups()[0].collapsed);
    assert_eq!(model.groups()[0].rows.len(), 1);
    model.set_query("");
    assert!(model.groups()[0].collapsed);
}

#[test]
fn status_needs_a_live_observation_of_the_current_manager_pointer() {
    let vault = Vault::new();
    let project = vault.manifest(
        "Dev/Areas/App",
        "name: App\nt3:\n  manager: {thread_id: 'mcp:new'}\n",
    );
    let mut model = vault.model(Vec::new());
    let indicator = |m: &PickerModel| m.groups()[0].rows[0].manager;
    assert_eq!(indicator(&model), ManagerIndicator::Checking);
    model.set_observations(BTreeMap::from([(
        project.clone(),
        ManagerObservation {
            manager: Manager::Thread("mcp:old".into()),
            status: Status::Running("running".into()),
        },
    )]));
    assert_eq!(indicator(&model), ManagerIndicator::Checking);
    for (status, expected) in [
        (Status::Running("queued".into()), ManagerIndicator::Running),
        (Status::NotRunning("idle".into()), ManagerIndicator::Idle),
        (
            Status::Unreachable("offline".into()),
            ManagerIndicator::Unreachable,
        ),
        (Status::Settled, ManagerIndicator::NotStarted),
    ] {
        model.set_observations(BTreeMap::from([(
            project.clone(),
            ManagerObservation {
                manager: Manager::Thread("mcp:new".into()),
                status,
            },
        )]));
        assert_eq!(indicator(&model), expected);
    }
    std::fs::write(
        project.join("ops/thread-ids.md"),
        "| Manager | — (not started) |\n",
    )
    .unwrap();
    model.refresh(super::super::discover(&vault.0));
    assert_eq!(indicator(&model), ManagerIndicator::NotStarted);
}

/// #1520: no status dots. A row shows only a working manager (activity) or
/// a manifest that needs fixing (problem); idle, unstarted, still checking
/// and an unconnected T3 show nothing.
#[test]
fn row_status_shows_only_activity_or_a_manifest_problem() {
    let vault = Vault::new();
    let wired = vault.manifest(
        "Dev/Areas/Wired",
        "name: Wired\nt3:\n  environment: maestro\n  manager: {project_id: p1, thread_id: 'mcp:w'}\n",
    );
    vault.manifest(
        "Dev/Areas/Orphan",
        "name: Orphan\nt3:\n  manager: {thread_id: 'mcp:o'}\n",
    );
    vault.manifest("Dev/Areas/Quiet", "name: Quiet\n");
    let mut model = vault.model(Vec::new());
    let status = |m: &PickerModel, name: &str| {
        m.groups()[0]
            .rows
            .iter()
            .find(|r| r.project.name == name)
            .unwrap()
            .status()
    };
    assert_eq!(status(&model, "Quiet"), None, "not started: nothing");
    assert_eq!(status(&model, "Wired"), None, "checking: nothing");
    assert!(matches!(
        status(&model, "Orphan"),
        Some(RowStatus::Problem(text)) if text.contains("Project manifest")
    ));
    let observe = |status: Status| {
        BTreeMap::from([(
            wired.clone(),
            ManagerObservation {
                manager: Manager::Thread("mcp:w".into()),
                status,
            },
        )])
    };
    for quiet in [
        Status::NotRunning("idle".into()),
        Status::Unreachable("Connect to T3 to read manager status".into()),
        Status::Settled,
    ] {
        model.set_observations(observe(quiet));
        assert_eq!(status(&model, "Wired"), None);
    }
    model.set_observations(observe(Status::Running("queued".into())));
    assert_eq!(
        status(&model, "Wired"),
        Some(RowStatus::Active(
            "Manager agent is working · queued".into()
        ))
    );
}

#[test]
fn broken_manifests_stay_visible_and_external_paths_never_become_rows() {
    let vault = Vault::new();
    vault.manifest("Dev/Areas/Broken", "kind: [code]\n");
    vault.manifest("Dev/Areas/intake", "kind: operating-area\n");
    let mut discovery = super::super::discover(&vault.0);
    discovery.projects.push(Project {
        folder: vault.0.join("../foreign"),
        name: "Foreign".into(),
        kind: Kind::Code,
        environment: None,
        manager_project: None,
        manager: Manager::NotStarted,
        appearance: Default::default(),
    });
    let mut model = PickerModel::new(vault.0.clone(), discovery, Vec::new());
    assert_eq!(model.errors().len(), 2);
    let groups = model.groups();
    assert!(groups.iter().all(|g| g.rows.is_empty()), "no project rows");
    // Each problem is a muted row inside its own domain, never a footer;
    // the non-project intake area is skipped without a problem row.
    let problems: Vec<_> = groups
        .iter()
        .flat_map(|g| {
            g.problems
                .iter()
                .map(move |p| (g.label.as_str(), p.name.as_str()))
        })
        .collect();
    assert_eq!(problems, [("Dev", "Broken"), ("Vault", "foreign")]);
    assert!(groups[0].problems[0]
        .detail
        .contains("invalid project kind"));
    model.set_query("broken");
    assert_eq!(model.groups().len(), 1);
    model.set_query("");
    model.set_filter(KindFilter::Code);
    assert!(
        model.groups().is_empty(),
        "unknown kind hides under a kind filter"
    );
}

#[test]
fn t3_picker_groups_by_pin_and_root_and_searches_repository_and_vault_path() {
    use crate::projects::catalog::{self, Activity, Group};
    use serde_json::json;

    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let tracked = root.join("Work Notes");
    std::fs::create_dir(&tracked).unwrap();
    let raw: Vec<crate::Project> = serde_json::from_value(json!([
        {"id":"p", "title":"Pinned Repo", "workspaceRoot":"/checkouts/p", "pinnedAt":"today"},
        {"id":"b", "title":"Brain Desk", "workspaceRoot":&root},
        {"id":"c", "title":"Harbor", "workspaceRoot":"/checkouts/c",
         "trackedFolders":[{"path":&tracked}],"repositoryIdentity":{"displayName":"studio/harbor"}},
        {"id":"d", "title":"Detached", "workspaceRoot":"/checkouts/d"},
        {"id":"x", "title":"Archived", "workspaceRoot":"/checkouts/x", "archivedAt":"today"}
    ]))
    .unwrap();
    let entries = raw
        .iter()
        .filter(|row| catalog::visible(row))
        .map(|row| {
            let resolved = catalog::resolve_vault(&root, &[], row);
            let folder = resolved.as_ref().map(|v| v.folder.clone());
            T3Entry {
                peer: None,
                id: row.id.clone(),
                group: catalog::group_for_vault(row, resolved.as_ref()),
                repository: row
                    .repository_identity
                    .as_ref()
                    .and_then(|r| r.display_name.clone()),
                repository_name: None,
                vault_folder: folder.clone(),
                vault_root: resolved.as_ref().map(|v| v.root.clone()),
                vault_name: resolved.as_ref().map(|v| v.name.clone()),
                linked_vault_issue: None,
                workspace_root: Some(row.workspace_root.clone()),
                workspace_vault_folder: None,
                workspace_real_root: None,
                cadence: None,
                archived: false,
                threads: Vec::new(),
                project: Project {
                    folder: folder.unwrap_or_default(),
                    name: row.title.clone(),
                    kind: if resolved.as_ref().is_some_and(|v| v.from_workspace_root) {
                        Kind::Knowledge
                    } else {
                        Kind::Code
                    },
                    environment: None,
                    manager_project: None,
                    manager: Manager::NotStarted,
                    appearance: Default::default(),
                },
                activity: Activity::default(),
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(entries[1].group, Group::Brain);
    assert_eq!(entries[2].vault_folder.as_ref(), Some(&tracked));
    let mut model = PickerModel::new(root, Discovery::default(), vec![tracked]);
    model.refresh_t3(entries.clone(), vec!["d".into()], Vec::new(), None);
    let groups = model.groups();
    // No Recent section: every project is listed once (01.12 mockup).
    assert_eq!(
        groups.iter().map(|g| g.label.as_str()).collect::<Vec<_>>(),
        ["Pinned", "Brain", "Code"]
    );
    assert_eq!(groups[2].rows[0].key.t3_id.as_deref(), Some("d"));
    assert_eq!(groups[2].rows[0].location, "без vault");
    assert_eq!(groups[2].rows[1].key.t3_id.as_deref(), Some("c"));
    assert_eq!(groups[2].count, 2);
    model.toggle_domain("Code");
    assert!(model.groups()[2].collapsed);
    model.set_query("studio work");
    let matching = model.groups();
    assert_eq!(matching[0].rows[0].key.t3_id.as_deref(), Some("c"));
    assert_eq!(matching[0].rows[0].location, "Work Notes");
    model.set_query("");
    assert!(model.groups()[2].collapsed);

    // By activity: settled work can be newest, and old failures stay dated.
    let threads = serde_json::from_value(json!([
        {"id":"old", "projectId":"p", "title":"Cutroom work", "status":"failed",
         "updatedAt":"2026-11-20T10:00:00Z"},
        {"id":"running", "projectId":"c", "title":"Active work", "status":"running",
         "updatedAt":"2026-12-02T09:00:00.500Z"},
        {"id":"finished", "projectId":"b", "title":"Finished work", "status":"completed",
         "updatedAt":"2026-12-02T08:00:00Z", "settledAt":"2026-12-02T12:00:00+02:00"},
        {"id":"earlier", "projectId":"b", "title":"Earlier work", "status":"completed",
         "updatedAt":"2026-12-02T07:00:00Z"},
        {"id":"unknown", "projectId":"d", "title":"Unknown date", "status":"waiting",
         "updatedAt":"invalid"}
    ]))
    .unwrap();
    let mut catalog = catalog::Catalog::default();
    catalog.apply(vec![crate::stream::shell::Update::Snapshot(threads)]);
    let mut activity = catalog.activity();
    let mut active = entries;
    active[0].project.name = "Cutroom".into();
    for entry in &mut active {
        entry.activity = activity.remove(&entry.id).unwrap_or_default();
    }
    let mut undated = active[3].clone();
    undated.id = "a".into();
    undated.project.name = "archive".into();
    undated.activity = Activity::default();
    active.push(undated);

    model.refresh_t3(active, Vec::new(), Vec::new(), None);
    model.set_order(Order::Activity);
    assert_eq!(
        model
            .groups()
            .into_iter()
            .flat_map(|group| group.rows)
            .map(|row| row.key.t3_id.unwrap())
            .collect::<Vec<_>>(),
        ["b", "c", "p", "a", "d"]
    );
}

#[test]
fn t3_picker_recognizes_known_and_marked_vaults() {
    use crate::projects::catalog::{self, Activity, Group};
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let open_vault = base.join("Grove");
    let sap_vault = base.join("SAP").join("vault");
    let closed_vault = base.join("ArchiveBrain");
    let closed_sub = closed_vault.join("Dev");
    let obsidian_vault = base.join("ObsidianNotes");
    let obsidian_sub = obsidian_vault.join("Music");
    let okilum_marked = base.join("StandaloneVault");
    let plain_repo = base.join("code-repo");
    for dir in [
        &open_vault,
        &sap_vault,
        &closed_sub,
        &obsidian_sub,
        &okilum_marked,
        &plain_repo,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::create_dir(obsidian_vault.join(".obsidian")).unwrap();
    std::fs::create_dir(okilum_marked.join(".okilum")).unwrap();
    std::fs::write(
        okilum_marked.join(".okilum/vault.json"),
        r#"{"name":"Field Notes"}"#,
    )
    .unwrap();
    std::fs::create_dir(plain_repo.join(".git")).unwrap();
    std::fs::write(plain_repo.join("README.md"), "# Code repo\n").unwrap();

    let known_vaults = vec![sap_vault.clone(), closed_vault.clone()];

    let raw: Vec<crate::Project> = serde_json::from_value(json!([
        {"id":"sap", "title":"SAP Work", "workspaceRoot":&sap_vault},
        {"id":"dev", "title":"Dev", "workspaceRoot":&closed_sub},
        {"id":"obs", "title":"Obsidian Root", "workspaceRoot":&obsidian_vault},
        {"id":"music", "title":"Music", "workspaceRoot":&obsidian_sub},
        {"id":"marked", "title":"Marked", "workspaceRoot":&okilum_marked},
        {"id":"repo", "title":"Plain Repo", "workspaceRoot":&plain_repo},
        {"id":"tracked", "title":"Tracked Repo", "workspaceRoot":&plain_repo,
         "trackedFolders":[{"path":&closed_sub}]}
    ]))
    .unwrap();

    let entries = raw
        .iter()
        .map(|row| {
            let resolved = catalog::resolve_vault(&open_vault, &known_vaults, row);
            let folder = resolved.as_ref().map(|v| v.folder.clone());
            T3Entry {
                peer: None,
                id: row.id.clone(),
                group: catalog::group_for_vault(row, resolved.as_ref()),
                repository: None,
                repository_name: None,
                vault_folder: folder.clone(),
                vault_root: resolved.as_ref().map(|v| v.root.clone()),
                vault_name: resolved.as_ref().map(|v| v.name.clone()),
                linked_vault_issue: None,
                workspace_root: Some(row.workspace_root.clone()),
                workspace_vault_folder: None,
                workspace_real_root: None,
                cadence: None,
                archived: false,
                threads: Vec::new(),
                project: Project {
                    folder: folder.unwrap_or_default(),
                    name: row.title.clone(),
                    kind: if resolved.as_ref().is_some_and(|v| v.from_workspace_root) {
                        Kind::Knowledge
                    } else {
                        Kind::Code
                    },
                    environment: None,
                    manager_project: None,
                    manager: Manager::NotStarted,
                    appearance: Default::default(),
                },
                activity: Activity::default(),
            }
        })
        .collect::<Vec<_>>();

    let by_id: BTreeMap<String, &T3Entry> = entries.iter().map(|e| (e.id.clone(), e)).collect();
    assert_eq!(by_id["sap"].vault_root.as_ref(), Some(&sap_vault));
    assert_eq!(by_id["sap"].group, Group::Brain);
    assert_eq!(by_id["dev"].vault_root.as_ref(), Some(&closed_vault));
    assert_eq!(by_id["dev"].vault_folder.as_ref(), Some(&closed_sub));
    assert_eq!(by_id["dev"].group, Group::Brain);
    assert_eq!(by_id["obs"].vault_root.as_ref(), Some(&obsidian_vault));
    assert_eq!(by_id["music"].vault_root.as_ref(), Some(&obsidian_vault));
    assert_eq!(by_id["marked"].vault_root.as_ref(), Some(&okilum_marked));
    assert_eq!(by_id["repo"].vault_root, None);
    assert_eq!(by_id["repo"].group, Group::Code);
    assert_eq!(by_id["tracked"].vault_root.as_ref(), Some(&closed_vault));
    assert_eq!(by_id["tracked"].group, Group::Code);

    let mut model = PickerModel::new(open_vault, Discovery::default(), Vec::new());
    model.refresh_t3(entries, Vec::new(), Vec::new(), None);
    let locations: BTreeMap<String, String> = model
        .groups()
        .into_iter()
        .flat_map(|g| g.rows)
        .filter_map(|r| Some((r.key.t3_id?, r.location)))
        .collect();

    assert_eq!(locations["sap"], "vault");
    assert_eq!(locations["dev"], "ArchiveBrain/Dev");
    assert_eq!(locations["obs"], "ObsidianNotes");
    assert_eq!(locations["music"], "ObsidianNotes/Music");
    assert_eq!(locations["marked"], "Field Notes");
    assert_eq!(locations["repo"], "без vault");
    assert_eq!(locations["tracked"], "ArchiveBrain/Dev");

    model.set_query("obsidiannotes music");
    let matched: Vec<String> = model
        .groups()
        .into_iter()
        .flat_map(|g| g.rows)
        .filter_map(|r| r.key.t3_id)
        .collect();
    assert_eq!(matched, ["music"]);
}

#[test]
fn t3_search_matches_folder_vault_root_segments_diacritics_threads_and_linked_envs() {
    use crate::projects::catalog::{Activity, Group};
    use chrono::DateTime;

    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("grove");
    std::fs::create_dir_all(&vault).unwrap();
    let vault = vault.canonicalize().unwrap();

    let maestro = crate::ServerIdentity {
        environment_id: "maestro".into(),
        label: "Maestro".into(),
    };
    let ts = DateTime::parse_from_rfc3339("2026-12-02T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);

    let m4_brain = T3Entry {
        id: "m4-brain".into(),
        peer: None,
        group: Group::Brain,
        vault_folder: Some(vault.clone()),
        vault_root: Some(vault.clone()),
        vault_name: None,
        linked_vault_issue: None,
        workspace_root: Some(vault.to_string_lossy().into_owned()),
        workspace_vault_folder: None,
        workspace_real_root: None,
        cadence: None,
        archived: false,
        repository: None,
        repository_name: None,
        activity: Activity::default(),
        threads: Vec::new(),
        project: Project {
            folder: vault.clone(),
            name: "m4 Brain".into(),
            kind: Kind::Knowledge,
            environment: None,
            manager_project: None,
            manager: Manager::NotStarted,
            appearance: Default::default(),
        },
    };
    let cafe = T3Entry {
        id: "cafe".into(),
        peer: None,
        group: Group::Code,
        vault_folder: None,
        vault_root: None,
        vault_name: None,
        linked_vault_issue: None,
        workspace_root: Some("/Users/oleg/work/Проекты/Ёлка".into()),
        workspace_vault_folder: None,
        workspace_real_root: None,
        cadence: None,
        archived: false,
        repository: None,
        repository_name: None,
        activity: Activity::default(),
        threads: Vec::new(),
        project: Project {
            folder: PathBuf::new(),
            name: "Café Desk".into(),
            kind: Kind::Code,
            environment: None,
            manager_project: None,
            manager: Manager::NotStarted,
            appearance: Default::default(),
        },
    };
    let linked_grove = T3Entry {
        id: "linked/7/maestro/grove".into(),
        peer: Some(maestro.clone()),
        group: Group::Code,
        vault_folder: None,
        vault_root: None,
        vault_name: None,
        linked_vault_issue: None,
        workspace_root: Some("/home/god/vaults/grove".into()),
        workspace_vault_folder: None,
        workspace_real_root: None,
        cadence: None,
        archived: false,
        repository: None,
        repository_name: None,
        activity: Activity {
            running: 1,
            last_activity_at: Some(ts),
            ..Default::default()
        },
        threads: vec![T3Thread {
            id: "t-assistant".into(),
            title: "Ассистент".into(),
            status: "running".into(),
            settled: false,
            last_activity_at: Some(ts),
        }],
        project: Project {
            folder: PathBuf::new(),
            name: "Grove".into(),
            kind: Kind::Code,
            environment: None,
            manager_project: None,
            manager: Manager::NotStarted,
            appearance: Default::default(),
        },
    };
    let linked_karaoke = T3Entry {
        id: "linked/7/maestro/karaoke".into(),
        peer: Some(maestro.clone()),
        group: Group::Code,
        vault_folder: None,
        vault_root: None,
        vault_name: None,
        linked_vault_issue: None,
        workspace_root: Some("/home/god/Developer/src/karaoke".into()),
        workspace_vault_folder: None,
        workspace_real_root: None,
        cadence: None,
        archived: false,
        repository: None,
        repository_name: None,
        activity: Activity {
            waiting: 1,
            last_activity_at: Some(ts),
            ..Default::default()
        },
        threads: vec![T3Thread {
            id: "t-sonereli".into(),
            title: "Sonereli — Олег".into(),
            status: "waiting".into(),
            settled: false,
            last_activity_at: Some(ts),
        }],
        project: Project {
            folder: PathBuf::new(),
            name: "Karaoke".into(),
            kind: Kind::Code,
            environment: None,
            manager_project: None,
            manager: Manager::NotStarted,
            appearance: Default::default(),
        },
    };

    let mut model = PickerModel::new(vault, Discovery::default(), Vec::new());
    model.refresh_t3(
        vec![m4_brain, cafe, linked_grove, linked_karaoke],
        Vec::new(),
        vec![LinkedGroup {
            identity: maestro,
            error: None,
        }],
        None,
    );

    // 1. "grove" matches local "m4 Brain" (via vault/folder name) and linked "Grove".
    for order in [Order::Groups, Order::Activity] {
        model.set_order(order);
        model.set_query("Grove");
        let names: Vec<_> = model
            .groups()
            .into_iter()
            .flat_map(|g| g.rows)
            .map(|r| r.project.name)
            .collect();
        assert!(
            names.contains(&"m4 Brain".to_string()),
            "{order:?}: {names:?}"
        );
        assert!(names.contains(&"Grove".to_string()), "{order:?}: {names:?}");
        assert!(
            !names.contains(&"Karaoke".to_string()),
            "{order:?}: {names:?}"
        );
    }

    // 2. Diacritic-, case-, and Cyrillic-insensitive matching on title and root path segments.
    model.set_order(Order::Groups);
    for query in ["cafe", "елка", "проекты"] {
        model.set_query(query);
        let ids: Vec<_> = model
            .groups()
            .into_iter()
            .flat_map(|g| g.rows)
            .filter_map(|r| r.key.t3_id)
            .collect();
        assert_eq!(ids, ["cafe"], "query={query}");
    }

    // 3. Linked project title match ("karaoke") works in both Groups and By activity.
    for order in [Order::Groups, Order::Activity] {
        model.set_order(order);
        model.set_query("karaoke");
        let rows: Vec<_> = model.groups().into_iter().flat_map(|g| g.rows).collect();
        assert_eq!(rows.len(), 1, "{order:?}");
        assert_eq!(rows[0].project.name, "Karaoke");
        assert_eq!(rows[0].key.thread_id, None);
    }

    // 4. Thread-title match: "sonereli" / "Sonerelí" / "олег" finds Karaoke + thread in BOTH tabs.
    for order in [Order::Groups, Order::Activity] {
        model.set_order(order);
        for query in ["sonereli", "Sonerelí", "олег", "karaoke sonereli"] {
            model.set_query(query);
            let rows: Vec<_> = model.groups().into_iter().flat_map(|g| g.rows).collect();
            assert_eq!(rows.len(), 1, "order={order:?} query={query}");
            assert_eq!(rows[0].project.name, "Karaoke");
            assert_eq!(rows[0].key.thread_id.as_deref(), Some("t-sonereli"));
            assert_eq!(
                rows[0].matched_thread.as_ref().map(|t| t.title.as_str()),
                Some("Sonereli — Олег")
            );
        }
    }

    // 5. Cyrillic thread-title match: "ассистент" finds linked Grove + thread in BOTH tabs.
    for order in [Order::Groups, Order::Activity] {
        model.set_order(order);
        model.set_query("ассистент");
        let rows: Vec<_> = model.groups().into_iter().flat_map(|g| g.rows).collect();
        assert_eq!(rows.len(), 1, "{order:?}");
        assert_eq!(rows[0].project.name, "Grove");
        assert_eq!(rows[0].key.thread_id.as_deref(), Some("t-assistant"));
        assert_eq!(
            rows[0].matched_thread.as_ref().map(|t| t.title.as_str()),
            Some("Ассистент")
        );
    }
}
