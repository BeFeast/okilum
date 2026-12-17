//! Fixture entry points for `tests/reader_deleted_note.rs` (#3985, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `DeletedNoteReader`.
use crate::{bind_keys, reader_features, reader_open, Opts, Reader};
use gpui::{AnyWindowHandle, App, Entity, TestAppContext, VisualTestContext, Window};
use std::path::Path;
use std::time::Duration;

#[derive(Clone)]
pub struct DeletedNoteReader {
    entity: Entity<Reader>,
}

impl DeletedNoteReader {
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
}
