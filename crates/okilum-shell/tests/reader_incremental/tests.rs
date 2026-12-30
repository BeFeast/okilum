use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use std::sync::Arc;

#[gpui::test]
fn issue2405_semantic_own_save_keeps_aliases_backlinks_and_titles_current(cx: &mut TestAppContext) {
    for shared in [false, true] {
        cx.update(|cx| {
            test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("note.md"),
            "---\naliases: [Before]\n---\n# Old title\n\n[[Old]]\n",
        )
        .unwrap();
        std::fs::write(root.join("ref.md"), "[[Before]] [[After]]").unwrap();
        std::fs::write(root.join("Old.md"), "old target").unwrap();
        std::fs::write(root.join("New.md"), "new target").unwrap();
        let (reader, visual) = OpenReader::mount(
            cx,
            Opts {
                vault: Some(root.clone()),
                note: Some("note.md".into()),
                index_dir: Some(temp.path().join("cache")),
                session_directory: Some(temp.path().join("state")),
                ..Default::default()
            },
        );

        visual.run_until_parked();
        let original = reader.update_visual(visual, |r| {
            if shared {
                assert!(r.share_session());
            }
            r.toggle_source();
            r.set_source_value("---\naliases: [After]\n---\n# New title\n\n[[New]]\n");
            let original = r.view().vault_arc().clone();
            assert!(r.save_source());
            original
        });
        visual.run_until_parked();
        if shared {
            reader.update_visual(visual, |r| r.poll_shared_session());
            visual.run_until_parked();
        }
        reader.read_with(visual, |r, _| {
            assert!(
                Arc::ptr_eq(&original, r.vault_arc()),
                "semantic own saves keep the inventory Arc"
            );
            assert_eq!(r.vault().resolve("After").path(), Some("note.md"));
            assert!(r.vault().resolve("Before").path().is_none());
            assert!(r.vault().backlinks("Old.md").is_empty());
            assert_eq!(r.vault().backlinks("New.md").len(), 1);
            assert_eq!(
                r.vault().backlinks("note.md").len(),
                1,
                "alias referrer is reparsed"
            );
            assert_eq!(r.backlink_title("note.md"), Some("New title"));
        });
        let (generation, stamp) = reader.update_visual(visual, |r| {
            let generation = r.view().loading_generation();
            let stamp = r.view().source_stamp();
            r.refresh_inventory(okilum_core::Changes {
                rescan: true,
                ..Default::default()
            });
            if shared {
                r.poll_shared_session();
            }
            (generation, stamp)
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(
                r.loading_generation() > generation,
                "positive control: full reconciliation ran"
            );
            assert!(
                Arc::ptr_eq(&original, r.vault_arc()),
                "full reconciliation also retains unchanged inventory ownership"
            );
            assert_eq!(
                r.source_stamp(),
                stamp,
                "full own-save echoes never reset native input/Undo"
            );
        });
    }
}

#[gpui::test]
fn explicit_save_updates_search_backlinks_without_loading_and_keeps_immutable_base(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let cache = temp.path().join("cache");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n\noldword [[Old]]").unwrap();
    std::fs::write(root.join("Old.md"), "old target").unwrap();
    std::fs::write(root.join("New.md"), "new target").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(cache.clone()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
    );

    visual.run_until_parked();
    let (original, generation) = reader.update_visual(visual, |v| {
        assert!(v.view().has_incremental_state());
        let baseline = v.view().search_index().cloned().unwrap();
        let generation = v.view().loading_generation();
        v.toggle_source();
        v.set_source_value("# Note\n\nnewword [[New]]");
        assert!(v.save_source());
        (baseline, generation)
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!v.incremental_active());
        assert!(v.has_incremental_state());
        assert_eq!(v.loading_generation(), generation, "no full preparation");
        assert_eq!(
            v.search_index()
                .unwrap()
                .search("newword", 10)
                .unwrap()
                .len(),
            1
        );
        assert!(v
            .search_index()
            .unwrap()
            .search("oldword", 10)
            .unwrap()
            .is_empty());
        assert!(
            original.search("newword", 10).unwrap().is_empty(),
            "immutable baseline remains unchanged"
        );
        assert_eq!(v.vault().backlinks("New.md").len(), 1);
        assert!(v.vault().backlinks("Old.md").is_empty());
        assert!(v.editing());
    });
    let saved = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
    assert!(saved.source("note.md").unwrap().contains("newword"));
    assert!(
        saved.search_generation.is_some(),
        "incremental committed index survives relaunch"
    );
    let (_, _, stats) =
        okilum_core::vault::warm::reconcile(&root, Some(&saved), false, &mut |_, _| Ok(()))
            .unwrap();
    assert_eq!((stats.read, stats.reused), (0, 3));
    assert!(stats.graph_reused);
    reader.update_visual(visual, |v| {
        v.start_loading(Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(cache.clone()),
            session_directory: Some(state.clone()),
            index_build_hook: Some(Arc::new(|_| {
                panic!("committed incremental generation must be opened, never rebuilt")
            })),
            ..Default::default()
        });
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!v.loading_active());
        assert!(v.has_incremental_state());
        assert_eq!(
            v.search_index()
                .unwrap()
                .search("newword", 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(v.vault().backlinks("New.md").len(), 1);
    });
}

#[gpui::test]
fn repeated_saves_retain_bounded_generations_and_reopen_warm(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    let cache = temp.path().join("cache");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n\noriginalword").unwrap();
    let opts = || Opts {
        vault: Some(root.clone()),
        note: Some("note.md".into()),
        index_dir: Some(cache.clone()),
        session_directory: Some(temp.path().join("state")),
        ..Default::default()
    };
    let families = || {
        std::fs::read_dir(cache.join("generations"))
            .unwrap()
            .map(|entry| {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                name.trim_end_matches(".repairs").to_owned()
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let (reader, visual) = OpenReader::mount(cx, opts());

    visual.run_until_parked();
    let full = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root)
        .unwrap()
        .search_generation
        .unwrap();
    let mut checkpoints = Vec::new();
    for (n, word) in ["alphaword", "bravoword", "charlieword", "deltaword"]
        .into_iter()
        .enumerate()
    {
        reader.update_visual(visual, |v| {
            if !v.editing() {
                v.toggle_source();
            }
            v.set_source_value(&format!("# Note\n\n{word}"));
            assert!(v.save_source());
        });
        visual.run_until_parked();
        let saved = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
        checkpoints.push(saved.search_generation.unwrap());
        assert_eq!(
            families(),
            std::collections::BTreeSet::from([full.clone(), checkpoints[n].clone()]),
            "only the source bank and current delta generations remain"
        );
    }
    assert_eq!(
        checkpoints
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4,
        "positive control: every save published a new generation"
    );
    reader.update_visual(visual, |v| {
        v.start_loading(Opts {
            index_build_hook: Some(Arc::new(|_| {
                panic!("persisted checkpoint generation must be opened, never rebuilt")
            })),
            ..opts()
        });
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!v.loading_active());
        let searcher = v.search_index().unwrap();
        assert_eq!(searcher.search("deltaword", 10).unwrap().len(), 1);
        assert!(searcher.search("charlieword", 10).unwrap().is_empty());
    });
}

#[gpui::test]
fn queued_second_change_is_not_lost_and_old_root_batch_cannot_publish(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("a");
    let other = temp.path().join("b");
    for folder in [&root, &other] {
        std::fs::create_dir(folder).unwrap();
        std::fs::write(folder.join("note.md"), "initialword").unwrap();
    }
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(temp.path().join("cache-a")),
            ..Default::default()
        },
    );

    visual.run_until_parked();
    let (send, hold) = async_channel::bounded(1);
    reader.update_visual(visual, |v| {
        v.hold_incremental(hold);
        std::fs::write(root.join("note.md"), "firstword").unwrap();
        v.apply_vault_changes(okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["note.md".into()]),
            ..Default::default()
        });
    });
    visual.run_until_parked();
    reader.update_visual(visual, |v| {
        assert!(v.view().incremental_active());
        std::fs::write(root.join("note.md"), "secondword").unwrap();
        v.apply_vault_changes(okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["note.md".into()]),
            ..Default::default()
        });
        assert!(v.change_deferred("note.md"));
    });
    send.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(
            v.search_index()
                .unwrap()
                .search("secondword", 10)
                .unwrap()
                .len(),
            1
        )
    });
    let (send, hold) = async_channel::bounded(1);
    reader.update_visual(visual, |v| {
        v.hold_incremental(hold);
        v.apply_vault_changes(okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["note.md".into()]),
            ..Default::default()
        });
        v.start_loading(Opts {
            vault: Some(other.clone()),
            note: Some("note.md".into()),
            index_dir: Some(temp.path().join("cache-b")),
            ..Default::default()
        });
    });
    visual.run_until_parked();
    send.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(v.vault_root(), other);
        assert_eq!(
            v.search_index()
                .unwrap()
                .search("initialword", 10)
                .unwrap()
                .len(),
            1
        );
        assert!(v
            .search_index()
            .unwrap()
            .search("secondword", 10)
            .unwrap()
            .is_empty());
        assert!(v.has_incremental_state());
    });
}
