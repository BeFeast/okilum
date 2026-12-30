use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::{EditorState, Undo};
use gpui_component::menu::PopupMenu;
use gpui_component::WindowExt as _;
use okilum_core::code_operations as model;
use okilum_shell::reader_editor_code_operations_fixture::{
    self as harness, status_text, Action, CachedPanels, CodeOpsReader, FileChromeHandle, Launch,
    AUTOSAVE_PAUSE, FORMAT_CODE_KEY, REPAIR_CODE_KEY, VALIDATE_CODE_KEY,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_kit::{brand, reader_ui_state};
use okilum_shell_viewers::reader_code_file::View;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

type Open<'a> = (
    CodeOpsReader,
    FileChromeHandle,
    Entity<EditorState>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
);

fn fixture_with_files<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    files: &[(&str, &str)],
) -> (CodeOpsReader, &'a mut VisualTestContext, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Folder/A long parent folder name")).unwrap();
    for (file_name, value) in [
        ("data.json", "{\"a\":1,\"a\":2e2}\r\n"),
        ("data.csv", "name,value\r\none,1\r\n"),
        ("source.rs", "fn main() {}\n"),
        ("text.txt", "hello שלום\r\n"),
        ("Folder/text.txt", "nested text\n"),
        ("Folder/A long parent folder name/file.txt", "nested text\n"),
        ("gateway.log", "2026-11-10T12:00:00Z INFO ready\n"),
        (
            "columns.log",
            "{\"ts\":\"2026-11-10T12:00:00Z\",\"level\":\"warn\",\"msg\":\"ready\",\"status\":502}\n",
        ),
        ("note.md", "# Note\n\nBody\n"),
        (
            "view.okilog",
            r#"{"version":1,"name":"Header geometry","vault_root":true,"glob":"columns.log"}"#,
        ),
        (
            "Folder/A very long attachment name that must keep a usable title.txt",
            "text\n",
        ),
        ("scene.canvas", "{\"nodes\":[],\"edges\":[]}"),
        (
            "drawing.excalidraw",
            r##"{"type":"excalidraw","version":2,"elements":[{"id":"tall","type":"rectangle","x":0,"y":0,"width":600,"height":4000,"strokeColor":"#000000","backgroundColor":"#0969e8","fillStyle":"solid","seed":42,"roughness":0}],"appState":{},"files":{}}"##,
        ),
    ] {
        std::fs::write(root.join(file_name), value).unwrap();
    }
    for (file_name, text) in files {
        std::fs::write(root.join(file_name), text).unwrap();
    }
    std::fs::write(
        root.join("image.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"600\" height=\"4000\"><rect width=\"600\" height=\"4000\" fill=\"blue\"/></svg>",
    )
    .unwrap();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .save(root.join("image.png"))
        .unwrap();
    std::fs::write(
        root.join("document.pdf"),
        okilum_shell_platform::pdf_engine::fixture::pdf(&[(200., 4000., [1., 1., 1.])]),
    )
    .unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::install_ui_state(&temp.path().join("state"), cx);
    });
    let (reader, visual) = CodeOpsReader::open(
        Launch {
            vault: Some(root),
            note: Some(name.into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("session")),
            panel_settings_override: Some(temp.path().join("panels.json")),
            ..Launch::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.run_until_parked();
    visual.update(|_, cx| assert_eq!(reader.selected_file(cx), name));
    (reader, visual, temp)
}

fn measured_bounds(
    visual: &mut VisualTestContext,
    selector: &'static str,
) -> Option<Bounds<Pixels>> {
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.debug_bounds(selector)
}

fn open<'a>(cx: &'a mut TestAppContext, name: &str, source: &str) -> Open<'a> {
    cx.executor().allow_parking();
    let (reader, visual, temp) = fixture_with_files(cx, name, &[(name, source)]);
    visual.simulate_resize(size(px(1440.), px(900.)));
    visual.update(|w, cx| {
        w.activate_window();
        reader.toggle_source(w, cx);
    });
    tick(visual, 130);
    let (file, input) = visual.update(|_, cx| {
        (
            reader.file_chrome(cx).expect("real file Edit entry"),
            reader.source_input(cx).expect("real file Edit entry"),
        )
    });
    frame(visual);
    measured(visual, "file-edit-status-line");
    (reader, file, input, visual, temp)
}

fn frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|w, cx| w.draw(cx).clear(cx));
}
fn tick(visual: &mut VisualTestContext, ms: u64) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(ms));
    frame(visual);
}
fn measured(visual: &mut VisualTestContext, name: &'static str) -> Bounds<Pixels> {
    measured_bounds(visual, name).unwrap_or_else(|| panic!("required mounted control: {name}"))
}
fn click(visual: &mut VisualTestContext, name: &'static str) {
    let at = measured(visual, name).center();
    visual.simulate_click(at, Modifiers::default());
    frame(visual);
}
fn drawn(input: &Entity<EditorState>) -> (usize, String, Vec<&'static str>) {
    harness::drawn_status(input.entity_id()).expect("real bottom line rendered")
}
fn text(input: &Entity<EditorState>, visual: &VisualTestContext) -> String {
    input.read_with(visual, |s, _| s.value().to_string())
}

fn settle_startup(reader: &CodeOpsReader, visual: &mut VisualTestContext) -> (u64, u64, u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut stable = None;
    loop {
        // Keep the real watcher and its ordinary debounce/publication path.
        // The debounce uses wall time, while Workbench uses the test clock.
        visual.update(|w, cx| reader.poll_vault(w, cx));
        tick(visual, 50);
        let current = visual.update(|_, cx| reader.startup_publication(cx));
        if let Some(current) = current {
            let (previous, since) = stable.get_or_insert((current, std::time::Instant::now()));
            if *previous != current {
                *previous = current;
                *since = std::time::Instant::now();
            }
            if since.elapsed() >= okilum_core::watch::QUIET_WINDOW {
                let _ = writeln!(
                    std::io::stderr(),
                    "FILE2811_STARTUP_SETTLED epoch={} workbench={} links={} current_rules=true current_links=true watcher=true incremental_idle=true",
                    current.0, current.1, current.2
                );
                return current;
            }
        } else {
            stable = None;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "startup did not settle"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[gpui::test]
fn file2811_note_host_has_a_positive_control_and_file_keeps_one_header(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    // The note host's code toolbar is hidden in the product by hotfix #3695.
    harness::set_edit_code_chrome_for_test(true);
    let note = "```json\n{\"needle\":1}\n```\n";
    let (reader, visual, _temp) = fixture_with_files(cx, "note.md", &[("note.md", note)]);
    visual.update(|w, cx| reader.toggle_source(w, cx));
    visual
        .update(|_, cx| reader.source_input(cx).unwrap())
        .update(visual, |i, cx| i.set_selected_range(12..12, cx));
    tick(visual, 150);
    measured(visual, "source-code-format");
    measured(visual, "source-code-validate");
    measured(visual, "source-code-repair");
    measured(visual, "note-find");
    visual.update(|_, cx| reader.open_source_find(cx));
    tick(visual, 70);
    measured(visual, "search-panel");
    visual.update(|w, cx| {
        reader.toggle_source(w, cx);
        reader.preview_file("data.json", w, cx);
    });
    tick(visual, 150);
    let header = measured(visual, "document-header-viewport");
    visual.update(|w, cx| reader.toggle_source(w, cx));
    tick(visual, 130);
    assert_eq!(measured(visual, "document-header-viewport"), header);
    measured(visual, "file-format");
    assert!(
        visual.debug_bounds("file-language").is_none(),
        "known extension has no standalone Language picker"
    );
    measured(visual, "viewer-find-field");
    measured(visual, "reader-read");
    for old in [
        "source-code-format",
        "source-code-validate",
        "source-code-repair",
        "source-code-validation",
        "note-find",
        "search-panel",
    ] {
        assert!(
            measured_bounds(visual, old).is_none(),
            "file never mounts legacy {old}"
        );
    }
    visual.update(|_, cx| {
        let chrome = reader.viewer_chrome(cx);
        assert!(chrome
            .views
            .iter()
            .any(|v| v.active && v.action.id == "code-view-raw"));
        for v in chrome
            .views
            .iter()
            .filter(|v| v.action.id != "code-view-raw")
        {
            assert!(!v.action.enabled);
            assert!(v
                .action
                .disabled_reason
                .as_ref()
                .unwrap()
                .contains("while editing"));
        }
        for a in chrome
            .actions
            .iter()
            .filter(|a| a.id == "code-fold-all" || a.id == "code-unfold-all")
        {
            assert!(!a.enabled);
            assert!(a
                .disabled_reason
                .as_ref()
                .unwrap()
                .contains("Folding is not available"));
        }
    });
}

#[gpui::test]
fn file2811_live_json_badge_and_bottom_follow_one_revision_without_refresh(
    cx: &mut TestAppContext,
) {
    let (_reader, file, input, visual, _temp) = open(cx, "test1.json", "{\"a\":1}");
    assert_eq!(drawn(&input).1, "Valid JSON.");
    let before = visual.update(|_, cx| (file.installs(cx), file.scans(cx)));
    input.update_in(visual, |i, w, cx| i.replace_source_range(6..6, ",", w, cx));
    tick(visual, 119);
    assert_eq!(
        visual.update(|_, cx| file.installs(cx)),
        before.0,
        "120 ms debounce is real"
    );
    tick(visual, 2);
    let status = drawn(&input);
    assert!(status.1.starts_with("Not valid JSON. Line 1, column"));
    assert_eq!(status.2, ["file-go-to-error", "file-status-repair"]);
    assert!(
        visual.debug_bounds("file-json-warning").is_some(),
        "live warning actually mounted without refresh"
    );
    visual.update(|_, cx| {
        assert_eq!(file.installs(cx), before.0 + 1);
        assert_eq!(
            file.current(cx).unwrap().source.stamp,
            input.read(cx).source_stamp()
        );
        assert_eq!(
            file.last_valid(cx).unwrap().source.text.rope().to_string(),
            "{\"a\":1}"
        );
    });
    input.update_in(visual, |i, w, cx| i.replace_source_range(6..7, "", w, cx));
    tick(visual, 121);
    assert_eq!(drawn(&input).1, "Valid JSON.");
    assert!(visual.debug_bounds("file-json-warning").is_none());
    assert!(!drawn(&input).1.contains("Not validated"));
}

#[gpui::test]
fn file2811_live_json_coalesces_keys_and_cancels_an_inflight_revision(cx: &mut TestAppContext) {
    let (_reader, file, input, visual, _temp) = open(cx, "test1.json", "{\"value\":\"\"}");
    let before = visual.update(|_, cx| (file.scans(cx), file.parses(cx), file.installs(cx)));
    for _ in 0..8 {
        input.update_in(visual, |i, w, cx| {
            i.replace_source_range(10..10, "n", w, cx)
        });
        tick(visual, 5);
    }
    assert_eq!(visual.update(|_, cx| file.scans(cx)), before.0);
    tick(visual, 121);
    assert_eq!(visual.update(|_, cx| file.parses(cx)), before.1 + 1);
    let (send, receive) = futures::channel::oneshot::channel();
    visual.update(|_, cx| file.set_worker_gate(receive, cx));
    input.update_in(visual, |i, w, cx| i.replace_source_range(0..1, "[", w, cx));
    tick(visual, 121);
    assert!(
        visual.update(|_, cx| file.parsing(cx)),
        "old worker is genuinely in flight"
    );
    input.update_in(visual, |i, w, cx| i.replace_source_range(0..1, "{", w, cx));
    send.send(()).unwrap();
    frame(visual);
    tick(visual, 121);
    visual.update(|_, cx| {
        assert_eq!(
            file.parses(cx),
            before.1 + 2,
            "cancelled worker never invokes the strict parser"
        );
        assert_eq!(
            file.installs(cx),
            before.2 + 2,
            "only coalesced and current revisions install"
        );
        assert_eq!(
            file.current(cx).unwrap().source.stamp,
            input.read(cx).source_stamp()
        );
        assert!(matches!(file.current(cx).unwrap().verdict, Ok(Ok(()))));
    });
}

#[gpui::test]
fn file2811_header_find_and_typing_do_not_render_slots_or_notify_panels(cx: &mut TestAppContext) {
    let _cached = CachedPanels::on();
    let (reader, file, input, visual, temp) = open(
        cx,
        "test1.json",
        r#"{"a":"needle","b":"needle","c":"needle"}"#,
    );
    visual.update(|w, cx| reader.open_find(w, cx));
    visual.simulate_keystrokes("home");
    let startup = settle_startup(&reader, visual);
    visual.update(|_, cx| {
        assert!(reader.editing_autosave_idle(cx));
    });
    let counts = Rc::new(std::cell::Cell::new([0; 2]));
    let _watch = visual.update(|_, cx| reader.observe_side_panels(counts.clone(), cx));
    let initial = harness::header_renders(reader.entity_id());
    assert!(initial > 0, "positive control: real cached header rendered");
    for c in "needle".chars() {
        visual.simulate_input(&c.to_string());
        frame(visual);
        assert_eq!(harness::header_renders(reader.entity_id()), initial);
        assert_eq!(counts.get(), [0, 0]);
    }
    tick(visual, 70);
    assert_eq!(visual.update(|_, cx| file.find_count(cx)), (0, 3));
    visual.simulate_keystrokes("enter");
    tick(visual, 70);
    let second =
        r#"{"a":"needle","b":"needle","c":"needle"}"#.match_indices("needle").nth(1).unwrap().0;
    assert_eq!(
        input.read_with(visual, |s, _| s.selected_range()),
        second..second + 6
    );
    visual.simulate_keystrokes("shift-enter");
    tick(visual, 70);
    assert_eq!(visual.update(|_, cx| file.find_count(cx)), (0, 3));
    assert!(input.read_with(visual, |s, _| s.search_session().external_presentation));
    assert!(visual.debug_bounds("search-panel").is_none());
    // Source mutation uses the same worker adapter; no matcher is rebuilt on a key.
    input.update_in(visual, |i, w, cx| {
        i.set_selected_range(6..6, cx);
        i.focus(w, cx);
    });
    visual.simulate_keystrokes("home");
    frame(visual);
    visual.update(|w, cx| {
        assert!(
            w.is_window_active(),
            "guard models typing in an active window, independently of focus-loss Save"
        );
        assert!(input.focus_handle(cx).is_focused(w));
    });
    let initial = harness::header_renders(reader.entity_id());
    let typing_started = visual.update(|_, cx| cx.background_executor().now());
    let saves = visual.update(|_, cx| reader.editing_saves(cx));
    let disk_path = temp.path().join("vault/test1.json");
    let disk_before = std::fs::read(&disk_path).unwrap();
    counts.set([0, 0]);
    for _ in 0..5 {
        visual.simulate_input(" ");
        frame(visual);
        tick(visual, 121);
        assert_eq!(
            harness::header_renders(reader.entity_id()),
            initial,
            "typing and live parse render zero cached slots"
        );
        assert_eq!(
            counts.get(),
            [0, 0],
            "typing and live parse notify zero panels"
        );
        let elapsed = visual.update(|_, cx| cx.background_executor().now()) - typing_started;
        assert!(elapsed < AUTOSAVE_PAUSE);
        visual.update(|_, cx| {
            assert_eq!(reader.startup_publication(cx), Some(startup));
            assert_eq!(reader.editing_saves(cx), saves);
            assert!(!reader.editing_autosaving(cx));
        });
        assert_eq!(std::fs::read(&disk_path).unwrap(), disk_before);
    }
    visual.update(|_, cx| reader.notify(cx));
    frame(visual);
    assert_eq!(
        counts.get(),
        [1, 1],
        "positive control: both cached panel observers are live"
    );
}

fn open_menu(visual: &mut VisualTestContext) -> (Entity<PopupMenu>, Vec<(String, bool)>) {
    harness::clear_format_popup();
    let b = measured(visual, "file-format-split");
    visual.simulate_click(
        point(b.right() - px(10.), b.center().y),
        Modifiers::default(),
    );
    frame(visual);
    let (popup, items) = harness::format_popup().expect("caret built its real menu");
    let popup = popup.upgrade().expect("popup remains mounted");
    assert!(
        visual.update(|w, cx| popup.focus_handle(cx).is_focused(w)),
        "popup received focus"
    );
    (popup, items)
}

#[gpui::test]
fn file2811_format_menu_has_live_commands_language_and_busy_explanations(cx: &mut TestAppContext) {
    let (reader, _file, input, visual, _temp) = open(cx, "test1.json", "{\"a\":1}");
    let (popup, items) = open_menu(visual);
    assert_eq!(
        items,
        [
            ("Format code".into(), false),
            ("Validate code".into(), false),
            ("Repair code…".into(), false),
        ],
        "JSON is fixed by its extension: no Language submenu (#2909)"
    );
    visual.simulate_keystrokes("down down enter");
    frame(visual);
    visual.update(|_, cx| {
        assert_eq!(
            reader.operations_last_action(cx),
            Some(Action::Validate),
            "menu actually dispatches Validate"
        );
    });
    assert!(!visual.update(|w, cx| popup.focus_handle(cx).is_focused(w)));
    let (send, receive) = futures::channel::oneshot::channel();
    visual.update(|w, cx| {
        reader.set_operations_worker_gate(receive, cx);
        reader.code_operation(Action::Format, w, cx);
    });
    frame(visual);
    assert!(harness::drawn_format(input.entity_id())
        .unwrap()
        .as_ref()
        .unwrap()
        .contains("Formatting"));
    let (_, items) = open_menu(visual);
    for (label, disabled) in items.iter().take(3) {
        assert!(*disabled);
        assert!(label.contains("Formatting"));
    }
    visual.simulate_keystrokes("escape");
    send.send(()).unwrap();
    frame(visual);
    assert!(harness::drawn_format(input.entity_id()).unwrap().is_none());
}

#[gpui::test]
fn file2811_repair_sheet_keeps_top_cancel_bytes_apply_and_undo(cx: &mut TestAppContext) {
    let original = "{ a: 1 }";
    let (reader, _file, input, visual, temp) = open(cx, "broken.json", original);
    let path = temp.path().join("vault/broken.json");
    let body = measured(visual, "file-edit-body");
    let invalid = drawn(&input);
    assert!(invalid.1.starts_with("Not valid JSON. Line 1, column"));
    let original_stamp = input.read_with(visual, |s, _| s.source_stamp());
    visual.update(|w, cx| reader.code_operation(Action::Repair, w, cx));
    frame(visual);
    measured(visual, "file-repair-sheet");
    assert_eq!(
        measured(visual, "file-edit-body"),
        body,
        "sheet is an overlay; editor viewport stays unchanged"
    );
    assert_eq!(text(&input, visual), original);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    click(visual, "file-repair-cancel");
    assert!(visual.debug_bounds("file-repair-sheet").is_none());
    assert_eq!(
        input.read_with(visual, |s, _| s.source_stamp()),
        original_stamp
    );
    assert_eq!(
        drawn(&input).1,
        invalid.1,
        "Cancel restores the live invalid JSON bottom line"
    );
    assert_eq!(drawn(&input).2, invalid.2);
    visual.update(|w, cx| reader.code_operation(Action::Repair, w, cx));
    frame(visual);
    click(visual, "file-repair-apply");
    assert_eq!(text(&input, visual), "{ \"a\": 1 }");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original,
        "Apply does not explicitly save"
    );
    assert_eq!(
        measured(visual, "file-edit-body"),
        body,
        "sheet is an overlay; editor viewport stays unchanged"
    );
    visual.dispatch_action(Undo);
    frame(visual);
    assert_eq!(
        text(&input, visual),
        original,
        "one Undo restores all of the repair"
    );
    visual.update(|w, cx| reader.code_operation(Action::Repair, w, cx));
    frame(visual);
    click(visual, "file-repair-apply");
    visual.update(|_, cx| assert!(reader.save_source(cx)));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        text(&input, visual)
    );
}

#[gpui::test]
fn file2811_repair_from_read_enters_edit_and_stale_sheet_closes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (reader, visual, _temp) =
        fixture_with_files(cx, "broken.json", &[("broken.json", "{ a: 1 }")]);
    tick(visual, 150);
    click(visual, "code-repair");
    assert!(visual.update(|_, cx| reader.editing_is_some(cx)));
    measured(visual, "file-repair-sheet");
    let input = visual.update(|_, cx| reader.source_input(cx).unwrap());
    input.update_in(visual, |s, w, cx| s.replace_source_range(5..6, "2", w, cx));
    frame(visual);
    assert!(
        visual.debug_bounds("file-repair-sheet").is_none(),
        "source mutation retires the actual sheet"
    );
    assert_eq!(text(&input, visual), "{ a: 2 }");
    visual.update(|w, cx| reader.apply_code_repair(w, cx));
    assert_eq!(text(&input, visual), "{ a: 2 }", "stale Apply is harmless");
    assert!(
        visual.update(|w, cx| !w.notifications(cx).is_empty()),
        "staleness has a real toast"
    );
}

/// A file long enough to have text beneath the whole sheet, with the sheet open.
fn open_long_repair<'a>(cx: &'a mut TestAppContext) -> Open<'a> {
    let lines: Vec<_> = (0..200).map(|line| format!("  a{line}: 1")).collect();
    let source = format!("{{\n{}\n}}", lines.join(",\n"));
    let (reader, file, input, visual, temp) = open(cx, "broken.json", &source);
    input.update(visual, |input, cx| input.set_selected_range(0..0, cx));
    visual.update(|w, cx| reader.code_operation(Action::Repair, w, cx));
    frame(visual);
    (reader, file, input, visual, temp)
}

/// The repair sheet floats over the editor: a press on it must not move the
/// caret of the file beneath (#4236).
#[gpui::test]
fn repair_sheet_keeps_presses_from_the_editor_beneath(cx: &mut TestAppContext) {
    let (reader, _file, input, visual, _temp) = open_long_repair(cx);
    let source = text(&input, visual);
    let caret = |visual: &VisualTestContext| input.read_with(visual, |i, _| i.selected_range());
    let sheet = measured(visual, "file-repair-sheet");
    let cancel = measured(visual, "file-repair-cancel").center();
    let apply = measured(visual, "file-repair-apply").center();
    let gap = point(sheet.left() + px(120.), sheet.bottom() - px(4.));
    for (name, at) in [
        ("the gap below the panes", gap),
        ("the gap between the panes", sheet.center()),
        ("the title", point(sheet.left() + px(40.), cancel.y)),
        ("the original", sheet.center() - point(px(200.), px(0.))),
    ] {
        visual.simulate_click(at, Modifiers::default());
        frame(visual);
        assert_eq!(caret(visual), 0..0, "{name} moved the caret beneath");
        measured(visual, "file-repair-sheet");
    }
    visual.simulate_mouse_down(cancel, MouseButton::Left, Modifiers::default());
    frame(visual);
    assert_eq!(caret(visual), 0..0, "Cancel moved the caret beneath");
    visual.simulate_mouse_up(cancel, MouseButton::Left, Modifiers::default());
    frame(visual);
    assert!(visual.debug_bounds("file-repair-sheet").is_none());
    assert_eq!(caret(visual), 0..0);
    assert_eq!(text(&input, visual), source);

    visual.simulate_click(gap, Modifiers::default());
    frame(visual);
    assert_ne!(caret(visual), 0..0, "control: the editor lies beneath");

    input.update(visual, |input, cx| input.set_selected_range(0..0, cx));
    visual.update(|w, cx| reader.code_operation(Action::Repair, w, cx));
    frame(visual);
    visual.simulate_mouse_down(apply, MouseButton::Left, Modifiers::default());
    frame(visual);
    assert_eq!(caret(visual), 0..0, "Apply moved the caret beneath");
    visual.simulate_mouse_up(apply, MouseButton::Left, Modifiers::default());
    frame(visual);
    assert!(text(&input, visual).starts_with("{\n  \"a0\": 1"));
}

/// The wheel over the sheet's own gaps still scrolls the file, and a click
/// above the sheet still reaches it and leaves the sheet open.
#[gpui::test]
fn repair_sheet_leaves_the_wheel_and_outside_clicks_alone(cx: &mut TestAppContext) {
    let (_reader, _file, input, visual, _temp) = open_long_repair(cx);
    let sheet = measured(visual, "file-repair-sheet");
    visual.simulate_click(
        point(sheet.center().x, sheet.top() - px(60.)),
        Modifiers::default(),
    );
    frame(visual);
    assert_ne!(input.read_with(visual, |i, _| i.selected_range()), 0..0);
    measured(visual, "file-repair-sheet");
    let top = |visual: &VisualTestContext| input.read_with(visual, |i, _| i.top_visible_line());
    let before = top(visual);
    visual.simulate_event(ScrollEvent {
        position: point(sheet.left() + px(120.), sheet.bottom() - px(4.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-600.))),
        ..Default::default()
    });
    frame(visual);
    assert!(top(visual) > before, "the wheel scrolls the file");
}

/// #2884: the Format split is one control. Its action half and its menu half
/// share top, height and the header button height, meet at a 1 px seam and
/// fill the split's bounds exactly, so nothing steps or sticks out. The menu
/// half is measured on its own (`file-format-split-menu`), and the peer header
/// button is the control: it proves the measured height is the toolbar's.
#[gpui::test]
fn file2884_format_split_halves_form_one_control(cx: &mut TestAppContext) {
    let (_reader, _file, _input, visual, _temp) = open(cx, "test1.json", "{\"a\":1}");
    for mode in [
        gpui_component::ThemeMode::Light,
        gpui_component::ThemeMode::Dark,
    ] {
        visual.update(|_, cx| {
            gpui_component::Theme::change(mode, None, cx);
            brand::apply_theme(cx);
        });
        frame(visual);
        let header = measured(visual, "document-header-viewport");
        let split = measured(visual, "file-format-split");
        let action = measured(visual, "file-format");
        let menu = measured(visual, "file-format-split-menu");
        let peer = measured(visual, "reader-read");
        let context = format!("{mode:?}: action {action:?}, menu {menu:?}, split {split:?}");
        assert_eq!(action.top(), menu.top(), "halves share a top: {context}");
        assert_eq!(
            action.size.height, menu.size.height,
            "halves share a height: {context}"
        );
        assert_eq!(
            action.size.height, peer.size.height,
            "the split is as tall as the other header buttons: {context}, peer {peer:?}"
        );
        assert_eq!(
            (action.top(), action.bottom()),
            (split.top(), split.bottom()),
            "no half sticks out of the split: {context}"
        );
        let seam = menu.left() - action.right();
        assert!(
            seam >= px(0.) && seam <= px(1.),
            "halves are adjacent, a 1 px seam at most: {context}"
        );
        assert_eq!(
            action.left(),
            split.left(),
            "outline starts at the split: {context}"
        );
        assert_eq!(
            menu.right(),
            split.right(),
            "outline ends at the split: {context}"
        );
        assert!(
            split.top() >= header.top()
                && split.bottom() <= header.bottom()
                && split.left() >= header.left()
                && split.right() <= header.right(),
            "the split sits inside the header: {context}, header {header:?}"
        );
    }
    // The measured menu half is the real trigger: clicking its centre opens
    // the Format menu.
    harness::clear_format_popup();
    click(visual, "file-format-split-menu");
    assert!(
        harness::format_popup().is_some(),
        "the measured menu half opens the Format menu"
    );
}

#[gpui::test]
fn file2811_narrow_header_protects_find_read_save_format_and_more(cx: &mut TestAppContext) {
    let (_reader, _file, input, visual, _temp) = open(cx, "broken.json", "{ a: 1 }");
    for mode in [
        gpui_component::ThemeMode::Light,
        gpui_component::ThemeMode::Dark,
    ] {
        input.update_in(visual, |i, w, cx| {
            i.focus(w, cx);
            i.replace_source_range(0..0, " ", w, cx)
        });
        visual.update(|_, cx| {
            gpui_component::Theme::change(mode, None, cx);
            brand::apply_theme(cx);
        });
        visual.simulate_resize(size(px(700.), px(800.)));
        frame(visual);
        let header = measured(visual, "document-header-viewport");
        assert!(
            header.left() >= px(0.) && header.right() <= px(700.),
            "the viewport itself fits the 700 px window: {header:?}"
        );
        for id in [
            "viewer-find-field",
            "code-view-menu",
            "file-format-split",
            "reader-read",
            "source-save",
            "document-more",
        ] {
            let bounds = measured(visual, id);
            assert!(
                bounds.left() >= header.left() && bounds.right() <= header.right(),
                "{id} must fit: {bounds:?}, header {header:?}"
            );
            assert!(bounds.size.height >= px(28.), "{id} has a full hit area");
        }
        assert!(measured_bounds(visual, "file-language").is_none());
        let (_, items) = open_menu(visual);
        assert!(
            !items.iter().any(|i| i.0.starts_with("Language:")),
            "narrow JSON still has no Language picker (#2909)"
        );
        visual.simulate_keystrokes("escape");
        frame(visual);
    }
}

#[gpui::test]
fn file2811_return_to_read_restores_view_folds_query_and_does_not_remember_raw(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (reader, visual, _temp) = fixture_with_files(
        cx,
        "test1.json",
        &[("test1.json", r#"{"a":{"needle":1},"b":{"needle":2}}"#)],
    );
    tick(visual, 150);
    visual.update(|w, cx| reader.code_view_set_view(View::Tree, w, cx));
    frame(visual);
    click(visual, "data-node-fold-1");
    visual.update(|w, cx| reader.code_view_set_find_query("needle", w, cx));
    tick(visual, 70);
    let saved = visual.update(|_, cx| reader.code_view_save_presentation(cx));
    visual.update(|w, cx| reader.toggle_source(w, cx));
    tick(visual, 130);
    assert_eq!(
        visual.update(|_, cx| reader.file_editor_find_query(cx).unwrap()),
        "needle"
    );
    visual.update(|w, cx| reader.toggle_source(w, cx));
    tick(visual, 150);
    assert_eq!(
        visual.update(|_, cx| reader.code_view_save_presentation(cx)),
        saved
    );
    visual.update(|_, cx| {
        assert_eq!(
            reader_ui_state::code_view("json", cx),
            Some(View::Tree),
            "internal Raw editing never becomes a remembered read choice"
        )
    });
}

#[test]
fn file2811_every_legacy_outcome_has_a_plain_file_home() {
    for (old, language, action, expected) in [
        ("Valid strict JSON", "json", None, "Valid JSON."),
        (
            "Validation unavailable above 256 KiB",
            "yaml",
            None,
            "Too large to validate. 300 KB is over the 256 KB limit.",
        ),
        (
            "Syntax validation for yaml works with files up to 256 KiB; this file is 0.3 MiB.",
            "yaml",
            None,
            "Too large to validate. 300 KB is over the 256 KB limit.",
        ),
        (
            "Invalid JSON · 2:3 · expected a value",
            "json",
            None,
            "Not valid JSON. Line 2, column 3: expected a value",
        ),
        (
            "Validation not checked for this revision",
            "rust",
            None,
            "Not validated since your last change.",
        ),
        (
            "Validation unavailable for jsonc; no other dialect substituted.",
            "jsonc",
            None,
            "Validation is not available for JSONC. Nothing was checked.",
        ),
        (
            "Syntax error (yaml) · 2:4 · missing value",
            "yaml",
            None,
            "Syntax problem in YAML. Line 2, column 4.",
        ),
        (
            "Syntax checked (yaml); semantic validation is not available.",
            "yaml",
            None,
            "No syntax problems found. Full validation is not available for YAML.",
        ),
        (
            "Syntax check exceeded its budget; source unchanged.",
            "yaml",
            None,
            "Syntax check stopped: it took too long. Nothing was changed.",
        ),
        (
            "JSON is invalid at 12:3; source unchanged.",
            "json",
            Some(Action::Format),
            "Not formatted. The text has a syntax error on line 12. Nothing was changed.",
        ),
        (
            "No formatter installed.",
            "yaml",
            Some(Action::Format),
            "Not formatted. No formatter installed. Nothing was changed.",
        ),
        (
            "Unterminated string.",
            "json",
            Some(Action::Repair),
            "No safe repair. Unterminated string. Nothing was changed.",
        ),
    ] {
        assert_eq!(status_text(old, language, action, 300 * 1024), expected);
    }
}

#[gpui::test]
fn file2811_error_navigation_uses_utf8_offsets(cx: &mut TestAppContext) {
    let (_reader, file, input, visual, _temp) = open(cx, "broken.json", "{\"é\":1,}");
    let expected = visual.update(|_, cx| {
        file.current(cx)
            .unwrap()
            .diagnostic
            .as_ref()
            .unwrap()
            .offset
    });
    click(visual, "file-json-warning");
    assert_eq!(
        input.read_with(visual, |s, _| s.selected_range()),
        expected..expected
    );
}

#[gpui::test]
fn file2811_actual_save_failure_and_conflict_disable_all_commands(cx: &mut TestAppContext) {
    let (reader, _file, input, visual, temp) = open(cx, "test1.json", "{\"a\":1}");
    let path = temp.path().join("vault/test1.json");
    input.update_in(visual, |i, w, cx| i.replace_source_range(0..0, " ", w, cx));
    // The file's identity/content is unchanged; publication itself is refused.
    #[cfg(unix)]
    let protected = temp.path().join("vault");
    #[cfg(windows)]
    let protected = path.clone();
    struct Restore(PathBuf, std::fs::Permissions);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, self.1.clone());
        }
    }
    let restore = Restore(
        protected.clone(),
        std::fs::metadata(&protected).unwrap().permissions(),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&protected, std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut permissions = restore.1.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&protected, permissions).unwrap();
    }
    visual.update(|_, cx| {
        assert!(!reader.save_source(cx));
        assert!(reader.editing_save_failed(cx));
    });
    frame(visual);
    assert!(drawn(&input).1.starts_with("Saving failed."));
    let (_, items) = open_menu(visual);
    for (label, disabled) in items.iter().take(3) {
        assert!(*disabled);
        assert!(label.contains("Saving failed"));
    }
    visual.simulate_keystrokes("escape");
    frame(visual);
    drop(restore);
    visual.update(|_, cx| assert!(reader.save_source(cx)));
    input.update_in(visual, |i, w, cx| i.replace_source_range(0..0, " ", w, cx));
    std::fs::write(&path, "{\"disk\":2}").unwrap();
    visual.update(|_, cx| {
        assert!(!reader.save_source(cx));
        assert!(reader.editing_conflict_detected(cx));
    });
    frame(visual);
    assert!(drawn(&input).1.starts_with("This file changed on disk."));
    let (_, items) = open_menu(visual);
    for (label, disabled) in items.iter().take(3) {
        assert!(*disabled);
        assert!(label.contains("changed on disk"));
    }
    visual.simulate_keystrokes("escape");
    frame(visual);
    measured(visual, "source-park");
    measured(visual, "file-conflict-actions");
}

#[gpui::test]
fn file2811_explicit_non_json_validation_refusal_and_shortcuts_use_the_new_host(
    cx: &mut TestAppContext,
) {
    let (reader, _file, input, visual, temp) = open(cx, "source.rs", "fn main() {}\n");
    assert_eq!(drawn(&input).1, "Not validated since your last change.");
    let bytes = std::fs::read(temp.path().join("vault/source.rs")).unwrap();
    input.update_in(visual, |i, w, cx| i.focus(w, cx));
    frame(visual);
    visual.simulate_keystrokes(VALIDATE_CODE_KEY);
    frame(visual);
    assert!(drawn(&input).1.contains("No syntax problems found"));
    assert_eq!(
        std::fs::read(temp.path().join("vault/source.rs")).unwrap(),
        bytes
    );
    visual.simulate_keystrokes(FORMAT_CODE_KEY);
    frame(visual);
    assert!(drawn(&input).1.starts_with("Not formatted."));
    visual.simulate_keystrokes(REPAIR_CODE_KEY);
    frame(visual);
    assert!(drawn(&input).1.starts_with("No safe repair."));
    assert_eq!(
        std::fs::read(temp.path().join("vault/source.rs")).unwrap(),
        bytes
    );
    visual.update(|_, cx| assert!(!reader.operations_busy(cx)));
}

#[gpui::test]
fn file2811_primary_format_preserves_tokens_bom_crlf_and_one_undo(cx: &mut TestAppContext) {
    let original = "\u{feff}{\"a\":1,\"a\":2e3,\"str\":\"\\u0041\"}\r\n";
    let (reader, _file, input, visual, temp) = open(cx, "tokens.json", original);
    // Minimal-edit apply leaves an unchanged BOM alone, so the span itself
    // must keep the BOM out of the operation (Undo would restore a second one
    // through any path that replaces it).
    visual.update(|_, cx| {
        let (range, target_text) = reader.code_target(cx).unwrap();
        assert_eq!(range.start, 3, "the BOM stays outside the Format span");
        assert!(!target_text.starts_with('\u{feff}'));
    });
    click(visual, "file-format");
    let formatted = text(&input, visual);
    assert_eq!(
        formatted,
        "\u{feff}{\r\n  \"a\": 1,\r\n  \"a\": 2e3,\r\n  \"str\": \"\\u0041\"\r\n}\r\n"
    );
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/tokens.json")).unwrap(),
        original
    );
    assert!(
        visual.update(|w, cx| !w.notifications(cx).is_empty()),
        "Format actually posted its toast"
    );
    visual.update(|_, cx| {
        assert!(
            reader.operations_notice(cx).is_none(),
            "success no longer occupies the bottom line"
        )
    });
    visual.dispatch_action(Undo);
    frame(visual);
    assert_eq!(text(&input, visual), original);
}

#[gpui::test]
fn file2811_late_format_and_park_cannot_apply_to_a_newer_source(cx: &mut TestAppContext) {
    let original = "{\"a\":1}";
    let (reader, _file, input, visual, _temp) = open(cx, "test1.json", original);
    // A real successful formatter is the control for the two rejected jobs.
    click(visual, "file-format");
    assert_ne!(text(&input, visual), original);
    visual.dispatch_action(Undo);
    frame(visual);
    assert_eq!(text(&input, visual), original);
    let (send, receive) = futures::channel::oneshot::channel();
    visual.update(|w, cx| {
        reader.set_operations_worker_gate(receive, cx);
        reader.code_operation(Action::Format, w, cx);
    });
    frame(visual);
    input.update_in(visual, |i, w, cx| i.replace_source_range(5..6, "2", w, cx));
    send.send(()).unwrap();
    frame(visual);
    assert_eq!(text(&input, visual), "{\"a\":2}");
    visual.update(|_, cx| assert!(!reader.operations_busy(cx)));
    assert!(visual.update(|w, cx| !w.notifications(cx).is_empty()));
    let (send, receive) = futures::channel::oneshot::channel();
    visual.update(|w, cx| {
        reader.set_operations_worker_gate(receive, cx);
        reader.code_operation(Action::Format, w, cx);
        reader.park_and_restore_editing(&input, cx);
    });
    send.send(()).unwrap();
    frame(visual);
    assert_eq!(text(&input, visual), "{\"a\":2}");
    click(visual, "file-format");
    assert_eq!(text(&input, visual), "{\n  \"a\": 2\n}");
}

#[gpui::test]
fn file2811_real_refusals_and_syntax_verdicts_have_one_bottom_home(cx: &mut TestAppContext) {
    let deep = format!("{{\"deep\":{}0{}}}", "[".repeat(129), "]".repeat(129));
    for (name, source, action, prefix, reason) in [
        (
            "invalid.json",
            "{ a: 1 }",
            Action::Format,
            "Not formatted.",
            "syntax error on line 1",
        ),
        (
            "mixed.json",
            "{\n\"a\":1\r\n}",
            Action::Format,
            "Mixed line endings;",
            "source unchanged.",
        ),
        (
            "deep.json",
            deep.as_str(),
            Action::Format,
            "Format supports JSON nesting up to 128 levels;",
            "bytes.",
        ),
        (
            "unclosed.json",
            "{\"a\":\"unfinished}",
            Action::Repair,
            "No safe repair.",
            "Unterminated",
        ),
        (
            "mismatch.json",
            "{\"a\":[}",
            Action::Repair,
            "No safe repair.",
            "Mismatched",
        ),
        (
            "missing.json",
            "{\"a\":,}",
            Action::Repair,
            "No safe repair.",
            "No safe strict-JSON correction",
        ),
        (
            "dialect.jsonc",
            "// comment\n{}",
            Action::Validate,
            "Validation is not available for JSONC.",
            "Nothing was checked",
        ),
        (
            "data.yml",
            "value: [",
            Action::Validate,
            "Syntax problem in YAML.",
            "Line 1",
        ),
    ] {
        let (reader, _file, input, visual, temp) = open(cx, name, source);
        visual.update(|w, cx| reader.code_operation(action, w, cx));
        frame(visual);
        let bottom = drawn(&input).1;
        assert!(
            bottom.starts_with(prefix) && bottom.contains(reason),
            "{name}: {bottom}"
        );
        // Prefix/contains alone would accept a reintroduced trailing host
        // sentence. These complete refusal contracts must be exact.
        match name {
            "mixed.json" => assert_eq!(bottom, "Mixed line endings; source unchanged."),
            "deep.json" => assert_eq!(
                bottom,
                format!(
                    "Format supports JSON nesting up to 128 levels; this file is {} bytes.",
                    source.len()
                )
            ),
            _ => {}
        }
        measured(visual, "file-edit-status-line");
        assert!(visual.debug_bounds("source-code-validation").is_none());
        assert_eq!(text(&input, visual), source);
        assert_eq!(
            std::fs::read_to_string(temp.path().join("vault").join(name)).unwrap(),
            source
        );
    }
}

#[gpui::test]
fn file2811_raw_parts_and_async_formatted_restore_after_edit(cx: &mut TestAppContext) {
    let source = format!(
        "{{\"payload\":\"{}\",\"tail\":42}}",
        "value ".repeat(20_000)
    );
    for view in [View::Raw, View::Formatted] {
        cx.executor().allow_parking();
        let (reader, visual, _temp) =
            fixture_with_files(cx, "paged.json", &[("paged.json", &source)]);
        tick(visual, 150);
        visual.update(|w, cx| reader.code_view_set_view(view, w, cx));
        frame(visual);
        if view == View::Raw {
            click(visual, "code-next-part");
        }
        visual.update(|_, cx| {
            reader.code_view_input(cx).unwrap().update(cx, |i, cx| {
                i.set_selected_range(2..8, cx);
                i.set_scroll_offset(point(px(-20.), px(-4.)), cx);
            });
        });
        let saved = visual.update(|_, cx| reader.code_view_save_presentation(cx));
        visual.update(|w, cx| reader.toggle_source(w, cx));
        tick(visual, 130);
        visual.update(|w, cx| reader.toggle_source(w, cx));
        tick(visual, 150);
        assert_eq!(
            visual.update(|_, cx| reader.code_view_save_presentation(cx)),
            saved,
            "{view:?} restores its page, selection and scroll after worker preparation"
        );
    }
}

#[gpui::test]
fn file2811_ambiguous_language_has_a_button_then_a_narrow_menu(cx: &mut TestAppContext) {
    let (_reader, _file, _input, visual, _temp) = open(cx, "scratch.txt", "plain text");
    measured(visual, "file-language");
    let (_, items) = open_menu(visual);
    assert!(
        !items.iter().any(|i| i.0.starts_with("Language:")),
        "wide standalone Language is not repeated in Format"
    );
    visual.simulate_keystrokes("escape");
    frame(visual);
    visual.simulate_resize(size(px(700.), px(800.)));
    frame(visual);
    assert!(measured_bounds(visual, "file-language").is_none());
    let (_, items) = open_menu(visual);
    assert!(
        items.iter().any(|i| i.0 == "Language: Plain text"),
        "narrow Language remains reachable"
    );
}

#[gpui::test]
fn file2909_known_file_types_have_no_language_picker(cx: &mut TestAppContext) {
    for (name, source) in [
        ("pom.xml", "<project/>"),
        ("data.json", "{\"a\":1}"),
        ("main.rs", "fn main() {}\n"),
        ("table.csv", "a,b\n1,2\n"),
    ] {
        let (_reader, _file, _input, visual, _temp) = open(cx, name, source);
        for width in [1440., 700.] {
            visual.simulate_resize(size(px(width), px(900.)));
            frame(visual);
            assert!(
                measured_bounds(visual, "file-language").is_none(),
                "{name} at {width}: no standalone Language button"
            );
            let (_, items) = open_menu(visual);
            assert!(
                !items.iter().any(|i| i.0.starts_with("Language:")),
                "{name} at {width}: no Language submenu in Format: {items:?}"
            );
            visual.simulate_keystrokes("escape");
            frame(visual);
        }
    }
}

#[gpui::test]
fn file2811_conflicting_repair_closes_the_sheet_without_applying_or_writing(
    cx: &mut TestAppContext,
) {
    let original = "{ a: 1 }";
    let (reader, _file, input, visual, temp) = open(cx, "broken.json", original);
    input.update_in(visual, |i, w, cx| i.replace_source_range(0..0, " ", w, cx));
    tick(visual, 121);
    visual.update(|w, cx| reader.code_operation(Action::Repair, w, cx));
    frame(visual);
    measured(visual, "file-repair-sheet");
    let path = temp.path().join("vault/broken.json");
    let remote = "{\"remote\":2}";
    std::fs::write(&path, remote).unwrap();
    visual.update(|_, cx| {
        assert!(!reader.save_source(cx));
        assert!(reader.editing_conflict_detected(cx));
    });
    frame(visual);
    visual.update(|w, cx| w.clear_notifications(cx));
    click(visual, "file-repair-apply");
    assert!(
        visual.debug_bounds("file-repair-sheet").is_none(),
        "stale conflict retires the real sheet"
    );
    assert_eq!(text(&input, visual), format!(" {original}"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), remote);
    assert!(
        visual.update(|w, cx| !w.notifications(cx).is_empty()),
        "stale Apply has a real toast"
    );
}

#[gpui::test]
fn file2811_app_teardown_releases_live_parts_and_pending_json_validation(cx: &mut TestAppContext) {
    let mut app = cx.new_app();
    let (reader, file, input, visual, temp) = open(&mut app, "test1.json", "{\"a\":1}");
    input.update_in(visual, |i, w, cx| i.replace_source_range(6..6, ",", w, cx));
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(
            file.has_pending_task(cx) && !file.parsing(cx),
            "positive control: strict validation debounce is still pending"
        );
    });
    let weak_file = file.downgrade();
    let weak_input = input.downgrade();
    assert!(weak_file.is_alive() && weak_input.upgrade().is_some());
    visual.update(|w, cx| {
        // VisualTestContext retains its TestWindow after close. Retire the
        // platform input handler, as destroying a native window would do.
        w.blur(cx);
        w.draw(cx).clear(cx);
        w.remove_window();
    });
    drop(reader);
    drop(file);
    drop(input);
    // Entity drops enqueue releases; flush an App effect cycle after the last
    // external owner is gone, before checking for a retained live-part cycle.
    app.update(|_| {});
    app.run_until_parked();
    assert!(
        !weak_file.is_alive(),
        "closing the window releases its live parts before App shutdown"
    );
    assert!(
        weak_input.upgrade().is_none(),
        "pending validation never retains the source editor"
    );
    app.quit();
    drop(app);
    cx.run_until_parked();
    drop(temp);
}

#[gpui::test]
fn file2811_conflict_bottom_actions_are_not_covered_by_a_duplicate_toast(cx: &mut TestAppContext) {
    let (reader, _file, input, visual, temp) = open(cx, "test1.json", "{\"a\":1}");
    settle_startup(&reader, visual);
    visual.update(|_, cx| {
        reader.set_link_notice(Some("Unrelated notice remains visible"), cx);
    });
    frame(visual);
    assert!(
        visual.update(|w, cx| !w.notifications(cx).is_empty()),
        "positive control: the real persistent notice host is live"
    );
    visual.update(|_, cx| {
        reader.set_link_notice(None, cx);
    });
    frame(visual);
    // Retire only the unrelated positive-control fixture before the conflict.
    // The conflict below must keep the notification host empty on its own.
    visual.update(|w, cx| w.clear_notifications(cx));
    // NotificationList retains dismissed entities through its 200 ms exit
    // animation; drive that lifecycle as its own flush_dismiss control does.
    tick(visual, 250);
    assert!(visual.update(|w, cx| w.notifications(cx).is_empty()));
    input.update_in(visual, |i, w, cx| i.replace_source_range(0..0, " ", w, cx));
    let path = temp.path().join("vault/test1.json");
    let remote = "{\"remote\":2}";
    std::fs::write(&path, remote).unwrap();
    visual.update(|_, cx| {
        assert!(!reader.save_source(cx));
        assert!(reader.editing_conflict_detected(cx));
    });
    frame(visual);
    assert!(drawn(&input).1.contains("This file changed on disk"));
    assert!(
        visual.update(|w, cx| w.notifications(cx).is_empty()),
        "the bottom-line conflict never mounts a second persistent toast"
    );
    click(visual, "source-park");
    assert!(
        visual.update(|_, cx| !reader.editing_is_some(cx)),
        "the actual Close, keeping draft action remains clickable"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), remote);
}

/// #2887: an XML file (the QA showcase Ant build) had no Edit button and a
/// «view-only» lock. It now edits through the same header as YAML and TOML:
/// the real Edit button opens it, typed text lands, Validate runs the XML
/// syntax check, Format leaves already formatted text alone (#2912), and
/// Save writes.
#[gpui::test]
fn xml2887_edit_button_typing_validate_format_and_save(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let name = "apache-ant-build.xml";
    let source = "<?xml version=\"1.0\"?>\n<project name=\"demo\" default=\"jar\">\n  <target name=\"jar\">\n    <jar destfile=\"demo.jar\" basedir=\"build\"/>\n  </target>\n</project>\n";
    let (reader, visual, temp) = fixture_with_files(cx, name, &[(name, source)]);
    let path = temp.path().join("vault").join(name);
    visual.simulate_resize(size(px(1440.), px(900.)));
    visual.update(|w, _| w.activate_window());
    tick(visual, 130);
    visual.update(|_, cx| {
        assert_eq!(reader.selected_file(cx), name);
        assert!(reader.code_file_editable(cx), "XML must be editable");
        assert!(!reader.editing_is_some(cx));
    });
    // The user's path: the header Edit button, not a direct call.
    click(visual, "reader-edit");
    tick(visual, 130);
    let input = visual.update(|_, cx| {
        reader
            .source_input(cx)
            .expect("Edit button opens the XML editor")
    });
    measured(visual, "reader-read");
    measured(visual, "file-edit-status-line");
    assert_eq!(text(&input, visual), source);
    assert!(input.read_with(visual, |i, _| i.is_editable()));

    // Typed input reaches the buffer (a comment after the root element).
    input.update_in(visual, |i, w, cx| {
        i.focus(w, cx);
        let position = gpui_component::input::Position {
            line: 6,
            character: 0,
        };
        i.set_cursor_position(position, w, cx);
    });
    frame(visual);
    visual.simulate_input("<!-- edited -->");
    frame(visual);
    let edited = text(&input, visual);
    assert_eq!(edited, format!("{source}<!-- edited -->"));

    // Validate runs the XML grammar; the text already has Format's layout.
    visual.update(|w, cx| reader.code_operation(Action::Validate, w, cx));
    frame(visual);
    let bottom = drawn(&input).1;
    assert!(bottom.contains("No syntax problems found"), "{bottom}");
    visual.update(|w, cx| reader.code_operation(Action::Format, w, cx));
    frame(visual);
    let bottom = drawn(&input).1;
    assert!(bottom.contains("No syntax problems found"), "{bottom}");
    assert_eq!(text(&input, visual), edited);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);

    // Save writes the edited text.
    visual.update(|_, cx| assert!(reader.save_source(cx)));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);

    // A broken document gets the XML syntax verdict, not a silent pass.
    let end = edited.len();
    input.update_in(visual, |i, w, cx| {
        i.replace_source_range(end..end, "<broken", w, cx)
    });
    frame(visual);
    visual.update(|w, cx| reader.code_operation(Action::Validate, w, cx));
    frame(visual);
    let bottom = drawn(&input).1;
    assert!(bottom.starts_with("Syntax problem in XML."), "{bottom}");
}

/// #2887 review: Edit is not offered for an XML file declaring a non-UTF-8
/// encoding; Ctrl/Cmd+E does nothing and the bytes stay as they were.
#[gpui::test]
fn xml2887_non_utf8_declaration_offers_no_edit_and_never_writes(cx: &mut TestAppContext) {
    for (name, encoding) in [
        ("latin.xml", "ISO-8859-1"),
        ("cyrillic.xml", "Windows-1251"),
    ] {
        cx.executor().allow_parking();
        let source = format!("<?xml version=\"1.0\" encoding=\"{encoding}\"?>\n<a>cafe</a>\n");
        let (reader, visual, temp) = fixture_with_files(cx, name, &[(name, &source)]);
        visual.simulate_resize(size(px(1440.), px(900.)));
        tick(visual, 130);
        visual.update(|w, cx| {
            assert_eq!(reader.selected_file(cx), name);
            assert!(!reader.code_file_editable(cx), "{name}");
            reader.toggle_source(w, cx);
            assert!(!reader.editing_is_some(cx), "{name}: Edit must not open");
        });
        frame(visual);
        assert!(visual.debug_bounds("reader-edit").is_none(), "{name}");
        assert_eq!(
            std::fs::read(temp.path().join("vault").join(name)).unwrap(),
            source.as_bytes()
        );
    }
}

/// #2887 review: a UTF-8 XML file round-trips non-ASCII text byte for byte.
#[gpui::test]
fn xml2887_utf8_non_ascii_round_trip(cx: &mut TestAppContext) {
    let source = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<a>Жcafé</a>\r\n";
    let (reader, _file, input, visual, temp) = open(cx, "utf8.xml", source);
    input.update_in(visual, |i, w, cx| {
        i.focus(w, cx);
        let position = gpui_component::input::Position {
            line: 2,
            character: 0,
        };
        i.set_cursor_position(position, w, cx);
    });
    frame(visual);
    visual.simulate_input("<!-- café Ж -->");
    frame(visual);
    let expected = format!("{source}<!-- café Ж -->");
    assert_eq!(text(&input, visual), expected);
    visual.update(|_, cx| assert!(reader.save_source(cx)));
    assert_eq!(
        std::fs::read(temp.path().join("vault/utf8.xml")).unwrap(),
        expected.as_bytes()
    );
}

/// #2912 (Oleg, 13.11): «нажатие кнопки "Формат" … ничего не делает … хоть
/// одной строчкой». The Format button and Alt+Shift+F pretty-print a one-line
/// pom.xml with the editor's two-space indent as one Undo step, keeping its
/// BOM, CRLF, declaration and comment; Save writes exactly that.
#[gpui::test]
fn xml2912_format_button_and_shortcut_pretty_print_as_one_undo_step(cx: &mut TestAppContext) {
    let original = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?><project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><!-- deps --><dependencies><dependency><groupId>junit</groupId><scope>test</scope></dependency></dependencies></project>\r\n";
    let pretty = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\r\n  <modelVersion>4.0.0</modelVersion>\r\n  <!-- deps -->\r\n  <dependencies>\r\n    <dependency>\r\n      <groupId>junit</groupId>\r\n      <scope>test</scope>\r\n    </dependency>\r\n  </dependencies>\r\n</project>\r\n";
    let (reader, _file, input, visual, temp) = open(cx, "pom.xml", original);
    let path = temp.path().join("vault/pom.xml");
    click(visual, "file-format");
    assert_eq!(text(&input, visual), pretty);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        original.as_bytes(),
        "no implicit save"
    );
    assert!(
        visual.update(|w, cx| !w.notifications(cx).is_empty()),
        "Format posted its toast"
    );
    let bottom = drawn(&input).1;
    assert!(bottom.contains("No syntax problems found"), "{bottom}");
    visual.dispatch_action(Undo);
    frame(visual);
    assert_eq!(text(&input, visual), original, "one Undo restores it all");

    // The keyboard path runs the same operation.
    input.update_in(visual, |i, w, cx| i.focus(w, cx));
    frame(visual);
    visual.simulate_keystrokes(FORMAT_CODE_KEY);
    frame(visual);
    assert_eq!(text(&input, visual), pretty);
    // Formatting the result again changes nothing.
    click(visual, "file-format");
    assert_eq!(text(&input, visual), pretty);
    visual.update(|_, cx| assert!(reader.save_source(cx)));
    assert_eq!(std::fs::read(&path).unwrap(), pretty.as_bytes());
}

fn line_of(bottom: &str, marker: &str) -> usize {
    bottom
        .split(marker)
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no line after {marker:?} in {bottom:?}"))
}

/// #2912: invalid XML stays as it was, and Format points at the same line
/// Validate reports, with Go to error. Duplicate attributes pass the grammar
/// and are caught by the well-formedness check; a mismatched tag by both.
#[gpui::test]
fn xml2912_invalid_xml_is_unchanged_and_shares_the_validate_position(cx: &mut TestAppContext) {
    for (name, source, line) in [
        (
            "duplicate.xml",
            "<project>\n  <a x=\"1\" x=\"2\"/>\n</project>\n",
            Some(2),
        ),
        (
            "mismatch.xml",
            "<project>\n  <a><b></a>\n</project>\n",
            None,
        ),
        ("two-roots.xml", "<a/>\n<b/>\n", None),
    ] {
        let (reader, _file, input, visual, temp) = open(cx, name, source);
        click(visual, "file-format");
        let (_, bottom, actions) = drawn(&input);
        assert!(
            bottom.starts_with("Not formatted. The text has a syntax error on line "),
            "{name}: {bottom}"
        );
        assert!(actions.contains(&"file-go-to-error"), "{name}: {actions:?}");
        let format_line = line_of(&bottom, "on line ");
        assert_eq!(text(&input, visual), source, "{name}");
        assert_eq!(
            std::fs::read_to_string(temp.path().join("vault").join(name)).unwrap(),
            source
        );
        click(visual, "file-go-to-error");
        let caret = input.read_with(visual, |i, _| i.selected_range().start);
        assert_eq!(
            source[..caret].matches('\n').count() + 1,
            format_line,
            "{name}: Go to error lands on the reported line"
        );
        visual.update(|w, cx| reader.code_operation(Action::Validate, w, cx));
        frame(visual);
        let bottom = drawn(&input).1;
        assert!(
            bottom.starts_with("Syntax problem in XML. Line "),
            "{name}: {bottom}"
        );
        assert_eq!(line_of(&bottom, "Line "), format_line, "{name}");
        if let Some(line) = line {
            assert_eq!(format_line, line, "{name}");
        }
    }
}

/// #2912: above the grammar's 256 KiB budget Format still runs on the worker
/// with the streaming check, can be cancelled without a result, and Validate
/// checks the same file instead of reporting it as too large.
#[gpui::test]
fn xml2912_large_file_formats_off_thread_and_cancels(cx: &mut TestAppContext) {
    let item = "<item id=\"1\"><name>n</name><value>42</value></item>";
    let original = format!("<items>{}</items>\n", item.repeat(8_000));
    assert!(original.len() > 256 * 1024);
    let (reader, _file, input, visual, _temp) = open(cx, "big.xml", &original);
    let (send, receive) = futures::channel::oneshot::channel();
    visual.update(|w, cx| {
        reader.set_operations_worker_gate(receive, cx);
        reader.code_operation(Action::Format, w, cx);
        assert!(reader.operations_busy(cx), "queued, not run inline");
        assert_eq!(reader.source_input(cx).unwrap().read(cx).value(), original);
    });
    frame(visual);
    assert_eq!(drawn(&input).1, "Formatting…");
    visual.update(|_, cx| reader.cancel_code_operation(cx));
    send.send(()).unwrap();
    frame(visual);
    assert_eq!(text(&input, visual), original, "cancel applies nothing");
    visual.update(|_, cx| assert!(!reader.operations_busy(cx)));
    // Positive control: the same file really formats.
    click(visual, "file-format");
    let formatted = text(&input, visual);
    assert!(formatted.starts_with("<items>\n  <item id=\"1\">\n    <name>n</name>\n"));
    assert_eq!(formatted.matches("    <value>42</value>\n").count(), 8_000);
    let bottom = drawn(&input).1;
    assert!(bottom.contains("No syntax problems found"), "{bottom}");
}

/// #2912: in Read, Format code does for XML exactly what it does for JSON —
/// nothing, with no editor opened and no bytes written. An XML file declaring
/// a non-UTF-8 encoding stays read-only (#2887), so Format cannot reach it.
#[gpui::test]
fn xml2912_read_mode_format_matches_json_and_non_utf8_stays_read_only(cx: &mut TestAppContext) {
    for (name, source, editable) in [
        ("data.json", "{\"a\":1}".to_string(), true),
        ("pom.xml", "<project><a/></project>".to_string(), true),
        (
            "latin.xml",
            "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a><b/></a>".to_string(),
            false,
        ),
    ] {
        cx.executor().allow_parking();
        let (reader, visual, temp) = fixture_with_files(cx, name, &[(name, &source)]);
        visual.simulate_resize(size(px(1440.), px(900.)));
        tick(visual, 130);
        visual.update(|w, cx| {
            assert_eq!(reader.selected_file(cx), name);
            assert_eq!(reader.code_file_editable(cx), editable, "{name}");
            reader.run_format_code(w, cx);
            assert!(
                !reader.editing_is_some(cx),
                "{name}: Format does not open Edit"
            );
        });
        frame(visual);
        assert!(visual.debug_bounds("file-format").is_none(), "{name}");
        assert_eq!(
            std::fs::read(temp.path().join("vault").join(name)).unwrap(),
            source.as_bytes(),
            "{name}"
        );
    }
}

/// #2912: the repository's XML corpus keeps every token through Format, and
/// a second Format changes nothing.
#[test]
fn xml2912_corpus_files_keep_tokens_and_reformat_idempotently() {
    use okilum_core::code_operations::{format, Formatted};
    for (name, source) in [
        (
            "pom.xml",
            include_str!("../../../../../okilum-shell-viewers/src/reader_code_file/document/corpus/pom.xml"),
        ),
        (
            "atom.xml",
            include_str!("../../../../../okilum-shell-viewers/src/reader_code_file/document/corpus/atom.xml"),
        ),
        (
            "schema.xsd",
            include_str!("../../../../../okilum-shell-viewers/src/reader_code_file/document/corpus/schema.xsd"),
        ),
    ] {
        let result = match format("xml", source) {
            Formatted::Changed(text) => text,
            Formatted::Unchanged(reason) => {
                assert_eq!(reason, "Already formatted.", "{name}");
                source.to_string()
            }
        };
        let tokens = |s: &str| s.split_ascii_whitespace().collect::<Vec<_>>().concat();
        assert_eq!(tokens(&result), tokens(source), "{name}");
        assert_eq!(
            format("xml", &result),
            Formatted::Unchanged("Already formatted.".into()),
            "{name}"
        );
    }
}

/// #2912 review: the highlighting grammar no longer vetoes valid XML.
/// A processing instruction before the root, a non-ASCII attribute name and
/// an internal-subset entity whose replacement holds markup validate and
/// format; the well-formedness check is the authority for both.
#[gpui::test]
fn xml2912_grammar_never_vetoes_valid_xml(cx: &mut TestAppContext) {
    for (name, source, expected) in [
        (
            "pi.xml",
            "<?p before?><r><x/></r>\n",
            "<?p before?>\n<r>\n  <x/>\n</r>\n",
        ),
        (
            "names.xml",
            "<r имя=\"x\"><x/></r>\n",
            "<r имя=\"x\">\n  <x/>\n</r>\n",
        ),
        (
            "entity.xml",
            "<!DOCTYPE r [<!ENTITY e \"<b>x</b>\">]>\n<r><k>&e;</k><y/></r>\n",
            "<!DOCTYPE r [<!ENTITY e \"<b>x</b>\">]>\n<r>\n  <k>&e;</k>\n  <y/>\n</r>\n",
        ),
    ] {
        let (reader, _file, input, visual, _temp) = open(cx, name, source);
        visual.update(|w, cx| reader.code_operation(Action::Validate, w, cx));
        frame(visual);
        let bottom = drawn(&input).1;
        assert!(
            bottom.contains("No syntax problems found"),
            "{name}: {bottom}"
        );
        click(visual, "file-format");
        assert_eq!(text(&input, visual), expected, "{name}");
    }
}

mod xml_large_tests;

#[gpui::test]
fn file2804_repair_depth_notice_is_exact_and_keeps_source(cx: &mut TestAppContext) {
    let source = format!("{{\"deep\":{}0{}}}", "[".repeat(129), "]".repeat(129));
    let (reader, _file, input, visual, temp) = open(cx, "repair-budget.json", &source);
    let (send, gate) = futures::channel::oneshot::channel();
    visual.update(|w, cx| {
        reader.set_operations_worker_gate(gate, cx);
        reader.code_operation(Action::Repair, w, cx);
        assert!(reader.operations_busy(cx));
    });
    frame(visual);
    let (_, busy, actions) = drawn(&input);
    assert_eq!(busy, "Preparing repair…");
    assert!(actions.contains(&"file-operation-cancel"));
    send.send(()).unwrap();
    frame(visual);
    let bottom = drawn(&input).1;
    assert_eq!(
        bottom,
        format!(
            "Repair supports JSON nesting up to 128 levels; this file is {} bytes.",
            source.len()
        )
    );
    visual.update(|_, cx| {
        assert!(
            !reader.operations_busy(cx)
                && !reader.operations_running_is_some(cx)
                && reader.operations_preview(cx).is_none()
        );
    });
    assert_eq!(text(&input, visual), source);
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/repair-budget.json")).unwrap(),
        source
    );
}

#[test]
fn file2804_repair_input_budget_preserves_the_complete_model_sentence() {
    // Exercise the real admission notice without allocating a 64 MiB editor.
    // The depth case above covers actual worker delivery and rendered status.
    let bytes = model::MAX_BYTES + 1;
    let notice = model::size_notice("Repair", bytes);
    assert_eq!(
        status_text(&notice, "json", Some(Action::Repair), bytes),
        notice,
        "the complete budget sentence must have no repair prefix or changed-source suffix"
    );
}
