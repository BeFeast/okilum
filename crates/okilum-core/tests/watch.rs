//! The vault watcher (#6): what a reader sees when files change under it.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use okilum_core::{Searcher, Vault, VaultWatcher};

fn fresh(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("okilum-watch-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::create_dir_all(root.join(".okilum-index")).unwrap();
    root
}

const WAIT: Duration = Duration::from_secs(3);

#[test]
fn a_single_save_arrives_as_one_batch_with_one_note() {
    let root = fresh("single");
    fs::write(root.join("notes/a.md"), "# A\n").unwrap();
    let mut w = VaultWatcher::new(&root).unwrap();

    fs::write(root.join("notes/a.md"), "# A\n\nedited\n").unwrap();
    let c = w.wait(WAIT).expect("a change must arrive");

    assert_eq!(c.changed.iter().collect::<Vec<_>>(), vec!["notes/a.md"]);
    assert!(c.removed.is_empty());
    assert!(!c.is_bulk());
}

#[test]
fn a_burst_of_writes_to_one_file_is_still_one_note() {
    // Editors save through temp-file + rename + chmod; a naive watcher would
    // report the same note three times, or three different paths.
    let root = fresh("burst");
    let mut w = VaultWatcher::new(&root).unwrap();
    for i in 0..10 {
        fs::write(root.join("notes/a.md"), format!("# A {i}\n")).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    let c = w.wait(WAIT).expect("a change must arrive");
    assert_eq!(c.changed.len(), 1, "{c:?}");
}

#[test]
fn a_deleted_note_is_reported_as_removed_not_changed() {
    let root = fresh("delete");
    fs::write(root.join("notes/a.md"), "# A\n").unwrap();
    let mut w = VaultWatcher::new(&root).unwrap();

    fs::remove_file(root.join("notes/a.md")).unwrap();
    let c = w.wait(WAIT).expect("a change must arrive");

    assert!(c.changed.is_empty(), "{c:?}");
    assert_eq!(c.removed.iter().collect::<Vec<_>>(), vec!["notes/a.md"]);
}

#[test]
fn the_legacy_index_and_service_directories_are_never_reported() {
    // A legacy index can live inside the vault. A watcher that reacted to
    // its own index writes would loop forever.
    let root = fresh("dotdirs");
    fs::write(root.join("notes/image.png"), "an existing attachment").unwrap();
    let mut w = VaultWatcher::new(&root).unwrap();

    fs::write(root.join(".okilum-index/meta.json"), "{}").unwrap();
    fs::write(root.join(".okilum-index/segment.md"), "not a note").unwrap();
    fs::create_dir_all(root.join(".obsidian")).unwrap();
    fs::write(root.join(".obsidian/workspace.md"), "not a note").unwrap();
    // An attachment's content write is not an inventory change.
    fs::write(root.join("notes/image.png"), "rewritten, not a note").unwrap();

    assert!(
        w.wait(Duration::from_millis(800)).is_none(),
        "nothing above is a note, so nothing must be reported"
    );
    // Absence only proves filtering when this same watcher can observe a write.
    fs::write(root.join("notes/real.md"), "# Positive control\n").unwrap();
    let change = w
        .wait(WAIT)
        .expect("the same watcher must deliver a real note write");
    assert_eq!(
        change.changed.iter().collect::<Vec<_>>(),
        vec!["notes/real.md"]
    );
    assert!(change.removed.is_empty(), "{change:?}");
    assert!(change.directories.is_empty(), "{change:?}");
}

#[test]
fn a_bulk_change_is_flagged_so_the_caller_can_rescan_instead() {
    let root = fresh("bulk");
    let mut w = VaultWatcher::new(&root).unwrap();
    for i in 0..60 {
        fs::write(root.join(format!("notes/n{i:03}.md")), "# n\n").unwrap();
    }
    let c = w.wait(WAIT).expect("a change must arrive");
    assert!(
        c.is_bulk(),
        "60 notes in one batch is a bulk operation: {}",
        c.changed.len()
    );
}

#[test]
fn end_to_end_a_save_updates_search_without_a_rebuild() {
    // The pair #6 + #13 as one behaviour: file changes -> watcher batch ->
    // single-note index update -> search sees it.
    let root = fresh("e2e");
    fs::write(root.join("notes/a.md"), "# A\n\nplain\n").unwrap();
    let vault = Vault::scan(&root).unwrap();
    let index = root.join(".okilum-index");
    let searcher = Searcher::build(&vault, &index).unwrap();
    assert!(searcher
        .search("hippopotomonstrosesquippedaliophobia", 5)
        .unwrap()
        .is_empty());

    let mut w = VaultWatcher::new(&root).unwrap();
    fs::write(
        root.join("notes/a.md"),
        "# A\n\nhippopotomonstrosesquippedaliophobia\n",
    )
    .unwrap();
    let c = w.wait(WAIT).expect("a change must arrive");
    assert!(!c.is_bulk());

    // What a caller does with a small batch: rescan the vault (link
    // resolution may have changed) and update just the notes named.
    let vault = Vault::scan(&root).unwrap();
    for rel in &c.changed {
        searcher.update_note(&vault, rel).unwrap();
    }
    let hits = searcher
        .search("hippopotomonstrosesquippedaliophobia", 5)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "notes/a.md");
}

#[test]
fn reading_notes_is_not_a_change() {
    // The reader reads the whole vault on every open (backlinks) and on
    // every rebuild. On Linux the OS reports those reads as events; if they
    // counted as changes, each rebuild would trigger the next one. This is
    // the 300%-CPU-forever bug from the first POC on a 4k-note vault.
    let root = fresh("reads");
    for i in 0..(okilum_core::watch::BULK_THRESHOLD + 10) {
        fs::write(
            root.join(format!("notes/n{i}.md")),
            format!("# n{i}\n\n[[n0]]\n"),
        )
        .unwrap();
    }
    let mut w = VaultWatcher::new(&root).unwrap();
    assert!(
        w.wait(Duration::from_millis(500)).is_none(),
        "nothing has happened yet"
    );

    let v = Vault::scan(&root).unwrap();
    let _ = v.backlinks("notes/n0.md");
    for n in &v.notes {
        let _ = v.read_note(&n.path);
    }

    let c = w.wait(Duration::from_secs(1));
    assert!(
        c.is_none(),
        "reading every note produced a change batch: {c:?}"
    );
    // Prove the absence above was not a dead or misregistered watcher.
    fs::write(root.join("notes/n0.md"), "# Edited positive control\n").unwrap();
    let change = w
        .wait(WAIT)
        .expect("the same watcher must deliver the subsequent write");
    assert_eq!(
        change.changed.iter().collect::<Vec<_>>(),
        vec!["notes/n0.md"]
    );
    assert!(change.removed.is_empty(), "{change:?}");
    assert!(change.directories.is_empty(), "{change:?}");
}

#[test]
fn new_cyrillic_note_in_hidden_folder_is_reported_but_service_notes_are_not() {
    let root = fresh("hidden-arrival");
    for directory in ["_Assets", ".ordinary", "node_modules"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    let mut watcher = VaultWatcher::new(&root).unwrap();
    for path in [
        "_Assets/Новая заметка.md",
        ".ordinary/скрытая.md",
        "node_modules/generated.md",
    ] {
        fs::write(root.join(path), "# Created after watching").unwrap();
    }
    let changes = watcher.wait(WAIT).expect("new notes must be reported");
    assert!(changes.changed.contains("_Assets/Новая заметка.md"));
    assert!(changes.changed.contains(".ordinary/скрытая.md"));
    assert!(!changes.changed.contains("node_modules/generated.md"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn note_rename_atomic_save_and_directory_move_report_incremental_hints() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::write(root.join("notes/a.md"), "# A").unwrap();
    let mut watcher = VaultWatcher::new(&root).unwrap();
    fs::rename(root.join("notes/a.md"), root.join("notes/b.md")).unwrap();
    let changes = watcher.wait(WAIT).unwrap();
    assert!(!changes.rescan, "known note rename: {changes:?}");
    assert!(changes.changed.contains("notes/b.md"));
    assert!(changes.removed.contains("notes/a.md"));
    let staging = root.join("notes/.okilum-save-test");
    fs::write(&staging, "replacement").unwrap();
    fs::rename(&staging, root.join("notes/b.md")).unwrap();
    let changes = watcher.wait(WAIT).unwrap();
    assert!(!changes.rescan, "atomic save: {changes:?}");
    assert!(changes.changed.contains("notes/b.md"));
    fs::rename(root.join("notes"), root.join("moved")).unwrap();
    let changes = watcher.wait(WAIT).unwrap();
    assert!(
        !changes.rescan
            && changes.directories.contains("notes")
            && changes.directories.contains("moved"),
        "directory endpoints are topology hints: {changes:?}"
    );
}

/// #8: a file another application creates or deletes changes the listed
/// inventory, Markdown or not. An untyped removal may name the file itself.
#[test]
fn an_attachment_created_or_deleted_reports_its_folder() {
    let root = fresh("attachment");
    let mut w = VaultWatcher::new(&root).unwrap();

    fs::write(root.join("notes/report.pdf"), "from another application").unwrap();
    let created = w.wait(WAIT).expect("an attachment creation must arrive");
    assert_eq!(
        created.directories.iter().collect::<Vec<_>>(),
        vec!["notes"]
    );
    assert!(created.changed.is_empty() && created.removed.is_empty() && !created.rescan);

    fs::remove_file(root.join("notes/report.pdf")).unwrap();
    let removed = w.wait(WAIT).expect("an attachment removal must arrive");
    assert_eq!(
        removed.directories.iter().collect::<Vec<_>>(),
        if cfg!(windows) {
            vec!["notes/report.pdf"]
        } else {
            vec!["notes"]
        }
    );
    assert!(removed.changed.is_empty() && removed.removed.is_empty() && !removed.rescan);
}

/// #3350: a note created while the reader runs, by an external
/// write-to-temp + rename into an existing private (0700) folder, reaches the
/// incremental baseline, content search and Quick open within one batch; a
/// second atomic replacement of the same path keeps it there.
#[test]
fn a_note_created_by_temp_and_rename_while_running_is_found_by_search_and_name() {
    use okilum_core::{
        quick_open,
        search::SearchDocument,
        vault::warm::{self, incremental::State},
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let folder = root.join("log/demo/reports");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("2026-09-09-zephyr-rent-coverage.md"),
        "# Zephyr: rent coverage\n\nOlder zephyr report.\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let (vault, snapshot, _) = warm::reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
    let documents = |state: &State, paths: &[String]| -> Vec<SearchDocument> {
        paths
            .iter()
            .filter_map(|path| {
                Some(SearchDocument {
                    path: path.clone(),
                    title: state.vault.note_title(path),
                    text: state.snapshot.source(path)?,
                })
            })
            .collect()
    };
    let mut state = State::new(vault, snapshot);
    let all: Vec<String> = state.vault.notes.iter().map(|n| n.path.clone()).collect();
    let searcher =
        Searcher::build_snapshot_in_memory(&state.vault, &documents(&state, &all), &mut |_, _| {
            Ok(())
        })
        .unwrap();
    let mut watcher = VaultWatcher::new(&root).unwrap();
    let path = "log/demo/reports/2026-11-28-zephyr-call-prep.md".to_string();

    for (round, body) in ["zebraquartz alphaonly", "zebraquartz betaonly"]
        .iter()
        .enumerate()
    {
        let staged = folder.join(format!(".syncthing.call-prep.{round}.tmp"));
        fs::write(&staged, format!("# Call with Zephyr\n\n{body}\n")).unwrap();
        fs::rename(&staged, root.join(&path)).unwrap();
        // Collect batches until one names the target: the temp file's own
        // creation may arrive first as a separate batch.
        let deadline = std::time::Instant::now() + WAIT;
        let mut changes = okilum_core::Changes::default();
        while !changes.changed.contains(&path) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let more = watcher
                .wait(left)
                .unwrap_or_else(|| panic!("round {round}: no batch names the note: {changes:?}"));
            changes.changed.extend(more.changed);
            changes.removed.extend(more.removed);
            changes.directories.extend(more.directories);
            changes.rescan |= more.rescan;
        }
        assert!(!changes.rescan, "round {round}: {changes:?}");
        let batch = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
        assert!(
            state.vault.notes.iter().any(|n| n.path == path),
            "round {round}: the note is in the inventory after {changes:?}"
        );
        let affected: Vec<String> = batch.affected.iter().cloned().collect();
        let removed: Vec<String> = batch.removed.iter().cloned().collect();
        searcher
            .update_snapshot_batch(&state.vault, &documents(&state, &affected), &removed)
            .unwrap();
        let hits = searcher
            .search(body.split(' ').nth(1).unwrap(), 10)
            .unwrap();
        assert_eq!(
            hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
            vec![path.as_str()],
            "round {round}"
        );
        let named: Vec<_> = searcher
            .search("zephyr", 10)
            .unwrap()
            .into_iter()
            .map(|h| h.path)
            .collect();
        assert!(named.contains(&path), "round {round}: {named:?}");
        let names = quick_open::inventory(state.vault.notes.iter().cloned(), &state.vault.entries);
        let found = quick_open::search(&names, "zephyr", &[], 10);
        assert_eq!(found.first().map(|n| n.path.as_str()), Some(path.as_str()));
    }
}
