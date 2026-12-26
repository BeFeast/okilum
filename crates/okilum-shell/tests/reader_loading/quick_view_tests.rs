use anyhow::Result;
use gpui::*;
use okilum_core::Vault;
use okilum_shell::reader_loading_fixture::*;
use okilum_shell_kit::reader_history;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ::core::prelude::v1::test;

fn folder_reader<'a>(
    cx: &'a mut TestAppContext,
    fixture: &Path,
) -> (Reader, &'a mut VisualTestContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let entity = new_reader(
            Opts {
                open_path: Some(fixture.join("notes/start.md")),
                single_file: true,
                session_directory: Some(fixture.join("state")),
                panel_settings_override: Some(fixture.join("panels.json")),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(entity.clone());
        root_view(&entity, window, cx)
    });
    visual.run_until_parked();
    (reader.unwrap(), visual)
}

fn listing(root: &Path, folder: &str) -> Result<Vault> {
    quick_folder(root, folder, &[], &Cancellation::default())
}

#[gpui::test]
fn quick_folder_newer_listing_wins_over_old_results_and_errors(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    std::fs::write(root.join("old.md"), "# Old").unwrap();
    let (reader, visual) = folder_reader(cx, fixture.path());
    reader.update_in(visual, |r, _, cx| {
        assert!(*r.single_file() && r.searcher().is_none() && r.index_dir().is_none());
        let old = r.begin_quick_folder_refresh(String::new());
        let old_listing = listing(r.vault_root(), "");
        let failed = r.begin_quick_folder_refresh(String::new());
        std::fs::rename(root.join("old.md"), root.join("new.md")).unwrap();
        let newest = r.begin_quick_folder_refresh(String::new());
        let newest_listing = listing(r.vault_root(), "");
        r.publish_quick_folder_refresh(newest, newest_listing, cx);
        assert!(r.vault().entries.iter().any(|e| e.path == "new.md"));
        r.publish_quick_folder_refresh(old, old_listing, cx);
        r.publish_quick_folder_refresh(failed, Err(anyhow::anyhow!("obsolete error")), cx);
        assert!(r.vault().entries.iter().any(|e| e.path == "new.md"));
        assert!(!r.vault().entries.iter().any(|e| e.path == "old.md"));
        assert!(!r
            .link_notice()
            .is_some_and(|s| s.contains("obsolete error")));
        // Watcher replacement invalidates an otherwise newest listing too.
        let obsolete_watch = r.begin_quick_folder_refresh(String::new());
        r.bump_watcher_generation();
        r.publish_quick_folder_refresh(obsolete_watch, Ok(quick_vault(r.vault_root(), vec![])), cx);
        assert!(r.vault().entries.iter().any(|e| e.path == "new.md"));
    });
}

/// #4396: the notice about a refused listing ends when that folder is listed.
#[gpui::test]
fn issue4396_a_listed_folder_closes_only_its_own_notice(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    std::fs::create_dir_all(root.join("child")).unwrap();
    std::fs::write(root.join("child/inside.md"), "# Inside").unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    let (reader, visual) = folder_reader(cx, fixture.path());
    reader.update_in(visual, |r, _, cx| {
        let refused = "Cannot list folder: Permission denied";
        let mut publish = |r: &mut ReaderMut, folder: &str, error: Option<&'static str>| {
            let request = r.begin_quick_folder_refresh(folder.into());
            let result = match error {
                Some(error) => Err(anyhow::anyhow!(error)),
                None => listing(r.vault_root(), folder),
            };
            r.publish_quick_folder_refresh(request, result, cx);
        };
        publish(r, "", None);
        publish(r, "child", None);
        assert_eq!(r.link_notice(), None, "control");

        publish(r, "", Some("Permission denied"));
        assert_eq!(r.link_notice(), Some(refused), "control");
        publish(r, "child", None);
        assert_eq!(r.link_notice(), Some(refused), "another folder was listed");
        publish(r, "", None);
        assert_eq!(r.link_notice(), None, "the folder is listed again");

        // The same words, but the folder that is still refused.
        publish(r, "", Some("Permission denied"));
        publish(r, "child", Some("Permission denied"));
        publish(r, "", None);
        assert_eq!(r.link_notice(), Some(refused), "the child is refused");
        publish(r, "child", None);
        assert_eq!(r.link_notice(), None);

        // Another notice took its place meanwhile.
        publish(r, "", Some("Permission denied"));
        r.set_link_notice("Something else");
        publish(r, "", None);
        assert_eq!(r.link_notice(), Some("Something else"));
    });
}

#[gpui::test]
fn quick_folder_removed_parent_invalidates_old_descendant_listing(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    std::fs::create_dir_all(root.join("child/nested")).unwrap();
    std::fs::write(root.join("child/nested/old.md"), "# Old").unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    let (reader, visual) = folder_reader(cx, fixture.path());
    reader.update_in(visual, |r, _, cx| {
        let child = r.begin_quick_folder_refresh("child".into());
        r.publish_quick_folder_refresh(child, listing(r.vault_root(), "child"), cx);
        let stale = r.begin_quick_folder_refresh("child/nested".into());
        let stale_listing = listing(r.vault_root(), "child/nested");
        std::fs::remove_dir_all(root.join("child")).unwrap();
        let removed = r.begin_quick_folder_refresh(String::new());
        r.publish_quick_folder_refresh(removed, listing(r.vault_root(), ""), cx);
        assert!(!r.quick_folders().contains("child/nested"));
        // Recreating the same paths must not revive the previous request.
        std::fs::create_dir_all(root.join("child/nested")).unwrap();
        let restored = r.begin_quick_folder_refresh(String::new());
        r.publish_quick_folder_refresh(restored, listing(r.vault_root(), ""), cx);
        let child = r.begin_quick_folder_refresh("child".into());
        r.publish_quick_folder_refresh(child, listing(r.vault_root(), "child"), cx);
        let nested = r.begin_quick_folder_refresh("child/nested".into());
        r.publish_quick_folder_refresh(nested, listing(r.vault_root(), "child/nested"), cx);
        r.publish_quick_folder_refresh(stale, stale_listing, cx);
        assert!(r.vault().entries.iter().any(|e| e.path == "child/nested"));
        assert!(!r.vault().entries.iter().any(|e| e.path.ends_with("old.md")));
    });
}

#[test]
fn quick_folder_rejects_traversal_and_redirected_directories() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    std::fs::create_dir_all(root.join("child")).unwrap();
    std::fs::write(root.join("child/inside.md"), "# Inside").unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(listing(&root, "child").unwrap().notes.len(), 1);
    assert!(listing(&root, "child/..").is_err());
    assert!(listing(&root, root.to_str().unwrap()).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("child"), root.join("redirect")).unwrap();
        assert!(listing(&root, "redirect").is_err());
        let outside = fixture.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("private.md"), "# Outside").unwrap();
        assert_eq!(
            listing(&outside.canonicalize().unwrap(), "")
                .unwrap()
                .notes
                .len(),
            1
        );
        std::fs::rename(&root, fixture.path().join("old-notes")).unwrap();
        std::os::unix::fs::symlink(outside, &root).unwrap();
        assert!(
            listing(&root, "").is_err(),
            "a redirected root cannot widen containment"
        );
    }
}

#[test]
fn quick_first_has_no_cache_and_siblings_are_shallow() {
    let directory = std::env::temp_dir().join(format!("okilum-quick-{}", uuid::Uuid::new_v4()));
    let root = directory.join("notes");
    std::fs::create_dir_all(root.join("child")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::create_dir(root.join(".obsidian")).unwrap();
    std::fs::write(
        root.join("start.md"),
        "# Start\n\n![image](picture.png)\n\n[[sibling]]",
    )
    .unwrap();
    std::fs::write(root.join("sibling.md"), "# Sibling").unwrap();
    std::fs::write(root.join("child/deep.md"), "# Deep").unwrap();
    std::fs::write(root.join("picture.png"), b"image").unwrap();
    let cache = directory.join("cache");
    let opts = Opts {
        open_path: Some(root.join("start.md")),
        index_dir: Some(cache.clone()),
        ..Default::default()
    };
    let Event::First {
        intent,
        vault,
        document,
        cache_lease,
        snapshot,
        searcher,
        ..
    } = prepare_first(&opts, &Cancellation::default()).unwrap()
    else {
        panic!("first document");
    };
    assert!(intent.single_file);
    assert_eq!(
        vault.notes.len(),
        1,
        "first publication never enumerates siblings"
    );
    assert!(document.unwrap().1.source.contains("Start"));
    assert!(cache_lease.is_none() && snapshot.is_none() && searcher.is_none());
    let siblings = quick_folder(&root, "", &[], &Cancellation::default()).unwrap();
    assert!(siblings.entries.iter().any(|e| e.path == "child"));
    assert!(siblings.entries.iter().any(|e| e.path == "picture.png"));
    assert!(!siblings.entries.iter().any(|e| e.path == "child/deep.md"));
    assert!(matches!(
        siblings.resolve("sibling"),
        okilum_core::vault::Resolution::Resolved { .. }
    ));
    assert!(matches!(
        siblings.resolve_markdown("child/deep.md", "start.md"),
        okilum_core::vault::Resolution::Resolved { .. }
    ));
    assert!(matches!(
        siblings.resolve_markdown("/child/deep.md", "start.md"),
        okilum_core::vault::Resolution::Resolved { .. }
    ));
    assert_eq!(
        siblings.resolve_asset("picture.png", "start.md"),
        Some(root.join("picture.png"))
    );
    let expanded =
        quick_folder(&root, "child", &siblings.entries, &Cancellation::default()).unwrap();
    assert!(expanded.entries.iter().any(|e| e.path == "child/deep.md"));
    assert!(!cache.exists(), "neither quick phase writes an index");
    let (send, _receive) = async_channel::unbounded();
    let full = Opts {
        vault: Some(root.clone()),
        index_dir: Some(cache.clone()),
        ..Default::default()
    };
    assert!(matches!(
        prepare_rest(&root, &full, &Cancellation::default(), &send).unwrap(),
        Event::Ready {
            searcher: Some(_),
            ..
        }
    ));
    assert!(cache.exists(), "positive full-vault index creation control");
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn quick_inventory_preserves_wikilink_ambiguity() {
    use okilum_core::vault::{EntryKind, Resolution, VaultEntry};
    let vault = quick_vault(
        Path::new("/notes"),
        ["one/same.md", "two/same.md"]
            .into_iter()
            .map(|path| VaultEntry {
                path: path.into(),
                kind: EntryKind::Markdown,
            })
            .collect(),
    );
    assert!(
        matches!(vault.resolve("same"), Resolution::Ambiguous { candidates } if candidates.len() == 2)
    );
    assert!(
        matches!(vault.resolve("one/same"), Resolution::Resolved { path } if path == "one/same.md")
    );
}

#[cfg(unix)]
#[test]
fn quick_siblings_keep_usable_entries_when_a_name_is_not_utf8() {
    use std::os::unix::ffi::OsStringExt;
    let root = std::env::temp_dir().join(format!("okilum-quick-names-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("valid.md"), "# Valid").unwrap();
    std::fs::write(
        root.join(std::ffi::OsString::from_vec(b"invalid-\xff.md".to_vec())),
        "# Other",
    )
    .unwrap();
    let vault = quick_folder(&root, "", &[], &Cancellation::default()).unwrap();
    assert_eq!(vault.notes.len(), 1);
    assert_eq!(vault.notes[0].path, "valid.md");
    assert_eq!(vault.unreadable.len(), 1);
    assert!(!vault.inventory_complete);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn quick_folder_external_create_delete_updates_browsed_inventory(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    std::fs::create_dir_all(root.join("child")).unwrap();
    std::fs::create_dir(root.join("unexpanded")).unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    std::fs::write(root.join("child/existing.md"), "# Existing").unwrap();
    std::fs::write(root.join("unexpanded/hidden.md"), "# Hidden").unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                open_path: Some(root.join("start.md")),
                session_directory: Some(fixture.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(*v.single_file() && v.document_ready());
        assert!(v.vault().entries.iter().any(|entry| entry.path == "child"));
        assert!(!v
            .vault()
            .entries
            .iter()
            .any(|entry| entry.path == "child/existing.md"));
    });
    // Actual external disk operations; no injected Changes or manual Rescan.
    let expect_paths = |present: &[&str], absent: &[&str], visual: &mut gpui::VisualTestContext| {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        loop {
            reader.update_in(visual, |v, window, cx| v.poll_vault(window, cx));
            visual.run_until_parked();
            let matches = reader.read_with(visual, |v, _| {
                present
                    .iter()
                    .all(|p| v.vault().entries.iter().any(|entry| entry.path == *p))
                    && absent
                        .iter()
                        .all(|p| !v.vault().entries.iter().any(|entry| entry.path == *p))
            });
            if matches {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "external folder changes did not reach the quick sidebar: present={present:?}, absent={absent:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    std::fs::write(root.join("external.md"), "# External").unwrap();
    std::fs::write(root.join("image.png"), b"attachment probe").unwrap();
    expect_paths(&["external.md", "image.png"], &[], visual);
    reader.update_in(visual, |v, _, cx| v.load_quick_folder("child".into(), cx));
    visual.run_until_parked();
    // Settle subscription registration before the second external batch.
    expect_paths(&["child/existing.md"], &[], visual);
    std::fs::write(root.join("child/added.txt"), "attachment").unwrap();
    std::fs::remove_file(root.join("external.md")).unwrap();
    std::fs::remove_file(root.join("image.png")).unwrap();
    std::fs::remove_file(root.join("child/existing.md")).unwrap();
    expect_paths(
        &["child/added.txt"],
        &["external.md", "image.png", "child/existing.md"],
        visual,
    );
    std::fs::remove_dir_all(root.join("child")).unwrap();
    expect_paths(&[], &["child", "child/added.txt"], visual);
    reader.read_with(visual, |v, _| {
        assert!(*v.single_file() && v.index_dir().is_none() && v.searcher().is_none());
        assert!(!v
            .vault()
            .entries
            .iter()
            .any(|entry| entry.path == "unexpanded/hidden.md"));
        assert_eq!(*v.current_rel(), "start.md");
        assert!(v.note_source().contains("# Start"));
    });
}

/// #8: in a folder opened with Open folder…, files another application
/// creates or deletes appear in and leave the tree, Markdown or not,
/// through the incremental path rather than a full rescan.
#[gpui::test]
fn open_folder_lists_external_file_creates_and_deletes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("folder");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    std::fs::write(root.join("old.txt"), "existing attachment").unwrap();
    let root = root.canonicalize().unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                index_dir: Some(fixture.path().join("cache")),
                session_directory: Some(fixture.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    let settle = |done: &dyn Fn(&ReaderRef) -> bool, visual: &mut gpui::VisualTestContext| {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            reader.update_in(visual, |v, window, cx| v.poll_vault(window, cx));
            visual.run_until_parked();
            if reader.read_with(visual, |v, _| done(v)) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "tree rows: {:?}",
                reader.read_with(visual, |v, _| v
                    .tree()
                    .rows
                    .iter()
                    .map(|row| row.path.clone())
                    .collect::<Vec<_>>())
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    settle(
        &|v| {
            !*v.single_file()
                && v.watcher().is_some()
                && v.incremental_state().is_some()
                && !v.loading_opt().is_some_and(|load| *load.active())
        },
        visual,
    );
    let generation = reader.read_with(visual, |v, _| {
        assert!(v.tree().rows.iter().any(|row| row.path == "old.txt"));
        *v.loading().generation()
    });
    let listed = |v: &ReaderRef, path: &str| v.tree().rows.iter().any(|row| row.path == path);
    // Real disk operations from outside the Reader; no injected Changes.
    // The Markdown create is the positive control that the watcher fired.
    std::fs::write(root.join("external.md"), "# External").unwrap();
    std::fs::write(root.join("report.pdf"), b"pdf from another app").unwrap();
    std::fs::write(root.join("docs/data.csv"), "a,b").unwrap();
    std::fs::remove_file(root.join("old.txt")).unwrap();
    reader.update(visual, |v, _| v.tree_mut().set_expanded("docs", true));
    settle(
        &|v| {
            listed(v, "external.md")
                && listed(v, "report.pdf")
                && listed(v, "docs/data.csv")
                && !listed(v, "old.txt")
        },
        visual,
    );
    std::fs::remove_file(root.join("report.pdf")).unwrap();
    std::fs::remove_file(root.join("docs/data.csv")).unwrap();
    settle(
        &|v| !listed(v, "report.pdf") && !listed(v, "docs/data.csv"),
        visual,
    );
    reader.read_with(visual, |v, _| {
        assert!(listed(v, "external.md") && listed(v, "docs"));
        assert_eq!(
            *v.loading().generation(),
            generation,
            "attachment changes are applied without a full rescan"
        );
    });
}

#[gpui::test]
fn window_mode_switch_saves_latest_buffer_and_refuses_conflicts_both_ways(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("notes");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    std::fs::create_dir_all(root.join("unopened")).unwrap();
    let path = root.join("nested/start.md");
    std::fs::write(&path, "# Original\n").unwrap();
    std::fs::write(root.join("nested/sibling.md"), "# Sibling\n").unwrap();
    std::fs::write(root.join("unopened/hidden.md"), "# Hidden\n").unwrap();
    cx.update(test_init);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("nested/start.md".into()),
                session_directory: Some(temp.path().join("state")),
                cache_base_override: Some(temp.path().join("cache")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    for single_file in [false, true] {
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(
                *r.single_file(),
                single_file,
                "both transition directions exercised"
            );
            if r.editing().is_none() {
                r.toggle_source(window, cx);
            }
            r.set_editing_value("# Latest unsaved buffer\n", window, cx);
        });
        std::fs::write(&path, "# External replacement\n").unwrap();
        reader.update_in(visual, |r, window, cx| r.switch_window_mode(window, cx));
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert_eq!(*r.single_file(), single_file, "conflict blocks mode switch");
            assert!(
                r.link_notice()
                    .is_some_and(|notice| notice.contains("Reload")),
                "the revision conflict is visible"
            );
            assert_eq!(
                r.source_text(cx).as_deref(),
                Some("# Latest unsaved buffer\n")
            );
        });
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# External replacement\n"
        );
        let editor = reader.read_with(visual, |r, _| r.editing().unwrap());
        reader.update_in(visual, |r, window, cx| {
            r.resolve_source(true, window, cx);
            r.set_editing_value("# Safely saved latest buffer\n", window, cx);
            r.switch_window_mode(window, cx);
        });
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# Safely saved latest buffer\n"
        );
        reader.read_with(visual, |r, _| {
            assert_eq!(*r.single_file(), !single_file);
            assert_eq!(*r.current_rel(), "nested/start.md");
            assert_eq!(
                r.editing().unwrap(),
                editor,
                "the native editor keeps its caret and viewport owner"
            );
            if !single_file {
                assert!(r.index_dir().is_none() && r.searcher().is_none());
                assert!(r
                    .vault()
                    .entries
                    .iter()
                    .any(|entry| entry.path == "nested/sibling.md"));
                assert!(!r
                    .vault()
                    .entries
                    .iter()
                    .any(|entry| entry.path == "unopened/hidden.md"));
            }
        });
    }
}

#[gpui::test]
fn window_mode_switch_keeps_typed_preview_entities_in_both_directions(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("notes");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Vault positive control\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        reader_open::install(cx);
    });
    for (name, text) in [
        ("plain.txt", "Literal text\n"),
        ("table.csv", "a,b\n1,2\n"),
        ("events.log", "2026-01-01T00:00:00Z INFO event\n"),
    ] {
        std::fs::write(root.join(name), text).unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = new_reader(
                Opts {
                    open_path: Some(root.join(name)),
                    single_file: true,
                    session_directory: Some(temp.path().join(name)),
                    cache_base_override: Some(temp.path().join("cache")),
                    ..Default::default()
                },
                window,
                cx,
            );
            entity = Some(reader.clone());
            root_view(&reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        let preview_ids = |r: &ReaderRef| r.file_preview_ids();
        let identities = reader.read_with(visual, |r, _| {
            assert!(*r.single_file());
            assert_eq!(r.selected_file(), name);
            let identities = preview_ids(r);
            assert!(
                identities.0.is_some() || identities.1.is_some() || identities.2.is_some(),
                "positive control: mounted typed viewer"
            );
            identities
        });
        for single_file in [false, true] {
            reader.update_in(visual, |r, window, cx| r.switch_window_mode(window, cx));
            visual.run_until_parked();
            reader.read_with(visual, |r, cx| {
                assert_eq!(
                    *r.single_file(),
                    single_file,
                    "{name}: mode actually switches"
                );
                assert_eq!(r.selected_file(), name);
                assert_eq!(
                    preview_ids(r),
                    identities,
                    "viewport/filter owners stay alive"
                );
                assert_eq!(r.searcher().is_some(), !single_file);
                let target = if single_file {
                    reader_update_restart::Window::Quick {
                        root: r.vault_root().clone(),
                        note: Some(name.into()),
                    }
                } else {
                    reader_update_restart::Window::Vault {
                        root: r.vault_root().clone(),
                        note: Some(name.into()),
                    }
                };
                assert!(
                    reader_update_restart::capture(cx).contains(&target),
                    "update restart retains the selected typed file and explicit mode"
                );
            });
        }
    }
}

#[gpui::test]
fn quick_upgrade_preserves_relative_image_and_viewport(cx: &mut TestAppContext) {
    check_quick_upgrade(cx, false);
}

#[gpui::test]
fn quick_upgrade_reconciles_edits_without_losing_image_or_viewport(cx: &mut TestAppContext) {
    check_quick_upgrade(cx, true);
}

fn check_quick_upgrade(cx: &mut TestAppContext, edit_during_scan: bool) {
    let directory = std::env::temp_dir().join(format!("okilum-upgrade-{}", uuid::Uuid::new_v4()));
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        // The per-window session record carries each window's mode.
        reader_open::install(cx);
        reader_open_windows::install(directory.join("state"), cx);
    });
    let root = directory.join("notes");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("img.png"), b"image resolution fixture").unwrap();
    std::fs::write(root.join("referrer.md"), "# Referrer\n\n[[start]]\n").unwrap();
    std::fs::write(
        root.join("start.md"),
        format!(
            "# Start\n\n![image](./img.png)\n\n{}",
            "Paragraph.\n\n".repeat(80)
        ),
    )
    .unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                open_path: Some(root.join("start.md")),
                session_directory: Some(directory.join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    let (content, source) = reader.read_with(visual, |reader, cx| {
        assert!(*reader.single_file());
        assert!(reader.note_source().contains("file://"));
        assert!(reader.note_source().contains("img.png"));
        reader
            .content()
            .read(cx)
            .list_state()
            .scroll_to(ListOffset {
                item_ix: 12,
                offset_in_item: px(3.),
            });
        (reader.content().clone(), reader.note_source().clone())
    });
    assert_eq!(
        reader_history::ReadingHistory::quick_document(&directory.join("state"), &root)
            .unwrap()
            .as_deref(),
        Some("start.md")
    );
    let (release, hold) = async_channel::bounded(1);
    reader.update_in(visual, |reader, window, cx| {
        reader.start_loading(
            Opts {
                vault: Some(root.clone()),
                note: Some("start.md".into()),
                index_dir: Some(directory.join("cache")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    for ready in [false, true] {
        if ready {
            if edit_during_scan {
                let path = root.join("start.md");
                let raw = std::fs::read_to_string(&path).unwrap();
                std::fs::write(path, format!("{raw}\nScan edit positive control\n")).unwrap();
            }
            release.try_send(()).unwrap();
            visual.run_until_parked();
            // Source replacement restores its viewport after parser readiness.
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        reader.read_with(visual, |reader, cx| {
            assert!(!*reader.single_file());
            assert_eq!(reader.searcher().is_some(), ready);
            if ready && edit_during_scan {
                assert!(reader.note_source().contains("Scan edit positive control"));
                assert!(reader.note_source().contains("file://"));
                assert!(reader.note_source().contains("img.png"));
            } else {
                assert_eq!(
                    *reader.content(),
                    content,
                    "upgrade retains the rendered document"
                );
                assert_eq!(
                    *reader.note_source(),
                    source,
                    "relative image survives publication and inventory"
                );
            }
            let position = reader.content().read(cx).list_state().logical_scroll_top();
            assert_eq!(position.item_ix, 12);
            assert_eq!(position.offset_in_item, px(3.));
        });
    }
    assert_eq!(
        reader_history::ReadingHistory::quick_document(&directory.join("state"), &root).unwrap(),
        None,
        "upgrade persists vault mode even when keeping the rendered document"
    );
    reader.update(visual, |reader, cx| reader.sync_sidebar(cx));
    visual.run_until_parked();
    let previous_vault = reader.read_with(visual, |reader, _| {
        assert!(
            !reader.backlinks_is_empty(),
            "positive control: full-vault backlinks"
        );
        assert!(
            reader.inbox_source_is_some(),
            "positive control: full graph retained by Inbox"
        );
        Arc::downgrade(reader.vault())
    });
    reader.update_in(visual, |reader, window, cx| {
        reader.open_quick_open(false, window, cx);
    });
    visual.run_until_parked();
    visual.simulate_input("single file mode");
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(reader.palette_offers_switch_window_mode());
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    reader.read_with(visual, |reader, cx| {
        assert!(*reader.single_file() && reader.vault().single_file);
        assert!(reader.index_dir().is_none() && reader.searcher().is_none());
        assert!(reader.shared_session_is_none() && reader.incremental_state().is_none());
        assert!(reader.backlinks_is_empty() && reader.backlink_groups_is_empty());
        assert!(reader.backlink_titles_is_empty());
        assert!(reader.inbox_is_empty() && !reader.inbox_source_is_some());
        assert_eq!(*reader.current_rel(), "start.md");
        assert!(reader.note_source().contains("img.png"));
        let position = reader.content().read(cx).list_state().logical_scroll_top();
        assert_eq!(position.item_ix, 12);
        assert_eq!(position.offset_in_item, px(3.));
        assert!(reader
            .vault()
            .entries
            .iter()
            .any(|entry| entry.path == "img.png"));
    });
    // #3123: the folder stays a known vault after the downgrade; the
    // window's single-file mode is persisted by its session record, not
    // by demoting the vault to a quick-viewer root.
    assert!(
        reader_history::ReadingHistory::known_vault_roots(&directory.join("state"))
            .unwrap()
            .contains(&root),
        "downgrade keeps the vault known"
    );
    assert_eq!(
        reader_open_windows::load_session_windows(&directory.join("state")),
        [((root.clone(), Some("start.md".to_owned())), true)],
        "downgrade persists single-file mode"
    );
    assert!(
        previous_vault.upgrade().is_none(),
        "downgrade releases the complete predecessor vault graph"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[gpui::test]
fn quick_reader_navigation_refresh_and_upgrade(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let directory = std::env::temp_dir().join(format!("okilum-quick-ui-{}", uuid::Uuid::new_v4()));
    let root = directory.join("notes");
    let cache = directory.join("index");
    let state = directory.join("state");
    std::fs::create_dir_all(root.join("child")).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\n[[sibling]]").unwrap();
    std::fs::write(root.join("sibling.md"), "# Sibling").unwrap();
    std::fs::write(root.join("child/deep.md"), "# Deep").unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                open_path: Some(root.join("start.md")),
                index_dir: Some(cache.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |reader, window, cx| {
        assert!(*reader.single_file() && reader.document_ready());
        assert!(
            reader.index_dir().is_none()
                && reader.searcher().is_none()
                && reader.watcher().is_some()
        );
        assert!(reader.vault().entries.iter().any(|e| e.path == "child"));
        assert!(!reader
            .vault()
            .entries
            .iter()
            .any(|e| e.path == "child/deep.md"));
        reader.open_note("sibling.md", None, window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |reader, window, cx| {
        assert_eq!(*reader.current_rel(), "sibling.md");
        reader.refresh_inventory(Default::default(), window, cx);
    });
    visual.run_until_parked();
    #[cfg(unix)]
    {
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |reader, _| reader.editing().unwrap());
        input.update_in(visual, |input, window, cx| {
            input.replace_text_in_range(Some(0..0), "edited ", window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |reader, _, cx| assert!(reader.save_source(cx)));
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(root.join("sibling.md")).unwrap(),
            "edited # Sibling"
        );
    }
    assert!(!cache.exists());
    assert_eq!(
        reader_history::ReadingHistory::quick_document(&state, &root)
            .unwrap()
            .as_deref(),
        Some("sibling.md")
    );
    reader.update_in(visual, |reader, window, cx| {
        assert!(*reader.single_file() && reader.searcher().is_none());
        reader.start_loading(
            Opts {
                vault: Some(root.clone()),
                note: Some(reader.current_rel().clone()),
                index_dir: Some(cache.clone()),
                ..Default::default()
            },
            window,
            cx,
        );
    });
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(!*reader.single_file());
        assert!(reader.searcher().is_some());
        assert_eq!(*reader.current_rel(), "sibling.md");
    });
    assert!(cache.exists());
    assert_eq!(
        reader_history::ReadingHistory::quick_document(&state, &root).unwrap(),
        None
    );
    std::fs::remove_dir_all(directory).unwrap();
}

/// #3073: Source is usable before the hidden Reader preview finishes, and
/// showing it stays inside the 100 ms frame and 1 s open budgets. Read
/// still waits for that parse. The note is past the synchronous parse
/// threshold, so a wait would show up as `held`.
#[gpui::test]
fn issue3073_saved_source_opens_before_the_hidden_preview_parse(cx: &mut TestAppContext) {
    issue3073_open_surface(cx, Issue3073Surface::SavedSource);
}

#[gpui::test]
fn issue3073_default_edit_opens_before_the_hidden_preview_parse(cx: &mut TestAppContext) {
    issue3073_open_surface(cx, Issue3073Surface::DefaultEdit);
}

#[gpui::test]
fn issue3073_read_mode_still_waits_for_the_hidden_preview_parse(cx: &mut TestAppContext) {
    issue3073_open_surface(cx, Issue3073Surface::Read);
}

#[derive(Clone, Copy)]
enum Issue3073Surface {
    Read,
    SavedSource,
    DefaultEdit,
}

fn issue3073_open_surface(cx: &mut TestAppContext, surface: Issue3073Surface) {
    const UI_FRAME_MS: f64 = 100.;
    const USABLE_OPEN_MS: f64 = 1_000.;
    source_open_probe::reset();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let body = format!(
        "# Note\n\nSOURCE3073 sentinel\n\n{}",
        "A paragraph long enough that the hidden preview parses off the UI thread.\n".repeat(80)
    );
    assert!(
        body.len() > 4 * 1024,
        "positive control: this note's preview parse is asynchronous"
    );
    std::fs::write(root.join("note.md"), &body).unwrap();
    let root = root.canonicalize().unwrap();
    // The first registration of a folder scans every writer scope the process
    // already holds and syncs the result (tens to hundreds of ms on a loaded
    // host; #3272). It would land inside the timed window below, but this
    // test measures the preview-parse wait, not that registration.
    okilum_write_authority::Authority::for_root(&root).unwrap();
    let directory = fixture.path().join("state");
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        reader_ui_state::install(&directory, cx);
        let saved = reader_ui_state::Layout {
            note: "note.md".into(),
            source: matches!(surface, Issue3073Surface::SavedSource),
            ..reader_ui_state::Layout::default()
        };
        reader_ui_state::record(&root, saved, true, cx);
        if matches!(surface, Issue3073Surface::DefaultEdit) {
            reader_ui_state::set_note_open_mode(reader_ui_state::NoteOpenMode::Edit, cx);
        }
        reader_ui_state::flush(cx);
        reader_ui_state::install(&directory, cx);
    });
    let (_release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("note.md".into()),
                preparation_hold: Some(hold),
                session_directory: Some(directory.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |reader, cx| match surface {
        Issue3073Surface::Read => {
            assert!(
                source_open_probe::held() > 0,
                "positive control: Read publication waited for the preview"
            );
            assert!(!source_open_probe::shown_before_preview());
            assert!(reader.editing().is_none());
            assert!(reader.document_ready());
            assert_eq!(reader.content().read(cx).preparation_status(), Some(Ok(())));
            assert!(reader.note_source().contains("SOURCE3073 sentinel"));
        }
        Issue3073Surface::SavedSource | Issue3073Surface::DefaultEdit => {
            assert_eq!(
                source_open_probe::held(),
                0,
                "Source must not wait out the hidden preview parse"
            );
            assert!(
                source_open_probe::shown_before_preview(),
                "Source is showing while the preview is still parsing"
            );
            let editing = reader.editing().expect("Source is usable");
            assert!(
                editing.read(cx).value().contains("SOURCE3073 sentinel"),
                "the opened note is the one on screen"
            );
            let ui_ms = source_open_probe::ui_ms();
            assert!(
                ui_ms < UI_FRAME_MS,
                "showing Source took {ui_ms} ms; the UI frame budget is {UI_FRAME_MS} ms"
            );
            assert!(
                ui_ms < USABLE_OPEN_MS,
                "showing Source took {ui_ms} ms; the usable-open budget is {USABLE_OPEN_MS} ms"
            );
        }
    });
}
