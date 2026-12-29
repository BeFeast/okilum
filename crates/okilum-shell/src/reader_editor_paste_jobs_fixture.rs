//! Fixture entry points for `tests/reader.rs` (`reader_editor::paste_jobs`) (#4086, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `PasteJobsReader`.
//!
//! `test_init` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suite.
use crate::note_paste::anchor::Anchor;
use crate::note_paste::files;
use crate::note_paste::router::FollowUp;
use crate::{bind_keys, reader_features, reader_ui_state, reader_window_state, Opts, Reader};
use gpui::{
    App, AppContext as _, Bounds, Entity, ExternalData, ExternalPaths, Focusable as _, Pixels,
    Point, TestAppContext, VisualTestContext, Window,
};
use gpui_component::input::EditorState;
use gpui_component::Root;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::note_paste::image_import;

/// Guard holding a taken native watcher so it stays alive until dropped.
pub struct HeldWatcher(#[allow(dead_code)] Box<dyn std::any::Any>);

pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    cx.set_global(reader_window_state::UnitTestDefaults);
    reader_features::test_init(cx);
    bind_keys(cx);
}

pub fn install_paste_ask_above_mb(ui_state: &Path, mb: u32, cx: &mut App) {
    reader_ui_state::install(ui_state, cx);
    reader_ui_state::set_paste_ask_above_mb(mb, cx);
}

#[derive(Clone)]
pub struct PasteJobsReader {
    entity: Entity<Reader>,
}

impl PasteJobsReader {
    pub fn open_note_path<'a>(
        cx: &'a mut TestAppContext,
        vault: Option<PathBuf>,
        open_path: Option<PathBuf>,
        note: Option<String>,
        state_root: &Path,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.update(test_init);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault,
                        open_path,
                        note,
                        index_dir: Some(state_root.join("index")),
                        session_directory: Some(state_root.join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        (
            Self {
                entity: entity.unwrap(),
            },
            visual,
        )
    }

    pub fn open_live_preview(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |reader, cx| reader.open_live_preview(window, cx));
    }

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |reader, cx| reader.toggle_source(window, cx));
    }

    pub fn source_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity.read(cx).source_input()
    }

    pub fn editing_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.editing.is_some()
    }

    pub fn run_webp_paste_follow_up(
        &self,
        raw_clipboard: bool,
        png: &[u8],
        source: &Path,
        root: &Path,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.entity.update(cx, |reader, cx| {
            let input = reader.source_input().unwrap();
            input.focus_handle(cx).focus(window, cx);
            let source_text = input.read(cx).value().to_string();
            let anchor = Anchor::at(&source_text, source_text.len());
            let options = image_import::Options {
                keep_original: true,
                ..Default::default()
            };
            let follow_up = if raw_clipboard {
                FollowUp::Image {
                    image: crate::note_paste::offer::PastedImage {
                        bytes: png.to_vec(),
                        kind: crate::note_paste::offer::ImageKind::Png,
                        source: None,
                    },
                    vault_root: root.to_path_buf(),
                    note_rel: "note.md".into(),
                    stamp: "1743".into(),
                    anchor,
                    image_options: options,
                    attachment_folder: None,
                }
            } else {
                let mut plan = files::plan(
                    std::slice::from_ref(&source.to_path_buf()),
                    root,
                    "note.md",
                    "1743",
                    None,
                );
                plan.image_options = options;
                FollowUp::Files { plan, anchor }
            };
            reader.run_paste_follow_up(input, follow_up, None, None, window, cx);
        });
    }

    pub fn take_watcher_open_live_and_drop_paths(
        &self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut App,
    ) -> HeldWatcher {
        self.entity.update(cx, |reader, cx| {
            assert!(!reader.loading.as_ref().unwrap().active);
            let watcher = reader
                .watcher
                .take()
                .expect("native watcher positive control");
            reader.open_live_preview(window, cx);
            reader.drop_on_editor((&ExternalPaths(paths.into())).into(), window, cx);
            HeldWatcher(Box::new(watcher))
        })
    }

    pub fn has_admitted_attachment(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .vault
            .entries
            .iter()
            .any(|entry| entry.kind == okilum_core::vault::EntryKind::Attachment)
    }

    pub fn single_file(&self, cx: &App) -> bool {
        self.entity.read(cx).single_file
    }

    pub fn source_live_preview(&self, cx: &App) -> bool {
        self.entity.read(cx).source_live_preview()
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    pub fn render_source(&self, rel: &str, source: &str, cx: &App) -> String {
        okilum_core::render::reader_document_from_source(&self.entity.read(cx).vault, rel, source)
            .rendered
    }

    pub fn list_item_bounds(&self, index: usize, cx: &App) -> Option<Bounds<Pixels>> {
        self.entity
            .read(cx)
            .pane
            .content
            .read(cx)
            .list_state()
            .bounds_for_item(index)
    }

    pub fn list_viewport_bounds(&self, cx: &App) -> Bounds<Pixels> {
        self.entity
            .read(cx)
            .pane
            .content
            .read(cx)
            .list_state()
            .viewport_bounds()
    }

    pub fn live_point(&self, offset: usize, cx: &App) -> Point<Pixels> {
        let editing = self.entity.read(cx).pane.editing.as_ref().unwrap();
        assert!(editing.live_host_painted());
        assert_eq!(editing.input().read(cx).cursor(), 0);
        editing
            .range_to_bounds(&(offset..offset), cx)
            .expect("painted byte")
            .center()
    }

    pub fn live_block_top(&self, offset: usize, cx: &App) -> Point<Pixels> {
        let editing = self.entity.read(cx).pane.editing.as_ref().unwrap();
        let bounds = editing
            .range_to_bounds(&(offset..offset), cx)
            .expect("painted block");
        assert!(
            bounds.size.height > gpui::px(30.),
            "expected a collapsed block: {bounds:?}"
        );
        gpui::point(bounds.center().x, bounds.top() + gpui::px(4.))
    }

    pub fn body_bounds_center(&self, cx: &App) -> Point<Pixels> {
        self.entity.read(cx).body_bounds.center()
    }

    pub fn drop_paths_on_reader(&self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.drop_on_reader((&ExternalPaths(paths.into())).into(), window, cx);
        });
    }

    pub fn drop_data_on_editor(&self, data: &ExternalData, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.drop_on_editor(data.into(), window, cx);
        });
    }

    pub fn set_note_source(&self, source: String, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.pane.note_source = source;
        });
    }

    pub fn set_shown_sources(&self, canonical: &str, source: String, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.pane.note_canonical_source = Some(Arc::from(canonical));
            r.pane.note_source = source;
        });
    }
}
