//! Reader fixtures of the app's file viewer unit tests. The viewer chrome
//! tests themselves run from `tests/reader_viewer_chrome.rs` (#3976).
use super::*;

pub(crate) fn fixture<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
) -> (Entity<Reader>, &'a mut VisualTestContext, tempfile::TempDir) {
    fixture_with_files(cx, name, &[])
}

pub(crate) fn fixture_with_files<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    files: &[(&str, &str)],
) -> (Entity<Reader>, &'a mut VisualTestContext, tempfile::TempDir) {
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
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
    std::fs::write(root.join("image.svg"), "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"600\" height=\"4000\"><rect width=\"600\" height=\"4000\" fill=\"blue\"/></svg>").unwrap();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .save(root.join("image.png"))
        .unwrap();
    // The production PDF fixture is already covered by the PDF tests and the
    // native Reader fixture; a minimal page is enough for header action tests.
    std::fs::write(
        root.join("document.pdf"),
        crate::pdf_engine::fixture::pdf(&[(200., 4000., [1., 1., 1.])]),
    )
    .unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
        reader_ui_state::install(&temp.path().join("state"), cx);
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(root),
                    note: Some(name.into()),
                    index_dir: Some(temp.path().join("index")),
                    session_directory: Some(temp.path().join("session")),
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
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.run_until_parked();
    let reader = reader.unwrap();
    reader.read_with(visual, |r, _| assert_eq!(r.selected_file(), name));
    (reader, visual, temp)
}

pub(crate) fn measured_bounds(
    visual: &mut VisualTestContext,
    selector: &'static str,
) -> Option<Bounds<Pixels>> {
    // GPUI replays cached paint/hitboxes but clears its test-only debug_bounds
    // map without replaying it. Measure a real fresh frame; all visibility,
    // size and click assertions remain unchanged.
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.debug_bounds(selector)
}
