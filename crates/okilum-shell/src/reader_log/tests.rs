//! Logs viewer Reader tests that stay in the app's unit-test harness: in the
//! reader-test-support harness (tests/reader_log.rs) these five see a
//! narrower log pane at the same window size, so they keep their in-app
//! home until that difference is understood (epic #3241).

use super::*;
use okilum_core::log::saved_query::SavedQuery;
use okilum_core::log::Level;

use ::core::prelude::v1::test;
use okilum_core::log::Query;
use okilum_shell_logs::reader_log::{match_counter, ROW_HEIGHT};

struct TestShutdown(TestAppContext);
impl Drop for TestShutdown {
    fn drop(&mut self) {
        self.0.quit();
    }
}

fn log_view(reader: &Entity<Reader>, visual: &mut VisualTestContext) -> Entity<LogView> {
    reader.read_with(visual, |reader, _| {
        reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .log
            .clone()
            .unwrap()
    })
}

fn open_log<'a>(
    text: &str,
    cx: &'a mut TestAppContext,
) -> (tempfile::TempDir, Entity<Reader>, &'a mut VisualTestContext) {
    open_named("app.jsonl", text.as_bytes(), cx)
}

/// Opens a file named `name` holding `bytes`, as a path given on launch.
fn open_named<'a>(
    name: &str,
    bytes: &[u8],
    cx: &'a mut TestAppContext,
) -> (tempfile::TempDir, Entity<Reader>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        crate::test_init(cx);
        crate::bind_keys(cx);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::write(root.join(name), bytes).unwrap();
    let state = root.join(".state");
    // Admit fixture state before the initial shallow inventory, so Follow
    // measures source appends rather than a newly created sibling folder.
    std::fs::create_dir_all(&state).unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            Reader::new(
                Opts {
                    open_path: Some(root.join(name)),
                    session_directory: Some(state.clone()),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        entity = Some(reader.clone());
        Root::new(reader, window, cx)
    });
    visual.run_until_parked();
    (directory, entity.unwrap(), visual)
}

fn shown(view: &Entity<LogView>, visual: &mut VisualTestContext) -> Vec<usize> {
    view.read_with(visual, |view, _| {
        (0..view.visible_len())
            .map(|row| view.entry_at(row).unwrap())
            .collect()
    })
}

fn counter(view: &Entity<LogView>, visual: &mut VisualTestContext) -> Option<String> {
    view.read_with(visual, |view, _| {
        match_counter(
            view.rows.as_ref().map(|rows| rows.len()),
            view.data().unwrap().index().len(),
            view.filtering,
        )
    })
}

fn filter_frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            // Cached header paint does not replay GPUI's test-only debug bounds.
            window.refresh();
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
}

fn filter_click(visual: &mut VisualTestContext, selector: &'static str) {
    filter_frame(visual);
    let position = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
        .center();
    visual.simulate_mouse_move(position, None, Modifiers::default());
    filter_frame(visual);
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    filter_frame(visual);
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    filter_frame(visual);
}

const CHIP_ROWS: &str = concat!(
    "{\"msg\":\"first\",\"sample\":\"200\"}\n",
    "{\"msg\":\"second\",\"sample\":200}\n",
    "{\"msg\":\"third\",\"sample\":false}\n",
    "{\"msg\":\"fourth\",\"sample\":null}\n",
    "{\"msg\":\"fifth\",\"sample\":\"\"}\n",
    "{\"msg\":\"sixth\"}\n",
);

const CHROME_LOG: &str = concat!(
    "{\"ts\":\"2026-11-10T10:00:00Z\",\"level\":\"info\",\"msg\":\"boot\",\"request_id\":\"first\"}\n",
    "{\"ts\":\"2026-11-10T10:01:00Z\",\"level\":\"error\",\"msg\":\"cache miss\",\"request_id\":\"second\"}\n",
    "{\"ts\":\"2026-11-10T10:02:00Z\",\"level\":\"warn\",\"msg\":\"slow\",\"request_id\":\"first\"}\n",
);

fn toolbar2808_enter_submenu(visual: &mut VisualTestContext) {
    let parent = visual.update(|window, cx| window.focused(cx).expect("parent menu focused"));
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    if visual.update(|window, _| parent.is_focused(window)) {
        // Menus at the window's right edge open leftward.
        visual.simulate_keystrokes("left");
        visual.run_until_parked();
    }
    visual.update(|window, _| {
        assert!(
            !parent.is_focused(window),
            "keyboard entered the actual submenu"
        )
    });
}

fn toolbar2808_open_copy_menu(visual: &mut VisualTestContext) {
    filter_click(visual, "document-more");
    // At 1,600 px every log action is inline: Reveal, then the Copy submenu.
    visual.simulate_keystrokes("down down");
    toolbar2808_enter_submenu(visual);
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(
            !gpui_base::GlobalState::native_overlays(window, cx).is_empty(),
            "Copy popup mounted"
        )
    });
}

/// #1169 acceptance: a filter saved on one log (name, query, levels) is
/// listed for every log and applies to another file; a name is required,
/// Enter saves and Escape cancels, and a saved query this version cannot
/// read is reported without changing the rows.
#[gpui::test]
fn a_saved_filter_applies_to_another_log(cx: &mut TestAppContext) {
    let _shutdown = TestShutdown(cx.clone());
    let first = concat!(
        r#"{"level":"info","msg":"boot","status":200}"#,
        "\n",
        r#"{"level":"warn","msg":"slow","status":200}"#,
        "\n",
        r#"{"level":"error","msg":"upstream","status":503}"#,
        "\n",
        r#"{"level":"error","msg":"bad gateway","status":502}"#,
        "\n",
    );
    let second = concat!(
        r#"{"level":"info","msg":"ok","status":500}"#,
        "\n",
        r#"{"level":"warn","msg":"slow","status":504}"#,
        "\n",
        r#"{"level":"error","msg":"missing","status":404}"#,
        "\n",
        r#"{"level":"error","msg":"down","status":500}"#,
        "\n",
        r#"{"level":"fatal","msg":"no status"}"#,
        "\n",
    );
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| reader_ui_state::install(state.path(), cx));
    let query = "level>=warn and status>=500";
    {
        let (_directory, reader, visual) = open_log(first, cx);
        let view = log_view(&reader, visual);
        // Saved views is a header icon at the default desktop width;
        // narrow headers expose the same live menu through overflow.
        visual.simulate_resize(gpui::size(px(1440.), px(900.)));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            reader_viewer_chrome::tests::measured_bounds(visual, "log-saved").is_some(),
            "the Saved button"
        );
        view.update_in(visual, |view, window, cx| {
            view.query_input
                .update(cx, |input, cx| input.set_value(query, window, cx));
            view.set_query(query.into(), cx);
        });
        visual.run_until_parked();
        assert_eq!(shown(&view, visual), [2, 3], "positive control");
        // The level menu's choice is part of what is saved, too.
        view.update(visual, |view, cx| {
            view.update_filter(|filter| filter.level.min = Some(Level::Warn), cx)
        });
        visual.run_until_parked();
        assert_eq!(shown(&view, visual), [2, 3]);

        // A name is required; the row stays open and says why.
        view.update_in(visual, |view, window, cx| view.begin_saving(window, cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("log-saving-name").is_some());
        view.update_in(visual, |view, window, cx| view.commit_saving(window, cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.debug_bounds("log-saving-error").is_some());
        assert!(visual.update(|_, cx| reader_ui_state::saved_log_filters(cx).is_empty()));

        // Escape cancels.
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(view.saving.is_none(), "cancelled")
        });

        // Enter saves under the typed name.
        view.update_in(visual, |view, window, cx| {
            view.begin_saving(window, cx);
            let input = view.saving.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_value("Server errors", window, cx));
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        view.read_with(visual, |view, _| assert!(view.saving.is_none(), "saved"));
        let saved = visual.update(|_, cx| reader_ui_state::saved_log_filters(cx));
        let saved = saved
            .get("server errors")
            .expect("saved under the typed name");
        assert_eq!(saved.min_level, "warn");
        assert_eq!(saved.name, "Server errors");
        assert!(saved.file.is_some(), "new saved views retain their source");
        // Older portable filters remain applicable to any currently open file.
        let mut legacy = saved.clone();
        legacy.file = None;
        visual.update(|_, cx| {
            assert!(reader_ui_state::save_log_filter(legacy, cx));
        });
    }
    // Another log: the filter is listed there and applies to its rows.
    let (_directory, reader, visual) = open_named("other.jsonl", second.as_bytes(), cx);
    let view = log_view(&reader, visual);
    assert_eq!(shown(&view, visual), [0, 1, 2, 3, 4], "positive control");
    view.update_in(visual, |view, window, cx| {
        view.apply_saved("Server errors", window, cx)
    });
    visual.run_until_parked();
    assert_eq!(shown(&view, visual), [1, 3]);
    assert_eq!(counter(&view, visual).as_deref(), Some("2 of 5"));
    // The query shows in its canonical spelling, in its field too.
    let canonical = Query::parse(query).unwrap().to_string();
    view.read_with(visual, |view, cx| {
        assert_eq!(view.query_text, canonical);
        assert_eq!(view.query_input.read(cx).value().as_ref(), canonical);
        assert_eq!(view.filter.level.min, Some(Level::Warn));
    });

    // A saved query this version cannot read: reported, rows unchanged.
    visual.update(|_, cx| {
        let broken = SavedQuery {
            name: "Broken".into(),
            query: "status >=".into(),
            ..Default::default()
        };
        assert!(reader_ui_state::save_log_filter(broken, cx));
    });
    view.update_in(visual, |view, window, cx| {
        view.apply_saved("Broken", window, cx)
    });
    visual.run_until_parked();
    assert_eq!(shown(&view, visual), [1, 3], "unchanged");

    // Deleted filters are gone for every log.
    visual.update(|_, cx| reader_ui_state::delete_log_filter("server  ERRORS", cx));
    let left: Vec<String> = visual.update(|_, cx| {
        reader_ui_state::saved_log_filters(cx)
            .sorted()
            .iter()
            .map(|query| query.name.clone())
            .collect()
    });
    assert_eq!(left, ["Broken"]);
}

/// #1167 acceptance: the Apache access sample with columns status,
/// duration_us, path and client is readable at 1440 px, without the
/// detail pane, and the columns are kept for the file.
#[gpui::test]
fn apache_access_reads_in_columns_at_1440(cx: &mut TestAppContext) {
    let _shutdown = TestShutdown(cx.clone());
    let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../okilum-core/tests/fixtures/log/samples/apache/apache-access.logfmt");
    let text = std::fs::read_to_string(sample).unwrap();
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| reader_ui_state::install(state.path(), cx));
    let (_directory, reader, visual) = open_log(&text, cx);
    visual.simulate_resize(gpui::size(px(1440.), px(900.)));
    visual.run_until_parked();
    let view = log_view(&reader, visual);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    // Built-in headers remain available for point-and-click filtering even
    // before the user chooses any additional field columns (#2389).
    assert!(
        visual.debug_bounds("log-columns").is_some(),
        "built-in filter headers"
    );
    assert!(
        visual.debug_bounds("log-column-0").is_none(),
        "positive control: no field columns yet"
    );
    view.read_with(visual, |view, cx| assert!(view.columns(cx).is_empty()));
    // One column from the detail pane with a real click, the rest by key.
    view.update_in(visual, |view, window, cx| view.select(0, true, window, cx));
    visual.run_until_parked();
    let status_field = view.read_with(visual, |view, _| {
        let record = view.data().unwrap().record(0).unwrap();
        record
            .fields
            .iter()
            .position(|f| f.key == "status")
            .unwrap()
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let toggle = visual
        .debug_bounds(Box::leak(
            format!("log-toggle-column-{status_field}").into_boxed_str(),
        ))
        .expect("the field offers a column");
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    view.update(visual, |view, cx| {
        for key in ["duration_us", "path", "client"] {
            view.toggle_column(key, cx);
        }
    });
    // Without the detail pane.
    view.update(visual, |view, cx| {
        view.detail_split.toggle_collapsed();
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let titles: Vec<_> = (0..4)
        .map(|at| {
            visual
                .debug_bounds(Box::leak(format!("log-column-{at}").into_boxed_str()))
                .unwrap()
        })
        .collect();
    let log = visual.debug_bounds("reader-log").unwrap();
    // In order, inside the view, with room left for the message.
    assert!(titles
        .windows(2)
        .all(|pair| pair[0].right() <= pair[1].left()));
    assert!(
        titles[3].right() + px(200.) < log.right(),
        "the message keeps room: {:?} in {log:?}",
        titles[3]
    );
    view.read_with(visual, |view, cx| {
        assert_eq!(
            view.columns(cx),
            ["status", "duration_us", "path", "client"]
        );
    });
    // Kept for the file, for the next launch.
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    let key = view.read_with(visual, |view, _| view.history_key().unwrap());
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.path().join("reader-ui.json")).unwrap())
            .unwrap();
    assert_eq!(saved["log_columns"][&key][2], "path");
    // Hiding from the header.
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let remove = visual.debug_bounds("log-column-0").unwrap();
    view.update(visual, |view, cx| view.toggle_column("status", cx));
    visual.run_until_parked();
    let _ = remove;
    view.read_with(visual, |view, cx| {
        assert_eq!(view.columns(cx), ["duration_us", "path", "client"]);
    });
}

#[gpui::test]
fn point_filters_blank_cells_keep_hitboxes_and_distinguish_empty_from_missing(
    cx: &mut TestAppContext,
) {
    let _shutdown = TestShutdown(cx.clone());
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| reader_ui_state::install(state.path(), cx));
    let (_dir, reader, visual) = open_log(CHIP_ROWS, cx);
    visual.simulate_resize(gpui::size(px(1440.), px(900.)));
    let view = log_view(&reader, visual);
    view.update(visual, |view, cx| view.toggle_column("sample", cx));
    filter_frame(visual);
    for (row, selector) in [(4, "log-field-cell-4-0"), (5, "log-field-cell-5-0")] {
        let bounds = visual
            .debug_bounds(selector)
            .expect("blank field has a hitbox");
        assert_eq!(bounds.size.height, px(ROW_HEIGHT));
        visual.simulate_mouse_down(bounds.center(), MouseButton::Right, Modifiers::default());
        filter_frame(visual);
        visual.simulate_mouse_up(bounds.center(), MouseButton::Right, Modifiers::default());
        filter_frame(visual);
        let menu = view.read_with(visual, |view, _| {
            view.cell_menu_handle().expect("right-click opened a menu")
        });
        visual.simulate_keystrokes("down enter");
        filter_frame(visual);
        assert_eq!(shown(&view, visual), [row]);
        assert!(view.read_with(visual, |view, _| view.cell_menu_handle().is_none()));
        assert!(
            menu.upgrade().is_none(),
            "filtering away the trigger releases its menu"
        );
        filter_click(visual, "log-chip-remove-0");
    }
    filter_click(visual, "log-field-cell-0-0-actions");
    let menu = view.read_with(visual, |view, _| {
        view.cell_menu_handle().expect("hover menu opened")
    });
    visual.simulate_keystrokes("escape");
    filter_frame(visual);
    assert!(
        menu.upgrade().is_none(),
        "Escape releases the popup without applying a filter"
    );
    assert_eq!(shown(&view, visual).len(), 6);
}

#[gpui::test]
fn toolbar2808_columns_menu_contains_the_live_message_field_chooser(cx: &mut TestAppContext) {
    let _shutdown = TestShutdown(cx.clone());
    let settings = tempfile::tempdir().unwrap();
    cx.update(|cx| reader_ui_state::install(settings.path(), cx));
    let (_dir, reader, visual) = open_log(CHROME_LOG, cx);
    let view = log_view(&reader, visual);
    visual.simulate_resize(gpui::size(px(1600.), px(900.)));
    let (columns, choice) = view.read_with(visual, |view, _| {
        (
            view.field_names().len(),
            view.string_fields()
                .iter()
                .position(|key| key == "request_id")
                .unwrap(),
        )
    });
    filter_click(visual, "log-columns-menu");
    visual.simulate_keystrokes(&("down ".repeat(columns + 1)));
    visual.run_until_parked();
    toolbar2808_enter_submenu(visual);
    visual.simulate_keystrokes(&("down ".repeat(choice + 1) + "enter"));
    visual.run_until_parked();
    view.read_with(visual, |view, cx| {
        assert_eq!(
            view.field_choices(cx).message.as_deref(),
            Some("request_id"),
            "message chooser remains reachable inside Columns"
        )
    });
    assert!(reader_viewer_chrome::tests::measured_bounds(visual, "log-query-row").is_none());
}

#[gpui::test]
fn toolbar2808_document_copy_submenu_uses_live_selection_and_confirms_every_payload(
    cx: &mut TestAppContext,
) {
    use gpui_component::menu::PopupMenuItem;
    use gpui_component::WindowExt as _;
    let _shutdown = TestShutdown(cx.clone());
    let (_dir, reader, visual) = open_log(CHROME_LOG, cx);
    let view = log_view(&reader, visual);
    visual.simulate_resize(gpui::size(px(1600.), px(900.)));
    let raw = reader.read_with(visual, |reader, cx| {
        reader.viewer_chrome(cx).copy_actions.remove(0)
    });
    let PopupMenuItem::Item {
        disabled, label, ..
    } = raw.menu_item()
    else {
        panic!("raw Copy item");
    };
    assert!(
        disabled && label.contains("Select a record first"),
        "disabled raw copy explains why"
    );
    visual.update(|window, cx| {
        window.clear_notifications(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
    });
    toolbar2808_open_copy_menu(visual);
    visual.simulate_keystrokes("down enter"); // disabled raw is skipped
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some(CHROME_LOG),
            "Copy file content is reachable while raw Copy is disabled"
        );
        assert!(!window.notifications(cx).is_empty());
    });
    view.update_in(visual, |view, window, cx| view.select(1, true, window, cx));
    let (root, rel) = reader.read_with(visual, |reader, _| {
        (reader.vault_root.clone(), reader.selected_file().to_owned())
    });
    let raw = CHROME_LOG.lines().nth(1).unwrap().to_owned();
    let stem = Path::new(&rel).file_stem().unwrap().to_str().unwrap();
    let wiki = format!("[[{rel}|{stem}]]");
    for (index, expected) in [
        raw.as_str(),
        CHROME_LOG,
        root.join(&rel).to_str().unwrap(),
        rel.as_str(),
        wiki.as_str(),
    ]
    .into_iter()
    .enumerate()
    {
        visual.update(|window, cx| {
            window.clear_notifications(cx);
            cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
        });
        toolbar2808_open_copy_menu(visual);
        visual.simulate_keystrokes(&("down ".repeat(index) + "enter"));
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(expected),
                "actual Copy submenu command {index}"
            );
            assert!(
                !window.notifications(cx).is_empty(),
                "Copy command {index} confirms with a toast"
            );
        });
    }
    assert_eq!(std::fs::read_to_string(root.join(rel)).unwrap(), CHROME_LOG);
}
