//! Fixture entry points for the HAR viewer integration harness
//! (`tests/reader.rs` (`reader_har`), #3977, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the accessors below.
use super::*;
use okilum_shell_viewers::reader_viewer_chrome::ViewerChrome;
use std::cell::Cell;

/// Draws the side panels through the cache, as in the app, while alive.
pub use crate::reader_log::fixture::CachedPanels;

/// The Reader the viewer chrome tests use: `name` open in a 1100×800 window
/// over a vault of sample files plus `files`, with the app's test globals,
/// key bindings and UI state installed.
pub fn fixture_with_files<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    files: &[(&str, &str)],
) -> (HarReader, &'a mut VisualTestContext, tempfile::TempDir) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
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
    std::fs::write(
        root.join("document.pdf"),
        crate::pdf_engine::fixture::pdf(&[(200., 4000., [1., 1., 1.])]),
    )
    .unwrap();
    cx.update(|cx| {
        crate::reader_features::test_init(cx);
        crate::bind_keys(cx);
        reader_ui_state::install(&temp.path().join("state"), cx);
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut reader = Reader::new(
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
            );
            // The app's unit tests start with both side panels closed (#321,
            // `cfg!(not(test))` in `Reader::new`); this library is built
            // without cfg(test), so apply the same default here.
            reader.panels = reader_layout::Panels::default();
            reader
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(1100.), px(800.)));
    visual.run_until_parked();
    let reader = HarReader {
        entity: reader.unwrap(),
    };
    reader
        .entity
        .read_with(visual, |r, _| assert_eq!(r.selected_file(), name));
    (reader, visual, temp)
}

/// Bounds of `selector` in a fresh frame. GPUI replays cached paint and
/// hitboxes but clears its test-only debug bounds without replaying them.
pub fn measured_bounds(
    visual: &mut VisualTestContext,
    selector: &'static str,
) -> Option<Bounds<Pixels>> {
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.debug_bounds(selector)
}

/// Header slot renders of a Reader, counted by the header builder.
pub fn header_renders(reader: EntityId) -> usize {
    crate::reader_viewer_chrome::header_renders(reader)
}

/// Watches notifications of the mounted side panels.
pub struct PanelObserver {
    _subscriptions: Vec<Subscription>,
}

/// A Reader window opened by [`fixture_with_files`].
#[derive(Clone)]
pub struct HarReader {
    entity: Entity<Reader>,
}

impl HarReader {
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    pub fn preview_file(&self, visual: &mut VisualTestContext, rel: &str) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.preview_file(rel, window, cx)
        });
    }

    /// The open file preview's HAR view.
    pub fn har(&self, visual: &VisualTestContext) -> Option<Entity<HarView>> {
        self.entity.read_with(visual, |reader, _| {
            reader.pane.file_preview.as_ref()?.har.clone()
        })
    }

    /// Previews `har`, then `then` in the same update, before `har` has
    /// indexed anything; returns that HAR view's cancel flag and a weak handle.
    pub fn preview_har_then(
        &self,
        visual: &mut VisualTestContext,
        har: &str,
        then: &str,
    ) -> (Arc<AtomicBool>, WeakEntity<HarView>) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.preview_file(har, window, cx);
            let view = reader
                .pane
                .file_preview
                .as_ref()
                .unwrap()
                .har
                .as_ref()
                .unwrap();
            let state = (view.read(cx).cancel.clone(), view.downgrade());
            reader.preview_file(then, window, cx);
            state
        })
    }

    pub fn viewer_chrome(&self, visual: &VisualTestContext) -> ViewerChrome {
        self.entity
            .read_with(visual, |reader, cx| reader.viewer_chrome(cx))
    }

    /// Whether an editor owns the open file.
    pub fn editing(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |reader, _| reader.pane.editing.is_some())
    }

    /// Whether the open file preview shows its source (code) view.
    pub fn has_code(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |reader, _| {
            reader.pane.file_preview.as_ref().unwrap().code.is_some()
        })
    }

    pub fn code_file_editable(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |reader, cx| reader.code_file_editable(cx))
    }

    pub fn open_find(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |reader, window, cx| reader.open_find(window, cx));
    }

    pub fn invoke_viewer_action(&self, visual: &mut VisualTestContext, id: &str) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.invoke_viewer_action(id, window, cx)
        });
    }

    /// Opens a side panel and notifies the Reader.
    pub fn open_panel(&self, visual: &mut VisualTestContext, panel: reader_layout::Panel) {
        self.entity.update(visual, |reader, cx| {
            reader.panels.open(panel);
            cx.notify();
        });
    }

    pub fn maximized(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |reader, _| reader.panels.maximized())
    }

    /// Whether `panel` is visible at the Reader body's width.
    pub fn panel_visible(&self, visual: &VisualTestContext, panel: reader_layout::Panel) -> bool {
        self.entity.read_with(visual, |reader, _| {
            reader
                .panels
                .visible(panel, f32::from(reader.body_bounds.size.width))
        })
    }

    /// Counts notifications of each mounted side panel ([left, right]) into
    /// `notifications` while the returned observer lives.
    pub fn observe_side_panels(
        &self,
        visual: &mut VisualTestContext,
        notifications: Rc<Cell<[usize; 2]>>,
    ) -> Entity<PanelObserver> {
        let panels = self
            .entity
            .read_with(visual, |reader, _| reader.side_panels.clone());
        visual.update(|_, cx| {
            cx.new(|cx: &mut Context<PanelObserver>| PanelObserver {
                _subscriptions: panels
                    .iter()
                    .enumerate()
                    .filter_map(|(i, panel)| Some((i, panel.clone()?)))
                    .map(|(i, panel)| {
                        let notifications = notifications.clone();
                        cx.observe(&panel, move |_, _, _| {
                            let mut counts = notifications.get();
                            counts[i] += 1;
                            notifications.set(counts);
                        })
                    })
                    .collect(),
            })
        })
    }

    /// Sends a real notification from each mounted side panel.
    pub fn notify_side_panels(&self, visual: &mut VisualTestContext) {
        let panels = self
            .entity
            .read_with(visual, |reader, _| reader.side_panels.clone());
        visual.update(|_, cx| {
            for panel in panels.into_iter().flatten() {
                panel.update(cx, |_, cx| cx.notify());
            }
        });
    }
}
