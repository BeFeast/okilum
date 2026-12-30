use ::core::prelude::v1::test;
use gpui::{point, px, size, Modifiers, TestAppContext, VisualTestContext};
use okilum_shell::reader_title_nav_fixture::{
    contexts, disambiguate, in_folder, location, reader_sidebar, switcher_face, Entry, Menu, Scope,
    TitleNavReader,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[test]
fn the_switcher_names_projects_or_the_active_project() {
    let (label, _, tip) = switcher_face(None);
    assert_eq!((label.as_ref(), tip), ("Projects", "Projects"));
    let project = okilum_t3::projects::Project {
        folder: "vault/Dev/Areas/okilum".into(),
        name: "okilum".into(),
        kind: okilum_t3::projects::Kind::Code,
        environment: None,
        manager_project: None,
        manager: okilum_t3::projects::Manager::NotStarted,
        appearance: Default::default(),
    };
    let (label, _, tip) = switcher_face(Some(&project));
    assert_eq!((label.as_ref(), tip), ("okilum", "Switch or leave project"));
}

#[test]
fn project_prefix_and_parent_location() {
    assert!(in_folder("Dev/App/plan.md", "Dev/App"));
    assert!(in_folder("Dev/App", "Dev/App"), "a pinned project folder");
    assert!(
        !in_folder("Dev/Apps/plan.md", "Dev/App"),
        "a sibling prefix"
    );
    assert!(!in_folder("Other/far.md", "Dev/App"));
    assert!(in_folder("Other/far.md", ""), "the whole vault");
    assert_eq!(
        location("Dev/App/design/rules.md", "Dev/App").as_deref(),
        Some("design")
    );
    assert_eq!(location("Dev/App/plan.md", "Dev/App"), None);
    assert_eq!(location("Dev/App/plan.md", "").as_deref(), Some("App"));
    assert_eq!(location("note.md", ""), None);
}

fn some(labels: &[&str]) -> Vec<Option<String>> {
    labels
        .iter()
        .map(|label| Some((*label).to_owned()))
        .collect()
}

#[test]
fn unique_names_keep_the_parent_folder_label() {
    let rows = [
        ("plan", "Dev/App/plan.md"),
        ("rules", "Dev/App/design/rules.md"),
        ("note", "note.md"),
    ];
    assert_eq!(
        contexts(&rows, ""),
        vec![Some("App".into()), Some("design".into()), None]
    );
    assert_eq!(
        contexts(&rows[..2], "Dev/App"),
        vec![None, Some("design".into())]
    );
}

#[test]
fn colliding_names_get_the_shortest_distinguishing_suffix() {
    // One folder level apart.
    let rows = [
        ("state", "karaoke/assistant/state.md"),
        ("state", "ok-player/assistant/state.md"),
        ("state", "okilum/assistant/state.md"),
        ("plan", "karaoke/plan.md"),
    ];
    assert_eq!(
        contexts(&rows, ""),
        some(&[
            "karaoke/assistant",
            "ok-player/assistant",
            "okilum/assistant",
            "karaoke"
        ])
    );
    // Three levels apart: only the outermost folders differ.
    let deep = [
        ("state", "a/x/assistant/state.md"),
        ("state", "b/x/assistant/state.md"),
    ];
    assert_eq!(
        contexts(&deep, ""),
        some(&["a/x/assistant", "b/x/assistant"])
    );
    // Depth is per row: a folder name no other row has stays short.
    let mixed = [
        ("state", "a/assistant/state.md"),
        ("state", "b/assistant/state.md"),
        ("state", "c/other/state.md"),
    ];
    assert_eq!(
        contexts(&mixed, ""),
        some(&["a/assistant", "b/assistant", "other"])
    );
    // Depth 2 for the pair, and a row with a shorter path keeps its own.
    let uneven = [
        ("state", "assistant/state.md"),
        ("state", "c/x/assistant/state.md"),
        ("state", "d/x/assistant/state.md"),
    ];
    assert_eq!(
        contexts(&uneven, ""),
        some(&["assistant", "c/x/assistant", "d/x/assistant"])
    );
}

#[test]
fn collisions_are_told_apart_inside_the_menus_scope() {
    let rows = [
        ("state", "Dev/App/a/assistant/state.md"),
        ("state", "Dev/App/b/assistant/state.md"),
    ];
    assert_eq!(
        contexts(&rows, "Dev/App"),
        some(&["a/assistant", "b/assistant"])
    );
}

#[test]
fn a_note_at_the_scope_root_has_no_label_even_when_the_name_repeats() {
    let rows = [("state", "state.md"), ("state", "x/state.md")];
    assert_eq!(contexts(&rows, ""), vec![None, Some("x".to_owned())]);
    // Two root notes of one name are told apart by file name.
    let twins = [("State", "a.md"), ("State", "b.md")];
    assert_eq!(contexts(&twins, ""), some(&["a.md", "b.md"]));
}

#[test]
fn same_name_in_one_folder_ends_in_the_file_name_and_one_note_never_collides() {
    let rows = [("State", "p/a.md"), ("State", "p/b.md")];
    assert_eq!(contexts(&rows, ""), some(&["p/a.md", "p/b.md"]));
    // The same note listed twice (Pinned and Recent rows) is not a collision.
    let twice = [("state", "p/state.md"), ("state", "p/state.md")];
    assert_eq!(contexts(&twice, ""), some(&["p", "p"]));
}

#[test]
fn disambiguating_entries_rewrites_only_colliding_locations() {
    let entry = |path: &str, label: &str| Entry {
        vault_root: None,
        path: path.into(),
        label: label.into(),
        location: location(path, ""),
        ..Entry::default()
    };
    let mut entries = vec![
        entry("a/assistant/state.md", "state"),
        entry("b/assistant/state.md", "state"),
        entry("a/assistant/plan.md", "plan"),
    ];
    disambiguate(&mut entries, "");
    let locations: Vec<_> = entries.iter().map(|e| e.location.as_deref()).collect();
    assert_eq!(
        locations,
        [Some("a/assistant"), Some("b/assistant"), Some("assistant")]
    );
}

/// Opens `vault` on `note.md` at a desktop width, with keys bound.
fn open_reader<'a>(
    cx: &'a mut TestAppContext,
    fixture: &Path,
    vault: &Path,
) -> (TitleNavReader, &'a mut VisualTestContext) {
    TitleNavReader::open(cx, fixture, vault)
}

fn write_project(vault: &Path, folder: &str) {
    std::fs::create_dir_all(vault.join(folder).join("ops")).unwrap();
    std::fs::write(
        vault.join(folder).join("ops/project.yaml"),
        "kind: knowledge\n",
    )
    .unwrap();
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    // Cached views replay interaction state, but GPUI does not replay debug
    // selectors. Rebuild the selector map before asserting the target bounds.
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} rendered"));
    visual.simulate_click(bounds.center(), Modifiers::none());
    visual.run_until_parked();
}

#[gpui::test]
fn everywhere_stays_global_while_pinned_remembers_the_project_scope(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    write_project(&vault, "Dev/Areas/App");
    for (path, body) in [
        ("note.md", "# Retained note\n"),
        ("Dev/Areas/App/plan.md", "# Plan\n"),
        ("Dev/Areas/App/design/rules.md", "# Rules\n"),
        ("Other/far.md", "# Far\n"),
        ("@Private/hidden.md", "# Hidden\n"),
    ] {
        std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
        std::fs::write(vault.join(path), body).unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    let now = reader_sidebar::now();
    reader.set_recent_and_pinned(
        visual,
        vec![
            ("Dev/Areas/App/design/rules.md".into(), now - 60),
            ("Other/far.md".into(), now - 120),
            ("@Private/hidden.md".into(), now - 150),
            ("Dev/Areas/App/plan.md".into(), now - 3_600),
        ],
        vec![
            "Other/far.md".into(),
            "Dev/Areas/App".into(),
            "@Private/hidden.md".into(),
        ],
    );
    visual.run_until_parked();

    // #3669/#3720: panel toggle, vault, Projects, Pinned, search, then
    // Everywhere at the right edge, just before Feedback.
    let order: Vec<_> = [
        "reader-notes",
        "title-vault",
        "title-switcher",
        "title-pinned",
        "sidebar-search",
        "title-recent",
        "reader-feedback",
    ]
    .iter()
    .map(|s| {
        visual
            .debug_bounds(s)
            .unwrap_or_else(|| panic!("{s}"))
            .left()
    })
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
    let (everywhere, feedback) = (
        visual.debug_bounds("title-recent").unwrap(),
        visual.debug_bounds("reader-feedback").unwrap(),
    );
    assert!(
        feedback.left() - everywhere.right() <= px(4.),
        "{everywhere:?} {feedback:?}"
    );
    assert!(visual.debug_bounds("leave-vault-project").is_none());
    assert!(visual.debug_bounds("sidebar-vault-title").is_none());

    // The vault: everything but hidden notes (#635), no scope switch.
    assert_eq!(reader.nav_scope(visual), None);
    assert_eq!(
        reader.nav_paths(visual, Menu::Recent),
        [
            "Dev/Areas/App/design/rules.md",
            "Other/far.md",
            "Dev/Areas/App/plan.md"
        ]
    );
    assert_eq!(
        reader.nav_paths(visual, Menu::Pinned),
        ["Other/far.md", "Dev/Areas/App"]
    );
    let pinned = reader.nav_entries(visual, Menu::Pinned, now);
    assert!(pinned[1].folder && !pinned[0].folder);
    assert_eq!(
        reader.nav_entries(visual, Menu::Recent, now)[0]
            .age
            .as_deref(),
        Some("1m")
    );
    click(visual, "title-recent");
    assert!(visual.debug_bounds("recent-gallery-overlay").is_some());
    assert!(visual.debug_bounds("recent-gallery-card-2").is_some());
    assert!(visual.debug_bounds("recent-gallery-card-3").is_none());
    assert!(visual.debug_bounds("title-nav-scope-project").is_none());
    assert!(
        visual
            .debug_bounds("recent-gallery-scope-project")
            .is_none(),
        "no scope switch outside a project"
    );
    let (trigger, menu) = (
        visual.debug_bounds("title-recent").unwrap(),
        visual.debug_bounds("recent-gallery-overlay").unwrap(),
    );
    assert!(menu.top() >= trigger.bottom());
    let viewport = visual.update(|window, _| window.viewport_size());
    assert!(menu.left() >= px(0.) && menu.right() <= viewport.width);
    assert!(menu.size.width <= px(800.));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-gallery-overlay").is_none());
    assert_eq!(reader.title_nav_menu(visual), None);

    // ⌘K from an open menu replaces it, so Escape then closes the palette
    // instead of a menu drawn over it.
    click(visual, "title-recent");
    visual.simulate_keystrokes("ctrl-k");
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-gallery-overlay").is_none());
    assert!(reader.quick_open_open(visual));
    assert_eq!(reader.title_nav_menu(visual), None);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.quick_open_open(visual));

    // A project: its notes by default.
    let project = okilum_t3::projects::Project::read(&vault.join("Dev/Areas/App")).unwrap();
    reader.enter_vault_project(visual, project.clone());
    visual.run_until_parked();
    assert_eq!(reader.nav_scope(visual), Some(Scope::Project));
    assert_eq!(
        reader.nav_paths(visual, Menu::Recent),
        ["Dev/Areas/App/design/rules.md", "Dev/Areas/App/plan.md"]
    );
    let entries = reader.nav_entries(visual, Menu::Recent, now);
    assert_eq!(entries[0].location.as_deref(), Some("design"));
    assert_eq!(entries[1].location, None);
    assert_eq!(reader.nav_paths(visual, Menu::Pinned), ["Dev/Areas/App"]);
    click(visual, "title-pinned");
    assert!(visual.debug_bounds("title-nav-pinned").is_some());
    assert!(visual.debug_bounds("title-nav-entry-0").is_some());
    assert!(visual.debug_bounds("title-nav-entry-1").is_none());
    // Another trigger switches menus in one click.
    click(visual, "title-recent");
    assert!(visual.debug_bounds("title-nav-pinned").is_none());
    assert!(visual.debug_bounds("recent-gallery-overlay").is_some());

    assert!(visual.debug_bounds("recent-gallery-card-2").is_some());
    assert!(visual
        .debug_bounds("recent-gallery-scope-project")
        .is_none());
    assert_eq!(reader.nav_scope(visual), Some(Scope::Project));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // Pinned retains and persists its project/vault scope control.
    click(visual, "title-pinned");
    click(visual, "title-nav-scope-vault");
    assert!(visual.debug_bounds("title-nav-pinned").is_some());
    assert!(visual.debug_bounds("title-nav-entry-1").is_some());
    assert_eq!(reader.nav_scope(visual), Some(Scope::Vault));
    let saved = reader.sidebar_path(visual).unwrap();
    visual.run_until_parked();
    assert!(reader_sidebar::State::load(&saved)
        .nav_all_vault
        .contains("Dev/Areas/App"));
    click(visual, "title-recent");
    assert!(visual.debug_bounds("title-nav-pinned").is_none());
    assert!(visual.debug_bounds("recent-gallery-card-2").is_some());
    // Gallery search and arrows retain exact file identity; highlight alone
    // never opens a note, and Enter closes the overlay after navigation.
    visual.simulate_keystrokes("right enter");
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "Other/far.md");
    assert!(!reader.recent_switcher_open(visual));
    assert_eq!(reader.title_nav_menu(visual), None);

    // Leaving drops the scope; re-entering remembers All vault.
    reader.leave_vault_project(visual);
    visual.run_until_parked();
    assert_eq!(reader.nav_scope(visual), None);
    reader.enter_vault_project(visual, project);
    visual.run_until_parked();
    assert_eq!(reader.nav_scope(visual), Some(Scope::Vault));
    reader.set_nav_scope(visual, Scope::Project);
    assert_eq!(reader.nav_scope(visual), Some(Scope::Project));
    assert!(reader.nav_all_vault_empty(visual));
    // Show hidden files brings hidden notes back, as in the tree.
    reader.set_nav_scope(visual, Scope::Vault);
    reader.toggle_hidden_files(visual);
    assert!(reader
        .nav_paths(visual, Menu::Recent)
        .contains(&"@Private/hidden.md".to_owned()));
}

#[gpui::test]
fn recent_gallery_shows_cards_beyond_the_old_list_cap_and_narrow_windows_keep_glyphs(
    cx: &mut TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
    let total = 43;
    for i in 0..total {
        std::fs::write(vault.join(format!("n{i}.md")), format!("# N{i}\n")).unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    let now = reader_sidebar::now();
    reader.set_recent(
        visual,
        (0..total)
            .map(|i| (format!("n{i}.md"), now - i as u64))
            .collect(),
    );
    visual.run_until_parked();
    let wide = visual.debug_bounds("title-recent").unwrap();
    click(visual, "title-recent");
    // #2329 replaces the trimmed list/Show all footer with at most 40 cards.
    // Prove both the inventory bound and an actual card beyond the old list cap.
    let expected = (0..40).map(|i| format!("n{i}.md")).collect::<Vec<_>>();
    assert_eq!(reader.gallery_paths(visual), expected);
    assert!(visual.debug_bounds("title-nav-show-all").is_none());
    visual.simulate_input("n39.md");
    visual.run_until_parked();
    assert_eq!(
        reader.current_rel(visual),
        "note.md",
        "search alone is not navigation"
    );
    assert_eq!(reader.gallery_selection(visual).as_deref(), Some("n39.md"));
    click(visual, "recent-gallery-card-39");
    assert_eq!(reader.current_rel(visual), "n39.md");
    assert!(!reader.recent_switcher_open(visual));
    click(visual, "title-recent");
    assert!(visual.debug_bounds("recent-gallery-overlay").is_some());
    // An outside press closes the menu.
    // The gallery covers the document center; choose a real point outside it.
    visual.simulate_click(point(px(10.), px(850.)), Modifiers::none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-gallery-overlay").is_none());

    visual.simulate_resize(size(px(800.), px(900.)));
    visual.run_until_parked();
    let narrow = visual
        .debug_bounds("title-recent")
        .expect("still reachable");
    assert!(
        narrow.size.width < wide.size.width && narrow.size.width <= px(28.5),
        "glyph only: {narrow:?} vs {wide:?}"
    );
    assert!(visual.debug_bounds("title-pinned").is_some());
}

#[gpui::test]
fn the_switcher_opens_the_shared_picker_enters_and_leaves(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    for folder in ["Dev/Areas/App", "Music/Areas/Studio"] {
        write_project(&vault, folder);
        std::fs::write(vault.join(folder).join("note.md"), "# Project note\n").unwrap();
    }
    std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    reader.fixture_t3_projects(
        visual,
        &[("App", "Dev/Areas/App"), ("Studio", "Music/Areas/Studio")],
    );
    let tree_before = reader.tree_row_paths(visual);

    // #1519: outside a project the switcher says «Projects», never the
    // vault's name (that lives in the sidebar header).
    assert_eq!(reader.switcher_label(visual), "Projects");
    click(visual, "title-switcher");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let switcher = visual.debug_bounds("title-switcher").unwrap();
    let picker = visual
        .debug_bounds("projects-picker")
        .expect("the shared picker opens from the switcher");
    assert!(
        (picker.left() - switcher.left()).abs() < px(1.) && picker.top() >= switcher.bottom(),
        "left-aligned below the switcher: {picker:?} {switcher:?}"
    );
    assert!(
        visual.debug_bounds("projects-picker-leave").is_none(),
        "nothing to leave outside a project"
    );
    // A second press on the switcher closes it.
    click(visual, "title-switcher");
    assert!(visual.debug_bounds("projects-picker").is_none());
    assert!(!reader.switcher_open(visual));

    // Choose a project: it enters through the existing pipeline.
    click(visual, "title-switcher");
    click(visual, "project-choice-1");
    assert_eq!(
        reader.active_project_folder(visual).unwrap(),
        vault.join("Dev/Areas/App")
    );
    assert!(!reader.switcher_open(visual));
    assert_eq!(reader.recent_t3_projects(visual), ["App"]);
    assert!(reader.viewing_t3_dashboard(visual));
    assert_eq!(reader.tree_scope(visual), "");
    assert_eq!(reader.tree_row_paths(visual), tree_before);
    // As in `click`: cached views do not replay debug selectors.
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(visual.debug_bounds("projects-picker").is_none());
    assert!(visual.debug_bounds("reader-files").is_none());
    assert!(visual.debug_bounds("title-vault").is_some());
    assert!(visual.debug_bounds("sidebar-tree-body").is_none());
    assert_eq!(
        reader.switcher_label(visual),
        "App",
        "inside a project: its name"
    );

    // Switch straight to another project from the same menu.
    click(visual, "title-switcher");
    // The 01.12 popover lists each project once: no Recent group repeats it.
    let (group_labels, project_names) = reader.switcher_group_labels_and_project_names(visual);
    assert!(group_labels.iter().all(|label| label != "Recent"));
    assert!(project_names.iter().any(|name| name == "App"));
    visual.simulate_input("studio");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(
        reader.active_project_folder(visual).unwrap(),
        vault.join("Music/Areas/Studio")
    );
    assert_eq!(reader.recent_t3_projects(visual), ["Studio", "App"]);
    assert!(reader.viewing_t3_dashboard(visual));
    assert_eq!(reader.tree_row_paths(visual), tree_before);

    // Leave project sits at the foot of the same menu.
    click(visual, "title-switcher");
    click(visual, "projects-picker-leave");
    assert_eq!(
        reader.switcher_label(visual),
        "Projects",
        "left the project"
    );
    assert!(reader.active_project_folder(visual).is_none());
    assert!(!reader.switcher_open(visual));
    assert_eq!(reader.tree_row_paths(visual), tree_before);
    assert!(visual.debug_bounds("projects-picker").is_none());
    // Esc closes the switcher too.
    click(visual, "title-switcher");
    assert!(visual.debug_bounds("projects-picker").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.switcher_open(visual));
    // ⌘K from the open switcher replaces it with the palette.
    click(visual, "title-switcher");
    visual.simulate_keystrokes("ctrl-k");
    visual.run_until_parked();
    assert!(visual.debug_bounds("projects-picker").is_none());
    assert!(reader.quick_open_open(visual) && !reader.switcher_open(visual));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.quick_open_open(visual));
}

/// #2329: Recent uses a search-focused gallery. Control release/Tab must not
/// start or commit the independent MRU gesture behind it; arrows select cards.
#[gpui::test]
fn recent_gallery_arrows_wrap_without_starting_the_ctrl_tab_switcher(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
    for name in ["a", "b", "c"] {
        std::fs::write(vault.join(format!("{name}.md")), format!("# {name}\n")).unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    let now = reader_sidebar::now();
    reader.set_recent(
        visual,
        vec![
            ("a.md".into(), now - 60),
            ("b.md".into(), now - 120),
            ("c.md".into(), now - 180),
        ],
    );
    visual.run_until_parked();
    click(visual, "title-recent");
    assert!(visual.debug_bounds("recent-gallery-overlay").is_some());
    let selected = |visual: &mut VisualTestContext| {
        assert_eq!(reader.title_nav_menu(visual), None);
        assert_eq!(
            reader.current_rel(visual),
            "note.md",
            "highlight is not navigation"
        );
        reader.gallery_selection(visual).unwrap()
    };
    assert_eq!(selected(visual), "a.md");
    visual.simulate_keystrokes("ctrl-tab");
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.executor().advance_clock(Duration::from_millis(150));
    visual.run_until_parked();
    assert_eq!(selected(visual), "a.md");
    assert!(visual.debug_bounds("recent-switcher").is_none());
    for expected in ["b.md", "c.md", "a.md"] {
        visual.simulate_keystrokes("right");
        visual.run_until_parked();
        assert_eq!(
            selected(visual),
            expected,
            "arrows wrap across gallery cards"
        );
    }
    visual.simulate_keystrokes("left left enter");
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "b.md");
    assert!(!reader.recent_switcher_open(visual));
    assert!(visual.debug_bounds("recent-gallery-overlay").is_none());
    click(visual, "title-recent");
    visual.simulate_keystrokes("right escape");
    visual.run_until_parked();
    assert!(!reader.recent_switcher_open(visual));
    assert_eq!(reader.current_rel(visual), "b.md");

    // Closed menu: ⌃Tab is the recent switcher, as before.
    reader.focus_window(visual);
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-tab");
    visual.run_until_parked();
    assert!(reader.recent_switcher_open(visual));
    assert_eq!(reader.title_nav_menu(visual), None);
    visual.simulate_keystrokes("ctrl-escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-switcher").is_none());
}

#[gpui::test]
fn issue2847_underscore_notes_remain_in_recent_pinned_and_inbox(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    let paths = [
        "note.md",
        "_Private/x.md",
        "Legacy/_index.md",
        "_Assets/Templates/Old.md",
        "_AgentContract.md",
        "@Private/y.md",
    ];
    for path in paths {
        std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
        std::fs::write(vault.join(path), "# Ordinary fixture\n").unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    let now = reader_sidebar::now();
    reader.assert_underscore_notes_visibility(visual, &paths, now);
}

#[gpui::test]
fn forty_older_vault_rows_do_not_hide_a_newer_archive_shortcut(cx: &mut TestAppContext) {
    // #3752: the Recent gallery caps its rows only after merging every source.
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("note.md"), "# Note\n").unwrap();
    for n in 0..40 {
        std::fs::write(vault.join(format!("{n}.md")), "# Old\n").unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    let (now, archive) = (reader_sidebar::now(), fixture.path().join("archive"));
    let mut recent: Vec<_> = (0..40)
        .map(|n| (format!("{n}.md"), now - 3_600 - n))
        .collect();
    recent.push(("note.md".into(), 0));
    reader.set_recent(visual, recent);
    reader.set_archive_shortcuts(
        visual,
        reader_sidebar::cutover::ArchiveShortcuts {
            root: archive.clone(),
            vault_id: "archive".into(),
            recent: vec![("moved.md".into(), now - 60)],
            pinned: Vec::new(),
        },
    );
    let entries = reader.recent_gallery_entries(visual);
    assert_eq!(entries.len(), 40, "{entries:?}");
    assert_eq!(entries[0].path, archive.join("moved.md").to_string_lossy());
    assert_eq!(
        (entries[1].path.as_str(), entries[39].path.as_str()),
        ("0.md", "38.md")
    );
    // A placeholder time 0 is unknown, as in outside rows.
    let rows = reader.nav_entries(visual, Menu::Recent, now);
    let note = rows.iter().find(|row| row.path == "note.md").unwrap();
    assert_eq!((note.at, note.age.as_deref()), (None, None));
}

#[gpui::test]
fn a_newer_standalone_open_lifts_its_current_vault_row(cx: &mut TestAppContext) {
    // #3752: sub/note.md read in this vault at 100, another vault's note at
    // 200, then sub/note.md opened on its own at 300.
    let fixture = tempfile::tempdir().unwrap();
    let (vault, other) = (fixture.path().join("vault"), fixture.path().join("other"));
    for (dir, file) in [
        (&vault, "note.md"),
        (&vault, "sub/note.md"),
        (&other, "far.md"),
    ] {
        std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        std::fs::write(dir.join(file), "# Title\n").unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    let root = reader.vault_root(visual);
    let record = |root: &Path, path: &str, at: u64, single_file: bool| serde_json::json!({"root": root, "path": path, "at": at, "single_file": single_file});
    let history = serde_json::json!({"schema": 1, "recent_documents": [
        record(&root.join("sub"), "note.md", 300, true),
        record(&other, "far.md", 200, false),
        record(&root, "sub/note.md", 100, false),
    ]});
    let state = fixture.path().join("state/update-session.json");
    std::fs::write(state, history.to_string()).unwrap();
    reader.set_recent(visual, vec![("sub/note.md".into(), 100)]);
    reader.toggle_recent_gallery(visual);
    visual.run_until_parked();
    let entries = reader.recent_gallery_entries(visual);
    let rows: Vec<_> = entries
        .iter()
        .map(|row| (row.path.as_str(), row.at))
        .collect();
    let far = other.join("far.md").to_string_lossy().into_owned();
    assert_eq!(
        rows,
        [("sub/note.md", Some(300)), (far.as_str(), Some(200))]
    );
}

/// #4003: the pin button on a folder row pins the folder, and choosing the
/// pinned folder in the title-bar Pinned menu reveals, selects and expands
/// it in the tree. Before the fix the tester (Windows) saw neither work.
#[gpui::test]
fn folder_pin_button_pins_and_the_pinned_folder_opens_in_the_tree(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    for (path, body) in [
        ("note.md", "# Note\n"),
        ("Work/Projects/plan.md", "# Plan\n"),
        ("Work/todo.md", "# Todo\n"),
        ("Other/far.md", "# Far\n"),
    ] {
        std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
        std::fs::write(vault.join(path), body).unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    reader.show_tree(visual);
    visual.run_until_parked();
    let rows = reader.tree_row_paths(visual);
    assert!(rows.iter().any(|r| r == "Work"), "{rows:?}");
    // Top-level folders head the tree without a pin button; open Work to
    // reach a nested folder row.
    if !rows.iter().any(|r| r == "Work/Projects") {
        click(visual, "folder-disclosure-Work");
    }
    let rows = reader.tree_row_paths(visual);
    assert!(rows.iter().any(|r| r == "Work/Projects"), "{rows:?}");
    assert!(
        !reader.is_pinned(visual, "Work/Projects"),
        "control: nothing pinned"
    );

    // The pin button on the folder row toggles its pin.
    click(visual, "pin-tree-row-Work/Projects");
    assert!(
        reader.is_pinned(visual, "Work/Projects"),
        "the folder pin button pins Work/Projects"
    );
    assert_eq!(reader.nav_paths(visual, Menu::Pinned), ["Work/Projects"]);
    assert!(reader.nav_entries(visual, Menu::Pinned, reader_sidebar::now())[0].folder);
    assert_eq!(
        reader.current_rel(visual),
        "note.md",
        "pinning opens nothing"
    );

    // Close Work again: choosing the pinned folder must open its parent,
    // then select and expand the folder itself.
    click(visual, "folder-disclosure-Work");
    let rows = reader.tree_row_paths(visual);
    assert!(!rows.iter().any(|r| r == "Work/Projects"), "{rows:?}");
    click(visual, "title-pinned");
    assert_eq!(reader.title_nav_menu(visual), Some(Menu::Pinned));
    click(visual, "title-nav-entry-0");
    assert_eq!(reader.title_nav_menu(visual), None, "the menu closes");
    assert_eq!(
        reader.tree_cursor(visual),
        Some(("Work/Projects".to_owned(), true)),
        "the pinned folder is selected and expanded in the tree"
    );
    let rows = reader.tree_row_paths(visual);
    assert!(
        rows.iter().any(|r| r == "Work/Projects/plan.md"),
        "{rows:?}"
    );

    // The button toggles back.
    click(visual, "pin-tree-row-Work/Projects");
    assert!(
        !reader.is_pinned(visual, "Work/Projects"),
        "a second click unpins"
    );
    assert!(reader.nav_paths(visual, Menu::Pinned).is_empty());
}

/// Whether `selector` is drawn on screen in a fresh frame: an auto-hidden
/// panel can keep its rows laid out beyond the window edge. Debug selectors
/// are `'static`; the few built here are leaked for the test's lifetime.
fn drawn(visual: &mut VisualTestContext, selector: &str) -> bool {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let viewport = visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        window.viewport_size()
    });
    visual
        .debug_bounds(selector)
        .is_some_and(|b| b.size.width > px(1.) && b.left() >= px(0.) && b.right() <= viewport.width)
}

/// #4170: in a tree long enough to scroll, the scrollbar overlays the rows'
/// right edge. The row's pin button stays clear of its track and clickable.
#[gpui::test]
fn the_pin_button_is_clickable_beside_the_tree_scrollbar(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    std::fs::create_dir_all(vault.join("Work")).unwrap();
    std::fs::write(vault.join("note.md"), "# Note\n").unwrap();
    for n in 10..90 {
        std::fs::write(vault.join(format!("Work/n{n}.md")), "# Row\n").unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    reader.show_tree(visual);
    visual.run_until_parked();
    let rows = reader.tree_row_paths(visual);
    if !rows.iter().any(|r| r == "Work/n10.md") {
        click(visual, "folder-disclosure-Work");
    }
    assert!(drawn(visual, "tree-row-Work/n12.md"));
    assert!(
        !drawn(visual, "tree-row-Work/n89.md"),
        "control: the tree overflows"
    );

    click(visual, "pin-tree-row-Work/n12.md");
    assert!(
        reader.is_pinned(visual, "Work/n12.md"),
        "the press reaches the pin button, not the scrollbar"
    );
    assert!(drawn(visual, "pin-tree-row-Work/n12.md"));
    let pin = visual.debug_bounds("pin-tree-row-Work/n12.md").unwrap();
    let body = visual.debug_bounds("sidebar-tree-body").unwrap();
    let track = body.right() - gpui_base::Scrollbar::width();
    assert!(
        pin.right() <= track,
        "{pin:?} overlaps the track at {track:?}"
    );

    // Control: the scrollbar is live on that edge and takes a press there.
    visual.simulate_click(
        point(body.right() - px(8.), body.bottom() - px(4.)),
        Modifiers::none(),
    );
    visual.run_until_parked();
    assert!(
        drawn(visual, "tree-row-Work/n89.md"),
        "a press on the track scrolls the tree"
    );
}

/// #4003: a pinned folder chosen while the left panel is hidden (closed, or
/// auto-hidden at the edge) brings the Folders tree back with the folder
/// drawn, selected and expanded; it never changes state out of sight.
#[gpui::test]
fn a_pinned_folder_shows_the_tree_when_the_left_panel_is_hidden(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    for (path, body) in [
        ("note.md", "# Note\n"),
        ("Work/Projects/plan.md", "# Plan\n"),
        ("Other/far.md", "# Far\n"),
    ] {
        std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
        std::fs::write(vault.join(path), body).unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    reader.toggle_pin(visual, "Work/Projects");
    reader.toggle_pin(visual, "Other");
    visual.run_until_parked();
    assert_eq!(
        reader.nav_paths(visual, Menu::Pinned),
        ["Work/Projects", "Other"]
    );

    for (hide, index, folder, child) in [
        (
            "closed",
            "title-nav-entry-0",
            "Work/Projects",
            "Work/Projects/plan.md",
        ),
        ("auto-hidden", "title-nav-entry-1", "Other", "Other/far.md"),
    ] {
        if hide == "closed" {
            reader.hide_tree(visual);
        } else {
            reader.auto_hide_tree(visual, &fixture.path().join("ui-state"));
        }
        visual.run_until_parked();
        assert!(
            !reader.tree_shown_and_focused(visual).0,
            "control ({hide}): the tree is not shown"
        );
        assert!(
            !drawn(visual, &format!("tree-row-{folder}")),
            "control ({hide}): the tree is not drawn"
        );
        click(visual, "title-pinned");
        click(visual, index);
        assert_eq!(
            reader.tree_cursor(visual),
            Some((folder.to_owned(), true)),
            "{hide}: {folder} is selected and expanded"
        );
        assert!(
            drawn(visual, &format!("tree-row-{folder}")),
            "{hide}: choosing pinned {folder} shows it in the tree"
        );
        assert!(
            drawn(visual, &format!("tree-row-{child}")),
            "{hide}: {folder} is open"
        );
        assert_eq!(
            reader.tree_shown_and_focused(visual),
            (true, true),
            "{hide}: the tree is shown and has focus"
        );
    }
}

/// #4003: inside a vault project the left side has no folder browser, so a
/// pinned folder chosen there has to bring back the vault's Folders tree,
/// as Files does for the project's own folder.
#[gpui::test]
fn a_pinned_folder_chosen_inside_a_project_opens_the_tree(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    write_project(&vault, "Dev/Areas/App");
    for (path, body) in [
        ("note.md", "# Note\n"),
        ("Dev/Areas/App/plan.md", "# Plan\n"),
        ("Dev/Areas/App/design/rules.md", "# Rules\n"),
    ] {
        std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
        std::fs::write(vault.join(path), body).unwrap();
    }
    let (reader, visual) = open_reader(cx, fixture.path(), &vault);
    reader.toggle_pin(visual, "Dev/Areas/App/design");
    let project = okilum_t3::projects::Project::read(&vault.join("Dev/Areas/App")).unwrap();
    reader.enter_vault_project(visual, project);
    visual.run_until_parked();
    assert_eq!(
        reader.nav_paths(visual, Menu::Pinned),
        ["Dev/Areas/App/design"]
    );
    assert!(
        !drawn(visual, "tree-row-Dev/Areas/App/design"),
        "control: no folder tree inside the project"
    );
    click(visual, "title-pinned");
    click(visual, "title-nav-entry-0");
    assert_eq!(
        reader.tree_cursor(visual),
        Some(("Dev/Areas/App/design".to_owned(), true))
    );
    assert!(
        drawn(visual, "tree-row-Dev/Areas/App/design"),
        "choosing the pinned folder shows it in the tree"
    );
    assert!(drawn(visual, "tree-row-Dev/Areas/App/design/rules.md"));
}

/// #4245: the saved sidebar state of a vault with three notes, two pinned.
struct SavedPins {
    fixture: tempfile::TempDir,
    vault: PathBuf,
    file: PathBuf,
}

impl SavedPins {
    fn new() -> Self {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        for note in ["note.md", "a.md", "b.md", "c.md", "d.md"] {
            std::fs::write(vault.join(note), format!("# {note}\n")).unwrap();
        }
        let vault = vault.canonicalize().unwrap();
        let file = reader_sidebar::State::path(&fixture.path().join("state"), &vault);
        let mut saved = reader_sidebar::State::default();
        saved.toggle_pin("a.md");
        saved.toggle_pin("b.md");
        saved.recent_projects = vec!["Work".into()];
        saved.save(&file).unwrap();
        Self {
            fixture,
            vault,
            file,
        }
    }

    fn kept(&self) -> PathBuf {
        self.fixture.path().join("kept.json")
    }

    /// A folder in its place cannot be read as a file by any user.
    fn fail(&self) {
        std::fs::rename(&self.file, self.kept()).unwrap();
        std::fs::create_dir(&self.file).unwrap();
    }

    fn return_access(&self) {
        std::fs::remove_dir(&self.file).unwrap();
        std::fs::rename(self.kept(), &self.file).unwrap();
    }

    fn open<'a>(&self, cx: &'a mut TestAppContext) -> (TitleNavReader, &'a mut VisualTestContext) {
        TitleNavReader::open(cx, self.fixture.path(), &self.vault)
    }

    fn pins(&self) -> Vec<String> {
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.file).unwrap()).unwrap();
        serde_json::from_value(saved["pinned"].clone()).unwrap()
    }
}

fn pass(visual: &mut VisualTestContext, seconds: u64) {
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(seconds));
    visual.run_until_parked();
}

#[gpui::test]
fn issue4245_a_failed_first_read_keeps_old_and_new_pins(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    saved.fail();
    let (reader, visual) = saved.open(cx);
    reader.toggle_pin(visual, "c.md");
    // Pinned again because it seemed lost, and then removed on purpose.
    reader.toggle_pin(visual, "a.md");
    reader.toggle_pin(visual, "a.md");
    visual.run_until_parked();
    assert!(saved.file.is_dir());

    saved.return_access();
    reader.toggle_pin(visual, "d.md");
    visual.run_until_parked();
    assert_eq!(saved.pins(), ["b.md", "c.md", "d.md"]);
    assert!(reader.is_pinned(visual, "b.md"), "shown in the window too");

    // Decided once: a pin removed later does not come back.
    reader.toggle_pin(visual, "b.md");
    reader.toggle_hidden_files(visual);
    pass(visual, 100);
    assert_eq!(saved.pins(), ["c.md", "d.md"]);
    visual.quit();
    assert_eq!(saved.pins(), ["c.md", "d.md"]);
}

#[gpui::test]
fn issue4245_saved_pins_return_without_another_action(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    saved.fail();
    let (reader, visual) = saved.open(cx);
    saved.return_access();
    pass(visual, 2);
    assert!(reader.is_pinned(visual, "a.md") && reader.is_pinned(visual, "b.md"));
    assert_eq!(saved.pins(), ["a.md", "b.md"]);
}

/// Every attempt failed; the file is readable again only when the app quits.
#[gpui::test]
fn issue4245_quit_makes_a_last_attempt(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    saved.fail();
    let (reader, visual) = saved.open(cx);
    reader.toggle_pin(visual, "c.md");
    for _ in 0..5 {
        pass(visual, 60);
    }
    saved.return_access();
    pass(visual, 600);
    assert_eq!(
        saved.pins(),
        ["a.md", "b.md"],
        "control: attempts are bounded"
    );
    visual.quit();
    assert_eq!(saved.pins(), ["a.md", "b.md", "c.md"]);
}

#[gpui::test]
fn issue4245_closing_the_window_makes_a_last_attempt(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    saved.fail();
    let (reader, visual) = saved.open(cx);
    reader.toggle_pin(visual, "c.md");
    for _ in 0..5 {
        pass(visual, 60);
    }
    saved.return_access();
    drop(reader);
    visual.update(|window, _| window.remove_window());
    pass(visual, 1);
    assert_eq!(saved.pins(), ["a.md", "b.md", "c.md"]);
}

/// Two starts in a row fail, the first one to its end.
#[gpui::test]
fn issue4245_a_second_failed_start_loses_nothing(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    let before = std::fs::read(&saved.file).unwrap();
    saved.fail();
    {
        let (reader, visual) = saved.open(cx);
        reader.toggle_pin(visual, "d.md");
        drop(reader);
        visual.update(|window, _| window.remove_window());
        pass(visual, 100);
    }
    assert_eq!(std::fs::read(saved.kept()).unwrap(), before);
    let (reader, visual) = saved.open(cx);
    reader.toggle_pin(visual, "c.md");
    visual.run_until_parked();
    assert!(saved.file.is_dir());
    saved.return_access();
    pass(visual, 2);
    assert_eq!(saved.pins(), ["a.md", "b.md", "c.md"]);
}

/// The state stays unreadable to the end: it is not replaced at all.
#[cfg(unix)]
#[gpui::test]
fn issue4245_a_state_that_stays_unreadable_is_not_replaced(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    // A link to itself fails for every user, yet a rename replaces it.
    std::fs::rename(&saved.file, saved.kept()).unwrap();
    std::os::unix::fs::symlink(&saved.file, &saved.file).unwrap();
    let (reader, visual) = saved.open(cx);
    reader.toggle_pin(visual, "c.md");
    pass(visual, 100);
    visual.quit();
    assert!(std::fs::symlink_metadata(&saved.file).unwrap().is_symlink());
    let directory = saved.file.parent().unwrap();
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
}

/// Controls: a readable state and a missing one are saved as before.
#[gpui::test]
fn issue4245_readable_and_missing_states_are_saved_as_before(cx: &mut TestAppContext) {
    let saved = SavedPins::new();
    {
        let (reader, visual) = saved.open(cx);
        assert!(reader.is_pinned(visual, "a.md"));
        reader.toggle_pin(visual, "a.md");
        reader.toggle_pin(visual, "c.md");
        visual.run_until_parked();
        assert_eq!(saved.pins(), ["b.md", "c.md"]);
        drop(reader);
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }
    std::fs::remove_file(&saved.file).unwrap();
    let (reader, visual) = saved.open(cx);
    reader.toggle_pin(visual, "d.md");
    visual.run_until_parked();
    assert_eq!(saved.pins(), ["d.md"]);
}

/// Whatever step the recovery has reached when the app quits, the pin of this
/// session is saved.
#[gpui::test]
fn issue4245_a_quit_at_any_step_of_the_recovery_keeps_the_pins(cx: &mut TestAppContext) {
    for steps in 0..12 {
        let mut cx = cx.new_app();
        let saved = SavedPins::new();
        saved.fail();
        let (reader, visual) = saved.open(&mut cx);
        saved.return_access();
        reader.toggle_pin(visual, "c.md");
        for _ in 0..steps {
            visual.executor().tick();
        }
        visual.quit();
        assert_eq!(saved.pins(), ["a.md", "b.md", "c.md"], "{steps} steps");
    }
}

/// The vault is left and opened again during another outage, with a recovery
/// of the first visit at any step. Its result is not the second visit's.
#[cfg(unix)]
#[gpui::test]
fn issue4245_a_late_recovery_is_not_taken_by_the_next_visit(cx: &mut TestAppContext) {
    for steps in 0..12 {
        let mut cx = cx.new_app();
        let saved = SavedPins::new();
        let other = saved.fixture.path().join("other");
        std::fs::create_dir(&other).unwrap();
        saved.fail();
        let (reader, visual) = saved.open(&mut cx);
        saved.return_access();
        reader.toggle_pin(visual, "c.md");
        for _ in 0..steps {
            visual.executor().tick();
        }
        // Unreadable again, although a rename would replace it.
        std::fs::remove_file(&saved.file).unwrap();
        std::os::unix::fs::symlink(&saved.file, &saved.file).unwrap();
        reader.switch_sidebar(visual, &other);
        reader.switch_sidebar(visual, &saved.vault);
        visual.run_until_parked();
        // Newer pins, saved elsewhere, are there when access returns.
        let mut newer = reader_sidebar::State::default();
        newer.toggle_pin("b.md");
        newer.toggle_pin("d.md");
        newer.save(&saved.kept()).unwrap();
        std::fs::remove_file(&saved.file).unwrap();
        std::fs::rename(saved.kept(), &saved.file).unwrap();
        reader.toggle_pin(visual, "note.md");
        for _ in 0..3 {
            pass(visual, 10);
        }
        assert_eq!(saved.pins(), ["b.md", "d.md", "note.md"], "{steps} steps");
    }
}

/// The sidebar was read, and then one save fails. The change stays pending
/// until `then` happens with the file readable again.
fn save_fails_once(
    cx: &mut TestAppContext,
    then: impl FnOnce(TitleNavReader, &mut VisualTestContext, &Path),
) {
    let saved = SavedPins::new();
    let other = saved.fixture.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let (reader, visual) = saved.open(cx);
    // Saves that belong to the start must not stand in for the retry.
    pass(visual, 100);
    saved.fail();
    reader.toggle_pin(visual, "a.md");
    reader.toggle_pin(visual, "c.md");
    visual.run_until_parked();
    assert!(saved.file.is_dir(), "control: the save was refused");
    saved.return_access();
    then(reader, visual, &other);
    visual.run_until_parked();
    assert_eq!(saved.pins(), ["b.md", "c.md"]);
}

#[gpui::test]
fn issue4245_a_failed_save_is_tried_again(cx: &mut TestAppContext) {
    save_fails_once(cx, |_, visual, _| pass(visual, 2));
}

#[gpui::test]
fn issue4245_a_failed_save_is_made_at_quit(cx: &mut TestAppContext) {
    save_fails_once(cx, |_, visual, _| visual.quit());
}

#[gpui::test]
fn issue4245_a_failed_save_is_made_when_the_window_closes(cx: &mut TestAppContext) {
    save_fails_once(cx, |reader, visual, _| {
        drop(reader);
        visual.update(|window, _| window.remove_window());
    });
}

#[gpui::test]
fn issue4245_a_failed_save_is_made_when_the_vault_is_left(cx: &mut TestAppContext) {
    save_fails_once(cx, |reader, visual, other| {
        reader.switch_sidebar(visual, other)
    });
}

/// Without a pending change the end of a session writes nothing: another
/// window may have saved newer pins.
#[gpui::test]
fn issue4245_a_session_without_a_pending_change_writes_nothing_at_its_end(cx: &mut TestAppContext) {
    for recovered in [false, true] {
        let mut cx = cx.new_app();
        let saved = SavedPins::new();
        if recovered {
            saved.fail();
        }
        let (reader, visual) = saved.open(&mut cx);
        if recovered {
            saved.return_access();
        }
        reader.toggle_pin(visual, "c.md");
        pass(visual, 100);
        assert_eq!(saved.pins(), ["a.md", "b.md", "c.md"]);
        let mut newer = reader_sidebar::State::default();
        newer.toggle_pin("d.md");
        newer.save(&saved.file).unwrap();
        let before = std::fs::read(&saved.file).unwrap();
        visual.quit();
        assert_eq!(std::fs::read(&saved.file).unwrap(), before, "{recovered}");
    }
}

/// Two windows of one vault: a save of the first one fails, and then the second
/// one saves a pin, or not. `then` ends the wait of the first one.
fn save_fails_beside_another_window(
    cx: &mut TestAppContext,
    then: impl Fn(TitleNavReader, &mut VisualTestContext),
) {
    for newer in [true, false] {
        let mut cx = cx.new_app();
        let saved = SavedPins::new();
        let (first, visual) = saved.open(&mut cx);
        {
            let (second, both) = saved.open(visual);
            pass(both, 100);
            saved.fail();
            first.toggle_pin(both, "c.md");
            both.run_until_parked();
            assert!(saved.file.is_dir(), "control: the save was refused");
            saved.return_access();
            if newer {
                second.toggle_pin(both, "d.md");
                both.run_until_parked();
                assert_eq!(saved.pins(), ["a.md", "b.md", "d.md"]);
            }
        }
        then(first, visual);
        visual.run_until_parked();
        let last = if newer { "d.md" } else { "c.md" };
        assert_eq!(saved.pins(), ["a.md", "b.md", last]);
    }
}

#[gpui::test]
fn issue4245_a_retry_does_not_undo_a_later_save_of_another_window(cx: &mut TestAppContext) {
    save_fails_beside_another_window(cx, |_, visual| pass(visual, 2));
}

#[gpui::test]
fn issue4245_a_closing_window_does_not_undo_a_later_save_of_another_window(
    cx: &mut TestAppContext,
) {
    save_fails_beside_another_window(cx, |reader, visual| {
        drop(reader);
        visual.update(|window, _| window.remove_window());
    });
}

/// A vault that was saved several times is left with nothing pending. A pin in
/// the next vault is pending all the same until it is saved.
fn pin_in_the_next_vault(
    cx: &mut TestAppContext,
    then: impl FnOnce(TitleNavReader, &mut VisualTestContext, &Path),
) {
    let saved = SavedPins::new();
    let other = saved.fixture.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let (reader, visual) = saved.open(cx);
    for pin in ["c.md", "d.md", "note.md"] {
        reader.toggle_pin(visual, pin);
        visual.run_until_parked();
    }
    pass(visual, 100);
    assert_eq!(saved.pins().len(), 5);
    reader.switch_sidebar(visual, &other);
    let file = reader.sidebar_path(visual).unwrap();
    then(reader, visual, &file);
    assert_eq!(reader_sidebar::State::load(&file).pinned, ["x.md"]);
    assert_eq!(saved.pins().len(), 5);
}

#[gpui::test]
fn issue4245_a_pin_in_the_next_vault_is_saved_at_quit(cx: &mut TestAppContext) {
    pin_in_the_next_vault(cx, |reader, visual, _| {
        reader.toggle_pin(visual, "x.md");
        visual.quit();
    });
}

#[gpui::test]
fn issue4245_a_failed_save_in_the_next_vault_is_made_when_the_window_closes(
    cx: &mut TestAppContext,
) {
    pin_in_the_next_vault(cx, |reader, visual, file| {
        std::fs::create_dir(file).unwrap();
        reader.toggle_pin(visual, "x.md");
        visual.run_until_parked();
        std::fs::remove_dir(file).unwrap();
        drop(reader);
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    });
}
