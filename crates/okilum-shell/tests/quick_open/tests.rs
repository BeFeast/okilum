use gpui::{point, px, size, Modifiers, TestAppContext, VisualTestContext};
use okilum_core::document_links::prepared::LinkStatus;
use okilum_core::properties::PropertyValue;
use okilum_core::quick_open::{is_agent_file, FileFilter};
use okilum_shell::quick_open_fixture::{
    install_feedback, sidebar_now, test_init_and_bind_keys, QuickOpenReader, QuickOpenReaderOpts,
};
use okilum_shell_kit::quick_open::{result_folder, result_location};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

#[gpui::test]
fn aliases_open_the_canonical_note_from_quick_open_and_body_links(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let source =
        "---\ntype: Quarter\naliases: ['[[Winter alias]]']\nrelated: '[[start]]'\n---\n# Quarterly plans\n";
    std::fs::write(root.join("24q4.md"), source).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\nSee [[Winter alias]].\n").unwrap();
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            panel_settings_override: Some(fixture.path().join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let url = reader
        .link_url_for_target("Winter alias", visual)
        .expect("body alias positive control");
    assert_eq!(
        reader.prepared_link_status(&url, visual),
        Some(LinkStatus::Resolved)
    );
    reader.handle_link(&url, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "24q4.md");
    assert_eq!(
        reader.properties_summary(visual),
        "Quarter · 1 relation",
        "alias declaration does not inflate relations"
    );
    assert_eq!(
        reader.property_value("aliases", visual),
        Some(PropertyValue::List(vec![PropertyValue::Text(
            "Winter alias".into()
        )]))
    );
    reader.open_note_at("start.md", visual);
    visual.run_until_parked();
    reader.open_quick_open(false, visual);
    reader.set_query_and_refresh("Winter alias", visual);
    visual.run_until_parked();
    let rows = reader.rows(visual);
    assert_eq!(
        rows.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
        ["24q4.md"]
    );
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "24q4.md");
    assert_eq!(
        std::fs::read_to_string(root.join("24q4.md")).unwrap(),
        source,
        "read-only aliases never rewrite canonical source"
    );
    // An alias-only edit must invalidate an unchanged source's prepared
    // link and the palette while the Reader stays open.
    reader.open_note_at("start.md", visual);
    visual.run_until_parked();
    std::fs::write(
        root.join("24q4.md"),
        source.replace("Winter alias", "Summer alias"),
    )
    .unwrap();
    reader.apply_vault_changes(
        okilum_core::Changes {
            changed: BTreeSet::from(["24q4.md".into()]),
            ..Default::default()
        },
        visual,
    );
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "start.md");
    let link_url = reader.link_url_for_target("Winter alias", visual).unwrap();
    assert_eq!(
        reader.prepared_link_status(&link_url, visual),
        Some(LinkStatus::MissingDocument)
    );
    for (query, count) in [("Winter alias", 0), ("Summer alias", 1)] {
        reader.open_quick_open(false, visual);
        reader.set_query_and_refresh(query, visual);
        visual.run_until_parked();
        assert_eq!(reader.rows(visual).len(), count, "{query}");
    }
}

#[gpui::test]
fn content_palette_keeps_hebrew_and_human_property_and_target_context(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Projects")).unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    std::fs::write(root.join("Projects/roadcanary.md"), "# Human Roadmap").unwrap();
    let source = "---\nqa_label: שלום\nupdated: 2026-10-08\n---\n# Source\nRead [[Projects/roadcanary.md|the overview]]. שלום.";
    std::fs::write(root.join("source.md"), source).unwrap();
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(temp.path().join("index")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for query in ["שלום", "roadcanary", "updated"] {
        reader.open_quick_open(true, visual);
        reader.set_query_and_refresh(query, visual);
        visual.run_until_parked();
        let rows = reader.rows(visual);
        let ix = rows
            .iter()
            .position(|h| h.path == "source.md")
            .expect("indexed source positive control");
        let snippets = reader.snippets(visual);
        let snippet = &snippets[ix];
        assert!(!snippet.text.contains("qa_label"));
        match query {
            "שלום" => {
                assert_eq!(&snippet.text[snippet.highlights[0].clone()], "שלום");
                let property = snippet.property_match.as_ref().unwrap();
                assert_eq!(property.text, "Property · Qa label: שלום");
                assert_eq!(&property.text[property.highlights[0].clone()], "שלום");
            }
            "roadcanary" => {
                let reason = snippet.hidden_match.as_ref().unwrap();
                assert_eq!(reason.text, "Link target: Human Roadmap");
                assert_eq!(&reason.text[reason.highlights[0].clone()], "Human Roadmap");
            }
            _ => assert_eq!(
                snippet.property_match.as_ref().unwrap().text,
                "Property · Updated: 8 Oct 2026"
            ),
        }
    }
    assert_eq!(
        std::fs::read_to_string(root.join("source.md")).unwrap(),
        source
    );
}

#[gpui::test]
fn enter_typed_ahead_of_results_opens_the_top_result(cx: &mut TestAppContext) {
    // #1005: on slow hardware Enter can arrive before the final query's rows.
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    for name in ["Home.md", "Reading list.md", "Other.md"] {
        std::fs::write(root.join(name), format!("# {name}\n")).unwrap();
    }
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("Home.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.open_quick_open(false, visual);
    // Files lists matches once there is text (#1518).
    reader.set_query_and_refresh("r", visual);
    visual.run_until_parked();
    let (release, hold) = async_channel::bounded(1);
    reader.hold_next_query(hold, visual);
    reader.set_query_and_refresh("reading", visual);
    assert!(
        reader.is_running(visual),
        "the final query is still in flight"
    );
    assert!(
        !reader.rows(visual).is_empty(),
        "the previous rows stay while the query runs"
    );
    visual.simulate_keystrokes("enter");
    assert!(reader.is_open(visual), "Enter waits for this query's rows");
    assert!(reader.has_accept_when_ready(visual));
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert!(!reader.is_open(visual), "the held Enter was applied");
    assert_eq!(reader.current_rel(visual), "Reading list.md");

    // A reset after the held Enter cancels it: Escape on text, another
    // keystroke, or reopening must never open a note nobody chose.
    for (name, reset_kind) in [
        ("escape on text", 0),
        ("another keystroke", 1),
        ("reopen", 2),
    ] {
        reader.open_note("Home.md", visual);
        reader.open_quick_open(false, visual);
        visual.run_until_parked();
        let (release, hold) = async_channel::bounded(1);
        reader.hold_next_query(hold, visual);
        reader.set_query_and_refresh("reading", visual);
        reader.accept_quick_open(visual);
        assert!(reader.has_accept_when_ready(visual), "{name}: held");
        match reset_kind {
            0 => reader.set_query_and_refresh("", visual),
            1 => reader.set_query_and_refresh("other", visual),
            2 => reader.open_quick_open(true, visual),
            _ => unreachable!(),
        }
        release.try_send(()).unwrap();
        visual.run_until_parked();
        assert!(reader.is_open(visual), "{name}: palette stays open");
        assert_eq!(
            reader.current_rel(visual),
            "Home.md",
            "{name}: nothing opened"
        );
        reader.close_quick_open(visual);
    }
}

#[gpui::test]
fn content_results_stay_on_screen_until_the_next_query_answers(cx: &mut TestAppContext) {
    // #1006: a keystroke on a frequent word blanked the list for ~0.3 s.
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    for ix in 0..6 {
        std::fs::write(
            root.join(format!("Common {ix}.md")),
            "# Common\n\nmeridia text\n",
        )
        .unwrap();
    }
    std::fs::write(root.join("Rare.md"), "# Rare\n\nmeridian only here\n").unwrap();
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("Common 0.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    assert!(
        reader.has_searcher(visual),
        "index must publish before searching"
    );
    reader.open_quick_open(true, visual);
    reader.set_query_and_refresh("meridia", visual);
    visual.run_until_parked();
    let before: Vec<String> = reader
        .rows(visual)
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    assert_eq!(before.len(), 6, "the frequent word finds the common notes");

    let (release, hold) = async_channel::bounded(1);
    reader.hold_next_query(hold, visual);
    reader.set_selected(3, visual);
    reader.set_query_and_refresh("meridian", visual);
    visual.run_until_parked();
    assert!(
        reader.is_running(visual),
        "the new query is still in flight"
    );
    let paths: Vec<_> = reader
        .rows(visual)
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    assert_eq!(paths, before, "the previous results stay while it runs");
    assert_eq!(reader.snippets(visual).len(), before.len());
    assert_eq!(
        reader.result_query(visual),
        "meridia",
        "highlights belong to visible rows"
    );
    assert_eq!(
        reader.selected(visual),
        0,
        "a new query restarts the selection"
    );
    // A row on screen can be clicked even though it answers the previous text.
    reader.open_quick_open_row(1, visual);
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    assert_eq!(reader.current_rel(visual), before[1]);
    release.try_send(()).unwrap();
    visual.run_until_parked();

    // Positive control: once the answer arrives the rows are replaced, so the
    // check above could have failed.
    let (release, hold) = async_channel::bounded(1);
    reader.open_quick_open(true, visual);
    reader.set_query_and_refresh("meridia", visual);
    visual.run_until_parked();
    assert_eq!(reader.rows(visual).len(), 6);
    reader.hold_next_query(hold, visual);
    reader.set_query_and_refresh("meridian", visual);
    reader.set_selected(2, visual);
    visual.run_until_parked();
    release.try_send(()).unwrap();
    visual.run_until_parked();
    let paths: Vec<_> = reader
        .rows(visual)
        .into_iter()
        .map(|hit| hit.path)
        .collect();
    assert_eq!(paths, ["Rare.md"], "the answer replaces the previous rows");
    assert_eq!(reader.selected(visual), 0);

    // Cancellation retires the snapshot even while another worker is held.
    let (release, hold) = async_channel::bounded(1);
    reader.hold_next_query(hold, visual);
    reader.set_query_and_refresh("meridia", visual);
    visual.run_until_parked();
    assert!(
        !reader.rows(visual).is_empty(),
        "positive control: snapshot exists"
    );
    reader.set_query_and_refresh("", visual);
    assert!(
        reader.rows(visual).is_empty(),
        "empty input retires old results immediately"
    );
    assert!(reader.result_query(visual).is_empty());
    assert!(reader.result_root(visual).is_none());
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert!(
        reader.rows(visual).is_empty(),
        "cancelled reply cannot resurrect rows"
    );
    // Reopening, like closing, never shows rows of an earlier session.
    reader.open_quick_open(true, visual);
    assert!(reader.rows(visual).is_empty());
}

#[gpui::test]
fn incremental_palette_5000_notes_and_superseded_results(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(cx, QuickOpenReaderOpts::default());
    visual.run_until_parked();
    reader.install_synthetic_notes(
        (0..5000).map(|i| format!("area/Note {i}.md")),
        "area/Note 4999.md",
        visual,
    );
    visual.run_until_parked();
    assert!(
        reader.rows(visual).is_empty(),
        "Files waits for text (#1518)"
    );
    visual.simulate_input("Note");
    visual.run_until_parked();
    assert_eq!(reader.rows(visual)[0].path, "area/Note 4999.md");
    visual.simulate_keystrokes("down");
    assert_eq!(reader.selected(visual), 1);
    visual.simulate_keystrokes("up");
    assert_eq!(reader.selected(visual), 0);
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    assert!(!reader.is_open(visual));
    visual.simulate_keystrokes("ctrl-k");
    visual.run_until_parked();
    assert!(reader.is_open(visual));
    assert!(reader.input_is_focused(visual));
    for character in "Note 4999".chars() {
        visual.simulate_input(&character.to_string());
        visual.run_until_parked();
        assert!(
            !reader.rows(visual).is_empty(),
            "each character publishes results"
        );
    }
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(reader.is_open(visual));
    assert!(reader.input_value(visual).is_empty());
    assert!(reader.input_is_focused(visual));
    assert!(
        reader.rows(visual).is_empty(),
        "empty query returns Files to its hint (#1518)"
    );
    visual.simulate_keystrokes("escape");
    assert!(!reader.is_open(visual));
    assert!(
        reader.reader_is_focused(visual),
        "empty vault keeps a mounted focus target"
    );
    reader.open_quick_open(false, visual);
    visual.simulate_input("Note 4999");
    visual.run_until_parked();
    let (release, hold) = async_channel::bounded(1);
    reader.hold_next_query(hold, visual);
    assert_eq!(reader.rows(visual)[0].path, "area/Note 4999.md");
    // A real task remains in flight while subsequent edits replace pending work.
    for text in ["Note 1", "Note 25", "Note 4998"] {
        reader.set_query_and_refresh(text, visual);
    }
    visual.run_until_parked();
    assert_eq!(reader.input_value(visual), "Note 4998");
    assert!(reader.is_running(visual));
    assert_eq!(
        reader.rows(visual)[0].path,
        "area/Note 4999.md",
        "the previous rows stay until the final query answers"
    );
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(reader.rows(visual)[0].path, "area/Note 4998.md");
    reader.set_query_and_refresh("Note 25", visual);
    reader.bump_watcher_generation(visual);
    visual.run_until_parked();
    assert_eq!(
        reader.rows(visual)[0].path,
        "area/Note 4998.md",
        "old inventory result rejected"
    );
    reader.set_query_and_refresh("Note 1", visual);
    reader.set_vault_root(PathBuf::from("replacement-root"), visual);
    visual.run_until_parked();
    assert_eq!(
        reader.rows(visual)[0].path,
        "area/Note 4998.md",
        "old root result rejected"
    );
    reader.refresh_quick_open(visual);
    reader.close_quick_open(visual);
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    assert!(
        reader.rows(visual).is_empty(),
        "closed palette rejects in-flight result"
    );
}

#[gpui::test]
fn hidden_notes_and_new_directory_arrivals_reach_both_palettes(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let temp = std::env::temp_dir().join(format!("okilum-hidden-search-{}", uuid::Uuid::new_v4()));
    let root = temp.join("vault");
    let path = "@Daily/Daily Notes/2026/10/04/2026-10-04-полный-ai-стэк.md";
    std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
    std::fs::write(root.join("Target.md"), "# Target").unwrap();
    std::fs::write(
        root.join(path),
        "# Полный AI

canaryhidden [[Target]]",
    )
    .unwrap();
    for directory in [".git", ".obsidian", ".trash", "node_modules"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
        std::fs::write(
            root.join(directory).join("excluded.md"),
            "canaryhidden [[Target]]",
        )
        .unwrap();
    }
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("Target.md".into()),
            index_dir: Some(temp.join("index")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for (new_note, expected_path, name, content) in [
        (false, path, "2026-10-04-полный-ai", "canaryhidden"),
        (
            true,
            "@Incoming/Новая заметка.md",
            "Новая заметка",
            "canaryarrival",
        ),
    ] {
        if new_note {
            let staged = temp.join("incoming");
            std::fs::create_dir_all(&staged).unwrap();
            std::fs::write(staged.join("Новая заметка.md"), "canaryarrival [[Target]]").unwrap();
            std::fs::rename(staged, root.join("@Incoming")).unwrap();
            let changes = reader.wait_and_apply_watcher_changes(Duration::from_secs(3), visual);
            assert!(!changes.rescan && changes.directories.contains("@Incoming"));
            visual.run_until_parked();
        }
        assert!(
            reader.has_searcher(visual),
            "published index positive control"
        );
        assert!(reader.vault_has_note(expected_path, visual));
        assert!(reader.vault_has_backlink("Target.md", expected_path, visual));
        assert!(reader.vault_resolves(expected_path.trim_end_matches(".md"), visual));
        assert!(!reader.vault_has_note_ending_with("excluded.md", visual));

        reader.sync_tree(visual);
        assert!(!reader.tree_show_hidden(visual));
        let tree_paths = reader.tree_row_paths(visual);
        assert!(tree_paths.iter().any(|p| p == "Target.md"));
        assert!(!tree_paths.iter().any(|p| p.starts_with('@')));
        let inventory_ptr = reader.vault_ptr(visual);
        // Exercise the same action as Show hidden files, without reveal:
        // revealing the current note would bypass the visibility filter.
        reader.toggle_hidden_files(visual);
        assert!(reader.tree_show_hidden(visual));
        reader.expand_tree_ancestors(expected_path, visual);
        let tree_paths = reader.tree_row_paths(visual);
        assert!(tree_paths.iter().any(|p| p == expected_path));
        assert!(!tree_paths
            .iter()
            .any(|p| [".git", ".obsidian", ".trash", "node_modules"].contains(&p.as_str())));
        reader.toggle_hidden_files(visual);
        let tree_paths = reader.tree_row_paths(visual);
        assert!(!tree_paths.iter().any(|p| p.starts_with('@')));
        assert_eq!(
            inventory_ptr,
            reader.vault_ptr(visual),
            "visibility must not replace inventory"
        );

        for (full_text, query) in [(false, name), (true, content)] {
            reader.open_quick_open(full_text, visual);
            reader.set_query_and_refresh(query, visual);
            visual.run_until_parked();
            let rows = reader.rows(visual);
            assert_eq!(rows.len(), 1, "query {query}");
            assert_eq!(rows[0].path, expected_path);
        }
    }
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn names_list_non_markdown_files_with_extension_and_folder(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let temp = std::env::temp_dir().join(format!("okilum-quick-files-{}", uuid::Uuid::new_v4()));
    let root = temp.join("Vault");
    std::fs::create_dir_all(root.join("Health")).unwrap();
    std::fs::write(root.join("start.md"), "# Start").unwrap();
    std::fs::write(root.join("tg.log"), "log line").unwrap();
    std::fs::write(root.join("Health/medications.md"), "# Medications").unwrap();
    std::fs::write(root.join("Health/medications-data.toml"), "dose = 1").unwrap();
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(temp.join("index")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let rows = |query: &str, visual: &mut VisualTestContext| {
        reader.open_quick_open(false, visual);
        reader.set_query_and_refresh(query, visual);
        visual.run_until_parked();
        assert!(reader.has_inventory(visual), "published inventory");
        reader
            .rows(visual)
            .into_iter()
            .map(|hit| {
                let loc = result_location("Vault", &hit.path);
                (hit.path, hit.title, loc)
            })
            .collect::<Vec<_>>()
    };
    let row = |path: &str, title: &str, folder: &str| {
        (path.to_string(), title.to_string(), folder.to_string())
    };
    assert_eq!(rows("tg", visual)[0], row("tg.log", "tg.log", "Vault"));
    // The note keeps its title; the data file keeps its extension.
    assert_eq!(
        rows("medications", visual),
        [
            row("Health/medications.md", "Medications", "Health"),
            row(
                "Health/medications-data.toml",
                "medications-data.toml",
                "Health"
            ),
        ]
    );
    // Files waits for text; Pinned and Recent are the empty palette (#1518).
    assert!(rows("", visual).is_empty());
    rows("tg.log", visual);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    let preview = reader.file_preview_state(visual);
    assert_eq!(
        preview.as_ref().map(|(rel, _, _)| rel.as_str()),
        Some("tg.log")
    );
    assert!(!reader.single_file(visual), "vault-mode positive control");
    let (_, has_log, has_text) = preview.unwrap();
    assert!(has_log, "Quick Open mounts the structured log viewer");
    assert!(!has_text);
    std::fs::remove_dir_all(temp).unwrap();
}

#[gpui::test]
fn mouse_and_keyboard_open_results_and_mark_content_match(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let root = std::env::temp_dir().join(format!("okilum-quick-open-{}", uuid::Uuid::new_v4()));
    let index = root.with_extension("index");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\nOrdinary text.").unwrap();
    std::fs::create_dir_all(root.join("Memory")).unwrap();
    std::fs::write(
        root.join("Memory/2026-10-06-kickoff.md"),
        "---\ntitle: Ignored\n---\n# Quarterly planning\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Memory/@index.md"),
        format!(
            "# Target\n\n{}\n\nUnique **canaryword** landing near [[start|the start]].",
            "Filler paragraph.\n\n".repeat(50)
        ),
    )
    .unwrap();
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(index.clone()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    assert!(
        reader.has_searcher(visual),
        "index must publish before searching"
    );
    reader.focus_reader(visual);
    // The resolved title matches, fuzzily too, although no file name or
    // path contains it (#645).
    for query in ["Quarterly planning", "qplan"] {
        reader.open_quick_open(false, visual);
        reader.set_query_and_refresh(query, visual);
        visual.run_until_parked();
        let rows = reader.rows(visual);
        assert_eq!(rows.len(), 1, "query {query}");
        assert_eq!(rows[0].path, "Memory/2026-10-06-kickoff.md");
        assert_eq!(rows[0].title, "Quarterly planning");
        reader.close_quick_open(visual);
    }
    // Name/path matching remains intact even though the displayed title differs.
    visual.simulate_keystrokes("ctrl-k");
    visual.run_until_parked();
    visual.simulate_input("Memory/@index");
    visual.run_until_parked();
    let rows = reader.rows(visual);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Memory");
    assert_eq!(reader.current_rel(visual), "start.md");
    let bounds = visual
        .debug_bounds("quick-open-result-0")
        .expect("visible name result");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    assert_eq!(reader.current_rel(visual), "Memory/@index.md");
    for mouse in [false, true] {
        reader.open_note("start.md", visual);
        visual.run_until_parked();
        if mouse {
            let search = visual
                .debug_bounds("reader-search")
                .expect("main toolbar search");
            visual.simulate_click(search.center(), Modifiers::default());
        } else {
            visual.simulate_keystrokes("ctrl-shift-f");
        }
        visual.run_until_parked();
        visual.simulate_input("canaryword");
        visual.run_until_parked();
        assert_eq!(reader.input_value(visual), "canaryword");
        assert!(
            reader.has_searcher(visual),
            "index publication positive control"
        );
        assert!(reader.is_full_text(visual));
        let rows = reader.rows(visual);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Memory");
        assert_eq!(rows[0].path, "Memory/@index.md");
        assert!(rows[0].snippet_html.contains("<b>canaryword</b>"));
        // #654: the row shows plain text with the match marked.
        let snippets = reader.snippets(visual);
        let snippet = &snippets[0];
        assert!(
            snippet
                .text
                .trim_end_matches(['…', '.'])
                .ends_with("Unique canaryword landing near the start"),
            "{snippet:?}"
        );
        assert!(!snippet.text.contains(['*', '[', '#']), "{snippet:?}");
        assert_eq!(
            snippet
                .highlights
                .iter()
                .map(|r| &snippet.text[r.clone()])
                .collect::<Vec<_>>(),
            ["canaryword"]
        );
        assert_eq!(result_folder(&rows[0].path), "Memory");
        let row = visual.debug_bounds("quick-open-result-0").unwrap();
        let list = visual.debug_bounds("quick-open-results").unwrap();
        assert_eq!(
            row.size.width, list.size.width,
            "selection must span the list"
        );
        assert!(
            row.size.height <= px(64.),
            "ordinary content result must be compact: {row:?}"
        );
        if mouse {
            let bounds = visual
                .debug_bounds("quick-open-result-0")
                .expect("visible search result");
            visual.simulate_click(bounds.center(), Modifiers::default());
        } else {
            visual.simulate_keystrokes("enter");
        }
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        assert!(!reader.is_open(visual));
        assert_eq!(reader.current_rel(visual), "Memory/@index.md");
        let (search_count, scroll_ix) = reader.content_search_count_and_scroll(visual);
        assert_eq!(search_count, 1);
        assert!(scroll_ix > 0);
    }
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(index).unwrap();
}

/// #3098: a fresh folder view has no file selected; ⌘K still finds
/// «Open folder as vault» and Enter converts the window.
#[gpui::test]
fn palette_converts_a_folder_view_without_a_selected_file(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let folder = fixture.path().join("folder");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("note.md"), "# Note\n").unwrap();
    let folder = folder.canonicalize().unwrap();
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(folder.clone()),
            single_file: true,
            session_directory: Some(fixture.path().join("state")),
            cache_base_override: Some(fixture.path().join("cache")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    assert!(
        reader.single_file(visual),
        "positive control: a folder view"
    );
    assert_eq!(reader.selected_file(visual), "", "no file is selected");
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    reader.set_query_and_refresh("open folder as vault", visual);
    visual.run_until_parked();
    let rows = reader.palette_rows(visual);
    let row = rows
        .iter()
        .position(|row| row == "Files: Open folder as vault")
        .unwrap_or_else(|| panic!("the conversion is offered: {rows:?}"));
    reader.set_selected(row, visual);
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    assert!(
        !reader.single_file(visual),
        "the palette converted the folder view"
    );
    assert_eq!(reader.vault_root(visual), folder);
}

#[gpui::test]
fn palette_sections_scope_to_the_project_and_enter_projects(cx: &mut TestAppContext) {
    // #1518: ⌘K lists Pinned, Recent, Projects and Files; one text
    // filters all four, ⌘1…⌘4 and Tab move between them, a project row
    // enters the project, and in a project its files come first.
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("vault");
    for folder in ["Dev/Areas/App", "Music/Areas/Studio"] {
        std::fs::create_dir_all(vault.join(folder).join("ops")).unwrap();
        std::fs::write(
            vault.join(folder).join("ops/project.yaml"),
            "kind: knowledge\n",
        )
        .unwrap();
    }
    for (path, body) in [
        ("note.md", "# Retained note\n"),
        ("Dev/Areas/App/design/rules.md", "# Rules\n"),
        ("Dev/Areas/App/design/plan draft.md", "# Plan draft\n"),
        ("Other/far.md", "# Far\n"),
        ("Other/plan.md", "# Plan\n"),
    ] {
        std::fs::create_dir_all(vault.join(path).parent().unwrap()).unwrap();
        std::fs::write(vault.join(path), body).unwrap();
    }
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(vault.clone()),
            note: Some("note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let now = sidebar_now();
    reader.set_sidebar_pinned_and_recent(
        vec!["Other/far.md".into()],
        vec![
            ("Dev/Areas/App/design/rules.md".into(), now - 60),
            ("note.md".into(), now - 90),
            ("Other/far.md".into(), now - 120),
        ],
        visual,
    );
    let type_text = |visual: &mut VisualTestContext, text: &'static str| {
        reader.set_query_and_refresh(text, visual);
        visual.run_until_parked();
    };
    let selected = |visual: &mut VisualTestContext| {
        reader.palette_rows(visual)[reader.selected(visual)].clone()
    };

    // Before typing: every section but Files, which says what it would
    // list. Recent leaves out the note on screen. Projects are found on
    // the first open, without opening the switcher.
    reader.fixture_t3_projects(
        &[("App", "Dev/Areas/App"), ("Studio", "Music/Areas/Studio")],
        visual,
    );
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    assert_eq!(reader.t3_project_count(visual), 2);
    assert_eq!(
        reader.palette_rows(visual),
        [
            "Pinned: Other/far.md",
            "Recent: Dev/Areas/App/design/rules.md",
            "Recent: Other/far.md",
            "Projects: App",
            "Projects: Studio",
            "Projects: All projects…",
        ]
    );
    assert_eq!(
        reader.files_hint(visual).as_deref(),
        Some("Type to search files in here")
    );
    assert!(reader.rows(visual).is_empty(), "Files waits for text");
    assert_eq!(selected(visual), "Pinned: Other/far.md");
    visual.simulate_keystrokes("tab");
    assert_eq!(selected(visual), "Recent: Dev/Areas/App/design/rules.md");
    visual.simulate_keystrokes("tab");
    assert_eq!(selected(visual), "Projects: App");
    visual.simulate_keystrokes("tab");
    assert_eq!(
        selected(visual),
        "Pinned: Other/far.md",
        "an empty Files is skipped and Tab wraps"
    );
    visual.simulate_keystrokes("shift-tab");
    assert_eq!(selected(visual), "Projects: App");
    visual.simulate_keystrokes("secondary-2");
    assert_eq!(selected(visual), "Recent: Dev/Areas/App/design/rules.md");
    visual.simulate_keystrokes("down down");
    assert_eq!(selected(visual), "Projects: App", "↓ crosses sections");

    // One text filters every section. Files ranks the whole vault and
    // leaves out what Pinned and Recent already show.
    type_text(visual, "plan");
    assert_eq!(
        reader.palette_rows(visual),
        [
            "Projects: All projects…",
            "Files: Other/plan.md",
            "Files: Dev/Areas/App/design/plan draft.md",
        ]
    );
    assert_eq!(reader.files_hint(visual), None);
    type_text(visual, "far");
    let rows = reader.palette_rows(visual);
    assert_eq!(rows[..2], ["Pinned: Other/far.md", "Recent: Other/far.md"]);
    assert!(
        !rows
            .iter()
            .any(|row| row.starts_with("Files: Other/far.md")),
        "{rows:?}"
    );
    assert!(reader
        .rows(visual)
        .iter()
        .any(|hit| hit.path == "Other/far.md"));
    type_text(visual, "zzzz qqq");
    assert_eq!(reader.palette_rows(visual), ["Projects: All projects…"]);
    assert_eq!(
        reader.files_hint(visual).as_deref(),
        Some("No matching files")
    );

    // ⌘3 and ↵ enter a project through the switcher's pipeline.
    type_text(visual, "");
    visual.simulate_keystrokes("secondary-3");
    assert_eq!(selected(visual), "Projects: App");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    assert_eq!(
        reader.active_project_folder(visual),
        Some(vault.join("Dev/Areas/App"))
    );
    assert_eq!(reader.sidebar_recent_t3_projects(visual), ["App"]);

    // In the project: Pinned and Recent follow its This project scope,
    // the entered project leads Projects, and the project's weaker
    // match leads Files before the rest of the vault.
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    let rows = reader.palette_rows(visual);
    assert!(rows.iter().all(|row| !row.contains("Other/")), "{rows:?}");
    assert!(rows.contains(&"Recent: Dev/Areas/App/design/rules.md".to_string()));
    let projects: Vec<_> = rows.iter().filter(|r| r.starts_with("Projects")).collect();
    assert_eq!(
        projects,
        [
            "Projects: App",
            "Projects: Studio",
            "Projects: All projects…"
        ]
    );
    type_text(visual, "plan");
    let files: Vec<_> = reader
        .palette_rows(visual)
        .into_iter()
        .filter(|row| row.starts_with("Files"))
        .collect();
    assert_eq!(
        files,
        [
            "Files: Dev/Areas/App/design/plan draft.md",
            "Files: Other/plan.md",
        ]
    );

    // «All projects…» hands the text to the full switcher.
    type_text(visual, "Stu");
    assert_eq!(
        reader.palette_rows(visual)[..2],
        ["Projects: Studio", "Projects: All projects…"]
    );
    visual.simulate_keystrokes("secondary-3 down enter");
    visual.run_until_parked();
    assert!(!reader.is_open(visual));
    let (switcher_open, switcher_query) = reader.switcher_open_and_query(visual);
    assert!(switcher_open);
    assert_eq!(switcher_query.as_deref(), Some("Stu"));
}

#[gpui::test]
fn agent_files_chip_filters_both_palettes_before_the_result_limit(cx: &mut TestAppContext) {
    // #1589: Quick Open and content search hide agent files by default;
    // the Agent files chip lists them alone. Filtering precedes the
    // 100-row cap, Pinned/Recent follow it, stored pins never change.
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let agent_files = [
        ("AGENTS.md", "# Vault rules\n\nzephyrcanary root\n"),
        (
            "Dev/App/AGENTS.md",
            "---\naliases: ['Okapi rules']\n---\n# App operating rules\n\nzephyrcanary app\n",
        ),
        ("Dev/App/CLAUDE.md", "# App Claude\n\nzephyrcanary claude\n"),
        ("Ops/Deep/AGENTS.md", "# Deep rules\n\nzephyrcanary deep\n"),
        (
            "Ops/GEMINI.md",
            "# Gemini notes\n\nzephyrcanary Работа: правилоканарейка.\n",
        ),
        (
            "Skills/review/SKILL.md",
            "# Review skill\n\nzephyrcanary skill\n",
        ),
    ];
    let ordinary = [
        ("start.md", "# Start\n"),
        (
            "Notes/agent workflow.md",
            "# Agent workflow\n\nzephyrcanary about AGENTS.md and agents.\n",
        ),
        (
            "Notes/my-AGENTS.md",
            "# Mine\n\nzephyrcanary personal copy\n",
        ),
        ("Work/Areas/Site/ops/project.yaml", "kind: knowledge\n"),
    ];
    // More excluded exact matches than the 100-row cap, each outranking
    // the one admitted lower-ranked match.
    let bulk: Vec<_> = (0..120)
        .map(|i| {
            (
                format!("Bulk/{i:03}/CLAUDE.md"),
                "# Bulk\n\nquillword quillword quillword\n".to_string(),
            )
        })
        .collect();
    let digest = format!(
        "# Digest\n\n{}quillword once.\n",
        "Unrelated filler words keep this note long. ".repeat(40)
    );
    let mut sources: Vec<(String, String)> = agent_files
        .iter()
        .chain(&ordinary)
        .map(|(p, b)| (p.to_string(), b.to_string()))
        .chain(bulk)
        .collect();
    sources.push(("Bulk/claude-digest.md".into(), digest));
    // A service directory stays out of scope in every view.
    sources.push((".git/AGENTS.md".into(), "zephyrcanary service\n".into()));
    for (path, body) in &sources {
        std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        std::fs::write(root.join(path), body).unwrap();
    }
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let now = sidebar_now();
    let pinned = vec![
        "Dev/App/AGENTS.md".to_string(),
        "Notes/agent workflow.md".to_string(),
        "Ops".to_string(),
    ];
    let recent = vec![
        ("Ops/GEMINI.md".to_string(), now - 60),
        ("Notes/my-AGENTS.md".to_string(), now - 90),
    ];
    assert!(
        reader.has_searcher(visual),
        "published index positive control"
    );
    assert!(
        reader.tree_is_directory("Ops", visual),
        "folder pin positive control"
    );
    reader.set_sidebar_pinned_and_recent(pinned.clone(), recent.clone(), visual);
    let type_text = |visual: &mut VisualTestContext, text: &str| {
        reader.set_query_and_refresh(text, visual);
        visual.run_until_parked();
    };
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is rendered"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    let paths = |visual: &mut VisualTestContext| -> Vec<String> {
        reader.rows(visual).into_iter().map(|h| h.path).collect()
    };
    let sorted = |mut paths: Vec<String>| {
        paths.sort();
        paths
    };
    // Every listed row is drawn, and nothing past them. The test API
    // takes static selectors; these few test strings are leaked.
    let assert_rendered = |visual: &mut VisualTestContext| {
        let (selectors, rows, items_len) = reader.palette_rendered_selectors(visual);
        let selector = |text: String| -> &'static str { text.leak() };
        for shown in selectors {
            let s = selector(shown);
            assert!(visual.debug_bounds(s).is_some(), "{s}");
        }
        assert!(visual
            .debug_bounds(selector(format!("quick-open-result-{rows}")))
            .is_none());
        assert!(visual
            .debug_bounds(selector(format!("quick-open-item-{items_len}")))
            .is_none());
    };

    // Names palette, default view: agent files are out of every section;
    // a folder pin and the project stay.
    reader.fixture_t3_projects(&[("Site", "Dev/App")], visual);
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    assert_eq!(reader.scope_filter(visual), FileFilter::Default);
    assert_eq!(
        reader.palette_rows(visual),
        [
            "Pinned: Notes/agent workflow.md",
            "Pinned: Ops",
            "Recent: Notes/my-AGENTS.md",
            "Projects: Site",
            "Projects: All projects…",
        ]
    );
    assert_rendered(visual);
    type_text(visual, "AGENTS");
    let rows = paths(visual);
    assert!(rows.iter().any(|p| p == "Notes/my-AGENTS.md"), "{rows:?}");
    assert!(!rows.iter().any(|p| is_agent_file(p)), "{rows:?}");
    assert_rendered(visual);

    // The chip switches to agent files only and keeps the text.
    click(visual, "quick-open-agent-files");
    assert_eq!(reader.scope_filter(visual), FileFilter::AgentFiles);
    assert_eq!(reader.input_value(visual), "AGENTS");
    let rows = paths(visual);
    for path in ["AGENTS.md", "Dev/App/AGENTS.md", "Ops/Deep/AGENTS.md"] {
        assert!(rows.iter().any(|p| p == path), "{path} in {rows:?}");
    }
    assert!(rows.iter().all(|p| is_agent_file(p)), "{rows:?}");
    assert!(
        !rows.iter().any(|p| p == ".git/AGENTS.md"),
        "no service paths"
    );
    let p_rows = reader.palette_rows(visual);
    assert_eq!(p_rows[0], "Pinned: Dev/App/AGENTS.md");
    assert!(
        p_rows.iter().all(|row| !row.starts_with("Projects")),
        "no project navigation in Agent files"
    );
    assert_rendered(visual);
    // Empty text: only agent pins and history.
    type_text(visual, "");
    assert_eq!(
        reader.palette_rows(visual),
        ["Pinned: Dev/App/AGENTS.md", "Recent: Ops/GEMINI.md"]
    );
    assert_eq!(
        reader.files_hint(visual).as_deref(),
        Some("Type to search agent files in here")
    );
    // Display titles and aliases match within the view.
    for query in ["okapi", "operating rules"] {
        type_text(visual, query);
        assert_eq!(paths(visual), ["Dev/App/AGENTS.md"], "{query}");
    }
    type_text(visual, "zzzz qqq");
    assert!(reader.rows(visual).is_empty());
    assert_eq!(
        reader.files_hint(visual).as_deref(),
        Some("No matching agent files")
    );
    // Over the cap: 121 exact CLAUDE.md names, 100 rows, all agent files.
    type_text(visual, "CLAUDE");
    let agent_rows = paths(visual);
    assert_eq!(agent_rows.len(), 100);
    assert!(agent_rows.iter().all(|p| p.ends_with("/CLAUDE.md")));
    // Back to the default view: the lower-ranked ordinary match survives.
    click(visual, "quick-open-agent-files");
    assert_eq!(reader.scope_filter(visual), FileFilter::Default);
    assert_eq!(reader.input_value(visual), "CLAUDE");
    assert_eq!(paths(visual), ["Bulk/claude-digest.md"]);
    assert_rendered(visual);
    // The alias is an agent file's: absent by default (positive control above).
    type_text(visual, "okapi");
    assert!(reader.rows(visual).is_empty());
    assert_eq!(
        reader.files_hint(visual).as_deref(),
        Some("No matching files")
    );
    // Activate a rendered agent-file row.
    click(visual, "quick-open-agent-files");
    type_text(visual, "SKILL");
    assert_eq!(paths(visual), ["Skills/review/SKILL.md"]);
    assert_rendered(visual);
    click(visual, "quick-open-result-0");
    assert!(!reader.is_open(visual));
    assert_eq!(reader.current_rel(visual), "Skills/review/SKILL.md");

    // Content search: every open starts in the default view.
    reader.open_note("start.md", visual);
    reader.open_quick_open(true, visual);
    visual.run_until_parked();
    assert_eq!(reader.scope_filter(visual), FileFilter::Default);
    type_text(visual, "quillword");
    assert_eq!(paths(visual), ["Bulk/claude-digest.md"]);
    // Positive control: an unfiltered top 100 never reaches the digest.
    let top = reader.search_raw("quillword", 100, visual);
    assert_eq!(top.len(), 100);
    assert!(top.iter().all(|hit| hit.path.ends_with("/CLAUDE.md")));
    assert_rendered(visual);
    click(visual, "quick-open-agent-files");
    let agent_rows = paths(visual);
    assert_eq!(agent_rows.len(), 100);
    assert!(agent_rows.iter().all(|p| p.ends_with("/CLAUDE.md")));
    type_text(visual, "zephyrcanary");
    let mut expected: Vec<_> = agent_files.iter().map(|(p, _)| p.to_string()).collect();
    expected.sort();
    assert_eq!(sorted(paths(visual)), expected);
    // Unicode highlights survive the filter.
    type_text(visual, "правилоканарейка");
    let rows = reader.rows(visual);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "Ops/GEMINI.md");
    let snippets = reader.snippets(visual);
    let snippet = &snippets[0];
    assert_eq!(
        &snippet.text[snippet.highlights[0].clone()],
        "правилоканарейка"
    );
    assert_rendered(visual);
    click(visual, "quick-open-agent-files");
    assert!(reader.rows(visual).is_empty());
    assert_eq!(reader.message(visual), "No matches");
    type_text(visual, "zephyrcanary");
    assert_eq!(
        sorted(paths(visual)),
        ["Notes/agent workflow.md", "Notes/my-AGENTS.md"]
    );

    // A query held in flight when the chip changes is dropped: its
    // default-view rows never appear, and an early Enter is cancelled.
    let (release, hold) = async_channel::bounded(1);
    reader.hold_next_query(hold, visual);
    reader.set_query_and_refresh("zephyrcanary agents", visual);
    assert!(reader.is_running(visual));
    reader.accept_quick_open(visual);
    assert!(reader.has_accept_when_ready(visual));
    click(visual, "quick-open-agent-files");
    assert!(reader.is_running(visual), "the old query is still held");
    assert!(reader.rows(visual).is_empty(), "no rows of the other view");
    assert!(!reader.has_accept_when_ready(visual));
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert!(reader.is_open(visual), "the held Enter was not applied");
    assert_eq!(reader.current_rel(visual), "start.md");
    assert_eq!(reader.input_value(visual), "zephyrcanary agents");
    // Rerun in the new view: the matching agent file, not the note.
    type_text(visual, "zephyrcanary");
    assert_eq!(sorted(paths(visual)), expected);
    click(visual, "quick-open-result-0");
    assert!(!reader.is_open(visual));
    let cur = reader.current_rel(visual);
    assert!(is_agent_file(&cur), "{cur}");

    // A held agent-view query answering after a vault switch is dropped.
    reader.open_quick_open(false, visual);
    reader.set_palette_filter(FileFilter::AgentFiles, visual);
    visual.run_until_parked();
    let (release, hold) = async_channel::bounded(1);
    reader.hold_next_query(hold, visual);
    reader.set_query_and_refresh("GEMINI", visual);
    reader.set_vault_root(PathBuf::from("replacement-root"), visual);
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert!(reader.rows(visual).is_empty(), "old root result rejected");
    // Positive control: the same query lands once the root matches.
    reader.set_vault_root(root.clone(), visual);
    reader.refresh_quick_open(visual);
    visual.run_until_parked();
    assert_eq!(paths(visual), ["Ops/GEMINI.md"]);
    assert_eq!(reader.result_root(visual).as_ref(), Some(&root));
    reader.set_vault_root(PathBuf::from("replacement-root"), visual);
    reader.refresh_quick_open(visual);
    assert!(
        reader.rows(visual).is_empty(),
        "vault refresh retires the old snapshot synchronously"
    );
    assert!(reader.result_root(visual).is_none());
    reader.set_vault_root(root.clone(), visual);
    reader.close_quick_open(visual);

    // Pins and history are stored as they were; no source was touched.
    assert_eq!(reader.sidebar_pinned(visual), pinned);
    // Opening notes adds history; filtering never removes any.
    let recent_paths = reader.sidebar_recent_paths(visual);
    for (path, _) in &recent {
        assert!(recent_paths.iter().any(|p| p == path), "{path}");
    }
    for (path, body) in &sources {
        assert_eq!(&std::fs::read_to_string(root.join(path)).unwrap(), body);
    }
}

#[gpui::test]
fn root_agent_contract_is_an_agent_file_in_both_palettes(cx: &mut TestAppContext) {
    // #2940: the vault-root @AgentContract.md behaves like AGENTS.md in
    // Quick Open, content search, Pinned and Recent; a nested or
    // differently prefixed contract stays an ordinary note.
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let sources = [
        ("start.md", "# Start\n"),
        ("AGENTS.md", "@./@AgentContract.md\n"),
        (
            "@AgentContract.md",
            "# Agent Contract\n\norbitcanary root\n",
        ),
        (
            "Area/@AgentContract.md",
            "# Area contract\n\norbitcanary area\n",
        ),
        (
            "_AgentContract.md",
            "# Draft contract\n\norbitcanary draft\n",
        ),
    ];
    for (path, body) in &sources {
        std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        std::fs::write(root.join(path), body).unwrap();
    }
    cx.update(test_init_and_bind_keys);
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let now = sidebar_now();
    assert!(
        reader.has_searcher(visual),
        "published index positive control"
    );
    assert!(!reader.tree_show_hidden(visual));
    reader.set_sidebar_pinned_and_recent(
        vec!["@AgentContract.md".into(), "_AgentContract.md".into()],
        vec![("AGENTS.md".into(), now - 60)],
        visual,
    );
    let type_text = |visual: &mut VisualTestContext, text: &str| {
        reader.set_query_and_refresh(text, visual);
        visual.run_until_parked();
    };
    let set_filter = |visual: &mut VisualTestContext, filter: FileFilter| {
        reader.set_palette_filter(filter, visual);
        visual.run_until_parked();
    };
    let paths = |visual: &mut VisualTestContext| -> Vec<String> {
        let mut paths: Vec<String> = reader.rows(visual).into_iter().map(|h| h.path).collect();
        paths.sort();
        paths
    };
    let rows = |visual: &mut VisualTestContext| -> Vec<String> { reader.palette_rows(visual) };

    // Names palette, default view: the root contract is not a file row.
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    type_text(visual, "AgentContract");
    assert_eq!(
        paths(visual),
        ["Area/@AgentContract.md", "_AgentContract.md"]
    );
    // Agent files view: the root contract alone, before and after typing.
    set_filter(visual, FileFilter::AgentFiles);
    assert_eq!(paths(visual), ["@AgentContract.md"]);
    type_text(visual, "");
    assert_eq!(
        rows(visual),
        ["Pinned: @AgentContract.md", "Recent: AGENTS.md"]
    );
    // With hidden files shown, the default view still leaves it out of Pinned.
    reader.toggle_hidden_files(visual);
    set_filter(visual, FileFilter::Default);
    type_text(visual, "");
    let default_rows = rows(visual);
    assert!(
        default_rows.contains(&"Pinned: _AgentContract.md".to_string()),
        "{default_rows:?}"
    );
    assert!(
        !default_rows
            .iter()
            .any(|row| row.ends_with(": @AgentContract.md")),
        "{default_rows:?}"
    );
    assert!(
        !default_rows.iter().any(|row| row.ends_with(": AGENTS.md")),
        "{default_rows:?}"
    );
    reader.toggle_hidden_files(visual);
    reader.close_quick_open(visual);

    // Content search: same split, filtered before the result limit.
    reader.open_quick_open(true, visual);
    visual.run_until_parked();
    type_text(visual, "orbitcanary");
    assert_eq!(
        paths(visual),
        ["Area/@AgentContract.md", "_AgentContract.md"]
    );
    set_filter(visual, FileFilter::AgentFiles);
    assert_eq!(paths(visual), ["@AgentContract.md"]);
    reader.close_quick_open(visual);
}

#[gpui::test]
fn issue3959_search_popup_is_non_modal_and_dismisses_on_outside_click_escape_and_feedback(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init_and_bind_keys(cx);
        install_feedback(cx);
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("alpha.md"), "# Alpha\n\nBody text.\n").unwrap();
    std::fs::write(root.join("beta.md"), "# Beta\n\nSecond note.\n").unwrap();
    let (reader, visual) = QuickOpenReader::open(
        cx,
        QuickOpenReaderOpts {
            vault: Some(root.clone()),
            note: Some("alpha.md".into()),
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            panel_settings_override: Some(fixture.path().join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1366.), px(768.)));
    visual.run_until_parked();

    // 1. Escape closes an open popup, including after clicking its non-input chrome.
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    assert!(visual.debug_bounds("quick-open").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!reader.is_open(visual));

    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    let panel_bounds = visual.debug_bounds("quick-open").unwrap();
    let header_point = point(
        panel_bounds.origin.x + px(40.),
        panel_bounds.origin.y + px(12.),
    );
    visual.simulate_click(header_point, Modifiers::default());
    visual.run_until_parked();
    assert!(
        reader.is_open(visual),
        "clicking inside the popup header keeps it open"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(
        !reader.is_open(visual),
        "Escape still closes the popup after clicking its header"
    );

    // 2. Clicking outside the popup closes it immediately.
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    assert!(reader.is_open(visual));
    visual.simulate_click(point(px(120.), px(400.)), Modifiers::default());
    visual.run_until_parked();
    assert!(
        !reader.is_open(visual),
        "clicking outside the popup must close it"
    );

    // 3. While the popup is open, clicking Feedback in the titlebar closes
    // the popup and opens the independent Feedback window.
    let windows_before = visual.read(|cx| cx.windows().len());
    reader.open_quick_open(false, visual);
    visual.run_until_parked();
    assert!(reader.is_open(visual));
    let feedback_button = visual
        .debug_bounds("reader-feedback")
        .expect("Feedback button painted in titlebar");
    visual.simulate_click(feedback_button.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        !reader.is_open(visual),
        "clicking Feedback must dismiss the search popup"
    );
    let feedback_handle = visual
        .read(|cx| cx.windows())
        .into_iter()
        .nth(windows_before)
        .expect("Feedback window must open when clicked while search is open");
    let mut feedback = VisualTestContext::from_window(feedback_handle, &visual.cx);
    feedback.simulate_resize(size(px(600.), px(900.)));
    feedback.run_until_parked();
    assert!(
        feedback.debug_bounds("feedback-form").is_some(),
        "Feedback form must be visible"
    );
    feedback.simulate_keystrokes("escape");
    feedback.run_until_parked();
}
