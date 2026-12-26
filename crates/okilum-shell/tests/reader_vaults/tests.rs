//! Mounted vault menu tests, moved from `okilum-shell/src/reader_vaults.rs`.
use ::core::prelude::v1::test;
use gpui::Modifiers;
use okilum_shell::reader_open_fixture::*;
use okilum_shell_kit::reader_history;

#[gpui::test]
fn name_menu_loads_missing_vault_and_remove_button_does_not_switch_or_touch_files(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let current = fixture.path().join("current");
    let missing = fixture.path().join("missing");
    std::fs::create_dir(&current).unwrap();
    let bytes = b"# Current\r\n";
    std::fs::write(current.join("note.md"), bytes).unwrap();
    reader_history::ReadingHistory::record_usable_document(&state, &missing, "offline.md").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        reader_ui_state::install(&state, cx);
    });
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(current.clone()),
            note: Some("note.md".into()),
            session_directory: Some(state.clone()),
            cache_base_override: Some(state.join("cache")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_visual(visual, |reader| reader.open_notes_panel());
    visual.run_until_parked();
    let title = visual.debug_bounds("title-vault").unwrap();
    visual.simulate_click(title.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("known-vault-0").is_some(),
        "positive control: current row loaded"
    );
    assert!(
        visual
            .debug_bounds("known-vault-status-1-Unavailable")
            .is_some(),
        "the absent vault is marked and remains listed"
    );
    let remove = visual.debug_bounds("known-vault-actions-1").unwrap();
    visual.simulate_click(remove.center(), Modifiers::default());
    visual.run_until_parked();
    let remove = visual.debug_bounds("remove-known-vault").unwrap();
    visual.simulate_click(remove.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("known-vault-1").is_none(),
        "successful removal updates the still-open menu"
    );
    assert!(
        visual.debug_bounds("known-vault-0").is_some(),
        "removal did not dismiss or switch the menu"
    );
    reader.read_with(visual, |reader, _| {
        assert_eq!(reader.vault_root(), current.canonicalize().unwrap());
        assert_eq!(reader.current_rel(), "note.md");
    });
    assert_eq!(
        reader_history::ReadingHistory::known_vault_roots(&state).unwrap(),
        [current.canonicalize().unwrap()]
    );
    assert!(!missing.exists());
    assert_eq!(std::fs::read(current.join("note.md")).unwrap(), bytes);
}

#[cfg(unix)]
#[gpui::test]
fn recent_hover_previews_inside_notes_only_and_click_opens(cx: &mut gpui::TestAppContext) {
    use okilum_shell_kit::reader_sidebar;
    use std::time::Duration;
    let fixture = tempfile::tempdir().unwrap();
    let (root, state) = (fixture.path().join("vault"), fixture.path().join("state"));
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("note.md"), "# Start\n").unwrap();
    std::fs::write(root.join("notes/long.md"), "# Long\n\nApples ripen.\n").unwrap();
    std::fs::write(fixture.path().join("secret.md"), "# outsidequartz\n").unwrap();
    std::os::unix::fs::symlink(fixture.path().join("secret.md"), root.join("Outside.md")).unwrap();
    cx.update(test_init);
    cx.update(|cx| reader_ui_state::install(&state, cx));
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("note.md".into()),
        session_directory: Some(state.clone()),
        cache_base_override: Some(state.join("cache")),
        ..Default::default()
    };
    let (reader, visual) = OpenReader::mount(cx, opts);
    visual.run_until_parked();
    reader.update_visual(visual, |reader| {
        let now = reader_sidebar::now();
        reader.set_recent(vec![
            ("notes/long.md".into(), now),
            ("Outside.md".into(), now - 60),
        ]);
        reader.open_notes_panel();
    });
    visual.run_until_parked();
    let title = visual.debug_bounds("title-vault").unwrap();
    visual.simulate_click(title.center(), Modifiers::default());
    visual.run_until_parked();
    let mut hover = |row: &'static str, shown: &str| {
        let row = visual.debug_bounds(row).expect("Recent row listed");
        visual.simulate_mouse_move(row.center(), None, Modifiers::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(150));
        visual.run_until_parked();
        assert!(visual.debug_bounds("recent-hover-card").is_some());
        let states = ["recent-hover-loading", "recent-hover-unavailable"];
        let found = states.map(|state| visual.debug_bounds(state).is_some());
        assert_eq!(found, states.map(|state| state == shown), "{shown}");
        row
    };
    let long = hover("recent-row-notes/long.md", "ready");
    hover("recent-row-Outside.md", "recent-hover-unavailable");
    visual.simulate_mouse_move(long.center(), None, Modifiers::default());
    visual.simulate_click(long.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("recent-hover-card").is_none(),
        "menu closed"
    );
    reader.read_with(visual, |reader, _| {
        assert_eq!(reader.current_rel(), "notes/long.md")
    });
}

#[gpui::test]
fn known_vault_click_reuses_destination_policy_and_keeps_vault_state_separate(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<_> = ["one", "two", "three"]
        .into_iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join(format!("{name}.md")), format!("# {name}")).unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(reader_history::TestSessionDirectory(state.clone()));
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_vault_open("current", cx);
        finish_open(
            Ok(Opts {
                vault: Some(roots[0].clone()),
                session_directory: Some(state.clone()),
                cache_base_override: Some(state.join("cache")),
                note: Some("one.md".into()),
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let reader = cx.update(|cx| readers(cx)[0].downgrade());
    let window = cx.update(|cx| reader.upgrade().unwrap().read(cx).reader_window());
    cx.update(|cx| open_known_vault(&reader, &roots[1], cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let reader = reader.upgrade().unwrap();
        let view = reader.read(cx);
        assert_eq!(
            cx.windows().len(),
            1,
            "current-window preference is respected"
        );
        assert_eq!(view.reader_window(), window);
        assert_eq!(view.vault_root(), roots[1]);
        assert_eq!(
            view.current_rel(),
            "two.md",
            "old vault note is not carried across"
        );
        assert!(view.document_ready());
        assert!(!view.single_file());
        assert!(view.index_dir().unwrap().starts_with(state.join("cache")));
    });
    cx.update(|cx| {
        reader_ui_state::set_vault_open("new", cx);
        open_known_vault(&reader, &roots[2], cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2, "new-window preference is respected");
    cx.update(|cx| {
        assert_eq!(reader.upgrade().unwrap().read(cx).vault_root(), roots[1]);
        let other = readers(cx)
            .into_iter()
            .find(|reader| reader.read(cx).vault_root() == roots[2])
            .unwrap();
        assert_eq!(other.read(cx).current_rel(), "three.md");
        // An already-open vault focuses it instead of creating another Reader.
        open_known_vault(&reader, &roots[2], cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2);
    cx.update(|cx| {
        reader_ui_state::set_vault_open("current", cx);
        open_vault_in_new_window(roots[1].clone(), state.clone(), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        3,
        "Settings explicitly opens another window despite the current-window preference"
    );
    cx.update(|cx| {
        assert_eq!(
            readers(cx)
                .iter()
                .filter(|reader| reader.read(cx).vault_root() == roots[1])
                .count(),
            2,
            "an existing vault is duplicated rather than just focused"
        );
    });
    for (root, name) in roots.iter().zip(["one", "two", "three"]) {
        assert_eq!(
            std::fs::read_to_string(root.join(format!("{name}.md"))).unwrap(),
            format!("# {name}")
        );
    }
}
