use super::*;
use ::core::prelude::v1::test;
use okilum_t3::chat::Conversation;

// Deliberately outside cfg(native_manager): the old Windows MCP fallback must
// fail this regression instead of silently excluding its entire test module.
#[cfg(windows)]
#[gpui::test]
fn windows_manager_1788_uses_native_constructor(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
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
        crate::test_init(cx);
        bind_keys(cx);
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
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        ..Opts::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        visual.update(|window, cx| {
            reader.update(cx, |view, cx| {
                view.show_app_section(reader_project_navigation::Section::Projects, window, cx)
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        reader.read_with(visual, |view, _| {
            assert_eq!(
                view.project_navigation.discovery.projects.len(),
                usize::from(with_project),
                "positive control: the fixture is what the section shows"
            );
        });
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
        crate::test_init(cx);
        bind_keys(cx);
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
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("note.md".into()),
                    index_dir: Some(fixture.path().join("index")),
                    session_directory: Some(fixture.path().join("state")),
                    ..Opts::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    let reader = reader.unwrap();
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let show = |visual: &mut gpui::VisualTestContext| {
        visual.update(|window, cx| {
            reader.update(cx, |view, cx| {
                view.show_app_section(reader_project_navigation::Section::Projects, window, cx)
            })
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    reader.update(visual, |view, cx| {
        view.fixture_t3_projects(&[("App", "Dev/Areas/App")], cx)
    });
    show(visual);
    reader.read_with(visual, |view, _| {
        let discovery = &view.project_navigation.discovery;
        let names: Vec<_> = discovery.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["App", "grisaille"], "intake is skipped quietly");
        assert_eq!(
            discovery.projects[1].manager,
            okilum_t3::projects::Manager::Thread(grisaille_id.into()),
            "a plain T3 UUID is a valid manager id"
        );
        assert_eq!(discovery.errors.len(), 1, "{:?}", discovery.errors);
        assert!(discovery.errors[0].0.ends_with("Music/Areas/Broken"));
    });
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
    let entity = reader.read_with(visual, |view, _| {
        view.project_navigation.picker.clone().unwrap()
    });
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
    reader.read_with(visual, |view, _| {
        assert_eq!(
            view.project_navigation.active.as_ref().unwrap().folder,
            vault.join("Dev/Areas/App")
        );
        assert_eq!(view.sidebar.recent_t3_projects, ["App"]);
    });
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
        crate::test_init(cx);
        bind_keys(cx);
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
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("note.md".into()),
                    index_dir: Some(fixture.path().join("index")),
                    session_directory: Some(fixture.path().join("state")),
                    ..Opts::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    let reader = reader.unwrap();
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let before = reader.update(visual, |view, cx| {
        view.sync_tree();
        view.tree.set_subtree("Dev", true);
        view.tree.cursor = Some("note.md".into());
        cx.notify();
        (
            view.tree
                .rows
                .iter()
                .map(|r| r.path.clone())
                .collect::<Vec<_>>(),
            view.panels.clone(),
            view.pane.content.clone(),
        )
    });
    let projects = [("App", "Dev/Areas/App"), ("Studio", "Music/Areas/Studio")];
    reader.update(visual, |view, cx| view.fixture_t3_projects(&projects, cx));
    for (id, folder) in projects {
        reader.update_in(visual, |view, window, cx| {
            view.enter_t3_project(id, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |view, _| {
            assert_eq!(
                view.project_navigation.active.as_ref().unwrap().folder,
                vault.join(folder)
            );
            assert!(view.viewing_t3_dashboard());
            assert_eq!(view.tree.scope(), "");
            assert_eq!(
                view.tree
                    .rows
                    .iter()
                    .map(|row| row.path.clone())
                    .collect::<Vec<_>>(),
                before.0,
            );
            assert_eq!(view.pane.current_rel, "note.md");
            assert!(view.pane.content == before.2);
        });
    }
    visual.update(|window, cx| reader.update(cx, |view, cx| view.leave_vault_project(window, cx)));
    visual.run_until_parked();
    reader.read_with(visual, |view, _| {
        assert!(view.project_navigation.active.is_none());
        assert!(!view.project_open);
        assert_eq!(
            view.tree
                .rows
                .iter()
                .map(|r| r.path.clone())
                .collect::<Vec<_>>(),
            before.0
        );
        assert_eq!(view.tree.cursor.as_deref(), Some("note.md"));
        assert_eq!(view.panels, before.1);
        assert!(view.pane.content == before.2);
    });
    assert_eq!(vault_files(&vault), vault_before);
    assert!(
        visual.debug_bounds("reader-project").is_none(),
        "old top-right toggle is removed"
    );
}

#[gpui::test]
fn rotation_deactivates_the_cached_manager_before_polling_its_replacement(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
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
        let reader = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("note.md".into()),
                    index_dir: Some(files.path().join("index")),
                    session_directory: Some(files.path().join("state")),
                    ..Opts::default()
                },
                window,
                cx,
            )
        });
        reader.update(cx, |reader, _| {
            reader.project_views.insert(
                (
                    vault.clone(),
                    serde_json::to_string(&Some(binding.clone())).unwrap(),
                ),
                old.clone(),
            );
            reader.project_views.insert(
                (
                    vault.clone(),
                    serde_json::to_string(&Some(rotated.clone())).unwrap(),
                ),
                new.clone(),
            );
        });
        entities = Some((reader.clone(), old, new, binding, rotated));
        Root::new(reader, window, cx)
    });
    let (reader, old, new, binding, rotated) = entities.unwrap();
    visual.run_until_parked();
    visual.update(|window, cx| reader.update(cx, |r, cx| r.toggle_project(window, cx)));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.project.as_ref().unwrap() == &old));
    assert!(
        !old_gateway.reads.lock().unwrap().is_empty(),
        "old poll positive control"
    );
    std::fs::write(
        vault.join("ops/project.yaml"),
        serde_yaml::to_string(&serde_json::json!({"kind": "code", "t3": rotated})).unwrap(),
    )
    .unwrap();
    visual.update(|window, cx| reader.update(cx, |r, cx| r.toggle_project(window, cx)));
    old.read_with(visual, |v, _| {
        assert!(!v.active, "close deactivates before replacement")
    });
    visual.update(|window, cx| reader.update(cx, |r, cx| r.toggle_project(window, cx)));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.project.as_ref().unwrap() == &new));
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
    visual.update(|window, cx| reader.update(cx, |r, cx| r.close_project(window, cx)));
    std::fs::write(
        vault.join("ops/project.yaml"),
        serde_yaml::to_string(&serde_json::json!({"kind": "code", "t3": binding})).unwrap(),
    )
    .unwrap();
    visual.update(|window, cx| reader.update(cx, |r, cx| r.toggle_project(window, cx)));
    visual.run_until_parked();
    new.read_with(visual, |v, _| assert!(!v.active));
    old.read_with(visual, |v, cx| {
        assert!(v.active);
        assert_eq!(v.compose.read(cx).value().as_ref(), "Old manager draft");
    });
    reader.read_with(visual, |r, _| assert!(r.project.as_ref().unwrap() == &old));
}

#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn mounted_manager_has_one_compact_header_with_status_menu_and_open(cx: &mut TestAppContext) {
    use fixture::assert_one_row_header;
    use okilum_t3::ServerIdentity;

    cx.update(crate::test_init);
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(vault.join("ops")).unwrap();
    std::fs::write(vault.join("ops/project.toml"), "kind = 'knowledge'\n").unwrap();
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("home.md".into()),
                    index_dir: Some(temp.path().join("index")),
                    session_directory: Some(temp.path().join("state")),
                    panel_settings_override: Some(temp.path().join("panels.json")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.run_until_parked();
    let reader = reader.unwrap();
    reader.update_in(visual, |reader, window, cx| {
        let project = cx.new(|cx| {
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
        });
        reader.project_navigation.active =
            Some(okilum_t3::projects::Project::read(&vault).unwrap());
        reader.project = Some(project);
        reader.project_open = true;
        reader.panels.close(reader_layout::Panel::Notes);
        reader.panels.open(reader_layout::Panel::Backlinks);
        reader.panel_widths.backlinks = 560.;
        cx.notify();
    });
    // The real mounted panel must keep identity, section navigation, status
    // and actions in one header row at its top, from the reported width down
    // to the minimum panel width (#2748).
    for width in [560., 320., reader_layout::PANEL_MIN_WIDTH] {
        reader.update(visual, |reader, cx| {
            reader.panel_widths.backlinks = width;
            cx.notify();
        });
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
            reader.read_with(visual, |reader, cx| {
                assert!(reader.project.as_ref().unwrap().read(cx).section == section);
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
