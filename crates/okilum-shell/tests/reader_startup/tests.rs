//! Local Reader startup and start-screen tests (#4047, epic #3241).
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_startup_fixture::{
    self as harness, history, recorded_slots, restorable_windows, restore_order, EntryRow,
    LeftMode, Listing, OpenIntent, ReadingHistory, SidebarState, StartupEntry, Unavailable, LIMIT,
};
use std::path::PathBuf;

/// Restore opens the front window first, but each window keeps the frame
/// slot it had in recorded order (`window-frames.json` keys frames by it).
#[test]
fn restored_windows_keep_their_recorded_frame_slots() {
    let vault = PathBuf::from("/v");
    let other = PathBuf::from("/o");
    let windows = vec![
        ((vault.clone(), Some("A.md".to_owned())), false),
        ((other.clone(), None), false),
        ((vault.clone(), Some("B.md".to_owned())), true),
        ((vault.clone(), Some("C.md".to_owned())), true),
    ];
    let slots = recorded_slots(&windows);
    assert_eq!(slots, [0, 0, 1, 2]);
    let order: Vec<_> = restore_order(windows)
        .into_iter()
        .map(|((_, note), _)| note)
        .zip(restore_order(slots))
        .collect();
    assert_eq!(
        order,
        [
            (Some("C.md".to_owned()), 2),
            (Some("A.md".to_owned()), 0),
            (None, 0),
            (Some("B.md".to_owned()), 1),
        ],
        "the front window opens first and still takes its own slot"
    );
}

#[test]
fn session_restore_uses_the_start_note_only_for_vault_windows_in_saved_now_mode() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(
        okilum_core::vault_descriptor::path(&root),
        r#"{"start":{"note":"Feed.md"}}"#,
    )
    .unwrap();
    for note in ["Feed.md", "Other.md"] {
        std::fs::write(root.join(note), "# Note").unwrap();
    }
    let window = (root.clone(), Some("Other.md".to_owned()));
    let windows = vec![(window.clone(), false), (window, true)];
    let sidebar_path = SidebarState::path(&state, &root);
    let mut sidebar = SidebarState::default();
    sidebar.choose_now(true);
    sidebar.select_left_mode(LeftMode::Tree);
    sidebar.save(&sidebar_path).unwrap();
    assert_eq!(restorable_windows(&state, windows.clone()), windows);

    sidebar.select_left_mode(LeftMode::Now);
    sidebar.save(&sidebar_path).unwrap();
    let restored = restorable_windows(&state, windows.clone());
    assert_eq!(restored[0], ((root.clone(), Some("Feed.md".into())), false));
    assert_eq!(restored[1], windows[1]);

    std::fs::remove_file(root.join("Feed.md")).unwrap();
    assert_eq!(restorable_windows(&state, windows.clone()), windows);
}

#[test]
fn lone_vault_uses_its_layout_note_and_siblings_keep_their_window_notes() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    for note in ["Current.md", "Earlier.md", "Other.md"] {
        std::fs::write(root.join(note), "# Note").unwrap();
    }
    std::fs::write(
        state.join("reader-ui.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "vaults": { (root.to_str().unwrap()): { "note": "Current.md" } }
        }))
        .unwrap(),
    )
    .unwrap();

    let earlier = ((root.clone(), Some("Earlier.md".into())), false);
    assert_eq!(
        restorable_windows(&state, vec![earlier.clone()]),
        [((root.clone(), Some("Current.md".into())), false)],
    );
    for single_file in [false, true] {
        let windows = vec![
            earlier.clone(),
            ((root.clone(), Some("Other.md".into())), single_file),
        ];
        assert_eq!(restorable_windows(&state, windows.clone()), windows);
    }
}

#[gpui::test]
fn restore_keeps_vault_and_quick_windows_of_the_same_file(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    let state = fixture.path().join("state");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("note.md"), "# Note\n").unwrap();
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1, "roots": [&root, &root],
            "notes": ["note.md", "note.md"], "single_file": [false, true]}))
        .unwrap(),
    )
    .unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::install_open_windows(state.clone(), cx);
        harness::launch_with_state(state.clone(), Some(state.join("cache")), cx);
    });
    // Restoration waits between publications on the foreground timer.
    for _ in 0..60 {
        cx.run_until_parked();
        if cx.update(|cx| {
            let readers = harness::reader_snapshots(cx);
            readers.len() == 2 && readers.iter().all(|reader| reader.document_ready)
        }) {
            break;
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
    }
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        assert_eq!(readers.len(), 2);
        let mut modes: Vec<_> = readers
            .iter()
            .map(|reader| {
                assert_eq!(reader.current_rel, "note.md");
                reader.single_file
            })
            .collect();
        // The quick viewer was in front: it opens first.
        assert_eq!(modes, vec![true, false]);
        modes.sort();
        assert_eq!(modes, vec![false, true], "one window in each mode");
    });
}

fn default_priority(cx: &mut TestAppContext, explicit: bool) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<_> = ["default", "restored", "explicit"]
        .into_iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("note.md"), format!("# {name}\r\n")).unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    for root in &roots[..2] {
        ReadingHistory::record_usable_document(&state, root, "note.md").unwrap();
    }
    ReadingHistory::set_default_vault(&state, Some(&roots[0])).unwrap();
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "roots": [&roots[1]], "notes": ["note.md"]
        }))
        .unwrap(),
    )
    .unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        harness::install_open(cx);
        harness::install_ui_state(&state, cx);
        harness::launch_with_explicit_override(
            state.clone(),
            state.join("cache"),
            explicit.then(|| roots[2].clone()),
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        assert_eq!(readers.len(), 1, "no extra default or restored window");
        let reader = &readers[0];
        assert_eq!(reader.vault_root, roots[if explicit { 2 } else { 1 }]);
        assert!(
            reader.document_ready,
            "positive control: usable note opened"
        );
        assert_eq!(reader.current_rel, "note.md");
    });
    assert_eq!(
        ReadingHistory::default_vault(&state).unwrap(),
        Some(roots[0].clone())
    );
    for (root, name) in roots.iter().zip(["default", "restored", "explicit"]) {
        assert_eq!(
            std::fs::read(root.join("note.md")).unwrap(),
            format!("# {name}\r\n").as_bytes()
        );
    }
}

#[gpui::test]
fn saved_windows_restore_before_the_default_vault(cx: &mut TestAppContext) {
    default_priority(cx, false);
}

#[gpui::test]
fn explicit_open_supersedes_saved_windows_and_default_vault(cx: &mut TestAppContext) {
    default_priority(cx, true);
}

/// #3098: the last window was a folder view (a quick viewer with no
/// file). Startup reopens that folder view instead of refusing it, and
/// never as a vault.
#[test]
fn the_last_folder_view_reopens_as_a_folder_view() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let folder = fixture.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    ReadingHistory::record_document_mode(&state, &folder, "", true).unwrap();
    let (_, _, selected) = history(Ok(state.clone())).unwrap();
    let (root, intent) = selected.unwrap();
    assert_eq!(root, folder);
    let intent = intent.unwrap();
    assert!(intent.single_file && intent.note.is_none());
    assert_eq!(intent.root, folder);
    // Gone: a visible failure, not a silent vault or another folder.
    std::fs::remove_dir(&folder).unwrap();
    let (_, _, selected) = history(Ok(state)).unwrap();
    assert!(selected.unwrap().1.is_err());
}

/// #3124: the last window was a quick viewer or folder view on `A`
/// showing `B/C.md`. The startup fallback keeps `A` as the root instead
/// of narrowing it to `B`, and the file is listed in Recent.
#[test]
fn the_last_quick_viewer_keeps_the_folder_it_was_opened_with() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let folder = fixture.path().join("A");
    std::fs::create_dir_all(folder.join("B")).unwrap();
    let folder = folder.canonicalize().unwrap();
    std::fs::write(folder.join("B").join("C.md"), "# C").unwrap();
    ReadingHistory::record_document_mode(&state, &folder, "B/C.md", true).unwrap();
    let (_, roots, selected) = history(Ok(state.clone())).unwrap();
    let (root, intent) = selected.unwrap();
    assert_eq!(root, folder);
    assert_eq!(
        intent.unwrap(),
        OpenIntent {
            root: folder.clone(),
            single_file: true,
            note: Some("B/C.md".into()),
            created_note: false,
        }
    );
    assert!(
        !roots.contains(&folder),
        "#3208: a quick viewer's folder is not a recent vault"
    );
    assert!(
        ReadingHistory::known_vault_roots(&state)
            .unwrap()
            .is_empty(),
        "still not a vault"
    );
    assert_eq!(
        ReadingHistory::quick_files(&state).unwrap()[0].0,
        folder.join("B/C.md"),
        "the document is in Recent"
    );
    // A document that is gone reopens its window in the original mode
    // with no file selected (#3267): still the folder `A`, never `B`,
    // and never a vault.
    std::fs::remove_file(folder.join("B").join("C.md")).unwrap();
    let (_, _, selected) = history(Ok(state)).unwrap();
    let (root, intent) = selected.unwrap();
    assert_eq!(root, folder);
    assert_eq!(
        intent.unwrap(),
        OpenIntent {
            root: folder.clone(),
            single_file: true,
            note: None,
            created_note: false,
        }
    );
}

/// #3124, end to end: whether the window set was saved (Quit, macOS
/// close) or is empty (the last window closed on Linux/Windows), the
/// window comes back rooted at `A` on `B/C.md`, as a quick viewer.
fn nested_quick_viewer_restores_on_its_folder(cx: &mut TestAppContext, saved_set: bool) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let folder = fixture.path().join("A");
    std::fs::create_dir_all(folder.join("B")).unwrap();
    let folder = folder.canonicalize().unwrap();
    std::fs::write(folder.join("top.md"), "# Top").unwrap();
    std::fs::write(folder.join("B").join("C.md"), "# C").unwrap();
    ReadingHistory::record_document_mode(&state, &folder, "B/C.md", true).unwrap();
    let (roots, notes, modes) = if saved_set {
        (vec![&folder], vec!["B/C.md"], vec![true])
    } else {
        (vec![], vec![], vec![])
    };
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "roots": roots, "notes": notes, "single_file": modes
        }))
        .unwrap(),
    )
    .unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::launch_with_state(state.clone(), Some(state.join("cache")), cx);
    });
    for _ in 0..60 {
        cx.run_until_parked();
        if cx.update(|cx| {
            harness::reader_snapshots(cx)
                .iter()
                .any(|reader| reader.document_ready)
        }) {
            break;
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
    }
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        assert_eq!(readers.len(), 1);
        let reader = &readers[0];
        assert!(reader.document_ready, "positive control: document opened");
        assert_eq!(reader.vault_root, folder, "rooted at A, not at B");
        assert_eq!(reader.current_rel, "B/C.md");
        assert!(reader.single_file, "still not a vault");
    });
}

#[gpui::test]
fn issue3124_last_window_closed_reopens_on_the_opened_folder(cx: &mut TestAppContext) {
    nested_quick_viewer_restores_on_its_folder(cx, false);
}

#[gpui::test]
fn issue3124_saved_window_set_reopens_on_the_opened_folder(cx: &mut TestAppContext) {
    nested_quick_viewer_restores_on_its_folder(cx, true);
}

#[test]
fn default_vault_precedes_last_used_only_in_the_startup_fallback() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let default = fixture.path().join("default");
    let recent = fixture.path().join("recent");
    for root in [&default, &recent] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("note.md"), "# Synthetic note").unwrap();
        ReadingHistory::record_usable_document(&state, root, "note.md").unwrap();
    }
    ReadingHistory::set_default_vault(&state, Some(&default)).unwrap();
    let (_, _, selected) = history(Ok(state.clone())).unwrap();
    let (root, intent) = selected.unwrap();
    assert_eq!(root, default);
    assert_eq!(intent.unwrap().root, default.canonicalize().unwrap());
    std::fs::remove_dir_all(&default).unwrap();
    let (_, roots, selected) = history(Ok(state.clone())).unwrap();
    let (root, intent) = selected.unwrap();
    assert_eq!(
        root, default,
        "a missing default must not silently select another vault"
    );
    assert!(intent.is_err());
    assert!(roots.contains(&default), "unmounted defaults remain known");
    ReadingHistory::set_default_vault(&state, None).unwrap();
    let (_, _, selected) = history(Ok(state)).unwrap();
    assert_eq!(
        selected.unwrap().0,
        recent,
        "clearing the preference restores the existing last-used fallback"
    );
}

#[gpui::test]
fn issue2805_replaced_start_window_names_its_close(cx: &mut TestAppContext) {
    struct VaultSurface;
    impl Render for VaultSurface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div()
        }
    }
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_launch_trace(state.path().to_owned(), cx);
        harness::show_empty_entry(cx);
    });
    cx.run_until_parked();
    cx.add_window(|_, _| VaultSurface);
    cx.update(harness::supersede_entry);
    cx.run_until_parked();
    let log = std::fs::read_to_string(state.path().join(harness::DIAGNOSTICS_LOG_FILE)).unwrap();
    let closed: Vec<serde_json::Value> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["phase"] == "window_closed")
        .collect();
    assert_eq!(closed.len(), 1, "{log}");
    assert_eq!(
        closed[0]["details"]["origin"],
        "start window replaced by a vault window"
    );
    assert_eq!(closed[0]["details"]["remaining_windows"], 1);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2044_startup_recovery_notice_is_visible_without_a_vault(cx: &mut TestAppContext) {
    use gpui_component::WindowExt;
    cx.update(|cx| {
        harness::test_init(cx);
        harness::set_startup_notice(
            vec!["Recovery needs attention; use Recover notes.".into()],
            cx,
        );
        harness::show_empty_entry(cx);
    });
    cx.run_until_parked();
    let entry = StartupEntry::current(cx);
    cx.update(|cx| {
        entry
            .window()
            .update(cx, |_, window, cx| {
                assert_eq!(
                    window.notifications(cx).len(),
                    1,
                    "global notice on the start screen"
                );
            })
            .unwrap();
        assert!(harness::startup_notice_is_empty(cx));
    });
}

#[gpui::test]
fn a_missing_last_vault_is_named_plainly_and_can_be_removed(cx: &mut TestAppContext) {
    // #1368, #3208: the folder of the last vault is gone. Its own row
    // says so in plain words (no detached notice), and Remove takes it
    // off the list.
    let fixture = std::env::temp_dir().join(format!("okilum-missing1368-{}", uuid::Uuid::new_v4()));
    let state = fixture.join("state");
    let kept = fixture.join("Kept");
    let gone_root = fixture.join("Work Notes");
    for root in [&kept, &gone_root] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("a.md"), "# A").unwrap();
    }
    let kept = kept.canonicalize().unwrap();
    let gone_root = gone_root.canonicalize().unwrap();
    ReadingHistory::record_usable_document(&state, &kept, "a.md").unwrap();
    ReadingHistory::record_usable_document(&state, &gone_root, "a.md").unwrap();
    std::fs::remove_dir_all(&gone_root).unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::launch_with_state(state.clone(), None, cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "the start screen, no vault window");
    let entry = StartupEntry::current(cx);
    assert!(!entry.has_notice(cx), "the row says why, not a notice");
    assert_eq!(
        entry.status_reason(&gone_root, cx).as_deref(),
        Some("Folder was moved or deleted")
    );
    assert_eq!(entry.roots(cx), vec![gone_root.clone(), kept.clone()]);
    assert_eq!(
        entry.selected(cx),
        1,
        "the first available vault is selected, so Enter reopens it"
    );
    assert_eq!(
        entry.unavailable(&gone_root, cx),
        Some(Unavailable::Missing)
    );
    assert_eq!(
        entry.unavailable(&kept, cx),
        None,
        "a vault that is there is not marked"
    );

    // Choosing the missing vault in the list does not try to open it.
    entry.open(gone_root.clone(), cx);
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(
        entry.unavailable(&gone_root, cx),
        Some(Unavailable::Missing)
    );
    assert!(entry.opening(cx).is_none(), "nothing is left opening");

    // Removing it takes it off the list and out of the saved history; the
    // other vault stays.
    entry.remove(gone_root.clone(), cx);
    cx.run_until_parked();
    assert_eq!(entry.roots(cx), vec![kept.clone()]);
    assert!(!entry.has_notice(cx), "its notice goes with it");
    assert_eq!(entry.unavailable(&gone_root, cx), None);
    let (last, roots) = ReadingHistory::startup_roots(&state).unwrap();
    assert_eq!(last, Some(kept.clone()));
    assert_eq!(roots, vec![kept.clone()]);
    std::fs::remove_dir_all(fixture).unwrap();
}

/// #3208: the start screen lists folders opened as vaults, newest first,
/// at most `LIMIT`; a folder that only held a file opened on its own is
/// not one. Clear list empties it for good.
#[gpui::test]
fn issue3208_recent_vaults_are_chosen_vaults_newest_first_capped(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let state = base.join("state");
    let mut vaults = Vec::new();
    let quick = base.join("Downloads");
    for index in 0..LIMIT + 2 {
        let root = base.join(format!("Vault {index:02}"));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.md"), "# A").unwrap();
        if index == LIMIT {
            // A file opened on its own from a folder: never a vault.
            std::fs::create_dir(&quick).unwrap();
            std::fs::write(quick.join("readme.md"), "# Readme").unwrap();
            ReadingHistory::record_document_mode(&state, &quick, "readme.md", true).unwrap();
        }
        ReadingHistory::record_usable_document(&state, &root, "a.md").unwrap();
        vaults.push(root);
    }
    // The newest vault is gone, so startup shows the start screen.
    let newest = vaults.last().unwrap().clone();
    std::fs::remove_dir_all(&newest).unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::launch_with_state(state.clone(), None, cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "the start screen, no vault window");
    let entry = StartupEntry::current(cx);
    let newest_first: Vec<PathBuf> = vaults.iter().rev().cloned().collect();
    assert_eq!(
        entry.roots(cx),
        newest_first,
        "chosen vaults only, newest first"
    );
    assert_eq!(entry.shown(cx), &newest_first[..LIMIT]);
    assert_eq!(entry.unavailable(&newest, cx), Some(Unavailable::Missing));
    assert_eq!(
        entry.status_reason(&newest, cx).as_deref(),
        Some("Folder was moved or deleted")
    );
    assert_eq!(entry.unavailable(&vaults[0], cx), None);

    entry.clear(cx);
    cx.run_until_parked();
    assert!(entry.roots(cx).is_empty());
    assert!(entry.shown(cx).is_empty());
    assert!(!entry.has_notice(cx));
    assert!(ReadingHistory::known_vault_roots(&state)
        .unwrap()
        .is_empty());
    // Only the quick viewer's folder is still remembered, as before.
    assert_eq!(
        ReadingHistory::startup_roots(&state).unwrap().1,
        vec![quick]
    );
}

/// #3208: type-to-filter narrows the list by name or path, ⌘n opens the
/// nth visible row, and New file creates an untitled draft that the
/// start screen then lists at the top once it holds text.
#[gpui::test]
fn issue3208_filter_number_keys_and_new_file(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let state = base.join("state");
    let mut vaults = Vec::new();
    for name in [
        "Gone",
        "Personal",
        "Zettel notes",
        "Quokka",
        "zettel-archive",
    ] {
        let root = base.join(name);
        std::fs::create_dir(&root).unwrap();
        vaults.push(root);
    }
    // Recorded oldest first: zettel-archive ends up newest, Gone (deleted
    // below) last of all, so startup shows the start screen.
    for root in vaults[1..].iter().chain(std::iter::once(&vaults[0])) {
        ReadingHistory::record_usable_document(&state, root, "a.md").unwrap();
    }
    std::fs::remove_dir_all(&vaults[0]).unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::set_test_session_directory(state.clone(), cx);
        harness::launch_with_state(state.clone(), None, cx);
    });
    cx.run_until_parked();
    let entry = StartupEntry::current(cx);
    entry.set_query("zettel".into(), cx);
    assert_eq!(
        entry.rows(cx),
        vec![
            EntryRow::Vault(vaults[4].clone()),
            EntryRow::Vault(vaults[2].clone()),
        ],
        "names holding «zettel», newest first"
    );
    // ⌘2 opens the second visible row of the filtered list.
    entry.open_nth(2, cx);
    assert_eq!(entry.opening(cx), Some(EntryRow::Vault(vaults[2].clone())));
    assert_eq!(entry.selected(cx), 1);
    // A path match counts too.
    let parent = base.file_name().unwrap().to_string_lossy().into_owned();
    entry.set_query("quokka".into(), cx);
    assert_eq!(entry.rows(cx), vec![EntryRow::Vault(vaults[3].clone())]);
    entry.set_query(parent, cx);
    assert_eq!(
        entry.rows(cx).len(),
        5,
        "every vault sits in the fixture folder"
    );

    // New file: a draft in the state directory, opened on its own.
    cx.update(harness::trigger_new_file);
    cx.run_until_parked();
    let created: Vec<_> = std::fs::read_dir(state.join("untitled"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .collect();
    assert_eq!(created.len(), 1, "one untitled draft folder");
    let file = created[0].path().join("Untitled.md");
    assert!(file.is_file());
    std::fs::write(&file, "# Plan\n").unwrap();
    let listing = Listing::read(&state);
    assert_eq!(listing.drafts.len(), 1);
    assert_eq!(listing.drafts[0].label, "Plan");
}

#[gpui::test]
fn preloaded_startup_restores_saved_session_window(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let state = base.join("state");
    let vault = base.join("vault");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("a.md"), "# Hello\n").unwrap();
    let descriptor = okilum_core::vault_descriptor::path(&vault);
    std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
    std::fs::write(descriptor, r#"{"name":"Saved vault"}"#).unwrap();
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "roots": [&vault],
            "notes": ["a.md"],
            "single_file": [false]
        }))
        .unwrap(),
    )
    .unwrap();
    harness::preload_and_launch(state, base.join("cache"), cx);
    cx.run_until_parked();
    let opened: Vec<_> = cx.update(|cx| {
        assert_eq!(harness::vault_name_shown(&vault, cx), "Saved vault");
        harness::reader_snapshots(cx)
            .into_iter()
            .map(|r| r.vault_root)
            .collect()
    });
    assert_eq!(opened, vec![vault]);
}

#[gpui::test]
fn start_screen_discard_refuses_outside_and_symlinked_drafts(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;

    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let state = base.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let valid = harness::create_untitled_draft(&state).unwrap();
    std::fs::write(&valid, "# Valid Draft\n").unwrap();

    let outside_dir = base.join("outside-folder");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("Untitled.md");
    let outside_keep = outside_dir.join("keep.txt");
    std::fs::write(&outside_file, "# Outside\n").unwrap();
    std::fs::write(&outside_keep, "do not delete").unwrap();

    #[cfg(unix)]
    let (symlink_target, symlink_keep, symlink_file) = {
        let target = base.join("symlink-target");
        std::fs::create_dir_all(&target).unwrap();
        let keep = target.join("precious.txt");
        std::fs::write(&keep, "keep me").unwrap();
        std::fs::write(target.join("Untitled.md"), "# Linked\n").unwrap();
        std::fs::write(target.join("draft.json"), r#"{"created": 1795000000}"#).unwrap();
        let link = state
            .join("untitled")
            .join(uuid::Uuid::new_v4().to_string());
        std::os::unix::fs::symlink(&target, &link).unwrap();
        (target, keep, link.join("Untitled.md"))
    };

    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::set_test_session_directory(state.clone(), cx);
        harness::launch_with_state(state.clone(), None, cx);
    });
    cx.run_until_parked();
    let entry = StartupEntry::current(cx);

    entry.confirm_discard(outside_file.clone(), cx);
    cx.run_until_parked();
    assert!(
        !entry
            .window()
            .update(cx, |_, window, cx| window.has_active_dialog(cx))
            .unwrap(),
        "outside path must be rejected before confirmation"
    );
    assert!(outside_file.is_file());
    assert_eq!(
        std::fs::read_to_string(&outside_keep).unwrap(),
        "do not delete"
    );

    #[cfg(unix)]
    {
        entry.confirm_discard(symlink_file.clone(), cx);
        cx.run_until_parked();
        assert!(
            !entry
                .window()
                .update(cx, |_, window, cx| window.has_active_dialog(cx))
                .unwrap(),
            "symlinked draft folder must be rejected before confirmation"
        );
        assert!(symlink_target.is_dir());
        assert_eq!(std::fs::read_to_string(&symlink_keep).unwrap(), "keep me");
    }
}

#[cfg(unix)]
#[gpui::test]
fn start_screen_discard_moves_to_trash_and_undo_restores_draft(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;

    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let state = base.join("state");
    let trash = base.join("isolated-trash");
    std::fs::create_dir_all(&state).unwrap();
    let draft = harness::create_untitled_draft(&state).unwrap();
    std::fs::write(&draft, "# Important Draft\n").unwrap();
    let attachment = draft.parent().unwrap().join("pasted.txt");
    std::fs::write(&attachment, "attachment bytes").unwrap();

    cx.update(|cx| {
        cx.set_reduce_motion(true);
        harness::test_init(cx);
        harness::bind_keys(cx);
        harness::install_open(cx);
        harness::set_test_session_directory(state.clone(), cx);
        harness::set_test_trash_dir(trash.clone(), cx);
        harness::launch_with_state(state.clone(), None, cx);
    });
    cx.run_until_parked();
    let entry = StartupEntry::current(cx);
    let mut visual = VisualTestContext::from_window(entry.window(), cx);
    visual.run_until_parked();
    assert_eq!(entry.draft_labels(&visual).len(), 1);

    entry.confirm_discard_in(draft.clone(), &mut visual);
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));

    let confirm_button = visual
        .debug_bounds("confirm-action")
        .expect("Discard button in confirmation dialog");
    visual.simulate_click(confirm_button.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !draft.parent().unwrap().exists(),
        "draft folder moved to Trash"
    );
    assert!(
        entry.draft_labels(&visual).is_empty(),
        "discarded draft removed from start screen"
    );

    let undo_button = visual
        .debug_bounds("undo-discard-draft")
        .expect("Undo button in toast");
    visual.simulate_click(undo_button.center(), Modifiers::default());
    visual.run_until_parked();

    assert_eq!(
        std::fs::read_to_string(&draft).unwrap(),
        "# Important Draft\n"
    );
    assert_eq!(
        std::fs::read_to_string(&attachment).unwrap(),
        "attachment bytes"
    );
    assert_eq!(entry.draft_labels(&visual), vec!["Important Draft"]);
}

/// #4148: `okilum://dashboard` that starts the app (the macOS open-URL event
/// arrives right after launch begins; Linux passes it as `%u`) must not stop
/// startup and show «Cannot open document». The last vault comes back and
/// takes the link: its Dashboard opens in place of the saved note view.
#[gpui::test]
fn issue4148_cold_dashboard_link_opens_the_last_vault_not_an_error(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    let state = fixture.path().join("state");
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("note.md"), "# Note\n").unwrap();
    std::fs::write(
        okilum_core::vault_descriptor::path(&root),
        r#"{"version":1,"start":{"dashboard":true}}"#,
    )
    .unwrap();
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1, "roots": [&root],
            "notes": ["note.md"], "single_file": [false]}))
        .unwrap(),
    )
    .unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::install_open_windows(state.clone(), cx);
        harness::install_ui_state(&state, cx);
        harness::launch_with_state(state.clone(), Some(state.join("cache")), cx);
        okilum_shell::reader_open_fixture::open_deep_link("okilum://dashboard", cx);
    });
    for _ in 0..60 {
        cx.run_until_parked();
        if cx.update(|cx| {
            harness::reader_snapshots(cx)
                .iter()
                .any(|reader| reader.document_ready && reader.vault_dashboard)
        }) {
            break;
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
    }
    cx.update(|cx| {
        let titles = harness::window_titles(cx);
        assert!(
            !titles.iter().any(|title| title.contains("Cannot open")),
            "no error window: {titles:?}"
        );
        let readers = harness::reader_snapshots(cx);
        assert_eq!(readers.len(), 1, "startup restored the last vault");
        let reader = &readers[0];
        assert!(reader.document_ready);
        assert_eq!(reader.vault_root, root);
        assert!(!reader.single_file);
        assert!(
            reader.vault_dashboard,
            "the vault window opened its Dashboard"
        );
        assert!(
            !harness::dashboard_link_pending(cx),
            "the link was used once"
        );
    });
}

/// A vault with a Пульт (`start.dashboard`) and two notes, and a state
/// directory that last showed `note.md` in one vault window.
fn issue4148_vault(fixture: &std::path::Path) -> (PathBuf, PathBuf) {
    let root = fixture.join("notes");
    let state = fixture.join("state");
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("note.md"), "# Note\n").unwrap();
    std::fs::write(root.join("other.md"), "# Other\n").unwrap();
    std::fs::write(
        okilum_core::vault_descriptor::path(&root),
        r#"{"version":1,"start":{"dashboard":true}}"#,
    )
    .unwrap();
    (root, state)
}

fn settle_until(cx: &mut TestAppContext, done: impl Fn(&App) -> bool) {
    for _ in 0..60 {
        cx.run_until_parked();
        if cx.update(|cx| done(cx)) {
            break;
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
    }
    // The deferred Dashboard open and its descriptor read.
    for _ in 0..5 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
    }
}

/// #4148 review: with only a non-vault window up (a single file), a
/// dashboard link has no vault to open in. It must not stay armed and
/// turn the next vault the user opens into its Dashboard.
#[gpui::test]
fn issue4148_dashboard_link_with_only_a_single_file_up_does_not_wait(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let (root, state) = issue4148_vault(fixture.path());
    // No Пульт here: a fresh vault with one opens on it by design, which
    // would hide a hijack. A stale link shows «no Dashboard» instead.
    std::fs::write(
        okilum_core::vault_descriptor::path(&root),
        r#"{"version":1}"#,
    )
    .unwrap();
    let loose = fixture.path().join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    std::fs::write(loose.join("file.md"), "# Loose\n").unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::install_ui_state(&state, cx);
        harness::set_test_session_directory(state.clone(), cx);
        okilum_shell::reader_open_fixture::open_window(
            okilum_shell::reader_open_fixture::Opts {
                vault: Some(loose.clone()),
                note: Some("file.md".into()),
                single_file: true,
                index_dir: Some(state.join("cache-loose")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    settle_until(cx, |cx| {
        harness::reader_snapshots(cx)
            .iter()
            .any(|reader| reader.document_ready)
    });
    cx.update(|cx| {
        okilum_shell::reader_open_fixture::open_deep_link("okilum://dashboard", cx);
        assert!(
            !harness::dashboard_link_pending(cx),
            "no vault window is coming for the link"
        );
        okilum_shell::reader_open_fixture::open_window(
            okilum_shell::reader_open_fixture::Opts {
                vault: Some(root.clone()),
                index_dir: Some(state.join("cache")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    settle_until(cx, |cx| {
        harness::reader_snapshots(cx)
            .iter()
            .any(|reader| !reader.single_file && reader.document_ready)
    });
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        let vault = readers
            .iter()
            .find(|reader| !reader.single_file)
            .expect("positive control: the vault opened");
        assert!(vault.document_ready);
        assert!(
            !vault.vault_dashboard && vault.link_notice.is_none(),
            "a vault opened later is not sent to its Dashboard: {:?}",
            vault.link_notice
        );
    });
}

/// #4148 review: a note the user opens after a cold dashboard link wins;
/// the waiting link must not replace it with the Dashboard.
#[gpui::test]
fn issue4148_note_opened_after_a_cold_dashboard_link_wins(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let (root, state) = issue4148_vault(fixture.path());
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1, "roots": [&root],
            "notes": ["note.md"], "single_file": [false]}))
        .unwrap(),
    )
    .unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::install_open_windows(state.clone(), cx);
        harness::install_ui_state(&state, cx);
        harness::set_test_session_directory(state.clone(), cx);
        harness::launch_with_state(state.clone(), Some(state.join("cache")), cx);
        okilum_shell::reader_open_fixture::open_deep_link("okilum://dashboard", cx);
        assert!(
            harness::dashboard_link_pending(cx),
            "positive control: armed"
        );
        okilum_shell::reader_open_fixture::open_vault_note_reusing_window(
            root.clone(),
            Some("other.md".into()),
            cx,
        );
    });
    settle_until(cx, |cx| {
        harness::reader_snapshots(cx)
            .iter()
            .any(|reader| reader.document_ready && reader.current_rel == "other.md")
    });
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        let reader = readers
            .iter()
            .find(|reader| reader.current_rel == "other.md")
            .expect("the note the user asked for opened");
        assert!(reader.document_ready);
        assert!(
            !reader.vault_dashboard,
            "the note wins over the waiting link"
        );
        assert!(!harness::dashboard_link_pending(cx));
    });
}

/// A state whose session had two windows; the last vault is the front one.
fn issue4240_session(base: &std::path::Path) -> (PathBuf, [PathBuf; 3]) {
    let state = base.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let roots = ["one", "two", "new"].map(|name| {
        let root = base.join(name);
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n").unwrap();
        root.canonicalize().unwrap()
    });
    ReadingHistory::record_usable_document(&state, &roots[1], "note.md").unwrap();
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::json!({"version": 1, "roots": &roots[..2],
            "notes": ["note.md", "note.md"], "single_file": [false, false]})
        .to_string(),
    )
    .unwrap();
    (state, roots)
}

/// Start like the app does and let every window finish opening.
fn issue4240_start(state: &std::path::Path, cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_open(cx);
        harness::install_ui_state(state, cx);
        harness::install_open_windows(state.to_owned(), cx);
        harness::set_test_session_directory(state.to_owned(), cx);
        harness::launch_with_state(state.to_owned(), Some(state.join("cache")), cx);
    });
    issue4240_settle(cx);
}

fn issue4240_settle(cx: &mut TestAppContext) {
    for _ in 0..60 {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
    }
}

fn issue4240_open(root: &std::path::Path, cx: &mut TestAppContext) {
    cx.update(|cx| {
        okilum_shell::reader_open_fixture::open_vault_note_reusing_window(
            root.to_owned(),
            Some("note.md".into()),
            cx,
        );
    });
    issue4240_settle(cx);
}

fn issue4240_shown(cx: &mut TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        readers.into_iter().map(|r| r.vault_root).collect()
    })
}

fn issue4240_notices(cx: &mut TestAppContext) -> usize {
    use gpui_component::{Root, WindowExt as _};
    cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<Root>())
            .map(|w| w.update(cx, |_, w, cx| w.notifications(cx).len()).unwrap())
            .sum()
    })
}

/// #4240: the list of open windows cannot be read at the start and can again
/// later. Focus changes and the quit keep every window that was in it.
#[gpui::test]
fn issue4240_a_failed_first_read_does_not_lose_the_saved_windows(cx: &mut TestAppContext) {
    // Its own process: an outage told in another test would replace the notice.
    #[cfg(target_os = "linux")]
    if !okilum_shell_platform::full_disk::in_child(
        "reader_startup::tests::issue4240_a_failed_first_read_does_not_lose_the_saved_windows",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let (state, [one, two, new]) = issue4240_session(&fixture.path().canonicalize().unwrap());
    let list = state.join("open-windows.json");
    let kept = state.join("kept.json");
    let saved = || {
        let list: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
        serde_json::from_value::<Vec<PathBuf>>(list["roots"].clone()).unwrap()
    };
    // A folder in its place cannot be read as a file by any user.
    std::fs::rename(&list, &kept).unwrap();
    std::fs::create_dir(&list).unwrap();
    issue4240_start(&state, cx);
    assert_eq!(
        issue4240_shown(cx),
        std::slice::from_ref(&two),
        "only the last vault"
    );
    let notices = issue4240_notices(cx);
    assert!(list.is_dir());

    std::fs::remove_dir(&list).unwrap();
    std::fs::rename(&kept, &list).unwrap();
    let window = cx.update(|cx| cx.windows()[0]);
    VisualTestContext::from_window(window, cx).deactivate_window();
    cx.update(|cx| window.update(cx, |_, window, _| window.activate_window()))
        .unwrap();
    issue4240_settle(cx);
    assert_eq!(saved(), [one.clone(), two.clone()], "after a focus change");

    // Windows of this session are recorded beside them.
    issue4240_open(&new, cx);
    assert_eq!(issue4240_shown(cx).len(), 2);
    let mut roots = saved();
    roots.sort();
    let mut all = vec![one, two, new];
    all.sort();
    assert_eq!(roots, all);
    cx.update(harness::quit_open_windows);
    assert_eq!(saved().len(), 3, "after the quit");
    if cfg!(target_os = "linux") {
        assert_eq!(notices, 1, "one notice says why the windows are missing");
    }
}

/// Two saved vaults, the second in front, as [`issue4240_session`] leaves them.
struct Issue4346 {
    _fixture: tempfile::TempDir,
    state: PathBuf,
    one: PathBuf,
    two: PathBuf,
}

impl Issue4346 {
    fn new(saved: &[usize]) -> Self {
        let fixture = tempfile::tempdir().unwrap();
        let (state, [one, two, _]) = issue4240_session(&fixture.path().canonicalize().unwrap());
        let roots: Vec<_> = saved.iter().map(|index| [&one, &two][*index]).collect();
        std::fs::write(
            state.join("open-windows.json"),
            serde_json::json!({"version": 1, "roots": roots,
                "notes": vec!["note.md"; saved.len()], "single_file": vec![false; saved.len()]})
            .to_string(),
        )
        .unwrap();
        Self {
            _fixture: fixture,
            state,
            one,
            two,
        }
    }

    fn saved(&self) -> Vec<PathBuf> {
        let list = std::fs::read(self.state.join("open-windows.json")).unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
        let mut roots: Vec<PathBuf> = serde_json::from_value(list["roots"].clone()).unwrap();
        roots.sort();
        roots
    }

    /// Start the app. No window may close as the last one: that ends it.
    fn start(&self, cx: &mut TestAppContext) {
        let ended = std::rc::Rc::new(std::cell::Cell::new(false));
        let last = ended.clone();
        let closed = cx.update(|cx| {
            cx.on_window_closed(move |cx, _| last.set(last.get() || cx.windows().is_empty()))
        });
        issue4240_start(&self.state, cx);
        assert!(!ended.get(), "the only window closed, so the app ended");
        drop(closed);
    }

    /// Quit, with the list as the quit wrote it.
    fn quit(&self, cx: &mut TestAppContext) {
        cx.update(harness::quit_open_windows);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        issue4240_settle(cx);
    }

    fn move_away(root: &std::path::Path) -> PathBuf {
        let away = root.with_extension("away");
        std::fs::rename(root, &away).unwrap();
        away
    }

    /// Only the start screen is up, and it says why `root` did not open.
    fn only_start_screen(root: &std::path::Path, reason: &str, cx: &mut TestAppContext) {
        assert_eq!(cx.windows().len(), 1, "the unopened window is replaced");
        let entry = StartupEntry::current(cx);
        assert!(entry.roots(cx).contains(&root.to_owned()));
        assert_eq!(entry.status_reason(root, cx).as_deref(), Some(reason));
    }
}

/// #4346: the only saved vault is gone. The start screen says so, the saved
/// window stays, and it opens again once the folder is back.
#[gpui::test]
fn issue4346_a_missing_last_vault_leaves_the_start_screen(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let away = Issue4346::move_away(&session.two);
    for start in 1..=2 {
        session.start(cx);
        Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
        session.quit(cx);
        let saved = session.saved();
        assert_eq!(saved, std::slice::from_ref(&session.two), "start {start}");
    }
    std::fs::rename(away, &session.two).unwrap();
    session.start(cx);
    assert_eq!(issue4240_shown(cx), std::slice::from_ref(&session.two));
    session.quit(cx);
    assert_eq!(session.saved(), std::slice::from_ref(&session.two), "once");
}

#[cfg(unix)]
#[gpui::test]
fn issue4346_an_unreadable_last_vault_leaves_the_start_screen(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let session = Issue4346::new(&[1]);
    let mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&session.two, mode).unwrap();
    };
    mode(0o000);
    assert!(
        std::fs::read_dir(&session.two).is_err(),
        "control: not root"
    );
    session.start(cx);
    Issue4346::only_start_screen(&session.two, "Okilum isn’t allowed to read this folder", cx);
    session.quit(cx);
    mode(0o755);
    assert_eq!(session.saved(), std::slice::from_ref(&session.two));
}

/// One of two saved vaults is gone, in front or behind: the other opens and
/// names it, and both come back once the folder does.
#[gpui::test]
fn issue4346_one_missing_vault_of_two_stays_saved(cx: &mut TestAppContext) {
    for front in [true, false] {
        let session = Issue4346::new(&[0, 1]);
        let (missing, other) = match front {
            true => (&session.two, &session.one),
            false => (&session.one, &session.two),
        };
        let away = Issue4346::move_away(missing);
        session.start(cx);
        assert_eq!(issue4240_shown(cx), std::slice::from_ref(other), "{front}");
        assert_eq!(cx.windows().len(), 1, "no window without a vault: {front}");
        session.quit(cx);
        let mut both = vec![session.one.clone(), session.two.clone()];
        both.sort();
        assert_eq!(session.saved(), both, "missing in front: {front}");
        std::fs::rename(away, missing).unwrap();
        session.start(cx);
        assert_eq!(issue4240_shown(cx).len(), 2, "both are back: {front}");
        session.quit(cx);
        assert_eq!(session.saved(), both, "nothing multiplied: {front}");
    }
}

/// Two windows of one missing vault: one start screen, both windows kept.
#[gpui::test]
fn issue4346_two_windows_of_a_missing_vault_stay_saved(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1, 1]);
    Issue4346::move_away(&session.two);
    session.start(cx);
    Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
    session.quit(cx);
    assert_eq!(session.saved(), [session.two.clone(), session.two.clone()]);
}

/// Removed from the vault list, the missing vault is not tried again.
#[gpui::test]
fn issue4346_removing_a_missing_vault_forgets_its_window(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    Issue4346::move_away(&session.two);
    session.start(cx);
    StartupEntry::current(cx).remove(session.two.clone(), cx);
    issue4240_settle(cx);
    session.quit(cx);
    assert!(session.saved().is_empty());
}

/// The check fails only after the window showed its note.
#[gpui::test]
fn issue4346_a_late_failure_leaves_the_start_screen(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    session.start(cx);
    assert_eq!(issue4240_shown(cx).len(), 1, "control: it opened");
    Issue4346::move_away(&session.two);
    cx.update(|cx| {
        harness::fail_saved_window_late(session.two.clone(), "note.md", session.state.clone(), cx)
    });
    issue4240_settle(cx);
    Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
    session.quit(cx);
    assert_eq!(session.saved(), std::slice::from_ref(&session.two));
}

impl Issue4346 {
    /// Save these windows instead: folder, note, and whether it is a vault.
    fn save(&self, windows: &[(&PathBuf, &str, bool)]) {
        let list = serde_json::json!({"version": 1,
            "roots": windows.iter().map(|w| w.0).collect::<Vec<_>>(),
            "notes": windows.iter().map(|w| w.1).collect::<Vec<_>>(),
            "single_file": windows.iter().map(|w| !w.2).collect::<Vec<_>>()});
        std::fs::write(self.state.join("open-windows.json"), list.to_string()).unwrap();
    }

    fn saved_notes(&self) -> Vec<String> {
        let list = std::fs::read(self.state.join("open-windows.json")).unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
        let mut notes: Vec<String> = serde_json::from_value(list["notes"].clone()).unwrap();
        notes.sort();
        notes
    }

    /// Start with every load of a window held back until a release.
    fn start_held(&self, cx: &mut TestAppContext) -> async_channel::Sender<()> {
        let release = self.launch_held(cx);
        cx.run_until_parked();
        release
    }

    /// [`Self::start_held`], before anything has run.
    fn launch_held(&self, cx: &mut TestAppContext) -> async_channel::Sender<()> {
        use okilum_shell::reader_open_fixture as open;
        let (release, hold) = async_channel::bounded(1);
        cx.update(|cx| {
            harness::test_init(cx);
            harness::install_open(cx);
            harness::install_ui_state(&self.state, cx);
            harness::install_open_windows(self.state.clone(), cx);
            harness::set_test_session_directory(self.state.clone(), cx);
            let opts = open::Opts {
                session_directory: Some(self.state.clone()),
                cache_base_override: Some(self.state.join("cache")),
                validation_hold: Some(hold),
                ..Default::default()
            };
            open::reader_startup::launch(opts, cx);
        });
        release
    }

    /// The user closes the window; whether it went at once.
    fn close(window: AnyWindowHandle, cx: &mut TestAppContext) -> bool {
        let closes = VisualTestContext::from_window(window, cx).simulate_close();
        if closes {
            cx.update(|cx| window.update(cx, |_, window, _| window.remove_window()))
                .unwrap();
        }
        closes
    }

    fn load_ended(cx: &mut TestAppContext) -> bool {
        let readers = cx.update(|cx| harness::reader_snapshots(cx));
        readers.iter().any(|reader| reader.load_phase.is_some())
    }
}

/// Something saves the list while the first window still loads: the window that
/// is not open yet is in it, and each is there once in the end.
#[gpui::test]
fn issue4346_a_write_during_the_restore_keeps_the_pending_window(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[0, 1]);
    let both = session.saved();
    let release = session.start_held(cx);
    assert_eq!(cx.windows().len(), 1, "control: the second is pending");
    cx.update(harness::record_open_windows);
    cx.run_until_parked();
    assert_eq!(session.saved(), both, "a crash now loses none");
    assert_eq!(session.saved_notes(), ["note.md", "note.md"]);
    for _ in 0..2 {
        release.try_send(()).unwrap();
        issue4240_settle(cx);
    }
    assert_eq!(issue4240_shown(cx).len(), 2, "control: both opened");
    session.quit(cx);
    assert_eq!(session.saved(), both, "each once");
}

/// The folder comes back at any moment while three windows of its vault are
/// restored: opened or not, all stay saved. The fallback may open one of them.
#[gpui::test]
fn issue4346_a_folder_that_comes_back_during_the_restore_keeps_all_windows(
    cx: &mut TestAppContext,
) {
    for ticks in 0..80 {
        let session = Issue4346::new(&[1]);
        let two = &session.two;
        let notes = ["a.md", "b.md", "note.md"];
        for note in &notes[..2] {
            std::fs::write(two.join(note), "# Note\n").unwrap();
        }
        session.save(&notes.map(|note| (two, note, true)));
        let away = Issue4346::move_away(two);
        let release = session.start_held(cx);
        release.try_send(()).unwrap();
        cx.run_until_parked();
        assert!(Issue4346::load_ended(cx), "control: the first load failed");
        // One step at a time: `advance_clock` would run everything at once.
        for _ in 0..ticks {
            if !cx.executor().tick() {
                cx.dispatcher.advance_clock_to_next_timer();
            }
        }
        std::fs::rename(away, &session.two).unwrap();
        drop(release);
        issue4240_settle(cx);
        session.quit(cx);
        let all = vec![session.two.clone(); 3];
        assert_eq!(session.saved(), all, "after {ticks} ticks");
        assert_eq!(session.saved_notes(), notes, "after {ticks} ticks");
    }
}

/// Two windows of a missing vault keep their own notes.
#[gpui::test]
fn issue4346_windows_of_a_missing_vault_keep_their_notes(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    std::fs::write(session.two.join("other.md"), "# Other\n").unwrap();
    let two = &session.two;
    session.save(&[(two, "note.md", true), (two, "other.md", true)]);
    let away = Issue4346::move_away(two);
    session.start(cx);
    session.quit(cx);
    assert_eq!(session.saved_notes(), ["note.md", "other.md"]);
    std::fs::rename(away, two).unwrap();
    session.start(cx);
    session.quit(cx);
    assert_eq!(session.saved_notes(), ["note.md", "other.md"], "once each");
}

/// Removing a vault, or clearing the list, leaves a folder view of its folder.
#[gpui::test]
fn issue4346_removing_a_vault_keeps_the_folder_view_of_its_folder(cx: &mut TestAppContext) {
    for clear in [false, true] {
        let session = Issue4346::new(&[1]);
        let two = &session.two;
        session.save(&[(two, "note.md", false), (two, "note.md", true)]);
        Issue4346::move_away(two);
        session.start(cx);
        let entry = StartupEntry::current(cx);
        match clear {
            true => entry.clear(cx),
            false => entry.remove(two.clone(), cx),
        }
        issue4240_settle(cx);
        session.quit(cx);
        let list = std::fs::read(session.state.join("open-windows.json")).unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
        assert_eq!(list["roots"], serde_json::json!([two]), "cleared: {clear}");
        assert_eq!(list["single_file"], serde_json::json!([true]));
    }
}

/// The user closes the failed window by hand before the start screen is up,
/// while startup still checks its folder and after that.
#[gpui::test]
fn issue4346_closing_the_failed_window_leads_to_the_start_screen(cx: &mut TestAppContext) {
    for launching in [true, false] {
        let session = Issue4346::new(&[1]);
        if launching {
            Issue4346::move_away(&session.two);
        }
        let release = session.start_held(cx);
        let window = cx.update(|cx| cx.windows()[0]);
        assert_eq!(issue4240_shown(cx).len(), 1, "control: a vault window");
        if !launching {
            Issue4346::move_away(&session.two);
        }
        release.try_send(()).unwrap();
        cx.run_until_parked();
        if !launching {
            issue4240_settle(cx);
        }
        assert!(Issue4346::load_ended(cx), "control: the load failed");
        assert_eq!(cx.windows(), [window], "control: no start screen yet");
        let closed = Issue4346::close(window, cx);
        assert!(!closed, "the only window closed, so the app ended");
        let again = VisualTestContext::from_window(window, cx).simulate_close();
        assert!(again, "a second close is not held back");
        issue4240_settle(cx);
        Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
        session.quit(cx);
        assert_eq!(session.saved(), std::slice::from_ref(&session.two));
    }
}

/// The user closes a restored window while it still loads: it is not saved any
/// more. The front window is the only one; the other one opens behind it.
#[gpui::test]
fn issue4346_a_window_closed_while_it_loads_is_given_up(cx: &mut TestAppContext) {
    for behind in [false, true] {
        let session = Issue4346::new(if behind { &[0, 1] } else { &[1] });
        let release = session.start_held(cx);
        if behind {
            release.try_send(()).unwrap();
            issue4240_settle(cx);
        }
        let window = *cx.windows().last().unwrap();
        assert_eq!(cx.windows().len(), 1 + usize::from(behind), "control");
        assert!(!Issue4346::load_ended(cx) || behind, "control: it loads");
        Issue4346::close(window, cx);
        cx.run_until_parked();
        assert!(!cx.windows().contains(&window), "it closes at once");
        let rest: &[PathBuf] = match behind {
            true => std::slice::from_ref(&session.two),
            false => &[],
        };
        assert_eq!(session.saved(), rest, "behind: {behind}");
        drop(release);
        session.quit(cx);
        assert_eq!(session.saved(), rest, "after the quit, behind: {behind}");
    }
}

/// The note opens before the folder check of the close answers, and the user
/// types in it: the late answer does not take the text away.
#[gpui::test]
fn issue4346_a_late_close_keeps_what_was_typed(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let note = session.two.join("note.md");
    let release = session.start_held(cx);
    let window = cx.windows()[0];
    let checked = cx.update(harness::hold_close_checks);
    assert!(!Issue4346::close(window, cx), "control: the close waits");
    release.try_send(()).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let reader = okilum_shell::reader_open_fixture::reader_of(&session.two, cx).unwrap();
        let reader = reader.upgrade().unwrap();
        assert!(reader.read(cx).document_ready(), "control: the note opened");
        window
            .update(cx, |_, window, cx| {
                reader.update_in(window, cx, |reader| {
                    if !reader.editing() {
                        reader.toggle_source();
                    }
                    assert!(reader.editing(), "control: the editor is open");
                    reader.set_editor_value("# Note\ntypedlate\n");
                })
            })
            .unwrap();
    });
    cx.run_until_parked();
    let text = || std::fs::read_to_string(&note).unwrap();
    assert!(!text().contains("typedlate"), "control: not saved yet");
    drop(checked);
    // Long enough for a close that only waits for the save (#4436) to end.
    issue4240_settle(cx);
    let open = cx.windows().contains(&window);
    assert!(open, "the window stays with fresh edits");
    if !Issue4346::close(window, cx) {
        issue4240_settle(cx);
    }
    assert!(!cx.windows().contains(&window), "an ordinary close");
    assert!(text().contains("typedlate"), "the text is lost");
}

/// The user closes the failed window and presses Retry before the folder check
/// answers: that answer is about a close that no longer counts.
#[gpui::test]
fn issue4346_retry_ends_a_pending_close(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let two = std::slice::from_ref(&session.two);
    let release = session.start_held(cx);
    let window = cx.windows()[0];
    let away = Issue4346::move_away(&session.two);
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert!(Issue4346::load_ended(cx), "control: the load failed");
    std::fs::rename(away, &session.two).unwrap();
    let checked = cx.update(harness::hold_close_checks);
    assert!(!Issue4346::close(window, cx), "control: the close waits");
    cx.update(|cx| harness::retry_loading(&session.two, cx));
    drop(checked);
    issue4240_settle(cx);
    assert_eq!(cx.windows(), [window], "Retry keeps the window");
    assert!(!Issue4346::load_ended(cx), "control: Retry still loads");
    session.quit(cx);
    assert_eq!(session.saved(), two, "a quit during Retry keeps it");
}

/// The saved target passes its check, then its folder goes away, and the user
/// closes the window while startup is still running. The folder may be back
/// before startup is done: the window still does not go without another one.
#[gpui::test]
fn issue4346_a_close_during_startup_leads_to_the_start_screen(cx: &mut TestAppContext) {
    for back in [false, true] {
        let session = Issue4346::new(&[1]);
        let release = session.start_held(cx);
        let window = cx.windows()[0];
        let away = Issue4346::move_away(&session.two);
        release.try_send(()).unwrap();
        cx.run_until_parked();
        assert!(Issue4346::load_ended(cx), "control: the load failed");
        assert!(!Issue4346::close(window, cx), "control: the close waits");
        cx.run_until_parked();
        assert_eq!(cx.windows(), [window], "control: startup still runs");
        if back {
            std::fs::rename(away, &session.two).unwrap();
        }
        issue4240_settle(cx);
        assert!(!cx.windows().is_empty(), "the app ended without a word");
        if !back {
            Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
        }
        session.quit(cx);
        // The fallback opens the kept window of a folder that is back (#4384).
        let saved = session.saved();
        assert_eq!(saved, std::slice::from_ref(&session.two), "back: {back}");
    }
}

/// Controls: the app quits, or the folder is away, while the window loads.
#[gpui::test]
fn issue4346_a_quit_or_a_missing_folder_keeps_a_loading_window(cx: &mut TestAppContext) {
    for away in [false, true] {
        let session = Issue4346::new(&[1]);
        let two = std::slice::from_ref(&session.two);
        let release = session.start_held(cx);
        let window = cx.windows()[0];
        assert!(!Issue4346::load_ended(cx), "control: it loads");
        if away {
            // Startup has stopped waiting for it; the load itself goes on.
            for _ in 0..3 {
                issue4240_settle(cx);
            }
            Issue4346::move_away(&session.two);
            assert!(!Issue4346::close(window, cx), "it waits for the start");
            issue4240_settle(cx);
            Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
            assert_eq!(session.saved(), two);
        }
        session.quit(cx);
        assert_eq!(session.saved(), two, "away: {away}");
        drop(release);
    }
}

/// An update restart reopens the windows that were open. A saved window whose
/// folder is away was not one of them and stays saved.
#[gpui::test]
fn issue4346_an_update_restart_keeps_a_window_whose_folder_is_away(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[0, 1]);
    let both = session.saved();
    let away = Issue4346::move_away(&session.one);
    session.start(cx);
    let two = std::slice::from_ref(&session.two);
    assert_eq!(issue4240_shown(cx), two, "control: one is away");
    let restart = cx.update(|cx| harness::UpdateRestart::capture(cx));
    session.quit(cx);
    assert_eq!(session.saved(), both, "control: before the restart");
    cx.update(|cx| {
        harness::install_open(cx);
        harness::install_open_windows(session.state.clone(), cx);
        restart.restore(session.state.clone(), cx);
    });
    issue4240_settle(cx);
    assert_eq!(issue4240_shown(cx), two, "only what was open");
    cx.update(harness::record_open_windows);
    cx.run_until_parked();
    assert_eq!(session.saved(), both, "the first write after it");
    session.quit(cx);
    std::fs::rename(away, &session.one).unwrap();
    session.start(cx);
    assert_eq!(issue4240_shown(cx).len(), 2, "the next start");
    session.quit(cx);
    assert_eq!(session.saved(), both, "each once");
}

/// The front window's note goes away before it is checked, not the folder: the
/// other window of the vault opens.
#[gpui::test]
fn issue4346_a_missing_note_does_not_hold_back_the_other_window(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let two = &session.two;
    std::fs::write(two.join("other.md"), "# Other\n").unwrap();
    session.save(&[(two, "other.md", true), (two, "note.md", true)]);
    let release = session.launch_held(cx);
    while cx.windows().is_empty() {
        if !cx.executor().tick() {
            cx.dispatcher.advance_clock_to_next_timer();
        }
    }
    std::fs::remove_file(two.join("note.md")).unwrap();
    cx.run_until_parked();
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert!(Issue4346::load_ended(cx), "control: the first load failed");
    issue4240_settle(cx);
    let _ = release.try_send(());
    issue4240_settle(cx);
    let readers = cx.update(|cx| harness::reader_snapshots(cx));
    let shown: Vec<_> = readers.iter().map(|r| r.current_rel.as_str()).collect();
    assert_eq!(shown, ["other.md"]);
    session.quit(cx);
    assert_eq!(session.saved_notes(), ["", "other.md"], "both stay saved");
}

/// The user pressed Retry before the failed check closes the window: it stays,
/// loading or recovered, and is saved once.
#[gpui::test]
fn issue4346_retry_keeps_the_window_and_one_entry(cx: &mut TestAppContext) {
    for recovered in [false, true] {
        let session = Issue4346::new(&[1]);
        let release = session.start_held(cx);
        let away = Issue4346::move_away(&session.two);
        release.try_send(()).unwrap();
        issue4240_settle(cx);
        assert!(Issue4346::load_ended(cx), "control: the first load failed");
        let window = cx.update(|cx| cx.windows()[0]);
        let ready = |cx: &mut TestAppContext| {
            let readers = cx.update(|cx| harness::reader_snapshots(cx));
            readers.iter().any(|reader| reader.document_ready)
        };
        let fail = |cx: &mut App| {
            let (root, state) = (session.two.clone(), session.state.clone());
            harness::fail_saved_window_late(root, "note.md", state, cx);
        };
        if recovered {
            std::fs::rename(&away, &session.two).unwrap();
        }
        cx.update(|cx| harness::retry_loading(&session.two, cx));
        if recovered {
            release.try_send(()).unwrap();
            issue4240_settle(cx);
            assert!(ready(cx), "control: Retry recovered it");
        }
        cx.update(fail);
        issue4240_settle(cx);
        assert_eq!(cx.windows(), [window], "recovered: {recovered}");
        if !recovered {
            std::fs::rename(&away, &session.two).unwrap();
            release.try_send(()).unwrap();
            issue4240_settle(cx);
            assert!(ready(cx), "Retry ends in the same window");
        }
        session.quit(cx);
        let two = std::slice::from_ref(&session.two);
        assert_eq!(session.saved(), two, "recovered: {recovered}");
    }
}

/// The folder is there, but the saved note can never be read: the user closes
/// what opened, and it does not come back for ever.
#[cfg(unix)]
#[gpui::test]
fn issue4346_a_window_whose_note_stays_unreadable_can_be_closed_for_good(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    for vault in [true, false] {
        let session = Issue4346::new(&[1]);
        let note = session.two.join("note.md");
        session.save(&[(&session.two, "note.md", vault)]);
        std::fs::set_permissions(&note, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(std::fs::read(&note).is_err(), "control: not root");
        for _ in 0..2 {
            issue4240_start(&session.state, cx);
            for window in cx.windows() {
                Issue4346::close(window, cx);
            }
            issue4240_settle(cx);
        }
        assert!(session.saved().is_empty(), "vault: {vault}");
    }
}

impl Issue4346 {
    /// The updated app starts and gets these windows from the one before it.
    fn restart(&self, restart: harness::UpdateRestart, cx: &mut TestAppContext) {
        cx.update(|cx| {
            harness::install_open(cx);
            harness::install_open_windows(self.state.clone(), cx);
            restart.restore(self.state.clone(), cx);
        });
    }

    fn notes(cx: &mut TestAppContext) -> Vec<String> {
        let readers = cx.update(|cx| harness::reader_snapshots(cx));
        readers.into_iter().map(|r| r.current_rel).collect()
    }
}

/// The update restarts the app while the front window loads and the other
/// window of its vault is not open yet. The front one comes back on its note,
/// the other stays saved, also after a build that did not hand the note over.
fn issue4384_restart_while_loading(older_build: bool, cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let two = &session.two;
    for note in ["a.md", "b.md"] {
        std::fs::write(two.join(note), "# Note\n").unwrap();
    }
    session.save(&[(two, "a.md", true), (two, "b.md", true)]);
    let release = session.start_held(cx);
    assert_eq!(cx.windows().len(), 1, "control: a.md has no window");
    assert!(!Issue4346::load_ended(cx), "control: b.md loads");
    let restart = match older_build {
        true => harness::UpdateRestart::without_note(two.clone()),
        false => cx.update(|cx| harness::UpdateRestart::capture(cx)),
    };
    session.quit(cx);
    assert_eq!(session.saved_notes(), ["a.md", "b.md"], "control");
    session.restart(restart, cx);
    issue4240_settle(cx);
    let shown = Issue4346::notes(cx);
    session.quit(cx);
    let mut all = vec!["a.md", "b.md", "note.md"];
    all.truncate(if older_build { 3 } else { 2 });
    assert_eq!(session.saved_notes(), all, "older: {older_build}");
    // Without a note the vault opens on its last document.
    let note = if older_build { "note.md" } else { "b.md" };
    assert_eq!(shown, [note], "older: {older_build}");
    drop(release);
}

#[gpui::test]
fn issue4384_a_restart_while_a_window_loads_keeps_every_note(cx: &mut TestAppContext) {
    issue4384_restart_while_loading(false, cx);
}

#[gpui::test]
fn issue4384_a_restart_from_an_older_build_keeps_every_note(cx: &mut TestAppContext) {
    issue4384_restart_while_loading(true, cx);
}

/// Drafts are not reopened by an update restart, so they do not stay in the
/// list of windows either.
#[gpui::test]
fn issue4384_a_draft_of_a_restart_does_not_stay_saved(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    // The app before the update.
    session.start(cx);
    session.quit(cx);
    let drafts = okilum_shell_kit::draft_storage::ACTIVE;
    let draft = session.state.join(drafts).join("one");
    std::fs::create_dir_all(&draft).unwrap();
    std::fs::write(draft.join("Untitled.md"), "# Draft\n").unwrap();
    session.save(&[
        (&session.two, "note.md", true),
        (&draft, "Untitled.md", false),
    ]);
    assert_eq!(
        session.saved().len(),
        2,
        "control: the draft is in the list"
    );
    let restart = harness::UpdateRestart::quick(draft, "Untitled.md");
    session.restart(restart, cx);
    issue4240_settle(cx);
    session.quit(cx);
    let two = std::slice::from_ref(&session.two);
    assert_eq!(session.saved(), two, "the draft stays saved");
}

/// The folder of the only window comes back without its note while startup
/// runs: the vault opens on what it has, not a window with an error.
#[gpui::test]
fn issue4384_the_fallback_opens_a_vault_whose_note_is_gone(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let release = session.start_held(cx);
    let window = cx.windows()[0];
    let away = Issue4346::move_away(&session.two);
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert!(Issue4346::load_ended(cx), "control: the load failed");
    assert!(!Issue4346::close(window, cx), "control: the close waits");
    cx.run_until_parked();
    std::fs::rename(away, &session.two).unwrap();
    std::fs::rename(session.two.join("note.md"), session.two.join("new.md")).unwrap();
    issue4240_settle(cx);
    let two = std::slice::from_ref(&session.two);
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(issue4240_shown(cx), two, "the vault is not open");
    session.quit(cx);
    assert_eq!(session.saved(), two, "once");
}

/// The saved list is damaged at an update restart, and the app quits before
/// all its windows have opened.
#[gpui::test]
fn issue4384_a_damaged_list_loses_no_window_of_a_restart(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[0, 1]);
    let both = session.saved();
    session.start(cx);
    assert_eq!(issue4240_shown(cx).len(), 2, "control: both were open");
    let restart = cx.update(|cx| harness::UpdateRestart::capture(cx));
    session.quit(cx);
    std::fs::write(session.state.join("open-windows.json"), "{ not json").unwrap();
    session.restart(restart, cx);
    let set_aside = || {
        let mut state = std::fs::read_dir(&session.state).unwrap();
        state.any(|entry| {
            let name = entry.unwrap().file_name();
            name.to_string_lossy().starts_with("open-windows.invalid-")
        })
    };
    // One step at a time, until the damaged list was found and a window is up.
    while cx.windows().is_empty() || !set_aside() {
        if !cx.executor().tick() {
            cx.dispatcher.advance_clock_to_next_timer();
        }
    }
    assert_eq!(cx.windows().len(), 1, "control: the second is pending");
    session.quit(cx);
    assert_eq!(session.saved(), both);
}

/// The start of an update restart does not read the list itself, and nothing
/// is saved until it is read: what is in it by then is kept.
#[gpui::test]
fn issue4384_a_restart_reads_the_list_later_and_saves_nothing_before(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[0, 1]);
    let both = session.saved();
    let (one, two) = (&session.one, &session.two);
    Issue4346::move_away(one);
    session.start(cx);
    let restart = cx.update(|cx| harness::UpdateRestart::capture(cx));
    session.quit(cx);
    assert_eq!(session.saved(), both, "control: one is kept");
    session.save(&[(two, "note.md", true)]);
    session.restart(restart, cx);
    session.save(&[(one, "note.md", true), (two, "note.md", true)]);
    let list = || std::fs::read(session.state.join("open-windows.json")).unwrap();
    let before = list();
    cx.update(harness::record_open_windows);
    assert_eq!(list(), before, "saved before the list was read");
    issue4240_settle(cx);
    assert_eq!(issue4240_shown(cx), std::slice::from_ref(two), "control");
    assert_ne!(list(), before, "control: it saves again");
    assert_eq!(session.saved(), both, "the list was read at once");
    session.quit(cx);
    assert_eq!(session.saved(), both, "each once");
}

/// The list can be read only after the restart has found that the note of its
/// window is gone: that still counts, and the window is saved once.
#[gpui::test]
fn issue4384_a_list_read_late_takes_what_happened_before(cx: &mut TestAppContext) {
    let session = Issue4346::new(&[1]);
    let two = &session.two;
    std::fs::write(two.join("other.md"), "# Other\n").unwrap();
    session.start(cx);
    let restart = cx.update(|cx| harness::UpdateRestart::capture(cx));
    session.quit(cx);
    std::fs::remove_file(two.join("note.md")).unwrap();
    let list = session.state.join("open-windows.json");
    let kept = session.state.join("kept.json");
    // A folder in its place cannot be read as a file by any user.
    std::fs::rename(&list, &kept).unwrap();
    std::fs::create_dir(&list).unwrap();
    session.restart(restart, cx);
    issue4240_settle(cx);
    assert_eq!(issue4240_shown(cx), std::slice::from_ref(two), "control");
    assert!(list.is_dir(), "control: the list is not read yet");
    std::fs::remove_dir(&list).unwrap();
    std::fs::rename(&kept, &list).unwrap();
    assert_eq!(session.saved_notes(), ["note.md"], "control: the old note");
    cx.update(harness::record_open_windows);
    issue4240_settle(cx);
    let shown = Issue4346::notes(cx);
    session.quit(cx);
    assert_eq!(session.saved(), std::slice::from_ref(two), "once");
    assert_eq!(session.saved_notes(), shown, "as the window shows it");
}

/// #4397: the list could not be saved. Once it can, it is saved without another
/// change of the windows, and never over a newer list.
#[cfg(unix)]
#[gpui::test]
fn issue4397_a_refused_list_is_saved_again_by_itself(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let session = Issue4346::new(&[1]);
    for note in ["other.md", "third.md"] {
        std::fs::write(session.two.join(note), "# Note\n").unwrap();
    }
    session.start(cx);
    let window = cx.windows()[0];
    let writable = |writable: bool| {
        let mode = if writable { 0o700 } else { 0o500 };
        std::fs::set_permissions(&session.state, std::fs::Permissions::from_mode(mode)).unwrap();
        let probe = std::fs::create_dir(session.state.join("probe"));
        assert_eq!(probe.is_ok(), writable, "control: not root");
        let _ = std::fs::remove_dir(session.state.join("probe"));
    };
    let show = |note: &str, cx: &mut TestAppContext| {
        cx.update(|cx| harness::navigate(window, note, cx));
        cx.run_until_parked();
        assert_eq!(Issue4346::notes(cx), [note], "control: the window moved on");
        cx.update(harness::record_open_windows);
        cx.run_until_parked();
    };
    writable(false);
    show("other.md", cx);
    issue4240_settle(cx);
    issue4240_settle(cx);
    assert_eq!(session.saved_notes(), ["note.md"], "control: it is refused");
    writable(true);
    cx.run_until_parked();
    assert_eq!(session.saved_notes(), ["note.md"], "control: not at once");
    issue4240_settle(cx);
    assert_eq!(session.saved_notes(), ["other.md"], "it is not tried again");

    // The user is faster than the next attempt.
    writable(false);
    show("third.md", cx);
    writable(true);
    show("note.md", cx);
    assert_eq!(session.saved_notes(), ["note.md"], "control");
    issue4240_settle(cx);
    assert_eq!(
        session.saved_notes(),
        ["note.md"],
        "an older list came back"
    );

    // The app quits before the next attempt: the windows that close then are
    // not taken off the list.
    writable(false);
    show("third.md", cx);
    writable(true);
    session.quit(cx);
    assert_eq!(session.saved_notes(), ["third.md"], "the final list");
}

/// macOS keeps the app without a window. The user closes the only failed one a
/// second time while its folder is still checked: no start screen comes up by
/// itself, and a reopen shows it.
fn issue4384_second_close(launching: bool, cx: &mut TestAppContext) {
    use okilum_shell::reader_open_fixture as open;
    let session = Issue4346::new(&[1]);
    let two = std::slice::from_ref(&session.two);
    let release = session.start_held(cx);
    let window = cx.windows()[0];
    if !launching {
        // Startup has stopped waiting for it; the load itself goes on.
        for _ in 0..3 {
            issue4240_settle(cx);
        }
    }
    Issue4346::move_away(&session.two);
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert!(Issue4346::load_ended(cx), "control: the load failed");
    let checked = cx.update(harness::hold_close_checks);
    assert!(!Issue4346::close(window, cx), "control: the close waits");
    assert!(Issue4346::close(window, cx), "a second one does not");
    drop(checked);
    issue4240_settle(cx);
    assert!(cx.windows().is_empty(), "launching: {launching}");
    assert_eq!(session.saved(), two, "its folder is away: it stays");
    cx.update(|cx| {
        let base = open::Opts {
            session_directory: Some(session.state.clone()),
            cache_base_override: Some(session.state.join("cache")),
            ..Default::default()
        };
        open::reader_startup::set_reopen_base(base, cx);
        open::reader_startup::reopen(cx);
    });
    issue4240_settle(cx);
    Issue4346::only_start_screen(&session.two, "Folder was moved or deleted", cx);
    session.quit(cx);
    assert_eq!(session.saved(), two);
}

#[gpui::test]
fn issue4384_a_second_close_is_not_followed_by_the_start_screen(cx: &mut TestAppContext) {
    issue4384_second_close(false, cx);
}

#[gpui::test]
fn issue4384_a_second_close_during_startup_is_not_followed_by_it(cx: &mut TestAppContext) {
    issue4384_second_close(true, cx);
}

/// macOS: every window is closed, and a dashboard link starts Okilum again. The
/// late folder check of the close does not drop the window that comes back.
#[gpui::test]
fn issue4384_a_dashboard_link_ends_a_pending_close(cx: &mut TestAppContext) {
    use okilum_shell::reader_open_fixture as open;
    let session = Issue4346::new(&[1]);
    let two = std::slice::from_ref(&session.two);
    let release = session.start_held(cx);
    let window = cx.windows()[0];
    for _ in 0..3 {
        issue4240_settle(cx);
    }
    let checked = cx.update(harness::hold_close_checks);
    assert!(!Issue4346::close(window, cx), "control: the close waits");
    assert!(Issue4346::close(window, cx), "a second one does not");
    let (again, hold) = async_channel::bounded(1);
    cx.update(|cx| {
        let base = open::Opts {
            session_directory: Some(session.state.clone()),
            cache_base_override: Some(session.state.join("cache")),
            validation_hold: Some(hold),
            ..Default::default()
        };
        open::reader_startup::set_reopen_base(base, cx);
        open::open_deep_link("okilum://dashboard", cx);
    });
    cx.run_until_parked();
    assert_eq!(issue4240_shown(cx), two, "control: it comes back");
    assert_ne!(cx.windows(), [window], "control: in a new window");
    drop(checked);
    cx.run_until_parked();
    assert!(!Issue4346::load_ended(cx), "control: it still loads");
    session.quit(cx);
    assert_eq!(session.saved(), two);
    drop((release, again));
}

/// Startup would close a window whose text it cannot save: that one stays up,
/// and the other window does not name its folder as one that did not open.
fn issue4384_failed_window_with_text(conflict: bool, cx: &mut TestAppContext) {
    use gpui_component::{Root, WindowExt as _};
    let session = Issue4346::new(&[0, 1]);
    session.start(cx);
    let windows = cx.windows();
    let (window, other) = (windows[0], windows[1].downcast::<Root>().unwrap());
    cx.update(|cx| {
        let reader = okilum_shell::reader_open_fixture::reader_of(&session.two, cx).unwrap();
        let reader = reader.upgrade().unwrap();
        window
            .update(cx, |_, window, cx| {
                reader.update_in(window, cx, |reader| {
                    if !reader.editing() {
                        reader.toggle_source();
                    }
                    reader.set_editor_value("# Note\ntyped\n");
                })
            })
            .unwrap();
    });
    if conflict {
        std::fs::write(session.two.join("note.md"), "# Changed outside\n").unwrap();
    }
    let named = |cx: &mut TestAppContext| {
        cx.update(|cx| other.update(cx, |_, w, cx| w.notifications(cx).len()))
            .unwrap()
    };
    assert_eq!(named(cx), 0, "control");
    cx.update(|cx| {
        let (root, state) = (session.two.clone(), session.state.clone());
        harness::fail_saved_window_late(root, "note.md", state, cx)
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().contains(&window), conflict, "control");
    assert_eq!(named(cx), usize::from(!conflict), "conflict: {conflict}");
    session.quit(cx);
}

#[gpui::test]
fn issue4384_a_window_kept_for_its_text_is_not_named_as_skipped(cx: &mut TestAppContext) {
    issue4384_failed_window_with_text(true, cx);
}

#[gpui::test]
fn issue4384_a_window_closed_with_its_text_is_named_as_skipped(cx: &mut TestAppContext) {
    issue4384_failed_window_with_text(false, cx);
}

/// Saved windows of one folder, and the one that the fallback opens.
struct Issue4240 {
    _fixture: tempfile::TempDir,
    state: PathBuf,
    root: PathBuf,
}

impl Issue4240 {
    /// Windows on A.md and B.md; the fallback opens A.md.
    fn new(single: bool) -> Self {
        Self::with(single, "A.md", &["A.md", "B.md"])
    }

    fn with(single: bool, last: &str, notes: &[&str]) -> Self {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().canonicalize().unwrap();
        let (state, root) = (base.join("state"), base.join("vault"));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir(&root).unwrap();
        for note in ["A.md", "B.md", "C.md", "D.md"] {
            std::fs::write(root.join(note), format!("# {note}\n")).unwrap();
        }
        ReadingHistory::record_document_mode(&state, &root, last, single).unwrap();
        std::fs::write(
            state.join("open-windows.json"),
            serde_json::json!({"version": 1, "roots": vec![&root; notes.len()],
                "notes": notes, "single_file": vec![single; notes.len()]})
            .to_string(),
        )
        .unwrap();
        Self {
            _fixture: fixture,
            state,
            root,
        }
    }

    fn list(&self) -> PathBuf {
        self.state.join("open-windows.json")
    }

    fn saved(&self) -> Vec<String> {
        let list: serde_json::Value =
            serde_json::from_slice(&std::fs::read(self.list()).unwrap()).unwrap();
        let mut notes: Vec<String> = serde_json::from_value(list["notes"].clone()).unwrap();
        notes.sort();
        notes
    }

    fn shown(&self, cx: &mut TestAppContext) -> Vec<String> {
        let readers = cx.update(|cx| harness::reader_snapshots(cx));
        let mut notes: Vec<_> = readers.into_iter().map(|r| r.current_rel).collect();
        notes.sort();
        notes
    }

    /// Start while the list cannot be read; then it can be again.
    fn failed_start(&self, cx: &mut TestAppContext) {
        let kept = self.state.join("kept.json");
        std::fs::rename(self.list(), &kept).unwrap();
        std::fs::create_dir(self.list()).unwrap();
        issue4240_start(&self.state, cx);
        assert_eq!(self.shown(cx).len(), 1, "control: only the last window");
        std::fs::remove_dir(self.list()).unwrap();
        std::fs::rename(&kept, self.list()).unwrap();
    }

    fn navigate(&self, note: &str, cx: &mut TestAppContext) {
        let window = cx.update(|cx| cx.windows()[0]);
        cx.update(|cx| harness::navigate(window, note, cx));
        issue4240_settle(cx);
        assert_eq!(self.shown(cx), [note], "control: the window moved on");
    }

    fn focus(&self, cx: &mut TestAppContext) {
        let window = cx.update(|cx| cx.windows()[0]);
        VisualTestContext::from_window(window, cx).deactivate_window();
        cx.update(|cx| window.update(cx, |_, window, _| window.activate_window()))
            .unwrap();
        issue4240_settle(cx);
    }

    /// The process ends, leaving the list as it is on disk now.
    fn end(&self, cx: &mut TestAppContext) {
        let list = std::fs::read(self.list()).unwrap();
        cx.update(harness::quit_open_windows);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        issue4240_settle(cx);
        std::fs::write(self.list(), list).unwrap();
    }
}

fn issue4240_navigation_keeps_the_other_window(single: bool, cx: &mut TestAppContext) {
    let session = Issue4240::new(single);
    session.failed_start(cx);
    session.focus(cx);
    assert_eq!(session.saved(), ["A.md", "B.md"], "the first save");
    session.navigate("C.md", cx);
    cx.update(harness::quit_open_windows);
    assert_eq!(session.saved(), ["B.md", "C.md"]);
    session.end(cx);
    issue4240_start(&session.state, cx);
    assert_eq!(session.shown(cx), ["B.md", "C.md"], "the next start");
}

/// The window that opened moves to another note after the list was recovered.
#[gpui::test]
fn issue4240_navigation_keeps_the_other_vault_window(cx: &mut TestAppContext) {
    issue4240_navigation_keeps_the_other_window(false, cx);
}

#[gpui::test]
fn issue4240_navigation_keeps_the_other_single_file_window(cx: &mut TestAppContext) {
    issue4240_navigation_keeps_the_other_window(true, cx);
}

/// The window moves on before the list can be read, in two starts in a row.
#[gpui::test]
fn issue4240_failed_starts_in_a_row_do_not_multiply_windows(cx: &mut TestAppContext) {
    for single in [false, true] {
        let session = Issue4240::new(single);
        for note in ["C.md", "D.md"] {
            let kept = session.state.join("kept.json");
            std::fs::rename(session.list(), &kept).unwrap();
            std::fs::create_dir(session.list()).unwrap();
            issue4240_start(&session.state, cx);
            session.navigate(note, cx);
            std::fs::remove_dir(session.list()).unwrap();
            std::fs::rename(&kept, session.list()).unwrap();
            cx.update(harness::quit_open_windows);
            assert_eq!(session.saved(), ["B.md", note], "single-file: {single}");
            session.end(cx);
        }
    }
}

/// A folder view opens without a note. The file it goes to later is not how it
/// opened, so the window saved on that file stays.
#[gpui::test]
fn issue4240_a_folder_view_does_not_stand_for_a_file_it_goes_to(cx: &mut TestAppContext) {
    let session = Issue4240::with(true, "", &["B.md"]);
    session.failed_start(cx);
    assert_eq!(session.shown(cx), [""], "control: a folder view");
    session.focus(cx);
    assert_eq!(session.saved(), ["", "B.md"], "the first save");
    issue4240_folder_view_goes_on(&session, || {}, cx);
}

#[gpui::test]
fn issue4240_a_folder_view_that_moved_before_the_recovery_stands_for_no_file(
    cx: &mut TestAppContext,
) {
    let session = Issue4240::with(true, "", &["B.md"]);
    let kept = session.state.join("kept.json");
    std::fs::rename(session.list(), &kept).unwrap();
    std::fs::create_dir(session.list()).unwrap();
    issue4240_start(&session.state, cx);
    assert_eq!(session.shown(cx), [""], "control: a folder view");
    let recover = || {
        std::fs::remove_dir(session.list()).unwrap();
        std::fs::rename(&kept, session.list()).unwrap();
    };
    issue4240_folder_view_goes_on(&session, recover, cx);
}

fn issue4240_folder_view_goes_on(
    session: &Issue4240,
    recover: impl FnOnce(),
    cx: &mut TestAppContext,
) {
    session.navigate("B.md", cx);
    session.focus(cx);
    session.navigate("C.md", cx);
    recover();
    cx.update(harness::quit_open_windows);
    assert_eq!(session.saved(), ["B.md", "C.md"]);
    session.end(cx);
    issue4240_start(&session.state, cx);
    assert_eq!(session.shown(cx), ["B.md", "C.md"], "the next start");
}

/// A second window of the open vault takes the entry it opens on, once.
#[gpui::test]
fn issue4240_a_second_window_takes_the_entry_it_opens_on(cx: &mut TestAppContext) {
    use okilum_shell::reader_open_fixture as open;
    let session = Issue4240::new(false);
    session.failed_start(cx);
    session.focus(cx);
    cx.update(|cx| {
        let source = open::reader_of(&session.root, cx).unwrap();
        open::duplicate_window(source, Some("B.md".into()), cx).detach();
    });
    issue4240_settle(cx);
    assert_eq!(
        session.shown(cx),
        ["A.md", "B.md"],
        "control: both are open"
    );
    cx.update(harness::quit_open_windows);
    assert_eq!(session.saved(), ["A.md", "B.md"], "no duplicate");
}

/// A window that is still loading when the list is recovered takes its entry
/// once it has loaded, also when another note was chosen in the meantime.
#[gpui::test]
fn issue4240_a_loading_window_takes_its_entry_once_it_has_loaded(cx: &mut TestAppContext) {
    use okilum_shell::reader_open_fixture as open;
    for chosen in [None, Some("other.md")] {
        let fixture = tempfile::tempdir().unwrap();
        let (state, [one, two, _]) = issue4240_session(&fixture.path().canonicalize().unwrap());
        std::fs::write(one.join("other.md"), "# Other\n").unwrap();
        let (list, kept) = (state.join("open-windows.json"), state.join("kept.json"));
        let saved = || {
            let list: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
            let roots: Vec<PathBuf> = serde_json::from_value(list["roots"].clone()).unwrap();
            let notes: Vec<String> = serde_json::from_value(list["notes"].clone()).unwrap();
            let mut windows: Vec<_> = roots.into_iter().zip(notes).collect();
            windows.sort();
            windows
        };
        let window = |root: &PathBuf, note: &str| (root.clone(), note.to_owned());
        std::fs::rename(&list, &kept).unwrap();
        std::fs::create_dir(&list).unwrap();
        issue4240_start(&state, cx);
        let (release, hold) = async_channel::bounded(1);
        cx.update(|cx| {
            let opts = open::Opts {
                vault: Some(one.clone()),
                note: Some("note.md".into()),
                session_directory: Some(state.clone()),
                cache_base_override: Some(state.join("cache")),
                validation_hold: Some(hold),
                ..Default::default()
            };
            open::open_window(opts, cx).unwrap();
        });
        issue4240_settle(cx);
        std::fs::remove_dir(&list).unwrap();
        std::fs::rename(&kept, &list).unwrap();
        cx.update(|cx| {
            let loading = harness::reader_snapshots(cx);
            assert!(
                loading
                    .iter()
                    .any(|r| r.vault_root == one && !r.document_ready),
                "control: still loading"
            );
            let window = cx.windows()[0];
            window.update(cx, |_, window, _| window.activate_window())
        })
        .unwrap();
        cx.update(harness::record_open_windows);
        issue4240_settle(cx);
        let both = [window(&one, "note.md"), window(&two, "note.md")];
        assert_eq!(saved(), both, "while it loads");
        if let Some(note) = chosen {
            cx.update(|cx| {
                open::open_vault_note_reusing_window(one.clone(), Some(note.into()), cx)
            });
        }
        release.try_send(()).unwrap();
        issue4240_settle(cx);
        cx.update(harness::quit_open_windows);
        let shown = window(&one, chosen.unwrap_or("note.md"));
        assert_eq!(saved(), [shown, window(&two, "note.md")], "once loaded");
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        issue4240_settle(cx);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Issue4240Opening {
    Succeeds,
    PreviewFails,
    NoteQueued,
    LoadCancelled,
    LoadFails,
}

/// The vault `one` was saved on `B.md` or `B.bin`. The list is recovered while
/// a new window of `one` loads; its first opening ends in `ending`, and then
/// the window goes to `B.md`, if that is the saved one, and to `C.md`.
fn issue4240_first_opening(ending: Issue4240Opening, cx: &mut TestAppContext) {
    use okilum_shell::reader_open_fixture as open;
    use Issue4240Opening::*;
    let fixture = tempfile::tempdir().unwrap();
    let (state, [one, two, _]) = issue4240_session(&fixture.path().canonicalize().unwrap());
    let loads = !matches!(ending, LoadCancelled | LoadFails);
    let (saved_on, first) = match loads {
        true => ("B.bin", "B.bin"),
        false => ("B.md", "note.md"),
    };
    for note in ["B.md", "C.md"] {
        std::fs::write(one.join(note), "# Note\n").unwrap();
    }
    // A file type without a live watcher, whose thread this scheduler refuses.
    std::fs::write(one.join("B.bin"), "data").unwrap();
    let list = state.join("open-windows.json");
    let recorded = serde_json::json!({"version": 1, "roots": [&one, &two],
        "notes": [saved_on, "note.md"], "single_file": [false, false]});
    let saved = || {
        let list: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
        let roots: Vec<PathBuf> = serde_json::from_value(list["roots"].clone()).unwrap();
        let notes: Vec<String> = serde_json::from_value(list["notes"].clone()).unwrap();
        let of_one = roots
            .into_iter()
            .zip(notes)
            .filter(|(root, _)| *root == one);
        let mut notes: Vec<_> = of_one.map(|(_, note)| note).collect();
        notes.sort();
        notes
    };
    std::fs::remove_file(&list).unwrap();
    std::fs::create_dir(&list).unwrap();
    issue4240_start(&state, cx);
    assert_eq!(
        issue4240_shown(cx),
        std::slice::from_ref(&two),
        "control: the fallback"
    );
    let request = |note: &str, hold, cx: &mut TestAppContext| {
        let opts = open::Opts {
            vault: Some(one.clone()),
            note: Some(note.into()),
            session_directory: Some(state.clone()),
            cache_base_override: Some(state.join("cache")),
            validation_hold: hold,
            ..Default::default()
        };
        cx.update(|cx| open::open_window(opts, cx)).unwrap();
        issue4240_settle(cx);
        assert_eq!(cx.windows().len(), 2, "control: one window of the vault");
    };
    let (release, hold) = async_channel::bounded(1);
    request(first, Some(hold), cx);
    std::fs::remove_dir(&list).unwrap();
    std::fs::write(&list, recorded.to_string()).unwrap();
    cx.update(harness::record_open_windows);
    issue4240_settle(cx);
    assert_eq!(saved(), [saved_on], "control: recovered while it loads");

    match ending {
        Succeeds => release.try_send(()).unwrap(),
        PreviewFails => {
            release.try_send(()).unwrap();
            // The worker prepares the document in the step that takes this.
            while !release.is_empty() {
                assert!(cx.executor().tick());
            }
            std::fs::remove_file(one.join("B.bin")).unwrap();
        }
        NoteQueued => {
            request("C.md", None, cx);
            release.try_send(()).unwrap();
        }
        LoadCancelled => cx.update(|cx| harness::cancel_loading(&one, cx)),
        LoadFails => drop(release),
    }
    issue4240_settle(cx);
    std::fs::write(one.join("B.bin"), "data").unwrap();
    if ending == Succeeds {
        cx.update(harness::record_open_windows);
        issue4240_settle(cx);
        assert_eq!(saved(), ["B.bin"], "it took its entry, no duplicate");
        return;
    }
    if !loads {
        let ready = cx.update(|cx| {
            let readers = harness::reader_snapshots(cx);
            readers
                .iter()
                .any(|r| r.vault_root == one && r.document_ready)
        });
        assert!(!ready, "control: the first load ended without a document");
        request("B.md", None, cx);
    }
    request("C.md", None, cx);
    cx.update(harness::quit_open_windows);
    assert_eq!(saved(), [saved_on, "C.md"], "{ending:?}");
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    issue4240_settle(cx);
    issue4240_start(&state, cx);
    cx.update(harness::quit_open_windows);
    assert_eq!(issue4240_shown(cx).len(), 3, "the next start");
    assert_eq!(saved(), [saved_on, "C.md"], "the next start");
}

#[gpui::test]
fn issue4240_a_shown_preview_takes_its_entry(cx: &mut TestAppContext) {
    issue4240_first_opening(Issue4240Opening::Succeeds, cx);
}

#[gpui::test]
fn issue4240_a_failed_preview_takes_no_entry(cx: &mut TestAppContext) {
    issue4240_first_opening(Issue4240Opening::PreviewFails, cx);
}

#[gpui::test]
fn issue4240_a_preview_replaced_by_a_queued_note_takes_no_entry(cx: &mut TestAppContext) {
    issue4240_first_opening(Issue4240Opening::NoteQueued, cx);
}

#[gpui::test]
fn issue4240_a_request_after_a_cancelled_load_takes_no_entry(cx: &mut TestAppContext) {
    issue4240_first_opening(Issue4240Opening::LoadCancelled, cx);
}

#[gpui::test]
fn issue4240_a_request_after_a_failed_load_takes_no_entry(cx: &mut TestAppContext) {
    issue4240_first_opening(Issue4240Opening::LoadFails, cx);
}

/// #4278: the list cannot be read and the first load of a saved window fails or
/// is cancelled. Retry repeats that opening, so its success takes the entry,
/// whether the list is recovered before or after it.
///
/// `outside` is asked for in that vault while the Retry is held back. The window
/// moves on to it, so the saved window stays, unless it is the same note.
fn issue4278_retry(
    cancelled: bool,
    recovered_first: bool,
    outside: Option<&str>,
    cx: &mut TestAppContext,
) {
    use okilum_shell::reader_open_fixture as open;
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let (state, [one, two, _]) = issue4240_session(&base);
    std::fs::write(one.join("other.md"), "# Other\n").unwrap();
    let (list, kept) = (state.join("open-windows.json"), state.join("kept.json"));
    let away = base.join("away");
    std::fs::rename(&list, &kept).unwrap();
    std::fs::create_dir(&list).unwrap();
    issue4240_start(&state, cx);
    assert_eq!(issue4240_shown(cx), [two.as_path()], "control: fallback");
    let (release, hold) = async_channel::bounded(1);
    cx.update(|cx| {
        let opts = open::Opts {
            vault: Some(one.clone()),
            note: Some("note.md".into()),
            session_directory: Some(state.clone()),
            cache_base_override: Some(state.join("cache")),
            validation_hold: Some(hold),
            ..Default::default()
        };
        open::open_window(opts, cx).unwrap();
    });
    issue4240_settle(cx);
    let ready = |cx: &mut TestAppContext| {
        let readers = cx.update(|cx| harness::reader_snapshots(cx));
        let reader = readers.into_iter().find(|r| r.vault_root == one).unwrap();
        reader.document_ready
    };
    if cancelled {
        cx.update(|cx| harness::cancel_loading(&one, cx));
        // The cancelled worker ends, so that the next one gets the next pass.
        release.try_send(()).unwrap();
    } else {
        std::fs::rename(&one, &away).unwrap();
        release.try_send(()).unwrap();
        issue4240_settle(cx);
        std::fs::rename(&away, &one).unwrap();
    }
    issue4240_settle(cx);
    assert!(!ready(cx), "control: the first load ended without a note");
    let recover = |cx: &mut TestAppContext| {
        std::fs::remove_dir(&list).unwrap();
        std::fs::rename(&kept, &list).unwrap();
        cx.update(harness::record_open_windows);
        issue4240_settle(cx);
    };
    if recovered_first {
        recover(cx);
    }
    cx.update(|cx| harness::retry_loading(&one, cx));
    issue4240_settle(cx);
    assert!(!ready(cx), "control: the Retry is held back");
    if let Some(note) = outside {
        cx.update(|cx| {
            open::open_vault_note_reusing_window(one.clone(), Some(note.into()), cx);
        });
        issue4240_settle(cx);
        assert_eq!(cx.windows().len(), 2, "control: the same window is reused");
    }
    release.try_send(()).unwrap();
    issue4240_settle(cx);
    assert!(ready(cx), "control: Retry shows the note");
    if !recovered_first {
        recover(cx);
    }
    cx.update(harness::quit_open_windows);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    issue4240_settle(cx);
    issue4240_start(&state, cx);
    let shown = |cx: &mut TestAppContext| {
        let readers = cx.update(|cx| harness::reader_snapshots(cx));
        let of_one = readers.into_iter().filter(|r| r.vault_root == one);
        let mut notes: Vec<_> = of_one.map(|r| r.current_rel).collect();
        notes.sort();
        notes
    };
    let mut expected = vec!["note.md"];
    expected.extend(outside.filter(|note| *note != "note.md"));
    assert_eq!(shown(cx), expected, "the next start");
}

#[gpui::test]
fn issue4278_retry_takes_its_entry_from_a_recovered_list(cx: &mut TestAppContext) {
    issue4278_retry(false, true, None, cx);
}

#[gpui::test]
fn issue4278_retry_takes_its_entry_when_the_list_is_recovered_later(cx: &mut TestAppContext) {
    issue4278_retry(false, false, None, cx);
}

#[gpui::test]
fn issue4278_retry_after_cancel_takes_its_entry(cx: &mut TestAppContext) {
    issue4278_retry(true, true, None, cx);
}

/// Another note asked for from outside while the Retry prepares: both windows
/// are there at the next start.
#[gpui::test]
fn issue4278_a_request_during_retry_keeps_the_entry_of_a_recovered_list(cx: &mut TestAppContext) {
    issue4278_retry(false, true, Some("other.md"), cx);
}

#[gpui::test]
fn issue4278_a_request_during_retry_keeps_the_entry_of_a_list_recovered_later(
    cx: &mut TestAppContext,
) {
    issue4278_retry(false, false, Some("other.md"), cx);
}

/// Control: the same note asked for again is still that opening.
#[gpui::test]
fn issue4278_the_same_note_asked_for_during_retry_takes_its_entry(cx: &mut TestAppContext) {
    issue4278_retry(false, true, Some("note.md"), cx);
}

/// A second window of an open vault fails to show the saved `file`. The same
/// file opened there later is a new navigation: the saved window stays.
fn issue4278_shared_window_fails(file: &str, cx: &mut TestAppContext) {
    use okilum_shell::reader_open_fixture as open;
    let session = Issue4240::with(false, "A.md", &["A.md", file]);
    let path = session.root.join(file);
    std::fs::write(&path, "# Saved\n").unwrap();
    session.failed_start(cx);
    session.focus(cx);
    assert_eq!(session.saved(), ["A.md", file], "control: recovered");
    let first = cx.update(|cx| cx.windows()[0]);
    std::fs::remove_file(&path).unwrap();
    cx.update(|cx| {
        let source = open::reader_of(&session.root, cx).unwrap();
        open::duplicate_window(source, Some(file.into()), cx).detach();
    });
    issue4240_settle(cx);
    let second = cx.update(|cx| cx.windows().into_iter().find(|w| *w != first));
    let second = second.expect("control: a second window");
    assert_eq!(session.shown(cx), ["", "A.md"], "control: it shows nothing");
    std::fs::write(&path, "# Saved\n").unwrap();
    for note in [file, "C.md"] {
        cx.update(|cx| harness::navigate(second, note, cx));
        issue4240_settle(cx);
    }
    assert_eq!(session.shown(cx), ["A.md", "C.md"], "control: it moved on");
    cx.update(harness::quit_open_windows);
    assert_eq!(session.saved(), ["A.md", file, "C.md"]);
}

#[gpui::test]
fn issue4278_a_shared_window_whose_note_fails_takes_no_entry(cx: &mut TestAppContext) {
    issue4278_shared_window_fails("B.md", cx);
}

#[gpui::test]
fn issue4278_a_shared_window_whose_preview_fails_takes_no_entry(cx: &mut TestAppContext) {
    // A file type without a live watcher, whose thread this scheduler refuses.
    issue4278_shared_window_fails("B.bin", cx);
}

/// A list on a slow or absent disk is not read at every focus change: the next
/// attempt waits, and still comes without another event.
#[gpui::test]
fn issue4240_an_unreadable_list_is_read_again_only_after_a_pause(cx: &mut TestAppContext) {
    let session = Issue4240::new(false);
    session.failed_start(cx);
    let before = std::fs::read(session.list()).unwrap();
    let window = cx.update(|cx| cx.windows()[0]);
    for _ in 0..3 {
        VisualTestContext::from_window(window, cx).deactivate_window();
        cx.update(|cx| window.update(cx, |_, window, _| window.activate_window()))
            .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
    }
    let read = || std::fs::read(session.list()).unwrap();
    assert_eq!(read(), before, "no attempt within the pause");
    issue4240_settle(cx);
    assert_ne!(read(), before, "then it is read and saved");
    assert_eq!(session.saved(), ["A.md", "B.md"]);
}

/// No quit: what the first save left is what the next start restores.
#[gpui::test]
fn issue4240_a_crash_after_the_first_save_keeps_the_other_window(cx: &mut TestAppContext) {
    let session = Issue4240::new(false);
    session.failed_start(cx);
    session.focus(cx);
    assert_eq!(session.saved(), ["A.md", "B.md"], "the first save");
    session.navigate("C.md", cx);
    session.focus(cx);
    assert_eq!(session.saved(), ["B.md", "C.md"], "saved without a quit");
    session.end(cx);
    issue4240_start(&session.state, cx);
    assert_eq!(session.shown(cx), ["B.md", "C.md"]);
}

/// The list stays unreadable to the end: it is not replaced at all.
#[cfg(unix)]
#[gpui::test]
fn issue4240_a_list_that_stays_unreadable_is_not_replaced(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let (state, [_, two, new]) = issue4240_session(&fixture.path().canonicalize().unwrap());
    let list = state.join("open-windows.json");
    // A link to itself fails for every user, yet a rename replaces it.
    std::fs::remove_file(&list).unwrap();
    std::os::unix::fs::symlink(&list, &list).unwrap();
    issue4240_start(&state, cx);
    assert_eq!(issue4240_shown(cx), [two]);
    issue4240_open(&new, cx);
    cx.update(harness::quit_open_windows);
    assert!(std::fs::symlink_metadata(&list).unwrap().is_symlink());
}

/// Controls: a list that reads is restored and then follows the windows, and a
/// missing one is an empty session. Neither shows a notice.
#[gpui::test]
fn issue4240_a_readable_or_missing_list_is_recorded_as_before(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let (state, [one, two, _]) = issue4240_session(&fixture.path().canonicalize().unwrap());
    let list = state.join("open-windows.json");
    let saved = || {
        let list: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
        serde_json::from_value::<Vec<PathBuf>>(list["roots"].clone()).unwrap()
    };
    issue4240_start(&state, cx);
    let mut shown = issue4240_shown(cx);
    shown.sort();
    assert_eq!(shown, [one.clone(), two.clone()]);
    assert_eq!(issue4240_notices(cx), 0);
    // A window the user closes leaves the list.
    cx.update(|cx| {
        let window = cx.windows()[0];
        window.update(cx, |_, window, _| window.remove_window())
    })
    .unwrap();
    issue4240_settle(cx);
    assert_eq!(saved().len(), 1);

    std::fs::remove_file(&list).unwrap();
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    std::fs::remove_file(&list).unwrap();
    issue4240_start(&state, cx);
    let shown = issue4240_shown(cx);
    assert_eq!(shown.len(), 1, "only the last vault");
    assert_eq!(issue4240_notices(cx), 0);
    cx.update(harness::quit_open_windows);
    assert_eq!(saved(), shown);
}

/// #4232: with no space for the state, the cache or the index, the last vault
/// still opens on its note, and nothing saved earlier is lost.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue4232_a_full_disk_still_opens_the_vault_and_keeps_saved_state(cx: &mut TestAppContext) {
    full_disk_start(
        "reader_startup::tests::issue4232_a_full_disk_still_opens_the_vault_and_keeps_saved_state",
        true,
        cx,
    );
}

/// A vault this account never opened has no local writer scope, and creating
/// one needs space. That check is not skipped: the note is shown, and the
/// status line says why the vault did not load, beside Retry.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue4232_a_vault_without_a_writer_scope_says_why_it_did_not_load(cx: &mut TestAppContext) {
    full_disk_start(
        "reader_startup::tests::issue4232_a_vault_without_a_writer_scope_says_why_it_did_not_load",
        false,
        cx,
    );
}

#[cfg(target_os = "linux")]
fn full_disk_start(test: &str, known_vault: bool, cx: &mut TestAppContext) {
    use gpui_component::{Root, WindowExt as _};
    use okilum_shell_platform::full_disk::{directory, in_child, snapshot, FullDisk};
    if !in_child(test) {
        return;
    }
    let fixture = directory();
    let state = fixture.path().join("state");
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    for note in ["first.md", "second.md"] {
        std::fs::write(root.join(note), format!("# {note}\n")).unwrap();
    }
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1, "roots": [&root],
            "notes": ["second.md"], "single_file": [false]}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        state.join("reader-ui.json"),
        serde_json::json!({ "version": 1, "toolbar_labels": true }).to_string(),
    )
    .unwrap();
    ReadingHistory::record_usable_document(&state, &root, "first.md").unwrap();
    if known_vault {
        // Any earlier open of the vault registered its scope.
        okilum_write_authority::Authority::for_root(&root).unwrap();
    }
    let before = (snapshot(&state), snapshot(&root));

    let disk = FullDisk::fill();
    cx.update(|cx| {
        harness::test_init(cx);
        okilum_shell_platform::startup_failure::install_unsaved_notice(cx);
        harness::install_open(cx);
        harness::install_ui_state(&state, cx);
        harness::install_open_windows(state.clone(), cx);
        harness::launch_with_state(state.clone(), Some(fixture.path().join("cache")), cx);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..60 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
        }
    };
    settle(cx);
    cx.update(|cx| {
        let readers = harness::reader_snapshots(cx);
        assert_eq!(readers.len(), 1);
        assert!(readers[0].document_ready, "the note is shown");
        assert_eq!(readers[0].current_rel, "second.md");
        assert_eq!(readers[0].link_notice, None, "no notice per file");
        let phase = readers[0].load_phase.as_deref().expect("the load ended");
        if known_vault {
            assert_eq!(phase, "Ready");
            assert!(readers[0].inventory_scanned, "the whole vault is listed");
        } else {
            // Without OKILUM_FULL_DISK_VOLUME the refusal is a file size limit.
            assert!(
                [
                    "Can’t prepare this vault: the disk is full",
                    "Can’t prepare this vault: unexpected error"
                ]
                .contains(&phase),
                "{phase}"
            );
        }
        let window = cx.windows()[0].downcast::<Root>().unwrap();
        let notices = window.update(cx, |_, window, cx| window.notifications(cx).len());
        assert_eq!(notices.unwrap(), 1);
    });
    let after = (snapshot(&state), snapshot(&root));
    assert_eq!(after, before, "saved state or notes changed");

    disk.free();
    cx.update(|cx| {
        okilum_shell_kit::reader_ui_state::set_shortcut_toast(true, cx);
        okilum_shell_kit::reader_ui_state::flush(cx);
    });
    settle(cx);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.join("reader-ui.json")).unwrap()).unwrap();
    assert_eq!(saved["toolbar_labels"], true);
    assert_eq!(saved["shortcut_toast"], true);
}

/// #4009: the saved window cannot be created, and the start screen comes only
/// after a slow look at the known vaults. The launch waits for it. When the
/// start screen fails too, nothing is left and the launch ends.
#[cfg(target_os = "linux")]
#[test]
fn issue4009_a_launch_waits_for_its_slow_start_screen() {
    use okilum_shell_platform::{first_window, platform::text_platform};
    use std::time::Duration;
    const CHILD: &str = "OKILUM_ISSUE4009_FAILING_WINDOWS";
    if let Ok(failing) = std::env::var(CHILD) {
        let fixture = tempfile::tempdir().unwrap();
        let (state, _) = issue4240_session(&fixture.path().canonicalize().unwrap());
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(40));
            std::process::exit(77);
        });
        first_window::guard(None);
        first_window::fail_next_windows(failing.parse().unwrap());
        okilum_shell_viewers::reader_startup_data::FALLBACK_DELAY_MS
            .store(2500, std::sync::atomic::Ordering::SeqCst);
        text_platform::application().run(move |cx| {
            harness::test_init(cx);
            harness::install_open(cx);
            harness::install_ui_state(&state, cx);
            harness::install_open_windows(state.clone(), cx);
            harness::set_test_session_directory(state.clone(), cx);
            harness::launch_with_state(state.clone(), Some(state.join("cache")), cx);
            cx.spawn(async move |cx| {
                while cx.update(|cx| cx.windows().is_empty()) {
                    cx.background_executor()
                        .timer(Duration::from_millis(20))
                        .await;
                }
                std::process::exit(0);
            })
            .detach();
        });
        return;
    }
    // Both saved windows fail; the third one is the fallback.
    for (failing, code) in [("2", 0), ("9", first_window::EXIT)] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "reader_startup::tests::issue4009_a_launch_waits_for_its_slow_start_screen",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, failing)
            .env("GPUI_HEADLESS", "1")
            // No tool that could show a message on this desktop.
            .env("PATH", "/nonexistent")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{failing}: {text}");
        assert!(text.contains("Cannot reopen"), "control: {text}");
    }
}
