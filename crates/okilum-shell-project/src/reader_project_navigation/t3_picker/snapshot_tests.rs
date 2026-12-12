//! #3447: a shell-stream thread update must not redo the per-project path
//! work of every T3 project. Measured on the size of a real directory
//! (41 projects, 800 threads).
use super::*;
use ::core::prelude::v1::test;
use okilum_t3::stream::shell::Thread;
use serde_json::json;
use std::time::Instant;

mod portfolio_fallback;

const PROJECTS: usize = 41;
const THREADS: usize = 800;
const EVENTS: u32 = 40;

fn catalog(root: &Path) -> catalog::Catalog {
    let vault = root.join("vault");
    std::fs::create_dir_all(vault.join(".okilum")).unwrap();
    let rows = (0..PROJECTS)
        .map(|i| {
            let checkout = root.join(format!("checkouts/project-{i:02}"));
            std::fs::create_dir_all(&checkout).unwrap();
            let area = vault.join(format!("Dev/Areas/project-{i:02}"));
            std::fs::create_dir_all(&area).unwrap();
            if i % 2 == 0 {
                std::fs::create_dir_all(area.join(".okilum")).unwrap();
                std::fs::write(
                    area.join(".okilum/project.yaml"),
                    format!("t3:\n  manager:\n    thread_id: manager-{i}\n"),
                )
                .unwrap();
            }
            json!({
                "id": format!("project-{i:02}"),
                "title": format!("Project {i:02}"),
                "workspaceRoot": checkout,
                "trackedFolders": [{"path": area}],
                "repositoryIdentity": {"displayName": format!("studio/project-{i:02}")},
            })
        })
        .collect::<Vec<_>>();
    let mut catalog = catalog::Catalog::default();
    catalog.replace_projects(serde_json::from_value(json!(rows)).unwrap());
    catalog.threads = (0..THREADS)
        .map(|i| {
            let thread = Thread {
                id: format!("thread-{i:03}"),
                project_id: format!("project-{:02}", i % PROJECTS),
                title: format!("Thread {i:03}"),
                status: "idle".into(),
                updated_at: Some(format!("2026-12-01T10:{:02}:00Z", i % 60)),
                ..Default::default()
            };
            (thread.id.clone(), thread)
        })
        .collect();
    catalog
}

/// One `thread.updated`: thread `n` starts running, the previous one stops,
/// so exactly one thread runs after each event.
fn event(catalog: &mut catalog::Catalog, n: u32) {
    let n = n as usize;
    for (index, status) in [(n + THREADS - 1, "idle"), (n, "running")] {
        let thread = catalog
            .threads
            .get_mut(&format!("thread-{:03}", index % THREADS))
            .unwrap();
        thread.status = status.into();
        thread.updated_at = Some(format!("2026-12-02T10:{:02}:00Z", n % 60));
    }
}

#[test]
fn a_linked_workspace_can_draw_a_logo_from_its_local_vault_copy() {
    let scratch = tempfile::tempdir().unwrap();
    let vault = scratch.path().join("vaults/fixture");
    let folder = vault.join("Area");
    std::fs::create_dir_all(&folder).unwrap();
    let logo = folder.join("logo.svg");
    std::fs::write(&logo, "<svg/>").unwrap();
    let peer = okilum_t3::ServerIdentity {
        environment_id: "peer".into(),
        label: "Peer".into(),
    };
    let mut project = okilum_t3::Project {
        workspace_root: "/Users/fixture/vaults/fixture/Area".into(),
        favicon_path: Some("/Users/fixture/vaults/fixture/Area/logo.svg".into()),
        ..Default::default()
    };

    let work = path_work(
        &vault,
        &[],
        None,
        &RowOrigin::Linked(peer.clone()),
        &project,
    );
    assert_eq!(
        work.entry.project.appearance.logo,
        Some(logo.canonicalize().unwrap())
    );

    let shared = scratch.path().join("shared.svg");
    std::fs::write(&shared, "<svg/>").unwrap();
    project.favicon_path = Some(shared.display().to_string());
    let work = path_work(
        &vault,
        &[],
        None,
        &RowOrigin::Linked(peer.clone()),
        &project,
    );
    assert!(work.entry.project.appearance.logo.is_none());
}

#[gpui::test]
async fn thread_updates_reuse_the_per_project_path_work(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let vault = root.join("vault");
    let mut catalog = catalog(&root);
    let executor = cx.executor();
    let open = vec![vault.clone()];
    macro_rules! snapshot {
        ($catalog:expr, None) => {
            make_snapshot(
                &executor,
                Some("local"),
                &vault,
                None,
                open.clone(),
                $catalog,
                &RowOrigin::Primary {
                    this_machine: false,
                },
            )
            .await
        };
        ($catalog:expr, $paths:expr) => {
            make_snapshot_cached(
                &executor,
                Some("local"),
                &vault,
                None,
                open.clone(),
                $catalog,
                &RowOrigin::Primary {
                    this_machine: false,
                },
                $paths,
            )
            .await
        };
    }

    let first = snapshot!(&catalog, None);
    assert_eq!(first.entries.len(), PROJECTS, "positive control: all rows");
    assert_eq!(
        first.manager_bindings.len(),
        PROJECTS.div_ceil(2),
        "positive control: bindings read from project.yaml"
    );
    assert!(
        first
            .entries
            .iter()
            .all(|entry| entry.vault_root.as_deref() == Some(vault.as_path())),
        "positive control: every project resolved into the vault"
    );

    // Before: every event redoes the path work of all projects.
    let start = Instant::now();
    for n in 0..EVENTS {
        event(&mut catalog, n);
        snapshot!(&catalog, None);
    }
    let before = start.elapsed() / EVENTS;

    // After: one live directory keeps its path cache between events.
    let mut paths = PathCache::default();
    snapshot!(&catalog, &mut paths);
    let start = Instant::now();
    let mut cached = None;
    for n in EVENTS..2 * EVENTS {
        event(&mut catalog, n);
        cached = Some(snapshot!(&catalog, &mut paths));
    }
    let after = start.elapsed() / EVENTS;
    eprintln!(
        "#3447 make_snapshot, {PROJECTS} projects, {THREADS} threads, per thread event: \
         before {before:?}, after {after:?}"
    );
    assert!(
        cached.unwrap() == snapshot!(&catalog, None),
        "the cached snapshot equals a full rebuild"
    );
    assert!(
        after < before,
        "reusing the path work is faster: {after:?} vs {before:?}"
    );

    // Thread activity still arrives through the cache.
    event(&mut catalog, 2 * EVENTS);
    let running = snapshot!(&catalog, &mut paths);
    assert_eq!(
        running
            .entries
            .iter()
            .map(|e| e.activity.running)
            .sum::<usize>(),
        1
    );

    // A changed project row is redone at once, without waiting for the TTL.
    catalog.projects.get_mut("project-03").unwrap().title = "Renamed".into();
    let renamed = snapshot!(&catalog, &mut paths);
    assert!(renamed.entries.iter().any(|e| e.project.name == "Renamed"));
    assert!(renamed == snapshot!(&catalog, None));
}
