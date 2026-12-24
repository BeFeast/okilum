//! Now workbench integration tests (epic #3241), moved from the inline
//! `reader_workbench::tests` suite of the app.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::workbench::{self, Index, Unit};
use okilum_shell::reader_workbench_fixture::{
    self as harness, reader_sidebar, LeftMode, ToggleLeftMode, WorkbenchMut, WorkbenchReader,
};
use okilum_shell_text::now_workbench_ui::{clock, units};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

macro_rules! diagnostic_println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

#[gpui::test]
fn compact_groups_keep_all_section_headers_footer_and_current_project_visible(
    cx: &mut TestAppContext,
) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    let now = reader_sidebar::now();
    let mut index = Index::default();
    index.set_units(
        std::iter::once(Unit {
            path: "Dev/Projects/App".into(),
            title: "App".into(),
            manager: true,
            ..Default::default()
        })
        .chain((0..60).map(|i| Unit {
            path: format!("Dev/Projects/Project{i:02}"),
            ..Default::default()
        }))
        .collect(),
    );
    index.replace("Dev/Projects/App/Note 090.md", "", now - 100);
    for i in 0..60 {
        index.replace(
            &format!("Dev/Projects/Project{i:02}/note.md"),
            "",
            now - i - 1,
        );
    }
    index.observed_at = now;
    index.refresh(now, now - 1000, now - workbench::DAY);
    reader.update(visual, |r| {
        r.set_current_rel("Dev/Projects/App/Note 090.md");
        r.set_workbench(index, now);
        r.sidebar_mut().pinned = vec![r.current_rel()];
        r.notify();
    });
    visual.run_until_parked();
    let active = visual.debug_bounds("now-heading-active").unwrap();
    let changes = visual.debug_bounds("now-heading-changes").unwrap();
    let pins = visual.debug_bounds("now-heading-pins").unwrap();
    let footer = visual.debug_bounds("now-tree-footer").unwrap();
    assert!(
        active.origin.y < changes.origin.y
            && changes.origin.y < pins.origin.y
            && pins.origin.y < footer.origin.y
    );
    assert!(
        footer.bottom() <= px(800.),
        "the long project list cannot push navigation offscreen"
    );
    let current = visual.debug_bounds("now-current-project").unwrap();
    assert!(
        current.size.height <= px(28.),
        "one compact line per project"
    );
    assert!(
        visual.debug_bounds("now-manager-badge").is_some(),
        "actual manager-binding positive control"
    );
    assert!(
        visual
            .debug_bounds("now-project-Dev/Projects/Project03")
            .is_some(),
        "the newest projects lead the compact group"
    );
    assert!(
        visual
            .debug_bounds("now-project-Dev/Projects/Project04")
            .is_none(),
        "group tail starts collapsed; the older current project is shown after it"
    );
    let more = visual.debug_bounds("now-more-projects").unwrap();
    visual.simulate_click(more.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual
        .debug_bounds("now-project-Dev/Projects/Project04")
        .is_some());
    assert!(
        visual.debug_bounds("now-heading-changes").unwrap().origin.y
            < visual.debug_bounds("now-tree-footer").unwrap().origin.y
    );
    let pins = visual.debug_bounds("now-heading-pins").unwrap();
    visual.simulate_click(pins.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("now-current-note").is_some(),
        "current pinned note is also marked"
    );
}

#[gpui::test]
fn contextual_now_offer_accept_and_dismiss_survive_reopen(cx: &mut TestAppContext) {
    for accept in [false, true] {
        let (reader, visual, temp) = WorkbenchReader::open(cx);
        let now = reader_sidebar::now();
        let mut index = Index::default();
        for day in 1..=3 {
            index.replace(&format!("Daily/2026-10-{day:02}.md"), "Daily", now);
        }
        index.refresh(now, now - 100, now - workbench::DAY);
        assert!(index.view.suggest_now);
        reader.update(visual, |r| {
            r.set_now_page(false);
            r.set_sidebar(reader_sidebar::State::default());
            r.sidebar_mut().initialize_now();
            r.set_workbench(index, now);
            r.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("sidebar-tree-body").is_some());
        assert!(visual.debug_bounds("left-mode-now").is_some());
        assert!(visual.debug_bounds("second-brain-offer").is_some());
        let button = visual
            .debug_bounds(if accept {
                "second-brain-enable"
            } else {
                "second-brain-dismiss"
            })
            .unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        let path =
            reader_sidebar::State::path(&temp.path().join("state"), &temp.path().join("vault"));
        let reopened = reader_sidebar::State::load(&path);
        assert_eq!(reopened.now_enabled(), accept);
        assert_eq!(reopened.left_mode, LeftMode::Tree);
        assert!(reopened.now_offer_answered);
        reader.update(visual, |r| {
            r.set_sidebar(reopened);
            r.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("second-brain-offer").is_none());
        assert_eq!(visual.debug_bounds("now-feed-pane").is_some(), accept);
    }
}

#[gpui::test]
fn plain_vault_keeps_tree_when_now_opens_in_the_pane(cx: &mut TestAppContext) {
    let (reader, visual, temp) = WorkbenchReader::open(cx);
    let now = reader_sidebar::now();
    let mut index = Index::default();
    index.replace("Note.md", "# Note", now);
    index.refresh(now, now - 100, now - workbench::DAY);
    assert_eq!(index.view.project_count, 0);
    reader.update(visual, |r| {
        r.set_vault_notes(["Note.md".into()]);
        r.set_current_rel("Note.md");
        r.set_now_page(false);
        r.set_sidebar(reader_sidebar::State::default());
        r.sidebar_mut().initialize_now();
        r.set_workbench(index, now);
        r.sync_tree();
        r.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    assert!(visual.debug_bounds("left-mode-now").is_some());
    assert!(visual.debug_bounds("second-brain-offer").is_none());
    assert!(!reader.now_enabled(visual));
    let now_tab = visual.debug_bounds("left-mode-now").unwrap();
    visual.simulate_click(now_tab.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("left-mode-now").is_some());
    assert!(visual.debug_bounds("now-feed-pane").is_some());
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    let tree = visual.debug_bounds("left-mode-tree").unwrap();
    visual.simulate_click(tree.center(), Modifiers::default());
    visual.run_until_parked();
    let path = reader_sidebar::State::path(&temp.path().join("state"), &temp.path().join("vault"));
    let mut reopened = reader_sidebar::State::load(&path);
    assert!(!reopened.initialize_now());
    assert!(reopened.now_enabled());
    assert_eq!(reopened.left_mode, LeftMode::Tree);
}

#[gpui::test]
fn mode_switch_keeps_tree_cursor_expansion_scroll_and_persists(cx: &mut TestAppContext) {
    let (reader, visual, temp) = WorkbenchReader::open(cx);
    assert!(visual.debug_bounds("left-mode-now").is_some());
    assert!(reader.showing_now_feed(visual));
    let toggle = visual.debug_bounds("left-mode-tree").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    let before = reader.tree_state(visual);
    // Now / Tree has no default chord since #773 gave it to Notes.
    visual.dispatch_action(ToggleLeftMode);
    visual.run_until_parked();
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    assert!(reader.showing_now_feed(visual));
    visual.dispatch_action(ToggleLeftMode);
    visual.run_until_parked();
    let after = reader.tree_state(visual);
    assert_eq!(after.0, before.0);
    assert_eq!(after.1, before.1);
    assert_eq!(after.2, before.2);
    assert_eq!(reader.left_mode(visual), LeftMode::Tree);
    let path = reader_sidebar::State::path(&temp.path().join("state"), &temp.path().join("vault"));
    assert!(
        path.is_file(),
        "the actual per-vault application state was saved"
    );
    let restored = reader_sidebar::State::load(&path);
    assert_eq!(restored.left_mode, LeftMode::Tree);
}

#[gpui::test]
fn projection_debounce_rejects_an_old_vault_and_preserves_source_bytes(cx: &mut TestAppContext) {
    let (reader, visual, temp) = WorkbenchReader::open(cx);
    let note = temp.path().join("canonical.md");
    std::fs::write(&note, "# Keep these exact bytes\r\n").unwrap();
    let before = std::fs::read(&note).unwrap();
    let before_time = std::fs::metadata(&note).unwrap().modified().unwrap();
    let mut index = Index::default();
    let now = reader_sidebar::now();
    index.replace(
        "Dev/Projects/App/@index.md",
        "---\ntype: project\n---\n",
        now,
    );
    index.refresh(
        now,
        now.saturating_sub(1000),
        now.saturating_sub(workbench::DAY),
    );
    reader.update(visual, |r| r.publish_workbench(Arc::new(index.clone())));
    visual.run_until_parked();
    assert!(reader.workbench_ready(visual).is_none());
    reader.update(visual, |r| r.bump_watcher_generation());
    visual.executor().advance_clock(Duration::from_millis(501));
    visual.run_until_parked();
    assert!(
        reader.workbench_ready(visual).is_none(),
        "old owner cannot publish"
    );
    reader.update(visual, |r| r.publish_workbench(Arc::new(index)));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(501));
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("now-feed-pane").is_some(),
        "positive publication control"
    );
    assert_eq!(reader.workbench_ready(visual).unwrap().view.active.len(), 1);
    assert_eq!(std::fs::read(&note).unwrap(), before);
    assert_eq!(
        std::fs::metadata(&note).unwrap().modified().unwrap(),
        before_time
    );
}

#[test]
fn mode_defaults_and_os_punctuation_preserve_the_physical_shortcut() {
    let mut state: reader_sidebar::State = serde_json::from_str("{}").unwrap();
    assert_eq!(
        state.left_mode,
        LeftMode::Tree,
        "no pre-discovery Now flash"
    );
    assert!(!state.now_enabled());
    assert!(state.initialize_now());
    assert_eq!(state.left_mode, LeftMode::Tree);
    state.set_now_enabled(true);
    assert_eq!(state.left_mode, LeftMode::Tree);
    let mac = gpui::Keystroke::parse("cmd-|").unwrap();
    let binding =
        |key| gpui::KeybindingKeystroke::from_keystroke(gpui::Keystroke::parse(key).unwrap());
    assert!(mac.should_match(&binding("cmd-|")));
    assert!(!mac.should_match(&binding("cmd-\\")));
    assert!(!mac.should_match(&binding("cmd-shift-\\")));
}

#[test]
#[ignore = "read-only live census; set OKILUM_WORKBENCH_VAULT explicitly"]
fn live_census_and_projection_latency() {
    let root =
        PathBuf::from(std::env::var_os("OKILUM_WORKBENCH_VAULT").expect("explicit census root"));
    let mut pending = vec![root.clone()];
    let mut sources = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if workbench::noise(&rel) {
                continue;
            }
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|e| e == "md") {
                let mtime = entry
                    .metadata()
                    .unwrap()
                    .modified()
                    .unwrap()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                if let Ok(source) = std::fs::read_to_string(path) {
                    sources.push((rel, source, mtime));
                }
            }
        }
    }
    let candidates = units(&root);
    let (now, midnight, yesterday) = clock();
    let start = std::time::Instant::now();
    let mut index = Index::default();
    index.set_units(candidates);
    for (path, source, mtime) in &sources {
        index.replace(path, source, *mtime);
    }
    index.refresh(now, midnight, yesterday);
    let full = start.elapsed();
    let start = std::time::Instant::now();
    let mut batch = index.clone();
    for (path, source, mtime) in sources.iter().take(20) {
        batch.replace(path, source, *mtime);
    }
    batch.refresh(now, midnight, yesterday);
    let cost = start.elapsed();
    diagnostic_println!("WORKBENCH_LIVE notes={} active7={} older14={} today={} places={} full_ms={:.3} batch20_ms={:.3}", sources.len(), index.view.active.len(), index.view.older,
        index.view.days[0].count, index.view.days[0].groups.len(), full.as_secs_f64()*1000., cost.as_secs_f64()*1000.);
    for activity in &index.view.active {
        diagnostic_println!("ACTIVE {}", activity.unit.path);
    }
    // Now's order from folder activity alone, then merged with a JSON map
    // of T3 activity (vault-relative project path -> Unix seconds).
    let t3: std::collections::BTreeMap<String, u64> = std::env::var_os("OKILUM_WORKBENCH_T3")
        .map(|path| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
        .unwrap_or_default();
    for (source, external) in [("folder", Default::default()), ("folder+t3", t3)] {
        let order = index.view.ordered(&external);
        for (part, rows) in [
            ("active", &order.active),
            ("older", &order.older),
            ("other", &order.other),
        ] {
            let names: Vec<_> = rows.iter().map(|row| row.unit.title.as_str()).collect();
            diagnostic_println!(
                "ORDER {source} {part} {}: {}",
                names.len(),
                names.join(", ")
            );
        }
    }
}

fn waiting_source(
    reader: &WorkbenchMut<'_, '_>,
    name: &str,
    thread: &str,
) -> okilum_t3::projects::waiting::Source {
    okilum_t3::projects::waiting::Source {
        folder: reader.vault_root().join("Dev/Areas").join(name),
        environment: "home".into(),
        project_id: "managers".into(),
        thread_id: thread.into(),
    }
}

fn waiting_read(
    source: &okilum_t3::projects::waiting::Source,
    ids: Result<Vec<&str>, &str>,
) -> (PathBuf, okilum_t3::projects::waiting::Read) {
    (
        source.folder.clone(),
        okilum_t3::projects::waiting::Read {
            source: Some(source.clone()),
            questions: Default::default(),
            unconfirmed: Default::default(),
            texts: ids
                .as_ref()
                .map(|ids| {
                    ids.iter()
                        .map(|id| (id.to_string(), format!("Ship {id}?")))
                        .collect()
                })
                .unwrap_or_default(),
            ids: ids
                .map(|ids| ids.into_iter().map(str::to_owned).collect())
                .map_err(str::to_owned),
        },
    )
}

fn ready_now(reader: &WorkbenchReader, visual: &mut VisualTestContext) -> u64 {
    let now = reader_sidebar::now();
    let mut index = Index::default();
    index.observed_at = now;
    index.refresh(now, now - 1000, now - workbench::DAY);
    reader.update(visual, |r| {
        r.set_workbench(index, now);
        r.notify();
    });
    now
}

/// #2346: rows are T3's pending questions of an exact manager thread; a
/// failed read keeps the confirmed rows marked stale and names the source.
#[gpui::test]
fn waiting_for_me_shows_exact_questions_stale_rows_and_unavailable_sources(
    cx: &mut TestAppContext,
) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    let now = ready_now(&reader, visual);
    reader.update(visual, |r| {
        let root = r.vault_root();
        let app = waiting_source(r, "App", "mcp:app");
        let down = waiting_source(r, "Down", "mcp:down");
        let titles = std::collections::BTreeMap::from([
            (app.folder.clone(), "App".to_owned()),
            (down.folder.clone(), "Down".to_owned()),
        ]);
        let (generation, permit) = r.waiting_begin(&root, titles);
        assert!(permit.allowed() && r.waiting_checking());
        let reads = std::collections::BTreeMap::from([
            waiting_read(&app, Ok(vec!["q1"])),
            waiting_read(&down, Err("T3 unreachable")),
        ]);
        assert!(r.accept_waiting(&root, generation, reads, now, "12:00".into()));
        assert!(!r.waiting_checking());
        let view = r.waiting_view();
        assert_eq!(
            r.waiting_question_lines(&view.rows[0]),
            (
                "Ship q1?".to_owned(),
                "App · open the manager thread".to_owned()
            ),
            "the row states the question T3 reports, then its project"
        );
        let mut unread = view.rows[0].clone();
        unread.text = None;
        assert_eq!(
            r.waiting_question_lines(&unread).0,
            "Question · text unavailable"
        );
    });
    visual.run_until_parked();
    let heading = visual.debug_bounds("now-heading-waiting").unwrap();
    assert!(heading.origin.y < visual.debug_bounds("now-heading-active").unwrap().origin.y);
    assert!(visual.debug_bounds("now-waiting-row").is_some());
    assert!(visual.debug_bounds("now-waiting-unavailable").is_some());
    assert!(visual.debug_bounds("now-waiting-status").is_some());
    assert!(visual.debug_bounds("now-waiting-stale-row").is_none());

    reader.update(visual, |r| {
        let root = r.vault_root();
        let app = waiting_source(r, "App", "mcp:app");
        let down = waiting_source(r, "Down", "mcp:down");
        let (generation, _) = r.waiting_begin(&root, Default::default());
        let reads = std::collections::BTreeMap::from([
            waiting_read(&app, Err("offline")),
            waiting_read(&down, Err("T3 unreachable")),
        ]);
        assert!(r.accept_waiting(&root, generation, reads, now + 60, "12:01".into()));
        let view = r.waiting_view();
        assert_eq!(view.rows.len(), 1);
        assert!(view.rows[0].stale);
        assert_eq!(
            view.rows[0].text.as_deref(),
            Some("Ship q1?"),
            "a stale row keeps its confirmed question text"
        );
        assert_eq!(
            view.rows[0].observed_at, now,
            "stale rows keep their own time"
        );
        assert_eq!(view.unavailable.len(), 2);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("now-waiting-stale-row").is_some());
    assert!(visual.debug_bounds("now-waiting-row").is_none());
}

/// Waiting rows follow Now's activity order, not folder names: a parked
/// project's question comes last, and T3 activity reorders the rest.
#[gpui::test]
fn waiting_rows_follow_project_activity_with_parked_last(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    let now = reader_sidebar::now();
    let mut index = Index::default();
    index.set_units(
        [("Alpha", false), ("Parked", true), ("Zed", false)]
            .into_iter()
            .map(|(name, parked)| Unit {
                path: format!("Dev/Areas/{name}"),
                title: name.into(),
                parked,
                ..Default::default()
            })
            .collect(),
    );
    index.replace("Dev/Areas/Alpha/a.md", "", now - 3 * workbench::DAY);
    index.replace("Dev/Areas/Parked/a.md", "", now);
    index.replace("Dev/Areas/Zed/a.md", "", now - 60);
    index.observed_at = now;
    index.refresh(now, now - 1000, now - workbench::DAY);
    let order = |r: &WorkbenchMut<'_, '_>| {
        r.ordered_waiting()
            .rows
            .iter()
            .map(|row| row.request_id.clone())
            .collect::<Vec<_>>()
    };
    reader.update(visual, |r| {
        r.set_workbench_ready(index);
        let root = r.vault_root();
        let sources = ["Alpha", "Parked", "Zed"]
            .map(|name| waiting_source(r, name, &format!("mcp:{}", name.to_lowercase())));
        let (generation, _) = r.waiting_begin(&root, Default::default());
        let reads = std::collections::BTreeMap::from([
            waiting_read(&sources[0], Ok(vec!["alpha"])),
            waiting_read(&sources[1], Ok(vec!["parked"])),
            waiting_read(&sources[2], Ok(vec!["zed-1", "zed-2"])),
        ]);
        assert!(r.accept_waiting(&root, generation, reads, now, "12:00".into()));
        assert_eq!(
            order(r),
            ["zed-1", "zed-2", "alpha", "parked"],
            "folder activity alone: newest first, parked last"
        );
        r.project_activity_mut()
            .insert(sources[0].folder.clone(), now - 5);
        r.project_activity_mut()
            .insert(sources[1].folder.clone(), now);
        assert_eq!(
            order(r),
            ["alpha", "zed-1", "zed-2", "parked"],
            "T3 activity reorders projects but never lifts a parked one"
        );
    });
}

/// #2346: a reply belongs to the vault, generation and enabled Now that
/// dispatched it. Disabling Now revokes the in-flight dispatch.
#[gpui::test]
fn late_waiting_replies_from_another_vault_an_older_read_or_a_disabled_now_are_refused(
    cx: &mut TestAppContext,
) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    ready_now(&reader, visual);
    reader.update_in(visual, |r, window| {
        let root = r.vault_root();
        let app = waiting_source(r, "App", "mcp:app");
        let reads = || std::collections::BTreeMap::from([waiting_read(&app, Ok(vec!["q1"]))]);
        let (old, old_permit) = r.waiting_begin(&root, Default::default());
        r.set_vault_root(root.join("other-vault"));
        assert!(
            !r.accept_waiting(&root, old, reads(), 1, "—".into()),
            "a reply for the previous vault"
        );
        r.set_vault_root(root.clone());
        let (current, permit) = r.waiting_begin(&root, Default::default());
        assert!(
            !old_permit.allowed(),
            "a newer read revokes the older dispatch"
        );
        assert!(
            !r.accept_waiting(&root, old, reads(), 1, "—".into()),
            "a superseded reply"
        );
        r.set_now_enabled(false, window);
        assert!(!permit.allowed(), "disabling Now revokes the dispatch");
        assert!(!r.waiting_checking());
        assert!(
            !r.accept_waiting(&root, current, reads(), 1, "—".into()),
            "a reply after Now was disabled"
        );
        assert!(r.waiting_view().rows.is_empty());
        assert_eq!(r.waiting_view().sources, 0);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("now-heading-waiting").is_none());
}

/// #2346: a row opens only its exact, still-current manager binding.
#[gpui::test]
fn a_waiting_row_opens_only_its_current_manager_binding(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    ready_now(&reader, visual);
    visual.update(|_, cx| harness::enable_test_modules(cx));
    reader.update_in(visual, |r, window| {
        let root = r.vault_root();
        let app = waiting_source(r, "App", "mcp:app");
        *r.t3_projects_mut() = vec![okilum_t3::projects::Project {
            folder: app.folder.clone(),
            name: "App".into(),
            kind: okilum_t3::projects::Kind::Code,
            environment: Some(app.environment.clone()),
            manager_project: Some(app.project_id.clone()),
            manager: okilum_t3::projects::Manager::Thread(app.thread_id.clone()),
            appearance: Default::default(),
        }];
        let (generation, _) = r.waiting_begin(&root, Default::default());
        let reads = std::collections::BTreeMap::from([waiting_read(&app, Ok(vec!["q1"]))]);
        assert!(r.accept_waiting(&root, generation, reads, 1, "—".into()));
        assert!(
            !r.open_waiting(&app, Some("q2"), window),
            "unknown question"
        );
        let other = waiting_source(r, "App", "mcp:previous");
        assert!(
            !r.open_waiting(&other, Some("q1"), window),
            "another thread"
        );
        let opened = r.project_generation();
        assert!(r.open_waiting(&app, Some("q1"), window));
        assert_ne!(
            r.project_generation(),
            opened,
            "the project entry pipeline started"
        );
        r.t3_projects_mut()[0].manager = okilum_t3::projects::Manager::Thread("mcp:rebound".into());
        assert!(
            !r.open_waiting(&app, Some("q1"), window),
            "a rebound manager no longer owns the question"
        );
    });
}

#[gpui::test]
fn a_lifecycle_vault_shows_areas_over_a_saved_tree_and_remembers_all_files(
    cx: &mut TestAppContext,
) {
    let (reader, visual, temp) = WorkbenchReader::open(cx);
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(vault.join(".okilum")).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault/.okilum/vault.json"),
        vault.join(".okilum/vault.json"),
    )
    .unwrap();
    let mut saved = reader_sidebar::State::default();
    saved.initialize_now();
    saved.select_left_mode(LeftMode::Tree);
    reader.update(visual, |r| {
        r.set_now_page(false);
        r.set_sidebar(saved);
        r.set_layout_vault([
            "state/health/sleep/plan.md".into(),
            "log/health/visits/first.md".into(),
        ]);
        r.set_current_rel("state/health/sleep/plan.md");
        r.notify();
    });
    visual.run_until_parked();
    let click = |visual: &mut VisualTestContext, id: &'static str| {
        let bounds = visual.debug_bounds(id).unwrap_or_else(|| panic!("{id}"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    // No tabs and no tree, and the open note's area is open with its topics.
    assert!(visual.debug_bounds("sidebar-areas").is_some());
    assert!(visual.debug_bounds("left-mode-tree").is_none());
    assert!(visual.debug_bounds("sidebar-tree-body").is_none());
    assert!(visual.debug_bounds("topic-sleep").is_some());
    assert!(visual.debug_bounds("topic-visits").is_some());
    // Closing it by hand holds while the same note stays open.
    click(visual, "area-health");
    assert!(visual.debug_bounds("topic-sleep").is_none());

    click(visual, "areas-all-files");
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    assert!(visual.debug_bounds("sidebar-areas").is_none());
    let path = reader_sidebar::State::path(&temp.path().join("state"), &vault);
    let reopened = reader_sidebar::State::load(&path);
    assert!(reopened.all_files(), "the choice survives a restart");
    click(visual, "tree-areas");
    assert!(visual.debug_bounds("sidebar-areas").is_some());
    assert!(!reader_sidebar::State::load(&path).all_files());
}

/// A reader on the layout of the lifecycle fixture, with no saved areas.
fn first_launch(r: &mut WorkbenchMut<'_, '_>, notes: &[&str]) {
    let root = r.vault_root();
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault/.okilum/vault.json"),
        root.join(".okilum/vault.json"),
    )
    .unwrap();
    r.set_now_page(false);
    r.set_layout_vault(notes.iter().map(|note| note.to_string()));
    r.set_current_rel("state/health/@index.md");
    r.notify();
}

/// #4191: the frame before the worker ran has the declared areas and no
/// topics, so the render itself did not walk the inventory.
#[gpui::test]
fn first_launch_paints_areas_before_a_worker_lists_their_topics(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    reader.update(visual, |r| {
        first_launch(r, &["state/health/sleep/plan.md"]);
    });
    assert!(visual.debug_bounds("area-health").is_some());
    assert!(visual.debug_bounds("topic-sleep").is_none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("topic-sleep").is_some());

    // A refresh of the same vault keeps its topics until the new ones are read.
    reader.update(visual, |r| {
        first_launch(r, &["state/health/exercise/plan.md"]);
    });
    assert!(visual.debug_bounds("topic-sleep").is_some());
    assert!(visual.debug_bounds("topic-exercise").is_none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("topic-sleep").is_none());
    assert!(visual.debug_bounds("topic-exercise").is_some());
}

#[gpui::test]
fn first_launch_topics_of_a_replaced_vault_are_dropped(cx: &mut TestAppContext) {
    let (reader, visual, temp) = WorkbenchReader::open(cx);
    reader.update(visual, |r| {
        first_launch(r, &["state/health/sleep/plan.md"]);
    });
    assert!(visual.debug_bounds("area-health").is_some());
    // The first load is still pending when another vault is published.
    reader.update(visual, |r| {
        r.set_vault_root(temp.path().join("other"));
        first_launch(r, &["state/health/exercise/plan.md"]);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("topic-exercise").is_some());
    assert!(visual.debug_bounds("topic-sleep").is_none());

    // Loaded topics of one vault never stand in for another's either.
    reader.update(visual, |r| {
        r.set_vault_root(temp.path().join("third"));
        first_launch(r, &["state/health/visits/first.md"]);
    });
    assert!(visual.debug_bounds("area-health").is_some());
    assert!(visual.debug_bounds("topic-exercise").is_none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("topic-visits").is_some());
}

/// Hidden areas do not render, so nothing replaces the pending load when the
/// same vault is refreshed; its late topics must not be listed afterwards.
#[gpui::test]
fn first_launch_topics_read_while_areas_are_hidden_are_dropped_after_a_refresh(
    cx: &mut TestAppContext,
) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    reader.update(visual, |r| {
        first_launch(r, &["state/health/sleep/plan.md"]);
    });
    assert!(visual.debug_bounds("area-health").is_some());
    // The first load is still pending when the refresh arrives.
    reader.update(visual, |r| {
        r.sidebar_mut().choose_all_files(true);
        first_launch(r, &["state/health/exercise/plan.md"]);
    });
    assert!(visual.debug_bounds("sidebar-areas").is_none());
    visual.run_until_parked();

    reader.update(visual, |r| {
        assert!(r.has_first_areas(), "the replaced load was not cancelled");
        r.sidebar_mut().choose_all_files(false);
        r.notify();
    });
    assert!(visual.debug_bounds("area-health").is_some());
    assert!(visual.debug_bounds("topic-sleep").is_none());
    assert!(visual.debug_bounds("topic-exercise").is_none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("topic-sleep").is_none());
    assert!(visual.debug_bounds("topic-exercise").is_some());
}

#[gpui::test]
fn first_launch_topics_do_not_replace_published_areas(cx: &mut TestAppContext) {
    let (reader, visual, _temp) = WorkbenchReader::open(cx);
    reader.update(visual, |r| {
        first_launch(r, &["state/health/sleep/plan.md"]);
    });
    assert!(visual.debug_bounds("area-health").is_some());
    reader.update(visual, |r| {
        let layout = okilum_core::vault_descriptor::LayoutState::load(&r.vault_root());
        let okilum_core::vault_descriptor::LayoutState::Managed(layout) = layout else {
            panic!("the fixture declares a layout");
        };
        let mut areas = okilum_core::records::areas::Areas::declared(&layout);
        let health = areas.areas.iter_mut().find(|area| area.id == "health");
        health
            .unwrap()
            .topics
            .push(okilum_core::records::areas::Topic {
                name: "exercise".into(),
                ..Default::default()
            });
        assert!(r.has_first_areas(), "the load is pending");
        r.publish_areas(areas);
        assert!(!r.has_first_areas(), "publishing cancels the load");
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("topic-exercise").is_some());
    assert!(visual.debug_bounds("topic-sleep").is_none());
}

#[gpui::test]
fn a_vault_without_a_layout_keeps_its_tree_and_tabs(cx: &mut TestAppContext) {
    let (_reader, visual, _temp) = WorkbenchReader::open(cx);
    assert!(visual.debug_bounds("sidebar-tree-body").is_some());
    assert!(visual.debug_bounds("left-mode-tree").is_some());
    assert!(visual.debug_bounds("sidebar-areas").is_none());
    assert!(visual.debug_bounds("tree-areas").is_none());
}
