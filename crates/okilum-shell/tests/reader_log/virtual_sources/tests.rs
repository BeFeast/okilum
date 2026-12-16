//! Reader-hosted tests of virtual log definitions, moved from
//! `okilum-shell/src/reader_log.rs` with unchanged names and assertions.
use super::super::tests::measured_bounds;
use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::log::chips::{FilterChip, FilterMode, FilterValue};
use okilum_core::log::query::FieldRef;
use okilum_shell::reader_log_fixture::{self as harness, Launch, LogReader};
use okilum_shell_kit::{reader_history, reader_layout};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The Reader viewer-chrome fixture vault (`reader_viewer_chrome::tests`),
/// with `name` open in a 1100×800 window.
fn viewer_fixture<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
) -> (LogReader, &'a mut VisualTestContext, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Folder/A long parent folder name")).unwrap();
    for (name, value) in [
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
        ("view.okilog", r#"{"version":1,"name":"Header geometry","vault_root":true,"glob":"columns.log"}"#),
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
        std::fs::write(root.join(name), value).unwrap();
    }
    std::fs::write(root.join("image.svg"), "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"600\" height=\"4000\"><rect width=\"600\" height=\"4000\" fill=\"blue\"/></svg>").unwrap();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .save(root.join("image.png"))
        .unwrap();
    std::fs::write(
        root.join("document.pdf"),
        okilum_shell_platform::pdf_engine::fixture::pdf(&[(200., 4000., [1., 1., 1.])]),
    )
    .unwrap();
    cx.update(|cx| {
        harness::init(cx);
        harness::bind_keys(cx);
        harness::install_ui_state(&temp.path().join("state"), cx);
    });
    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root),
            note: Some(name.into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("session")),
            panel_settings_override: Some(temp.path().join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.run_until_parked();
    reader.read(visual, |r| assert_eq!(r.selected_file(), name));
    (reader, visual, temp)
}

#[gpui::test]
fn toolbar2808_embedded_okilog_plans_from_its_docked_pane(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (reader, visual, _dir) = viewer_fixture(cx, "view.okilog");
    visual.simulate_resize(size(px(1100.), px(900.)));
    reader.update(visual, |reader| {
        reader.open_panel(reader_layout::Panel::Notes);
        reader.open_panel(reader_layout::Panel::Backlinks);
        reader.notify();
    });
    let bounds = measured_bounds;
    let panel = reader.read(visual, |reader| {
        reader.file_preview().unwrap().virtual_log().unwrap()
    });
    let start = bounds(visual, "virtual-start").expect("real embedded .okilog criteria loaded");
    visual.simulate_click(start.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(3);
    let view = loop {
        visual.run_until_parked();
        if let Some(view) = panel.read_with(visual, |panel, _| panel.view.clone()) {
            break view;
        }
        assert!(
            Instant::now() < deadline,
            "real .okilog selection reaches LogView"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    let pane = bounds(visual, "reader-log").unwrap();
    assert!(
        pane.size.width < px(700.),
        "positive control: pane is narrower than the 1100 px window"
    );
    for id in ["reader-notes-panel", "reader-backlinks-panel"] {
        assert!(
            bounds(visual, id).is_some(),
            "both actual panels are docked"
        );
    }
    for id in [
        "viewer-find-field",
        "log-level",
        "log-time",
        "log-query-toggle",
        "log-more",
    ] {
        let control = bounds(visual, id).expect("required compact-header control");
        assert!(
            control.left() >= pane.left() && control.right() <= pane.right(),
            "{id} {control:?} stays inside the measured embedded pane {pane:?}"
        );
    }
    let more = bounds(visual, "log-more").unwrap();
    assert!(
        (more.right() - (pane.right() - px(12.))).abs() <= px(1.),
        "More stays pinned to the pane's trailing padding"
    );
    for id in ["log-saved", "log-columns-menu", "log-export", "log-files"] {
        if let Some(control) = bounds(visual, id) {
            assert!(
                control.left() >= pane.left() && control.right() <= pane.right(),
                "visible {id} stays inside the measured embedded pane"
            );
        }
    }
    view.update_in(visual, |view, window, cx| {
        let chip = FilterChip::new(
            FieldRef::Key("status".into()),
            vec![FilterValue::string("502")],
            FilterMode::Include,
        );
        view.add_chip(chip, window, cx);
    });
    assert!(
        bounds(visual, "log-chip-count").is_some(),
        "chips fold from pane width, even though the window is wider than 900 px"
    );
    assert!(bounds(visual, "log-chip-0").is_none());
}

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(vault.join("logs")).unwrap();
    std::fs::write(vault.join("logs/a.log"), "first\n").unwrap();
    std::fs::write(vault.join("logs/b.log"), "second\n").unwrap();
    std::fs::write(
        vault.join("view.okilog"),
        r#"{"version":1,"name":"Combined","vault_root":true,"glob":"logs/*.log"}"#,
    )
    .unwrap();
    let path = vault.join("view.okilog");
    (dir, vault, path)
}

#[gpui::test]
fn file_open_routes_definitions_inline_without_starting_selection_and_keeps_normal_logs(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    cx.update(harness::init);
    let (dir, vault, path) = fixture();
    cx.update(|cx| {
        harness::install_ui_state(&dir.path().join("preferences"), cx);
        cx.set_global(reader_history::TestSessionDirectory(
            dir.path().join("history"),
        ));
    });
    std::fs::write(vault.join("home.md"), "# Home\n").unwrap();
    std::fs::write(vault.join("broken.okilog"), "not JSON").unwrap();
    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(vault.clone()),
            note: Some("home.md".into()),
            index_dir: Some(dir.path().join("index")),
            session_directory: Some(dir.path().join("state")),
            panel_settings_override: Some(dir.path().join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    reader.update(visual, |reader| reader.open_note("view.okilog"));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual.run_until_parked();
        if reader.read(visual, |reader| {
            reader
                .file_preview()
                .and_then(|preview| preview.virtual_log())
                .is_some_and(|panel| panel.read(reader.cx()).loaded.is_some())
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "definition must load through the real Reader file route"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    reader.read(visual, |reader| {
        let cx = reader.cx();
        assert_eq!(reader.selected_file(), "view.okilog");
        let preview = reader.file_preview().unwrap();
        assert!(preview.log().is_none() && !preview.has_code() && !preview.has_text());
        let panel = preview.virtual_log().unwrap();
        let panel = panel.read(cx);
        assert!(panel.embedded);
        assert_eq!(
            panel.loaded.as_ref().unwrap(),
            &path.canonicalize().unwrap()
        );
        assert!(
            panel.worker.is_none() && !panel.active,
            "file-open never selects sources or installs a source-root watch before Start"
        );
        assert_eq!(panel.generation, 0);
        assert!(panel.view.is_none() && panel.pending.is_none());
    });
    assert!(visual.debug_bounds("virtual-definition-view").is_some());
    // The ordinary Source command must acquire the same writer, not conflict
    // with the typed view's lock or bypass the Reader editor/recovery contract.
    reader.update(visual, |reader| {
        reader.toggle_source();
        let view = reader.view();
        assert!(view.editing(), "explicit .okilog Source must open");
        let panel = view.file_preview().unwrap().virtual_log().unwrap();
        assert!(panel.read(view.cx()).session.is_none());
        reader.toggle_source();
        assert!(!reader.view().editing());
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual.run_until_parked();
        if reader.read(visual, |reader| {
            let panel = reader.file_preview().unwrap().virtual_log().unwrap();
            panel.read(reader.cx()).session.is_some()
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "returning Read reopens canonical Save"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let inline = reader.read(visual, |reader| {
        reader.file_preview().unwrap().virtual_log().unwrap()
    });
    inline.update(visual, |panel, _| panel.watch = false);
    let start = visual.debug_bounds("virtual-start").unwrap();
    visual.simulate_click(start.center(), Modifiers::default());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual.run_until_parked();
        if inline.read_with(visual, |panel, _| panel.view.is_some()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "positive control: explicit Start must select the embedded source"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    inline.read_with(visual, |panel, cx| {
        assert!(panel.generation > 0);
        assert_eq!(panel.view.as_ref().unwrap().read(cx).total(), 2);
    });
    std::fs::remove_file(&path).unwrap();
    reader.update(visual, |reader| {
        reader.set_preview_unavailable("Deleted original");
        reader.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("virtual-definition-view").is_some(),
        "deleted original must not hide the retained criteria form"
    );
    assert!(visual.debug_bounds("reader-file-unavailable").is_none());
    drop(inline);
    reader.update(visual, |reader| reader.preview_file("broken.okilog"));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        visual.run_until_parked();
        if reader.read(visual, |reader| {
            let panel = reader.file_preview().unwrap().virtual_log().unwrap();
            panel.read(reader.cx()).error
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "malformed definition must remain a visible typed error"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    visual.update(|window, cx| window.draw(cx).clear(cx));
    reader.read(visual, |reader| {
        let cx = reader.cx();
        let preview = reader.file_preview().unwrap();
        let panel = preview.virtual_log().unwrap();
        let panel = panel.read(cx);
        assert!(panel.loaded.is_none() && panel.worker.is_none());
        assert_eq!(
            PathBuf::from(panel.path.read(cx).value().as_str()),
            vault.join("broken.okilog").canonicalize().unwrap()
        );
        assert!(!panel.message.is_empty());
    });
    reader.update(visual, |reader| reader.preview_file("logs/a.log"));
    visual.run_until_parked();
    reader.read(visual, |reader| {
        let preview = reader.file_preview().unwrap();
        assert!(
            preview.log().is_some() && preview.virtual_log().is_none(),
            "ordinary log route stays intact"
        );
    });
}
