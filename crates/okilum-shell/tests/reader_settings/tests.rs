use gpui::{
    point, px, rgb, size, App, Hsla, Modifiers, TestAppContext, VisualTestContext, WindowHandle,
};
use gpui_component::color_picker::ColorPickerState;
use gpui_component::{ActiveTheme as _, Root, TitleBar, WindowExt};
use okilum_shell::reader_settings_fixture as fixture;
use okilum_shell::reader_settings_fixture::{
    appearance_label, brand, log_sources_heading, navigation_label_width, reader_history,
    reader_owned_windows, ui_state, vault_color_swatch_choices, AppearancePreference,
    CloseSettings, Feature, ReaderHandle, ReaderOpts, Section, SettingsHandle, READER_MAX_WIDTH,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[gpui::test]
fn issue2798_settings_navigation_fits_every_label_at_default_and_minimum_width(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::set_feature_enabled(Feature::Agents, true, cx);
    });
    let (settings, visual) = fixture::add_settings_window_view(None, None, cx);
    for viewport in [size(px(780.), px(520.)), size(px(700.), px(440.))] {
        visual.simulate_resize(viewport);
        visual.run_until_parked();
        let navigation = visual.debug_bounds("settings-navigation").unwrap();
        let content = visual.debug_bounds("settings-content").unwrap();
        assert!(navigation.right() <= content.left());
        assert!(content.size.width > px(0.));
        for section in Section::all() {
            let label = visual
                .debug_bounds(format!("settings-label-{}", section.key()).leak())
                .expect("every Settings navigation label is rendered");
            let button = visual
                .debug_bounds(format!("settings-section-{}", section.label()).leak())
                .unwrap();
            let (intrinsic, padding) = visual.update(|window, _| {
                (
                    navigation_label_width(section, window),
                    window.rem_size() * 0.625,
                )
            });
            assert!(
                label.size.width + px(0.5) >= intrinsic,
                "{} must keep its complete shaped text: {label:?}, needs {intrinsic:?}",
                section.label()
            );
            assert!(
                label.left() >= button.left() + padding
                    && label.right() <= button.right() - padding,
                "{} must fit inside the button clip at {viewport:?}: {label:?}, button {button:?}",
                section.label()
            );
            assert!(button.left() >= navigation.left() && button.right() <= navigation.right());
        }
        // A visible full label must still activate its actual destination.
        let keyboard = visual.debug_bounds("settings-label-keyboard").unwrap();
        visual.simulate_click(keyboard.center(), Modifiers::default());
        visual.run_until_parked();
        visual.read(|cx| {
            assert!(settings.section(cx) == Section::Keyboard);
        });
    }
}

#[gpui::test]
fn feature_switches_apply_on_click_and_hide_disabled_module_settings(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::features_install(temp.path(), cx);
    });
    let (_, visual) = fixture::add_settings_window_view(None, Some(Section::Features), cx);
    visual.simulate_resize(size(px(820.), px(650.)));
    visual.run_until_parked();
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    assert!(visual.debug_bounds("settings-section-Sync").is_some());
    // Now guidance is shown with every module off and writes nothing (#3513).
    assert!(visual.debug_bounds("settings-features-now").is_some());
    assert!(!temp.path().join("features.json").exists());
    for feature in Feature::ALL
        .into_iter()
        .filter(|feature| feature.available())
    {
        let selector = match feature {
            Feature::Agents => "settings-feature-agents",
            Feature::SecondBrain => "settings-feature-second_brain",
            Feature::Sync => "settings-feature-sync",
            Feature::Logs => "settings-feature-logs",
        };
        let toggle = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert!(
                fixture::feature_enabled(feature, cx),
                "a real switch click enabled {}",
                feature.label()
            )
        });
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    assert!(visual.debug_bounds("settings-section-Sync").is_some());
    let toggle = visual.debug_bounds("settings-feature-agents").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|_, cx| {
        fixture::features_install(temp.path(), cx);
        assert!(!fixture::feature_enabled(Feature::Agents, cx));
        assert_eq!(
            fixture::feature_enabled(Feature::SecondBrain, cx),
            Feature::SecondBrain.available()
        );
        assert_eq!(
            fixture::feature_enabled(Feature::Sync, cx),
            Feature::Sync.available()
        );
    });
}

#[cfg(any(unix, windows))]
#[gpui::test]
fn file_tree_label_setting_updates_folder_and_vault_live(cx: &mut TestAppContext) {
    let fixture_dir = tempfile::tempdir().unwrap();
    let state = fixture_dir.path().join("state");
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(&state, cx);
    });
    let mut readers = Vec::new();
    let source = "---\ntitle: Ignored metadata\n---\n# Zebra heading\n";
    for folder in [false, true] {
        let root = fixture_dir
            .path()
            .join(if folder { "folder" } else { "vault" });
        std::fs::create_dir(&root).unwrap();
        for (path, body) in [
            ("a.md", source),
            ("z.md", "---\ntitle: Alpha metadata\n---\nBody\n"),
            ("@index.md", "# Index title\n"),
            ("data.csv", "x,y\n1,2\n"),
        ] {
            std::fs::write(root.join(path), body).unwrap();
        }
        let (handle, entity) = fixture::add_reader_window(
            ReaderOpts {
                vault: (!folder).then(|| root.clone()),
                open_path: folder.then(|| root.join("a.md")),
                note: (!folder).then(|| "a.md".into()),
                single_file: folder,
                session_directory: Some(state.clone()),
                index_dir: Some(fixture_dir.path().join(if folder {
                    "folder-cache"
                } else {
                    "vault-cache"
                })),
                panel_settings_override: Some(fixture_dir.path().join("panels.json")),
            },
            cx,
        );
        readers.push((handle, entity, folder));
    }
    cx.run_until_parked();
    let mut reader_visuals = readers
        .iter()
        .map(|(handle, _, _)| VisualTestContext::from_window((*handle).into(), cx))
        .collect::<Vec<_>>();
    // Reopen through the real production path after the initial inventory is
    // ready. No synthetic title projection: quick folders retain the actual
    // file-name fallback, while the indexed vault has captured source titles.
    for ((_, reader, _), reader_visual) in readers.iter().zip(&mut reader_visuals) {
        reader_visual.update(|window, cx| reader.open_note("a.md", window, cx));
        reader_visual.run_until_parked();
        reader_visual
            .executor()
            .advance_clock(Duration::from_millis(300));
        reader_visual.run_until_parked();
    }
    let (_, visual) =
        fixture::add_settings_window_view(Some(&readers[0].1), Some(Section::Sidebar), cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    visual.run_until_parked();
    assert!(
        !visual.update(|_, cx| ui_state::tree_note_titles(cx)),
        "file names are the default"
    );
    for (id, titles) in [
        ("settings-tree-file-name", false),
        ("settings-tree-note-title", true),
        ("settings-tree-file-name", false),
    ] {
        let button = visual
            .debug_bounds(id)
            .expect("real Settings control is rendered");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| assert_eq!(ui_state::tree_note_titles(cx), titles));
        for ((_, reader, folder), reader_visual) in readers.iter().zip(&mut reader_visuals) {
            // Draw outside WindowHandle<Root>::update: rendering Root while
            // borrowing that entity would recursively update the same Root.
            reader_visual.update(|window, cx| window.draw(cx).clear(cx));
            let check = reader_visual.update(|window, cx| reader.check_tree_and_rename(window, cx));
            assert_eq!(
                check.single_file, *folder,
                "positive control: both opener modes"
            );
            // #2278 gives the root index its own header, independent of
            // filename/title sorting and hidden-file settings.
            assert_eq!(check.vault_index_path.as_deref(), Some("@index.md"));
            assert!(!check.tree_has_index);
            let labels = check
                .tree_labels
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            assert_eq!(
                labels,
                if titles && !folder {
                    vec!["Alpha metadata", "data.csv", "Zebra heading"]
                } else {
                    vec!["a", "data.csv", "z"]
                },
                "LABEL1834: Settings must update existing tree rows and their sort live"
            );
            assert_eq!(check.current_rel, "a.md");
            assert_eq!(
                check.current_title, "Zebra heading",
                "the document title comes from the opened source in both modes (#3660)"
            );
            assert_eq!(
                check.first_outline_text, "Zebra heading",
                "the opened note retains its real H1"
            );
            assert_eq!(
                check.z_label,
                if *folder { "z" } else { "Alpha metadata" },
                "uncaptured quick-folder sibling titles keep the real filename fallback"
            );
            if *folder {
                assert!(
                    !check.has_z_backlink_title,
                    "quick folders do not read sibling bodies for titles"
                );
            }
            assert_eq!(
                check.cursor_after_focus.as_deref(),
                Some("a.md"),
                "Reveal follows path identity"
            );
            assert_eq!(check.rename_path, "z.md");
            assert_eq!(
                check.rename_value, "z",
                "rename edits the filename in either mode"
            );
            assert_eq!(
                std::fs::read_to_string(check.vault_root.join("a.md")).unwrap(),
                source
            );
            reader_visual.run_until_parked();
        }
        visual.run_until_parked();
    }
}

#[gpui::test]
fn first_open_defaults_to_about_and_last_pane_survives_restart(cx: &mut TestAppContext) {
    let directory =
        std::env::temp_dir().join(format!("okilum-settings-pane-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(&directory, cx);
    });
    let (owner, owner_settings) = fixture::add_settings_window(None, None, cx);
    cx.read(|cx| assert!(owner_settings.section(cx) == Section::About));
    cx.update(fixture::show);
    cx.run_until_parked();
    let handle = cx.read(fixture::settings_window_handle);
    handle
        .update(cx, |root, _, cx| {
            let settings = fixture::settings_from_root(root);
            assert!(settings.section(cx) == Section::About);
            settings.select_section(Section::Logs, cx);
        })
        .unwrap();
    cx.update(ui_state::flush);
    // Read a fresh store from disk, rather than keeping an in-memory preference.
    cx.update(|cx| ui_state::install(&directory, cx));
    owner
        .update(cx, |_, _, cx| {
            assert!(fixture::new_settings_section(cx) == Section::Logs);
        })
        .unwrap();
    // Explicit entries reuse the window and show their pane, but the
    // remembered pane stays the one the user picked.
    for (entry, expected) in [
        (fixture::show_about as fn(&mut App), Section::About),
        (fixture::show_updates, Section::About),
        (fixture::show_vault, Section::Vaults),
    ] {
        cx.update(entry);
        cx.run_until_parked();
        handle
            .update(cx, |root, _, cx| {
                let settings = fixture::settings_from_root(root);
                assert!(settings.section(cx) == expected);
            })
            .unwrap();
        cx.update(ui_state::flush);
        cx.update(|cx| ui_state::install(&directory, cx));
        assert!(cx.read(Section::remembered) == Section::Logs);
    }
    // A fresh window opened by an explicit entry also leaves it alone.
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    cx.update(fixture::clear_settings_window);
    cx.update(fixture::show_about);
    cx.run_until_parked();
    let handle = cx.read(fixture::settings_window_handle);
    handle
        .update(cx, |root, _, cx| {
            let settings = fixture::settings_from_root(root);
            assert!(settings.section(cx) == Section::About);
            // Navigating afterwards is a real choice and is remembered.
            settings.select_section(Section::Vaults, cx);
        })
        .unwrap();
    cx.update(ui_state::flush);
    cx.update(|cx| ui_state::install(&directory, cx));
    assert!(cx.read(Section::remembered) == Section::Vaults);
    // A pane unavailable on this platform/newer build never breaks Settings.
    cx.update(|cx| {
        ui_state::set_settings_section("future-pane", cx);
        assert!(Section::remembered(cx) == Section::About);
        ui_state::flush(cx);
    });
    std::fs::remove_dir_all(directory).unwrap();
}

#[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
#[gpui::test]
fn preview_uses_real_channel_controls_without_changing_the_platform_channel(
    cx: &mut TestAppContext,
) {
    cx.update(fixture::test_init);
    let (settings, visual) = fixture::add_settings_preview_updates_view(cx);
    let platform_channel = fixture::updater_channel();
    visual.run_until_parked();
    for (selector, expected) in [("settings-beta", true), ("settings-stable", false)] {
        let bounds = visual.debug_bounds(selector).expect("real channel segment");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.read(|cx| {
            assert_eq!(settings.preview_channel(cx), Some(expected));
        });
        assert_eq!(fixture::updater_channel(), platform_channel);
    }
    let bounds = visual
        .debug_bounds("settings-check-updates")
        .expect("refresh glyph");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(fixture::updater_channel(), platform_channel);
}

#[gpui::test]
fn manager_settings_entry_keeps_active_project_prefill(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("ops")).unwrap();
    std::fs::write(
        directory.path().join("ops/project.yaml"),
        "t3: {environment: test, origin: 'https://project.example'}",
    )
    .unwrap();
    let project = okilum_t3::projects::Project {
        folder: directory.path().into(),
        name: "Project".into(),
        kind: okilum_t3::projects::Kind::Knowledge,
        environment: Some("test".into()),
        manager_project: Some("brain".into()),
        manager: okilum_t3::projects::Manager::NotStarted,
        appearance: Default::default(),
    };
    let visual = fixture::add_reader_with_active_project(project, cx);
    // This is exactly the Manager button entry, including automatic active
    // Reader resolution in show_section before Settings becomes active.
    visual.update(|_, cx| fixture::show_t3(cx));
    visual.run_until_parked();
    let handle = visual.update(|_, cx| fixture::settings_window_handle(cx));
    handle
        .update(visual, |root, _, cx| {
            let settings = fixture::settings_from_root(root);
            assert!(settings.has_reader(cx));
            let origin = settings
                .t3_origin_value(cx)
                .expect("Projects / T3 pane initialized");
            assert_eq!(origin, "https://project.example");
        })
        .unwrap();
}

#[gpui::test]
fn about_routes_reuse_settings_without_a_reader_modal(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (_, visual) = fixture::add_reader_window_view(ReaderOpts::default(), cx);
    visual.update(fixture::about_show_about);
    visual.run_until_parked();
    let handle = visual.update(|_, cx| fixture::settings_window_handle(cx));
    handle
        .update(visual, |root, _, cx| {
            let settings = fixture::settings_from_root(root);
            assert!(settings.section(cx) == Section::About);
            settings.set_section(Section::Appearance, cx);
        })
        .unwrap();
    assert!(
        visual.debug_bounds("desktop-about").is_none(),
        "Reader is not covered by About"
    );
    visual.update(|_, cx| fixture::about_show_from_menu(cx));
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            cx.windows().len(),
            2,
            "Both About entries reuse one Settings window"
        );
        assert_eq!(
            fixture::settings_window_handle(cx).window_id(),
            handle.window_id()
        );
    });
    handle
        .update(visual, |root, _, cx| {
            let settings = fixture::settings_from_root(root);
            assert!(settings.section(cx) == Section::About);
        })
        .unwrap();
}

#[gpui::test]
fn reading_controls_update_the_shared_store(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(directory.path(), cx);
    });
    let (settings, visual) = fixture::add_settings_window_view(None, Some(Section::Sidebar), cx);
    visual.run_until_parked();
    let labels = visual
        .debug_bounds("settings-toolbar-labels-control")
        .expect("labels setting visible");
    assert!(!visual.update(|_, cx| ui_state::toolbar_labels(cx)));
    visual.simulate_click(labels.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.update(|_, cx| ui_state::toolbar_labels(cx)));
    visual.update(|_, cx| settings.set_section(Section::Appearance, cx));
    visual.run_until_parked();
    // UI zoom step (#3228): 5% by default, a click picks another size.
    assert_eq!(visual.update(|_, cx| ui_state::ui_zoom_step(cx)), 5);
    for (selector, step) in [
        ("settings-ui-zoom-step-2", 2),
        ("settings-ui-zoom-step-10", 10),
        ("settings-ui-zoom-step-5", 5),
    ] {
        let button = visual
            .debug_bounds(selector)
            .expect("UI zoom step choice visible");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.update(|_, cx| ui_state::ui_zoom_step(cx)), step);
    }
    // The normal-width slider renders (its range used to panic: min > max)
    // and shows the stored width.
    assert!(
        visual.debug_bounds("reading-width").is_some(),
        "normal note width slider visible"
    );
    visual.update(|_, cx| ui_state::set_reading_width(900., cx));
    visual.run_until_parked();
    visual.update(|_, cx| assert_eq!(ui_state::reading_width(cx), 900.));
    visual.update(|_, cx| ui_state::set_reading_width(READER_MAX_WIDTH, cx));
    visual.run_until_parked();
    let original = visual.update(|_, cx| ui_state::font_size(cx));
    for (selector, font, width) in [
        ("reading-larger", original + 1., READER_MAX_WIDTH),
        ("reading-smaller", original, READER_MAX_WIDTH),
    ] {
        let bounds = visual
            .debug_bounds(selector)
            .expect("reading control visible");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(ui_state::font_size(cx), font);
            assert_eq!(ui_state::reading_width(cx), width);
        });
    }
}

#[cfg(any(unix, windows))]
/// #954: the reminders note follows a rename or folder move inside the
/// vault, persisted; a note that is not there is said in Settings.
#[gpui::test]
fn reminders_note_follows_moves_and_a_missing_note_is_said(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (root, state) = (temp.path().join("vault"), temp.path().join("state"));
    std::fs::create_dir_all(root.join("Inbox")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    std::fs::write(root.join("Inbox/Remind.md"), "- [ ] Call Dana\n").unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(&state, cx);
    });
    let (_, reader) = fixture::add_reader_window(
        ReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        cx,
    );
    cx.run_until_parked();
    let (_, visual) = fixture::add_settings_window_view(Some(&reader), Some(Section::Daily), cx);
    let note = |visual: &mut VisualTestContext| visual.read(|cx| reader.reminder_note(cx));
    let missing = |visual: &mut VisualTestContext| {
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        visual.debug_bounds("reminder-note-missing").is_some()
    };
    visual.update(|_, cx| reader.set_reminder_note("Inbox/Remind.md", cx));
    assert!(!missing(visual), "positive control: the note exists");

    // Rename: the setting follows, persisted.
    std::fs::rename(root.join("Inbox/Remind.md"), root.join("Inbox/Todo.md")).unwrap();
    visual
        .update(|_, cx| reader.follow_moved_reminder_note("Inbox/Remind.md", "Inbox/Todo.md", cx));
    assert_eq!(note(visual), "Inbox/Todo.md");
    assert_eq!(
        fixture::reminder_settings_load(&state, &root).0,
        "Inbox/Todo.md"
    );
    assert!(!missing(visual));
    // A folder move carries the note inside it.
    std::fs::create_dir_all(root.join("Old")).unwrap();
    std::fs::rename(root.join("Inbox"), root.join("Old/Inbox")).unwrap();
    visual.update(|_, cx| reader.follow_moved_reminder_note("Inbox", "Old/Inbox", cx));
    assert_eq!(note(visual), "Old/Inbox/Todo.md");
    // An unrelated move leaves it alone.
    visual.update(|_, cx| reader.follow_moved_reminder_note("start.md", "Begin.md", cx));
    assert_eq!(note(visual), "Old/Inbox/Todo.md");
    // Deleted outside Okilum: Settings says so.
    std::fs::remove_file(root.join("Old/Inbox/Todo.md")).unwrap();
    assert!(missing(visual), "a note that is gone is said");
}

#[cfg(any(unix, windows))]
#[gpui::test]
fn reminder_rows_step_the_time_inside_waking_hours_and_persist(cx: &mut TestAppContext) {
    use time::Time;
    let temp = std::env::temp_dir().join(format!("okilum-settings-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(&state, cx);
    });
    let (_, reader) = fixture::add_reader_window(
        ReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        cx,
    );
    cx.run_until_parked();
    let (_, visual) = fixture::add_settings_window_view(Some(&reader), Some(Section::Daily), cx);
    visual.run_until_parked();
    let at = |h, m| Time::from_hms(h, m, 0).unwrap();
    let current = |visual: &mut VisualTestContext| visual.read(|cx| reader.reminder_notify_at(cx));
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} visible"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    assert!(visual.debug_bounds("reminder-time").is_some());
    assert!(visual.debug_bounds("reminder-note").is_some());
    assert_eq!(current(visual), at(9, 0));

    // Vault settings now scroll at the default window size.
    let content = visual.debug_bounds("settings-content").unwrap();
    let later = visual.debug_bounds("reminder-later").unwrap();
    visual.simulate_event(gpui::ScrollEvent {
        position: content.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), content.center().y - later.center().y)),
        ..Default::default()
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    // Positive control: "later" moves and is saved per vault.
    click(visual, "reminder-later");
    assert_eq!(current(visual), at(9, 30));
    assert_eq!(fixture::reminder_settings_load(&state, &root).1, at(9, 30));
    // "Earlier" returns, and at the end of quiet hours it stops: 08:30 would
    // only be held back until 09:00, so it is not offered.
    click(visual, "reminder-earlier");
    assert_eq!(current(visual), at(9, 0));
    click(visual, "reminder-earlier");
    assert_eq!(current(visual), at(9, 0));
    assert_eq!(fixture::reminder_settings_load(&state, &root).1, at(9, 0));
    for _ in 0..30 {
        click(visual, "reminder-later");
    }
    assert_eq!(
        current(visual),
        at(20, 30),
        "stops before quiet hours begin"
    );

    // An earlier complaint is cleared by the next accepted choice, even one
    // that changes nothing.
    visual.update(|_, cx| assert!(reader.reapply_reminder_prefs_clears_error(cx)));
    std::fs::remove_dir_all(temp).unwrap();
}

/// #957: at the default Settings width (half of a 1366 px screen) the
/// Reminder time help wraps instead of hiding the quiet hours.
#[cfg(any(unix, windows))]
#[gpui::test]
fn setting_help_wraps_instead_of_being_cut_off(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("okilum-settings-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(&state, cx);
    });
    let (_, reader) = fixture::add_reader_window(
        ReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        cx,
    );
    cx.run_until_parked();
    let (_, visual) = fixture::add_settings_window_view(Some(&reader), Some(Section::Daily), cx);
    let mut measure = |width: f32| {
        visual.simulate_resize(size(px(width), px(768.)));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let help = visual
            .debug_bounds("setting-help-Reminder time")
            .expect("Reminder time help shown");
        let control = visual
            .debug_bounds("reminder-earlier")
            .expect("Reminder time control shown");
        assert!(
            help.right() <= control.left(),
            "help {help:?} stays left of its control {control:?} at {width}"
        );
        help.size.height
    };
    let wide = measure(1600.);
    let narrow = measure(683.);
    assert!(wide > px(0.), "positive control: the help is laid out");
    assert!(
        narrow > wide,
        "at 683 px the help wraps onto more lines ({narrow:?}) instead of being cut ({wide:?})"
    );
    std::fs::remove_dir_all(temp).unwrap();
}

/// #1355: the vault's settings and the log options live apart, and a
/// templates folder that is not in the vault says so.
#[gpui::test]
fn issue2572_current_vault_card_and_named_log_sources_are_separate(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("okilum-settings-{}", uuid::Uuid::new_v4()));
    let (root, state) = (temp.join("vault"), temp.join("state"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    let other = temp.join("other-vault");
    std::fs::create_dir_all(&other).unwrap();
    reader_history::ReadingHistory::record_document_opened(
        &state,
        &other,
        "note.md",
        false,
        Some(1),
    )
    .unwrap();
    reader_history::ReadingHistory::record_document_opened(
        &state,
        &root,
        "start.md",
        false,
        Some(2),
    )
    .unwrap();
    reader_history::ReadingHistory::set_default_vault(&state, Some(&root)).unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        ui_state::install(&state, cx);
    });
    let (_, reader) = fixture::add_reader_window(
        ReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        cx,
    );
    cx.run_until_parked();
    let (settings, visual) =
        fixture::add_settings_window_view(Some(&reader), Some(Section::Vaults), cx);
    visual.simulate_resize(size(px(1200.), px(1500.)));
    let shown = |visual: &mut VisualTestContext, label: &str| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        // `debug_bounds` takes a static selector; leaking a few is fine here.
        let selector: &'static str = Box::leak(format!("setting-help-{label}").into_boxed_str());
        visual.debug_bounds(selector).is_some()
    };
    assert!(shown(visual, "Vault colour"), "positive control");
    assert!(visual.debug_bounds("settings-section-This vault").is_some());
    assert!(visual.debug_bounds("settings-section-Vault").is_none());
    assert!(visual.debug_bounds("settings-current-vault").is_some());
    assert!(visual
        .debug_bounds("settings-vault-current-badge")
        .is_some());
    assert!(visual.debug_bounds("settings-log-sources").is_none());
    assert!(visual
        .debug_bounds("settings-vault-default-badge")
        .is_some());
    assert!(shown(visual, "Templates folder"));
    assert!(!shown(visual, "Open log source links in"));
    assert!(!shown(visual, "Log source paths"));
    visual.read(|cx| {
        assert!(
            settings.template_missing(cx),
            "@Schema/Templates is not in the vault"
        );
    });
    visual.update(|_, cx| settings.set_section(Section::AllVaults, cx));
    assert!(shown(visual, "Open another vault"));
    assert!(
        visual.debug_bounds("settings-vault-row-0").is_none(),
        "current vault is not duplicated in Other vaults"
    );
    assert!(
        visual.debug_bounds("settings-vault-row-1").is_some(),
        "other vault remains listed"
    );
    visual.update(|_, cx| settings.set_section(Section::Logs, cx));
    assert!(shown(visual, "Open log source links in"));
    assert!(shown(visual, "Log source paths"));
    assert!(!shown(visual, "Vault colour"));
    assert!(visual
        .debug_bounds("settings-log-sources-heading")
        .is_some());
    visual.read(|cx| {
        assert_eq!(log_sources_heading(Some(&root), cx), "Log sources · vault");
        assert_eq!(log_sources_heading(None, cx), "Log sources");
    });
    let app_setting = visual
        .debug_bounds("setting-help-Open log source links in")
        .unwrap();
    let sources = visual.debug_bounds("settings-log-sources").unwrap();
    assert!(
        app_setting.bottom() <= sources.top(),
        "app-wide settings precede vault sources"
    );
    assert!(visual.debug_bounds("settings-https-log-sources").is_some());
    assert!(visual.debug_bounds("settings-kibana-sources").is_some());
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn issue2572_legacy_vault_sections_open_unified_vaults(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    cx.update(fixture::test_init);
    for key in ["vault", "vaults"] {
        std::fs::write(
            directory.path().join("reader-ui.json"),
            serde_json::to_vec(&serde_json::json!({"version": 1, "settings_section": key}))
                .unwrap(),
        )
        .unwrap();
        cx.update(|cx| {
            ui_state::install(directory.path(), cx);
            assert!(Section::remembered(cx) == Section::Vaults);
        });
        let (settings, visual) = fixture::add_settings_window_view(None, None, cx);
        visual.read(|cx| assert!(settings.section(cx) == Section::Vaults));
        visual.run_until_parked();
        assert!(visual.debug_bounds("settings-section-This vault").is_some());
        visual.update(|_, cx| settings.set_section(Section::AllVaults, cx));
        visual.run_until_parked();
        assert!(visual.debug_bounds("settings-vaults-list").is_some());
        assert!(visual.debug_bounds("settings-section-Vault").is_none());
    }
}

#[gpui::test]
fn issue2572_no_vault_log_sources_are_disabled(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (_, visual) = fixture::add_settings_window_view(None, Some(Section::Logs), cx);
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("settings-log-sources-heading")
            .is_some(),
        "positive control"
    );
    let windows = visual.read(|cx| cx.windows().len());
    for selector in ["settings-https-log-sources", "settings-kibana-sources"] {
        let bounds = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.read(|cx| cx.windows().len()), windows);
    }
    assert!(visual
        .debug_bounds("setting-help-Log source paths")
        .is_none());
}

#[gpui::test]
fn confirmations_opened_from_settings_are_drawn(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        fixture::test_init(cx);
        cx.set_global(AppearancePreference(None));
    });
    let (_, visual) = fixture::add_settings_window_view(None, None, cx);
    visual.run_until_parked();
    let answer = visual.update(|window, cx| {
        fixture::reader_confirm::confirm(
            window,
            cx,
            "Uninstall Okilum?",
            fixture::reader_confirm::Body {
                intro: vec!["Okilum and its data will be removed.".into()],
                items: vec![],
                outro: vec![],
            },
            "Uninstall",
        )
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
    assert!(
        visual.debug_bounds("confirm-action").is_some(),
        "the Settings window must draw its confirmation"
    );
    // Positive control: the drawn dialog answers and closes.
    let cancel = visual
        .debug_bounds("cancel-confirm")
        .expect("cancel button");
    visual.simulate_click(cancel.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(answer.try_recv(), Ok(false));
}

#[gpui::test]
fn about_copies_one_line_version_info_and_says_so_inline(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        cx.set_global(AppearancePreference(None));
    });
    let (_, visual) = fixture::add_settings_window_view(None, None, cx);
    visual.run_until_parked();
    let about = visual
        .debug_bounds("settings-section-Updates and About")
        .expect("About section");
    visual.simulate_click(about.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("about-version-copied").is_none());
    let copy = visual
        .debug_bounds("about-copy-version")
        .expect("copy button next to the version");
    visual.simulate_click(copy.center(), Modifiers::default());
    visual.run_until_parked();
    let copied = visual
        .update(|_, cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
        .expect("clipboard text");
    assert_eq!(copied, fixture::version_info_report());
    assert!(!copied.contains('\n'));
    assert!(
        visual.debug_bounds("about-version-copied").is_some(),
        "the label answers inline"
    );
    // Positive control: the label returns to Copy after the timer.
    visual.executor().advance_clock(Duration::from_secs(3));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("about-copy-version").is_some());
    assert!(visual.debug_bounds("about-version-copied").is_none());
}

#[gpui::test]
fn sections_switch_and_appearance_changes_without_a_vault(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        cx.set_global(AppearancePreference(None));
    });
    let (settings, visual) = fixture::add_settings_window_view(None, None, cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("settings-section-Vault").is_none());
    for (section, selector) in [
        (Section::Vaults, "settings-section-This vault"),
        (Section::Logs, "settings-section-Logs"),
        (Section::About, "settings-section-Updates and About"),
        (Section::Sidebar, "settings-section-Sidebar and toolbar"),
        (Section::Appearance, "settings-section-Appearance"),
    ] {
        let bounds = visual
            .debug_bounds(selector)
            .expect("section button rendered");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.read(|cx| {
            assert!(settings.section(cx) == section);
            assert!(!settings.has_vault(cx));
        });
    }
    let theme = visual
        .debug_bounds("theme-picker-nord")
        .expect("color themes are hosted in production Settings");
    visual.simulate_click(theme.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|_, cx| assert_eq!(brand::theme_id(cx), brand::ThemeId::Nord));
    for (id, label) in [("settings-dark", "Dark"), ("settings-system", "System")] {
        let bounds = visual.debug_bounds(id).expect("appearance option rendered");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(appearance_label(cx), label);
            assert_eq!(brand::theme_id(cx), brand::ThemeId::Nord);
        });
    }
}

#[gpui::test]
fn color_theme_actions_receive_the_current_canonical_root(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (settings, visual) = fixture::add_settings_window_view(None, Some(Section::Appearance), cx);
    let reader = visual
        .update(|window, cx| fixture::new_reader_in_window(ReaderOpts::default(), window, cx));
    visual.run_until_parked();
    // No shared store: this is the legacy appearance persistence path.
    visual.update(|_, cx| assert!(!ui_state::installed(cx)));
    visual.update(|_, cx| settings.set_reader(Some(&reader), cx));
    for (name, theme) in [("first-vault", "nord"), ("second-vault", "paper")] {
        let vault = PathBuf::from(name);
        visual.update(|_, cx| reader.set_vault_root(vault.clone(), cx));
        visual.run_until_parked();
        let bounds = visual
            .debug_bounds(format!("theme-picker-{theme}").leak())
            .expect("production theme card rendered");
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                fixture::theme_action_vault(cx),
                Some(vault),
                "theme action must protect the current canonical root after a vault switch"
            );
        });
    }
    visual.update(|_, cx| settings.set_reader(None, cx));
    visual.run_until_parked();
    let bounds = visual.debug_bounds("theme-picker-okilum").unwrap();
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(fixture::theme_action_vault(cx), None);
    });
}

/// Both visible hex views serialize the same authored RGB; alpha keeps
/// the library's existing rounding convention and original state value.
#[gpui::test]
fn colour_picker_hex_views_preserve_rgb_and_existing_alpha(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (picker, visual) = cx.add_window_view(ColorPickerState::new);
    for (value, expected) in [
        (0x16a34a, "#16A34A"),
        (0x3a7bd5, "#3A7BD5"),
        (0x000000, "#000000"),
        (0xffffff, "#FFFFFF"),
        (0xff0000, "#FF0000"),
        (0x00ff00, "#00FF00"),
        (0x0000ff, "#0000FF"),
    ] {
        for (alpha, suffix) in [
            (1., ""),
            (0., "00"),
            (0.1, "1A"),
            (0.5, "80"),
            (128. / 255., "80"),
        ] {
            visual.update(|window, cx| {
                let color: Hsla = rgb(value).into();
                picker.update(cx, |picker, cx| {
                    picker.set_value(Hsla { a: alpha, ..color }, window, cx)
                });
            });
            visual.run_until_parked();
            picker.read_with(visual, |picker, cx| {
                let expected = format!("{expected}{suffix}");
                assert_eq!(picker.hex_input().read(cx).value().as_str(), expected);
                let actual = picker.value().unwrap();
                assert_eq!(gpui_component::Colorize::to_hex(&actual), expected);
                assert_eq!(
                    actual.a, alpha,
                    "formatting must not quantize the stored alpha"
                );
            });
        }
    }
}

/// #1399: a custom colour is typed and applied through the real Settings
/// field; anything that is not a whole `#RRGGBB` is named in place and
/// changes nothing. The colour persists canonically, comes back after a
/// reload, is the one marked swatch, and every window of that vault (and
/// only that vault) draws it.
#[gpui::test]
fn custom_vault_colour_is_typed_applied_and_shown_in_every_window_of_that_vault(
    cx: &mut TestAppContext,
) {
    let fixture_dir = tempfile::tempdir().unwrap();
    let root = fixture_dir.path().join("vault");
    let other = fixture_dir.path().join("other");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&other).unwrap();
    let state = fixture_dir.path().join("state");
    let stored_path = state.join("reader-ui.json");
    cx.update(|cx| {
        gpui_component::init(cx);
        fixture::bind_keys(cx);
        ui_state::install(&state, cx);
    });
    let open = |vault: &Path, cx: &mut TestAppContext| {
        let (window, view) = fixture::add_reader_window(ReaderOpts::default(), cx);
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(size(px(1200.), px(700.)));
        visual.update(|_, cx| view.open_notes_panel_for_vault(vault.to_owned(), cx));
        visual.run_until_parked();
        (view, visual)
    };
    let (first_reader, mut first) = open(&root, cx);
    let (_, mut second) = open(&root, cx);
    let (_, mut unrelated) = open(&other, cx);
    fn open_settings<'a>(
        reader: &ReaderHandle,
        cx: &'a mut TestAppContext,
    ) -> (SettingsHandle, &'a mut VisualTestContext) {
        let (settings, visual) =
            fixture::add_settings_window_view(Some(reader), Some(Section::Vaults), cx);
        visual.simulate_resize(size(px(1400.), px(1000.)));
        visual.run_until_parked();
        (settings, visual)
    }
    let (settings, visual) = open_settings(&first_reader, cx);
    let redraw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        redraw(visual);
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is rendered"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    // Replace the field's text by typing, as a user would.
    let type_in_field = |visual: &mut VisualTestContext, text: &str| {
        click(visual, "settings-vault-color-input");
        visual.simulate_keystrokes(select_all);
        visual.simulate_keystrokes("backspace");
        if !text.is_empty() {
            visual.simulate_input(text);
        }
        visual.run_until_parked();
    };
    let current =
        |visual: &mut VisualTestContext| visual.update(|_, cx| ui_state::vault_color(&root, cx));
    let stored = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| ui_state::flush(cx));
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&stored_path).unwrap()).unwrap();
        json["vault_colors"][root.to_str().unwrap()]
            .as_str()
            .map(str::to_owned)
    };
    let invalid =
        |visual: &mut VisualTestContext| visual.read(|cx| settings.vault_color_rejected(cx));
    let marked = |visual: &mut VisualTestContext| {
        let choices = vault_color_swatch_choices(current(visual));
        assert_eq!(
            choices.iter().filter(|(_, selected)| *selected).count(),
            1,
            "exactly one swatch is marked: {choices:?}"
        );
        assert_eq!(
            &choices[..9]
                .iter()
                .map(|(color, _)| *color)
                .collect::<Vec<_>>()[..],
            &std::iter::once(None)
                .chain(brand::VaultColor::ALL.map(Some))
                .collect::<Vec<_>>()[..],
            "None and every preset stay offered"
        );
        choices
            .into_iter()
            .find(|(_, selected)| *selected)
            .unwrap()
            .0
    };

    // Nothing set: «None» is marked, there is no custom swatch.
    redraw(visual);
    assert_eq!(marked(visual), None);
    assert!(visual.debug_bounds("settings-vault-color-none").is_some());
    assert!(visual.debug_bounds("settings-vault-color-custom").is_none());
    // A preset first, so rejected text has a previous value to keep.
    click(visual, "settings-vault-color-teal");
    assert_eq!(current(visual), Some(brand::VaultColor::Teal));
    assert_eq!(stored(visual).as_deref(), Some("teal"));
    redraw(visual);
    let help_before = visual
        .debug_bounds("settings-vault-color-custom-help")
        .unwrap();
    let apply_before = visual.debug_bounds("settings-vault-color-apply").unwrap();

    // Empty, partial and malformed text: named in place, nothing applied.
    for (text, by_enter) in [
        ("", false),
        ("#3a7", true),
        ("#3a7bd", false),
        ("3a7bd5", false),
        ("#3a7bdg", true),
        ("#3a7bd5f", false),
    ] {
        type_in_field(visual, text);
        assert!(!invalid(visual), "{text:?}: typing alone does not complain");
        if by_enter {
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
        } else {
            click(visual, "settings-vault-color-apply");
        }
        assert!(invalid(visual), "{text:?} is named as not a colour");
        assert_eq!(current(visual), Some(brand::VaultColor::Teal), "{text:?}");
        assert_eq!(stored(visual).as_deref(), Some("teal"), "{text:?}");
        redraw(visual);
        assert_eq!(
            visual
                .debug_bounds("settings-vault-color-custom-help")
                .unwrap()
                .size
                .height,
            help_before.size.height,
            "the complaint replaces the help line without moving the row"
        );
        assert_eq!(
            visual.debug_bounds("settings-vault-color-apply").unwrap(),
            apply_before
        );
    }
    visual.read(|cx| {
        assert_eq!(
            settings.vault_color_input_value(cx),
            "#3a7bd5f",
            "rejected text stays in the field to be corrected"
        );
    });
    // Editing clears the complaint; Apply then takes a valid colour in
    // any case and stores it canonically. Preset -> custom.
    type_in_field(visual, "#3A7bD5");
    assert!(!invalid(visual), "editing clears the complaint");
    assert_eq!(current(visual), Some(brand::VaultColor::Teal), "not yet");
    click(visual, "settings-vault-color-apply");
    let typed = brand::VaultColor::Custom([0x3a, 0x7b, 0xd5]);
    assert!(!invalid(visual));
    assert_eq!(current(visual), Some(typed));
    assert_eq!(stored(visual).as_deref(), Some("#3a7bd5"));
    assert_eq!(marked(visual), Some(typed), "the custom swatch is marked");
    redraw(visual);
    assert!(visual.debug_bounds("settings-vault-color-custom").is_some());
    assert!(
        visual.debug_bounds("settings-title-tint").is_some(),
        "a custom colour offers the title tint like a preset"
    );
    // Every window of this vault draws it; the other vault stays plain.
    for window in [&mut first, &mut second] {
        redraw(window);
        assert!(window.debug_bounds("vault-accent-line").is_some());
        assert!(window.debug_bounds("title-vault-accent").is_some());
    }
    redraw(&mut unrelated);
    assert!(
        unrelated.debug_bounds("vault-accent-line").is_none(),
        "positive control: only this vault's windows change"
    );
    // The swatch shows the colour actually drawn in the live theme.
    visual.update(|_, cx| {
        let shown = typed.color(cx);
        let dark = cx.theme().is_dark();
        assert_eq!(shown, typed.display(brand::theme_id(cx), dark));
    });

    // Reload: a new Store from the same directory and a fresh Settings
    // window read the same colour back and prefill the field with it.
    visual.update(|_, cx| ui_state::flush(cx));
    cx.update(|cx| ui_state::install(&state, cx));
    let (settings, visual) = open_settings(&first_reader, cx);
    redraw(visual);
    assert_eq!(
        visual.update(|_, cx| ui_state::vault_color(&root, cx)),
        Some(typed)
    );
    assert!(visual.debug_bounds("settings-vault-color-custom").is_some());
    visual.read(|cx| {
        assert_eq!(settings.vault_color_input_value(cx), "#3A7BD5");
        let picker = settings.vault_color_picker(cx);
        let picker = picker.read(cx);
        assert_eq!(picker.hex_input().read(cx).value().as_str(), "#3A7BD5");
        assert_eq!(
            gpui_component::Colorize::to_hex(&picker.value().unwrap()),
            "#3A7BD5"
        );
        assert!(!settings.vault_color_rejected(cx));
    });

    // #2202: real library picker changes are drafts until Apply. Cancel
    // restores both controls without writing the selected draft to disk.
    click(visual, "settings-vault-color-picker");
    let picker = visual.read(|cx| settings.vault_color_picker(cx));
    assert!(picker.read_with(visual, |picker, _| picker.is_open()));
    visual.update(|window, cx| {
        picker.update(cx, |picker, cx| {
            picker.select_color(rgb(0x123456).into(), window, cx)
        });
    });
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(settings.vault_color_input_value(cx), "#123456");
    });
    assert_eq!(
        stored(visual).as_deref(),
        Some("#3a7bd5"),
        "picker alone cannot persist"
    );
    click(visual, "settings-vault-color-cancel");
    visual.read(|cx| {
        assert_eq!(settings.vault_color_input_value(cx), "#3A7BD5");
    });
    assert_eq!(current(visual), Some(typed));
    visual.update(|window, cx| {
        picker.update(cx, |picker, cx| {
            picker.select_color(rgb(0x123456).into(), window, cx)
        });
    });
    visual.run_until_parked();
    click(visual, "settings-vault-color-apply");
    assert_eq!(stored(visual).as_deref(), Some("#123456"));
    type_in_field(visual, "#16A34A");
    visual.read(|cx| {
        let picker = settings.vault_color_picker(cx);
        let picker = picker.read(cx);
        assert_eq!(picker.hex_input().read(cx).value().as_str(), "#16A34A");
        assert_eq!(
            gpui_component::Colorize::to_hex(&picker.value().unwrap()),
            "#16A34A"
        );
    });
    click(visual, "settings-vault-color-cancel");
    // A fresh Settings entity reopens with the authored RGB, not its
    // contrast-adapted display colour (the renderer keeps that adaptation).
    let (settings, visual) = open_settings(&first_reader, cx);
    visual.read(|cx| {
        let value = settings.vault_color_picker(cx).read(cx).value().unwrap();
        let rgb = value.to_rgb();
        assert_eq!(
            [
                (rgb.r * 255.).round() as u8,
                (rgb.g * 255.).round() as u8,
                (rgb.b * 255.).round() as u8
            ],
            [0x12, 0x34, 0x56]
        );
    });
    type_in_field(visual, "#ABCDEF");
    click(visual, "settings-vault-color-pink");
    click(visual, "settings-vault-color-cancel");
    assert_eq!(
        current(visual),
        Some(brand::VaultColor::Pink),
        "cancel keeps latest saved preset"
    );
    assert_eq!(stored(visual).as_deref(), Some("pink"));

    // Custom -> preset -> custom (by Enter) -> None.
    click(visual, "settings-vault-color-pink");
    let now = visual.update(|_, cx| ui_state::vault_color(&root, cx));
    assert_eq!(now, Some(brand::VaultColor::Pink));
    redraw(visual);
    assert!(
        visual.debug_bounds("settings-vault-color-custom").is_none(),
        "a preset leaves no custom swatch"
    );
    click(visual, "settings-vault-color-input");
    visual.simulate_keystrokes(select_all);
    visual.simulate_input("#FFFFFF");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let now = visual.update(|_, cx| ui_state::vault_color(&root, cx));
    assert_eq!(now, Some(brand::VaultColor::Custom([255, 255, 255])));
    click(visual, "settings-vault-color-none");
    let now = visual.update(|_, cx| ui_state::vault_color(&root, cx));
    assert_eq!(now, None);
    visual.update(|_, cx| ui_state::flush(cx));
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&stored_path).unwrap()).unwrap();
    assert!(json["vault_colors"].get(root.to_str().unwrap()).is_none());
    for window in [&mut first, &mut second] {
        redraw(window);
        assert!(window.debug_bounds("vault-accent-line").is_none());
    }
}

#[gpui::test]
fn hidden_files_setting_uses_the_reader_toggle(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (settings, visual) = fixture::add_settings_window_view(None, None, cx);
    let reader = visual.update(|window, cx| {
        fixture::new_synthetic_reader_no_sidebar(PathBuf::from("/synthetic-vault"), window, cx)
    });
    visual.update(|_, cx| {
        settings.set_reader(Some(&reader), cx);
        settings.set_section(Section::Sidebar, cx);
    });
    visual.run_until_parked();
    visual.read(|cx| assert!(!reader.show_hidden_state(cx).0));
    let bounds = visual
        .debug_bounds("settings-hidden-files")
        .expect("vault setting rendered");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    visual.read(|cx| {
        let (sidebar_hidden, tree_hidden) = reader.show_hidden_state(cx);
        assert!(sidebar_hidden);
        assert!(tree_hidden);
    });
}

#[gpui::test]
fn settings_files_shows_the_syncthing_ignore_state_and_its_button(cx: &mut TestAppContext) {
    // #1248: the same state and the same button as the offer when the vault opens.
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        fixture::test_init(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join(".stfolder")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("Note.md"), "# Note\n").unwrap();
    let before: &[u8] = b".archive-index\n// kept as it is\n";
    std::fs::write(root.join(".stignore"), before).unwrap();
    let (settings, visual) = fixture::add_settings_window_view(None, None, cx);
    let reader = visual.update(|window, cx| {
        fixture::new_reader_in_window(
            ReaderOpts {
                vault: Some(root.clone()),
                note: Some("Note.md".into()),
                index_dir: Some(temp.path().join("index")),
                session_directory: Some(temp.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        settings.set_reader(Some(&reader), cx);
        settings.set_section(Section::Vaults, cx);
    });
    visual.run_until_parked();
    // The offer's own toast goes away first, so the button clicked is the Settings one.
    visual.executor().advance_clock(Duration::from_secs(25));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("settings-stignore-add").is_some(),
        "the row is shown for a Syncthing vault without the lines"
    );
    assert_eq!(
        std::fs::read(root.join(".stignore")).unwrap(),
        before,
        "showing the row writes nothing"
    );
    let button = visual.debug_bounds("settings-stignore-add").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    let after = std::fs::read(root.join(".stignore")).unwrap();
    assert!(after.starts_with(before), "every other byte stays");
    assert!(String::from_utf8(after).unwrap().contains(".okilum-save-*"));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("settings-stignore-add").is_none(),
        "nothing left to add"
    );
    assert!(
        visual.debug_bounds("settings-stignore").is_some(),
        "the row now says the lines are ignored"
    );
    // A vault that is not a Syncthing folder has no such row.
    std::fs::remove_dir(root.join(".stfolder")).unwrap();
    visual.update(|window, cx| reader.check_stignore(window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("settings-stignore").is_none());
}

#[gpui::test]
fn issue2755_settings_caption_keeps_original_press_drag_and_platform_ownership(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        fixture::test_init(cx);
        let options = fixture::window_options(None, cx);
        assert_eq!(options.kind, gpui::WindowKind::Floating);
        assert!(!options.is_minimizable);
        let caption = options.titlebar.unwrap();
        if cfg!(target_os = "macos") {
            assert!(
                options.app_owns_titlebar_drag,
                "client dispatches the original press"
            );
            assert!(caption.appears_transparent, "no grey native strip");
            assert_eq!(
                caption.traffic_light_position,
                TitleBar::title_bar_options().traffic_light_position
            );
            assert_eq!(caption.title.as_deref(), Some("Okilum Settings"));
        } else {
            let original = TitleBar::window_options();
            assert_eq!(
                options.app_owns_titlebar_drag,
                original.app_owns_titlebar_drag
            );
            assert_eq!(
                caption.appears_transparent,
                original.titlebar.unwrap().appears_transparent
            );
        }
    });
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn issue2770_actual_settings_caption_moves_on_first_press_and_close_stays_interactive(
    cx: &mut TestAppContext,
) {
    use fixture::caption;
    use gpui::{MouseButton, MouseDownEvent};
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
    });
    cx.update(fixture::show_about);
    cx.run_until_parked();
    let handle = cx.read(fixture::settings_window_handle);
    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let row = visual.debug_bounds("settings-window-actions").unwrap();
    let close = visual.debug_bounds("settings-close").unwrap();
    caption::take_requests();
    let position = point(row.right() - px(3.), row.center().y);
    visual.simulate_event(MouseDownEvent {
        position,
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: true,
        modifiers: Modifiers::default(),
    });
    assert_eq!(caption::take_requests(), [caption::NativeAction::Move]);
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.simulate_click(close.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(caption::take_requests().is_empty());
    assert!(!cx.read(|cx| cx.windows().contains(&handle.into())));
}

#[gpui::test]
fn window_chrome_settings_about_closes_with_escape_shortcut_and_action(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
    });
    let owner = fixture::add_bare_settings_window(cx);
    for path in 0..4 {
        cx.update(fixture::show_about);
        cx.run_until_parked();
        let handle = cx.read(fixture::settings_window_handle);
        assert!(cx.read(|cx| cx.windows().contains(&handle.into())));
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("window-title-bar").is_some(),
            !cfg!(target_os = "macos"),
            "macOS uses its original-press caption; Linux/Windows keep TitleBar"
        );
        if cfg!(target_os = "macos") {
            let actions = visual.debug_bounds("settings-window-actions").unwrap();
            let close = visual.debug_bounds("settings-close").unwrap();
            assert!(close.top() >= actions.top());
            assert!(close.bottom() <= gpui_component::TITLE_BAR_HEIGHT);
        }
        match path {
            0 => visual.simulate_keystrokes("escape"),
            1 => visual.simulate_keystrokes("secondary-w"),
            2 => visual.dispatch_action(CloseSettings),
            _ => {
                let close = visual.debug_bounds("settings-close").unwrap();
                visual.simulate_click(close.center(), Modifiers::default());
            }
        }
        visual.run_until_parked();
        assert!(
            !cx.read(|cx| cx.windows().contains(&handle.into())),
            "close path {path} must remove the Settings window"
        );
        assert!(
            cx.read(|cx| cx.windows().contains(&owner)),
            "closing Settings must leave its owner open"
        );
    }
}

#[gpui::test]
fn window_chrome_reader_prefers_compositor_decorations(cx: &mut TestAppContext) {
    // None is GPUI's SSD preference. Its Wayland backend falls back to CSD
    // when xdg-decoration is absent and honors the compositor's configure.
    cx.update(|cx| {
        assert!(fixture::reader_open_window_options(cx)
            .window_decorations
            .is_none());
        assert!(TitleBar::window_options().window_decorations.is_none());
    });
}

#[gpui::test]
fn application_menu_finds_active_reader_and_reuses_settings_window(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (owner, visual) = fixture::add_reader_window_view(ReaderOpts::default(), cx);
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.activate_window();
        fixture::show(cx);
    });
    visual.run_until_parked();
    let first = visual.update(|_, cx| {
        let handle = fixture::settings_window_handle(cx);
        let settings = fixture::settings_from_root(handle.read(cx).unwrap());
        assert_eq!(settings.reader_entity_id(cx), Some(owner.entity_id()));
        handle.window_id()
    });
    visual.update(|window, cx| {
        window.activate_window();
        fixture::show(cx);
    });
    visual.run_until_parked();
    visual.update(|_, cx| assert_eq!(fixture::settings_window_handle(cx).window_id(), first));
}

#[gpui::test]
fn about_keeps_each_reader_owner_and_reuses_only_its_own_window(cx: &mut TestAppContext) {
    cx.update(fixture::test_init);
    let (_, first) = fixture::add_reader_window_view(ReaderOpts::default(), cx);
    let mut first = first.clone();
    let (_, second) = fixture::add_reader_window_view(ReaderOpts::default(), cx);
    let mut second = second.clone();
    first.update(fixture::about_show_about);
    first.run_until_parked();
    let first_about = cx.read(fixture::settings_window_handle);
    second.update(fixture::about_show_about);
    second.run_until_parked();
    let second_about = cx.read(fixture::settings_window_handle);
    assert_ne!(first_about, second_about, "each Reader needs its own About");
    for (mut reader, about) in [(first.clone(), first_about), (second.clone(), second_about)] {
        reader.update(|window, cx| {
            assert_eq!(
                reader_owned_windows::owner(about.into(), cx),
                window.window_handle()
            );
        });
        let mut tool = VisualTestContext::from_window(about.into(), cx);
        tool.update(fixture::about_show_about);
        tool.run_until_parked();
        cx.read(|cx| {
            assert_eq!(fixture::settings_window_handle(cx), about);
            assert_eq!(cx.windows().len(), 4, "reopen must reuse the owner's tool");
        });
        about
            .update(cx, |root, _, cx| {
                let settings = fixture::settings_from_root(root);
                assert!(settings.section(cx) == Section::About);
            })
            .unwrap();
    }
    first.update(|window, _| window.remove_window());
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!cx.windows().contains(&first_about.into()));
        assert!(cx.windows().contains(&second_about.into()));
    });
}

/// Settings records why it closed (#2805): GNOME's drawn close button and
/// the owner's closure both run its close procedure.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2805_settings_closes_record_their_origin(cx: &mut TestAppContext) {
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
        fixture::record_closes_with_drawn_controls(state.path(), cx);
    });
    let (_, visual) = fixture::add_reader_window_view(ReaderOpts::default(), cx);
    let mut visual = visual.clone();
    visual.simulate_resize(size(px(1200.), px(900.)));
    let open = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            window.activate_window();
            fixture::show(cx);
        });
        visual.run_until_parked();
        visual.update(|_, cx| fixture::settings_window_handle(cx))
    };
    let first = open(&mut visual);
    let mut settings = VisualTestContext::from_window(first.into(), cx);
    settings.update(|window, cx| window.draw(cx).clear(cx));
    let close = settings
        .debug_bounds("window-control-close")
        .expect("Settings draws GNOME's close button");
    settings.simulate_click(close.center(), Modifiers::default());
    settings.run_until_parked();
    assert!(!cx.read(|cx| cx.windows().contains(&first.into())));
    let second = open(&mut visual);
    visual.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(!cx.read(|cx| cx.windows().contains(&second.into())));
    let origin_of = |handle: WindowHandle<Root>| {
        fixture::logged_window_closed_origin(state.path(), handle.window_id())
    };
    assert_eq!(origin_of(first).as_deref(), Some("title bar close button"));
    assert_eq!(origin_of(second).as_deref(), Some("owner window closed"));
}

#[gpui::test]
fn owned_settings_center_reuse_escape_and_close_with_owner(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
    });
    let (_, visual) = fixture::add_reader_window_view(ReaderOpts::default(), cx);
    // Own the visual context so the parent context can drive other windows.
    let mut visual = visual.clone();
    visual.simulate_resize(size(px(1200.), px(900.)));
    let main = visual.update(|window, cx| {
        window.activate_window();
        fixture::show(cx);
        window.window_handle()
    });
    visual.run_until_parked();
    let handle = visual.update(|owner, cx| {
        let handle = fixture::settings_window_handle(cx);
        assert_eq!(
            reader_owned_windows::owner(handle.into(), cx),
            owner.window_handle()
        );
        let center = owner.bounds().center();
        handle
            .update(cx, |_, window, _| {
                assert_eq!(
                    window.bounds().center(),
                    center,
                    "center over the actual owner"
                );
                assert!(!window.is_minimizable());
            })
            .unwrap();
        handle
    });
    let mut settings = VisualTestContext::from_window(handle.into(), cx);
    settings.update(|window, cx| {
        window.activate_window();
        fixture::show(cx);
    });
    settings.run_until_parked();
    settings.update(|_, cx| {
        assert_eq!(fixture::settings_window_handle(cx), handle);
        assert_eq!(cx.windows().len(), 2, "reopen must focus the same window");
    });
    settings.simulate_keystrokes("escape");
    settings.run_until_parked();
    assert!(
        cx.read(|cx| cx.windows().contains(&main)),
        "Escape leaves owner usable"
    );
    visual.update(|window, cx| {
        window.activate_window();
        fixture::show(cx);
    });
    visual.run_until_parked();
    let reopened = visual.update(|_, cx| fixture::settings_window_handle(cx));
    let unrelated = fixture::add_bare_settings_window(cx);
    visual.update(|window, _| window.remove_window());
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(
            !cx.windows().contains(&reopened.into()),
            "owner closure closes Settings"
        );
        assert!(
            cx.windows().contains(&unrelated),
            "unrelated windows stay open"
        );
    });
}

/// #3107: a search result opens its page, Escape clears the search before it
/// closes Settings, and finding Sync does not turn Sync on.
#[gpui::test]
fn issue3107_search_opens_the_page_of_a_setting(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
        // The test default has every module on.
        fixture::set_feature_enabled(Feature::Sync, false, cx);
    });
    let (settings, visual) = fixture::add_settings_window_view(None, Some(Section::Appearance), cx);
    visual.run_until_parked();
    let search = |visual: &mut VisualTestContext, text: &str| {
        let input = visual.debug_bounds("settings-search").unwrap();
        visual.simulate_click(input.center(), Modifiers::default());
        visual.simulate_input(text);
        visual.run_until_parked();
    };
    search(visual, "fences");
    assert!(visual.debug_bounds("settings-search-result-0").is_some());
    assert!(visual.debug_bounds("settings-search-result-1").is_none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.read(|cx| assert!(settings.section(cx) == Section::Editor));
    assert!(visual.debug_bounds("settings-search-results").is_none());
    assert!(visual
        .debug_bounds("setting-help-Close code fences")
        .is_some());

    search(visual, "zebra");
    assert!(visual.debug_bounds("settings-search-results").is_some());
    assert!(visual.debug_bounds("settings-search-result-0").is_none());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("settings-search-results").is_none());
    visual.update(|_, cx| assert_eq!(cx.windows().len(), 1));
    visual.read(|cx| assert!(settings.section(cx) == Section::Editor));

    search(visual, "syncthing");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.read(|cx| {
        assert!(settings.section(cx) == Section::Features);
        assert!(!fixture::feature_enabled(Feature::Sync, cx));
    });
}

/// #3107: T3 is part of Agents and T3 and shows while the module is on.
#[gpui::test]
fn issue3107_agents_page_shows_t3_only_with_the_module(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::set_feature_enabled(Feature::Agents, false, cx);
    });
    let (_, visual) = fixture::add_settings_window_view(None, Some(Section::Agents), cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("settings-agents-t3").is_none());
    visual.update(|_, cx| fixture::set_feature_enabled(Feature::Agents, true, cx));
    visual.run_until_parked();
    assert!(visual.debug_bounds("settings-agents-t3").is_some());
}

fn issue3107_search(visual: &mut VisualTestContext, text: &str) {
    let input = visual.debug_bounds("settings-search").unwrap();
    visual.simulate_click(input.center(), Modifiers::default());
    visual.simulate_input(text);
    visual.run_until_parked();
}

/// #3107: a command that opens a page is not hidden behind an earlier search.
#[gpui::test]
fn issue3107_explicit_entry_clears_an_open_search(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
        fixture::show(cx);
    });
    cx.run_until_parked();
    let handle = cx.read(fixture::settings_window_handle);
    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    visual.run_until_parked();
    issue3107_search(&mut visual, "fences");
    assert!(visual.debug_bounds("settings-search-results").is_some());
    visual.update(|_, cx| fixture::show_t3(cx));
    visual.run_until_parked();
    assert!(visual.debug_bounds("settings-search-results").is_none());
    assert!(visual.debug_bounds("settings-agents-t3").is_some());
}

/// #3107: T3 without its module leads to the switch that turns it on.
#[gpui::test]
fn issue3107_search_for_t3_shows_the_module_switch(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
        fixture::set_feature_enabled(Feature::Agents, false, cx);
    });
    let (settings, visual) = fixture::add_settings_window_view(None, Some(Section::About), cx);
    visual.run_until_parked();
    issue3107_search(visual, "t3");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.read(|cx| {
        assert!(settings.section(cx) == Section::Features);
        assert!(!fixture::feature_enabled(Feature::Agents, cx));
    });
    assert!(visual.debug_bounds("setting-found-Agents").is_some());
}

/// #3107: the selected result stays visible, and so does the opened row.
#[gpui::test]
fn issue3107_selection_and_found_row_scroll_into_view(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
    });
    let (_, visual) = fixture::add_settings_window_view(None, Some(Section::About), cx);
    visual.simulate_resize(size(px(700.), px(440.)));
    visual.run_until_parked();
    let settle = |visual: &mut VisualTestContext| {
        for _ in 0..3 {
            visual.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
        }
    };
    let inside = |visual: &mut VisualTestContext, selector: &'static str| {
        let view = visual.debug_bounds("settings-content").unwrap();
        let row = visual.debug_bounds(selector).unwrap();
        row.top() >= view.top() && row.bottom() <= view.bottom()
    };
    issue3107_search(visual, "note");
    settle(visual);
    let last = (0..)
        .map(|index| -> &'static str { format!("settings-search-result-{index}").leak() })
        .take_while(|selector| visual.debug_bounds(selector).is_some())
        .last()
        .unwrap();
    assert!(
        !inside(visual, last),
        "positive control: the list is longer"
    );
    visual.simulate_keystrokes("up");
    settle(visual);
    assert!(
        inside(visual, last),
        "the selection wraps to the last result"
    );

    visual.simulate_keystrokes("escape");
    issue3107_search(visual, "pomoi token");
    visual.simulate_keystrokes("enter");
    settle(visual);
    assert!(inside(visual, "setting-found-pomoi.co token"));
}

/// #3107: a found row is highlighted only in the window that searched.
#[gpui::test]
fn issue3107_found_row_belongs_to_one_window(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        fixture::install(cx);
    });
    let (_, first) = fixture::add_settings_window_view(None, Some(Section::Editor), cx);
    let mut first = first.clone();
    let (_, second) = fixture::add_settings_window_view(None, Some(Section::Editor), cx);
    let mut second = second.clone();
    first.run_until_parked();
    issue3107_search(&mut first, "fences");
    first.simulate_keystrokes("enter");
    first.run_until_parked();
    for visual in [&mut second, &mut first] {
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    assert!(first
        .debug_bounds("setting-found-Close code fences")
        .is_some());
    assert!(second
        .debug_bounds("setting-help-Close code fences")
        .is_some());
    assert!(second
        .debug_bounds("setting-found-Close code fences")
        .is_none());
}

/// #4383: the search finds the switch, and the switch turns line numbers on.
#[gpui::test]
fn issue4383_line_numbers_switch_is_found_and_works(cx: &mut TestAppContext) {
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        fixture::test_init(cx);
        okilum_shell_kit::reader_ui_state::install(state.path(), cx);
    });
    let (settings, visual) = fixture::add_settings_window_view(None, Some(Section::Appearance), cx);
    visual.run_until_parked();
    issue3107_search(visual, "line numbers");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.read(|cx| assert!(settings.section(cx) == Section::Editor));
    let switch = visual
        .debug_bounds("settings-note-line-numbers-control")
        .unwrap();
    for on in [true, false] {
        visual.simulate_click(switch.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.read(okilum_shell_kit::reader_ui_state::note_line_numbers),
            on
        );
    }
}
