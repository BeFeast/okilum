//! Fixture entry points for `tests/reader.rs` (`reader_deleted_note`) (#3985, #4086, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `DeletedNoteReader`.
use crate::{bind_keys, prepared_links, reader_features, reader_open, Opts, Reader};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
};
use gpui_component::Root;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub use okilum_shell_kit::reader_deleted_note::Disk;
pub use okilum_shell_platform::reader_untitled::save_new_copy;

pub const MOVED_OR_DELETED_NOTICE: &str = crate::reader_editor::MOVED_OR_DELETED_NOTICE;

#[derive(Clone)]
pub struct DeletedNoteReader {
    entity: Entity<Reader>,
}

impl DeletedNoteReader {
    pub fn open_kind<'a>(
        cx: &'a mut TestAppContext,
        root: &Path,
        state: &Path,
        folder: bool,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            cx.set_global(crate::reader_window_state::UnitTestDefaults);
            cx.set_reduce_motion(true);
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: (!folder).then(|| root.to_path_buf()),
                        open_path: folder.then(|| root.join("Start.md")),
                        // The explicit quick viewer of a file: its lazy
                        // folder/recovery path (a folder alone is a folder view, #3098).
                        single_file: folder,
                        note: Some("Start.md".into()),
                        index_dir: (!folder).then(|| state.join("index")),
                        session_directory: Some(state.join("state")),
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
        let reader = Self {
            entity: entity.unwrap(),
        };
        if folder {
            reader.entity.update_in(visual, |r, window, cx| {
                r.open_note("Start.md", None, window, cx)
            });
            visual.run_until_parked();
        }
        reader.entity.read_with(visual, |r, _| {
            assert!(r.watcher.is_some(), "positive control: a watcher");
            assert_eq!(r.single_file, folder);
            assert_eq!(r.pane.current_rel, "Start.md", "positive control: opened");
            assert!(
                r.pane.note_source.contains("only copy"),
                "positive control: shown"
            );
        });
        (reader, visual)
    }

    pub fn open(
        cx: &mut TestAppContext,
        root: &Path,
        state: &Path,
        edited: Option<(bool, &str)>,
    ) -> (Self, VisualTestContext, AnyWindowHandle) {
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            reader_features::test_init(cx);
            cx.set_reduce_motion(true);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            if !cx.has_global::<reader_open::Readers>() {
                bind_keys(cx);
                reader_open::install(cx);
                #[cfg(all(unix, feature = "brain"))]
                crate::brain::app_quit::install(cx);
                #[cfg(not(all(unix, feature = "brain")))]
                crate::reader_app_menu::install(cx);
            }
            reader_open::create_window(
                Opts {
                    vault: Some(root.to_owned()),
                    note: Some("Start.md".into()),
                    session_directory: Some(state.to_owned()),
                    index_dir: Some(state.join("index")),
                    ..Default::default()
                },
                None,
                None,
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let entity = cx.update(|cx| {
            reader_open::readers(cx)
                .into_iter()
                .find(|reader| reader.read(cx).vault_root == root)
                .unwrap()
        });
        let handle = entity.read_with(cx, |r, _| r.reader_window);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let reader = Self { entity };
        reader.settle(&mut visual, "real window loaded", |r| {
            r.document_ready() && r.pane.note_source.contains("only copy")
        });
        if let Some((live, text)) = edited {
            reader.entity.update_in(&mut visual, |r, window, cx| {
                r.toggle_source(window, cx);
                r.set_live_preview(live, window, cx);
                r.pane.editing.as_ref().unwrap().set_value(text, window, cx);
            });
            visual.run_until_parked();
        }
        (reader, visual, handle)
    }

    fn settle(&self, visual: &mut VisualTestContext, what: &str, done: impl Fn(&Reader) -> bool) {
        for _ in 0..150 {
            std::thread::sleep(Duration::from_millis(100));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
            if self.entity.read_with(visual, |reader, _| done(reader)) {
                return;
            }
        }
        panic!("not reached after 15 s: {what}");
    }

    pub fn settle_rel_ready(&self, visual: &mut VisualTestContext, rel: &str, what: &str) {
        self.settle(visual, what, |r| {
            r.pane.current_rel == rel && r.document_ready()
        });
    }

    pub fn deleted_contents(&self, cx: &App) -> Option<String> {
        self.entity.read(cx).deleted_contents(cx)
    }

    pub fn deleted_current_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).deleted_current().is_some()
    }

    pub fn save_source_for_close(&self, cx: &mut App) -> bool {
        self.entity.update(cx, |r, cx| r.save_source_for_close(cx))
    }

    pub fn set_editing_value(&self, text: &str, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.pane.editing.as_ref().unwrap().set_value(text, window, cx);
        });
    }

    pub fn editing_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.editing.is_some()
    }

    pub fn deleted_note_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.deleted_note.is_some()
    }

    pub fn deleted_note_asking(&self, cx: &App) -> bool {
        self.entity.read(cx).deleted_note_asking
    }

    pub fn open_beside(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_beside(rel, None, window, cx));
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    pub fn split_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).split.is_some()
    }

    pub fn inactive_pane_current_rel(&self, cx: &App) -> String {
        self.entity
            .read(cx)
            .split
            .as_ref()
            .expect("split")
            .other
            .current_rel
            .clone()
    }

    pub fn inactive_pane_editing_is_some(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .split
            .as_ref()
            .expect("split")
            .other
            .editing
            .is_some()
    }

    pub fn inactive_pane_deleted_note_is_some(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .split
            .as_ref()
            .expect("split")
            .other
            .deleted_note
            .is_some()
    }

    pub fn focus_other_pane(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.focus_other_pane(window, cx));
    }

    pub fn track_deleted_note(&self, cx: &mut App) -> bool {
        self.entity
            .update(cx, |r, cx| r.track_deleted_note(&Default::default(), cx))
    }

    pub fn track_deleted_note_with(&self, stale: &HashMap<String, String>, cx: &mut App) -> bool {
        self.entity
            .update(cx, |r, cx| r.track_deleted_note(stale, cx))
    }

    pub fn disk(&self, cx: &App) -> Option<Disk> {
        self.entity
            .read(cx)
            .deleted_current()
            .map(|deleted| deleted.disk)
    }

    pub fn single_file(&self, cx: &App) -> bool {
        self.entity.read(cx).single_file
    }

    pub fn note_source(&self, cx: &App) -> String {
        self.entity.read(cx).pane.note_source.clone()
    }

    pub fn link_notice(&self, cx: &App) -> Option<String> {
        self.entity
            .read(cx)
            .link_notice
            .as_deref()
            .map(str::to_string)
    }

    pub fn set_current_rel(&self, rel: &str, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.pane.current_rel = rel.into();
        });
    }

    pub fn source_live_preview(&self, cx: &App) -> bool {
        self.entity.read(cx).source_live_preview()
    }

    pub fn source_text(&self, cx: &App) -> Option<String> {
        self.entity.read(cx).source_text(cx)
    }

    pub fn file_preview_rel(&self, cx: &App) -> Option<String> {
        self.entity
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .map(|preview| preview.rel.clone())
    }

    pub fn open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_note(rel, None, window, cx));
    }

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_source(window, cx));
    }

    pub fn set_live_preview(&self, live: bool, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.set_live_preview(live, window, cx));
    }

    pub fn save_source(&self, cx: &mut App) -> bool {
        self.entity.update(cx, |r, cx| r.save_source(cx))
    }

    pub fn bump_preparation_generation(&self, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.pane.navigation.preparation_generation += 1;
        });
    }

    pub fn save_deleted_note_as(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.save_deleted_note_as(None, window, cx));
    }

    pub fn refresh_source_from_disk(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.refresh_source_from_disk(window, cx));
    }

    pub fn reconcile_published_document(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.reconcile_published_document(window, cx));
    }

    pub fn preview_file(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.preview_file(rel, window, cx));
    }

    pub fn close_note(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.close_note(window, cx));
    }

    pub fn switch_window_mode(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.switch_window_mode(window, cx));
    }

    pub fn accept_prepared_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        let prepared =
            okilum_core::render::reader_document(&self.entity.read(cx).vault, rel).unwrap();
        self.entity.update(cx, |r, cx| {
            r.accept_prepared_document(
                prepared_links::DocumentRequest {
                    rel: rel.into(),
                    jump: None,
                    heading: None,
                    history_index: None,
                    restore_position: None,
                },
                Ok(prepared.into()),
                window,
                cx,
            );
        });
    }

    pub fn show_empty_vault(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.show_empty_vault(window, cx));
    }
}
