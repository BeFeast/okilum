use ::core::prelude::v1::test;
use gpui::{px, size, AppContext, Modifiers, TestAppContext, VisualTestContext};
#[cfg(windows)]
use gpui_component::Root;
use okilum_shell::project_fixture::{self as app, ProjectReader};
#[cfg(windows)]
use okilum_shell_project::project::ProjectView;
use okilum_shell_project::project::{fixture, ProjectSection};
use okilum_t3::chat::Conversation;
use std::sync::Arc;
use std::time::Duration;

// Deliberately outside cfg(native_manager): the old Windows MCP fallback must
// fail this regression instead of silently excluding its entire test module.
#[cfg(windows)]
#[gpui::test]
fn windows_manager_1788_uses_native_constructor(cx: &mut TestAppContext) {
    cx.update(app::test_init);
    let files = fixture::canonical_tempdir();
    cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let view = ProjectView::new(
                None,
                Some(files.path().join("state")),
                files.path().to_owned(),
                std::time::Instant::now(),
                window,
                cx,
            );
            assert!(
                cfg!(native_manager),
                "Windows must construct the shared native Manager, not the MCP fallback"
            );
            #[cfg(native_manager)]
            assert!(
                view.threads.enabled,
                "shipping constructor must select native"
            );
            view
        });
        Root::new(view, window, cx)
    });
}

/// Every regular file under `root` with its bytes, for "Help writes nothing" checks.
fn vault_files(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                files.push((path, bytes));
            }
        }
    }
    files.sort();
    files
}

#[gpui::test]
fn projects_help_opens_offline_from_the_projects_section_with_and_without_projects(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        app::test_init(cx);
        app::bind_keys(cx);
    });
    for with_project in [false, true] {
        let fixture = fixture::canonical_tempdir();
        let vault = fixture.path().join("vault");
        std::fs::create_dir_all(vault.join("Kitchen remodel/ops")).unwrap();
        std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
        if with_project {
            std::fs::write(
                vault.join("Kitchen remodel/ops/project.yaml"),
                "kind: knowledge\n",
            )
            .unwrap();
        }
        let before = vault_files(&vault);
        let (reader, visual) = ProjectReader::open(
            vault.clone(),
            "note.md",
            fixture.path().join("index"),
            fixture.path().join("state"),
            None,
            cx,
        );
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        reader.show_projects_section(visual);
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            reader.discovery_project_count(visual),
            usize::from(with_project),
            "positive control: the fixture is what the section shows"
        );
        assert!(visual.debug_bounds("projects-help-content").is_none());
        let section = visual
            .debug_bounds("app-section")
            .expect("section rendered");
        let picker = visual
            .debug_bounds("projects-picker")
            .expect("picker rendered");
        let entry = visual
            .debug_bounds("projects-help")
            .expect("contextual Projects Help entry");
        assert!(
            section.contains(&entry.center()) && entry.bottom() <= picker.top(),
            "Help sits in the section header above the picker: {entry:?} {picker:?}"
        );
        visual.simulate_click(entry.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("projects-help-content").is_some(),
            "a real click opens the written guide"
        );
        assert_eq!(visual.opened_url(), None, "reading Help opens no URL");
        assert_eq!(
            vault_files(&vault),
            before,
            "reading Help writes no vault file"
        );
    }
}

#[gpui::test]
fn projects_section_lists_t3_rows_and_leaves_vault_only_manifests_out(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        app::test_init(cx);
        app::bind_keys(cx);
    });
    let fixture = fixture::canonical_tempdir();
    let vault = fixture.path().join("vault");
    let grisaille_id = "b0728fed-73e6-45c2-9c61-a96f7df467f8";
    for (folder, manifest) in [
        ("Dev/Areas/App", "kind: knowledge\n".to_owned()),
        (
            "Dev/Areas/grisaille",
            format!(
                "slug: grisaille\nkind: code\nt3:\n  manager: {{thread_id: \"{grisaille_id}\"}}\n"
            ),
        ),
        ("Dev/Areas/intake", "kind: operating-area\n".to_owned()),
        ("Music/Areas/Broken", "kind: [code]\n".to_owned()),
    ] {
        std::fs::create_dir_all(vault.join(folder).join("ops")).unwrap();
        std::fs::write(vault.join(folder).join("ops/project.yaml"), manifest).unwrap();
        std::fs::write(vault.join(folder).join("note.md"), "# Project note\n").unwrap();
    }
    std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
    let (reader, visual) = ProjectReader::open(
        vault.clone(),
        "note.md",
        fixture.path().join("index"),
        fixture.path().join("state"),
        None,
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let show = |visual: &mut gpui::VisualTestContext| {
        reader.show_projects_section(visual);
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    reader.fixture_t3_projects(&[("App", "Dev/Areas/App")], visual);
    show(visual);
    let names = reader.discovery_project_names(visual);
    assert_eq!(names, ["App", "grisaille"], "intake is skipped quietly");
    assert_eq!(
        reader.discovery_project_manager(1, visual),
        okilum_t3::projects::Manager::Thread(grisaille_id.into()),
        "a plain T3 UUID is a valid manager id"
    );
    let errors = reader.discovery_errors(visual);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].0.ends_with("Music/Areas/Broken"));
    let section = visual
        .debug_bounds("app-section")
        .expect("section rendered");
    let picker = visual
        .debug_bounds("projects-picker")
        .expect("the shared picker is the Projects surface");
    assert!(picker.origin.x - section.origin.x < px(40.));
    assert!(visual.debug_bounds("project-choice-1").is_some());
    assert!(visual.debug_bounds("project-choice-2").is_none());
    assert!(visual.debug_bounds("project-problem-4").is_none());
    let entity = reader.picker(visual);
    entity.read_with(visual, |picker, _| {
        let groups = picker.model().groups();
        assert_eq!(groups[0].label, "Brain");
        assert_eq!(groups[0].count, 1);
        assert!(groups[0].problems.is_empty());
    });
    // Choosing a row enters through the existing pipeline and becomes recent.
    let app = visual.debug_bounds("project-choice-1").unwrap();
    visual.simulate_click(app.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert_eq!(
        reader.active_project_folder(visual).unwrap(),
        vault.join("Dev/Areas/App")
    );
    assert_eq!(reader.recent_t3_projects(visual), ["App"]);
    show(visual);
    // The 01.12 popover lists each project once: no Recent group repeats it.
    entity.read_with(visual, |picker, _| {
        let groups = picker.model().groups();
        assert!(groups.iter().all(|group| group.label != "Recent"));
        let rows: Vec<_> = groups
            .iter()
            .flat_map(|group| &group.rows)
            .filter(|row| row.project.name == "App")
            .collect();
        assert_eq!(rows.len(), 1, "App is listed once after it became recent");
    });
}

#[gpui::test]
fn projects_switch_without_narrowing_the_tree_or_writing_the_vault(cx: &mut TestAppContext) {
    cx.update(|cx| {
        app::test_init(cx);
        app::bind_keys(cx);
    });
    let fixture = fixture::canonical_tempdir();
    let vault = fixture.path().join("vault");
    for folder in ["Dev/Areas/App", "Music/Areas/Studio"] {
        std::fs::create_dir_all(vault.join(folder).join("ops")).unwrap();
        std::fs::write(
            vault.join(folder).join("ops/project.yaml"),
            "kind: knowledge\n",
        )
        .unwrap();
        std::fs::write(vault.join(folder).join("note.md"), "# Project note\n").unwrap();
    }
    std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
    for (name, source) in [
        (".okilum/board.toml", "title = 'Legacy board'\n"),
        (".okilum/board-local.toml", "cards = []\n"),
        ("ops/decisions/legacy.md", "# Legacy decision\n"),
    ] {
        let path = vault.join("Dev/Areas/App").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    let vault_before = vault_files(&vault);
    let (reader, visual) = ProjectReader::open(
        vault.clone(),
        "note.md",
        fixture.path().join("index"),
        fixture.path().join("state"),
        None,
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let before = reader.prepare_tree_snapshot("Dev", "note.md", visual);
    let projects = [("App", "Dev/Areas/App"), ("Studio", "Music/Areas/Studio")];
    reader.fixture_t3_projects(&projects, visual);
    for (id, folder) in projects {
        reader.enter_t3_project(id, visual);
        visual.run_until_parked();
        assert_eq!(
            reader.active_project_folder(visual).unwrap(),
            vault.join(folder)
        );
        assert!(reader.viewing_t3_dashboard(visual));
        assert_eq!(reader.tree_scope(visual), "");
        assert_eq!(reader.tree_rows(visual), before.0);
        assert_eq!(reader.current_rel(visual), "note.md");
        assert_eq!(reader.content_entity_id(visual), before.2);
    }
    reader.leave_vault_project(visual);
    visual.run_until_parked();
    assert!(reader.active_project_folder(visual).is_none());
    assert!(!reader.project_open(visual));
    assert_eq!(reader.tree_rows(visual), before.0);
    assert_eq!(reader.tree_cursor(visual).as_deref(), Some("note.md"));
    assert_eq!(reader.panels_snapshot(visual), before.1);
    assert_eq!(reader.content_entity_id(visual), before.2);
    assert_eq!(vault_files(&vault), vault_before);
    assert!(
        visual.debug_bounds("reader-project").is_none(),
        "old top-right toggle is removed"
    );
}

#[gpui::test]
fn rotation_deactivates_the_cached_manager_before_polling_its_replacement(cx: &mut TestAppContext) {
    cx.update(app::test_init);
    let files = fixture::canonical_tempdir();
    let vault = files.path().join("vault");
    std::fs::create_dir_all(vault.join("ops")).unwrap();
    std::fs::write(vault.join("note.md"), "# Retained note\n").unwrap();
    let old_gateway = Arc::new(fixture::Fake {
        grown: std::sync::Mutex::new(true),
        ..Default::default()
    });
    let new_gateway = Arc::new(fixture::Fake {
        grown: std::sync::Mutex::new(true),
        ..Default::default()
    });
    let mut entities = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let old =
            cx.new(|cx| fixture::view(files.path().join("state"), old_gateway.clone(), window, cx));
        let binding = old.read(cx).binding.clone().unwrap();
        let mut rotated = binding.clone();
        rotated.manager.thread_id = Some("mcp:rotated-manager".into());
        std::fs::write(
            vault.join("ops/project.yaml"),
            serde_yaml::to_string(&serde_json::json!({"kind": "code", "t3": binding})).unwrap(),
        )
        .unwrap();
        old.update(cx, |view, cx| {
            view.set_active(false, window, cx);
            view.compose.update(cx, |input, cx| {
                input.set_value("Old manager draft", window, cx)
            });
        });
        let new = cx.new(|cx| {
            let mut view =
                fixture::view(files.path().join("state"), new_gateway.clone(), window, cx);
            view.binding = Some(rotated.clone());
            view.chat = Some(Conversation::new("mcp:rotated-manager"));
            view.set_active(false, window, cx);
            view
        });
        let (reader, root) = ProjectReader::build_with_cached_views(
            vault.clone(),
            "note.md",
            files.path().join("index"),
            files.path().join("state"),
            vec![
                (
                    (
                        vault.clone(),
                        serde_json::to_string(&Some(binding.clone())).unwrap(),
                    ),
                    old.clone(),
                ),
                (
                    (
                        vault.clone(),
                        serde_json::to_string(&Some(rotated.clone())).unwrap(),
                    ),
                    new.clone(),
                ),
            ],
            window,
            cx,
        );
        entities = Some((reader, old, new, binding, rotated));
        root
    });
    let (reader, old, new, binding, rotated) = entities.unwrap();
    visual.run_until_parked();
    reader.toggle_project(visual);
    visual.run_until_parked();
    assert!(reader.active_project_view(visual).as_ref().unwrap() == &old);
    assert!(
        !old_gateway.reads.lock().unwrap().is_empty(),
        "old poll positive control"
    );
    std::fs::write(
        vault.join("ops/project.yaml"),
        serde_yaml::to_string(&serde_json::json!({"kind": "code", "t3": rotated})).unwrap(),
    )
    .unwrap();
    reader.toggle_project(visual);
    old.read_with(visual, |v, _| {
        assert!(!v.active, "close deactivates before replacement")
    });
    reader.toggle_project(visual);
    visual.run_until_parked();
    assert!(reader.active_project_view(visual).as_ref().unwrap() == &new);
    let old_count = old_gateway.reads.lock().unwrap().len();
    let new_count = new_gateway.reads.lock().unwrap().len();
    visual.executor().advance_clock(Duration::from_secs(60));
    visual.run_until_parked();
    assert_eq!(
        old_gateway.reads.lock().unwrap().len(),
        old_count,
        "superseded cache stopped polling"
    );
    assert!(
        new_gateway.reads.lock().unwrap().len() > new_count,
        "replacement polling positive control"
    );
    assert!(new_gateway
        .reads
        .lock()
        .unwrap()
        .iter()
        .all(|q| q.thread_id == "mcp:rotated-manager"));
    reader.close_project(visual);
    std::fs::write(
        vault.join("ops/project.yaml"),
        serde_yaml::to_string(&serde_json::json!({"kind": "code", "t3": binding})).unwrap(),
    )
    .unwrap();
    reader.toggle_project(visual);
    visual.run_until_parked();
    new.read_with(visual, |v, _| assert!(!v.active));
    old.read_with(visual, |v, cx| {
        assert!(v.active);
        assert_eq!(v.compose.read(cx).value().as_ref(), "Old manager draft");
    });
    assert!(reader.active_project_view(visual).as_ref().unwrap() == &old);
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn mounted_manager_has_one_compact_header_with_status_menu_and_open(cx: &mut TestAppContext) {
    use fixture::assert_one_row_header;
    use okilum_t3::ServerIdentity;

    cx.update(app::test_init);
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(vault.join("ops")).unwrap();
    std::fs::write(vault.join("ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    let (reader, visual) = ProjectReader::open(
        vault.clone(),
        "home.md",
        temp.path().join("index"),
        temp.path().join("state"),
        Some(temp.path().join("panels.json")),
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();
    let project = visual.update(|window, cx| {
        cx.new(|cx| {
            let mut project = fixture::view(
                temp.path().join("fixture"),
                Arc::new(fixture::Fake::default()),
                window,
                cx,
            );
            project.active = false;
            project.identity = Some(ServerIdentity {
                environment_id: "environment:fixture".into(),
                label: "Fixture".into(),
            });
            project
        })
    });
    reader.mount_backlinks_project(&vault, project, 560., visual);
    // The real mounted panel must keep identity, section navigation, status
    // and actions in one header row at its top, from the reported width down
    // to the minimum panel width (#2748).
    for width in [560., 320., app::PANEL_MIN_WIDTH] {
        reader.set_backlinks_width(width, visual);
        visual.run_until_parked();
        // A same-width parent notification can reuse the cached Manager scene.
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        let panel = visual
            .debug_bounds("reader-backlinks-panel")
            .expect("mounted Manager panel");
        assert!(
            visual.debug_bounds("reader-backlinks-header").is_none(),
            "no duplicate outer Manager title"
        );
        assert_eq!(panel.size.width, px(width));
        let header = visual
            .debug_bounds("project-chat-header")
            .expect("workspace owns one header");
        assert_eq!(header.top(), panel.top());
        assert_eq!(header.right(), panel.right());
        let open_inline = assert_one_row_header(|id| visual.debug_bounds(id), width);
        if width == 560. {
            assert!(open_inline, "Open in T3 stays a header action at 560px");
        }

        // #2463 was the identity heading plus a section tab also labelled
        // Manager. Selectors use each button's actual rendered label, so
        // restoring that label fails this check even with only one title node.
        // Exercise every section through its real button, including the return
        // to Chat: Rules/Skills must remain usable without repeating identity.
        for (selector, section) in [
            ("project-section-label-Rules", ProjectSection::Rules),
            ("project-section-label-Skills", ProjectSection::Skills),
            ("project-section-label-Chat", ProjectSection::Manager),
        ] {
            choose_section_by_pointer(visual, selector);
            let active = reader.active_project_view(visual).unwrap();
            active.read_with(visual, |project, _| {
                assert!(project.section == section);
            });
            assert!(
                visual.debug_bounds("project-chat-header").is_some()
                    && (width < 560. || visual.debug_bounds("project-manager-title").is_some()),
                "positive control: the Manager identity is mounted after selecting {selector}"
            );
            assert!(
                visual
                    .debug_bounds("project-section-label-Manager")
                    .is_none(),
                "Manager identity must not be repeated by section navigation after selecting {selector}"
            );
            let picker = visual.debug_bounds("project-section-picker").is_some();
            for selector in [
                "project-section-label-Chat",
                "project-section-label-Rules",
                "project-section-label-Skills",
            ] {
                assert!(
                    picker || visual.debug_bounds(selector).is_some(),
                    "visible {selector}"
                );
            }
        }
    }
}

/// Selects a section through whatever the one-row header shows: its tab, or
/// the narrowest row's section menu (Chat, Rules, Skills in that order).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn choose_section_by_pointer(visual: &mut VisualTestContext, tab: &'static str) {
    if let Some(picker) = visual.debug_bounds("project-section-picker") {
        let downs = match tab {
            "project-section-label-Chat" => "down enter",
            "project-section-label-Rules" => "down down enter",
            "project-section-label-Skills" => "down down down enter",
            other => panic!("unknown section {other}"),
        };
        visual.simulate_click(picker.center(), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes(downs);
    } else {
        let bounds = visual.debug_bounds(tab).expect("visible section tab");
        visual.simulate_click(bounds.center(), Modifiers::default());
    }
    visual.run_until_parked();
    // The cached chrome redraws on notify; refresh so selectors are current.
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}
