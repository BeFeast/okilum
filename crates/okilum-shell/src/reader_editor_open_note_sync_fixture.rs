//! Fixture entry points for `tests/reader.rs` (`reader_editor::open_note_sync`) (#4096, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `OpenNoteSyncReader`.
//!
//! `open` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suite.
use crate::{bind_keys, reader_features, reader_window_state, Opts, Reader};
use gpui::{
    App, AppContext as _, Bounds, Entity, Pixels, Point, TestAppContext, VisualTestContext, Window,
};
use gpui_component::input::EditorState;
use gpui_component::Root;
use okilum_shell_editor::projection::SourceStamp;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

pub use okilum_core::file_editor::FileEditor;

pub const CONFLICT_NOTICE: &str = Reader::OPEN_NOTE_SYNC_CONFLICT_NOTICE;

pub fn conflict_copy_rel(rel: &str) -> String {
    Reader::open_note_sync_conflict_copy_rel(rel)
}

pub fn affects_file(event: &notify::Event, path: &Path) -> bool {
    Reader::open_note_sync_affects_file(event, path)
}

pub fn protect_all_for_quit(cx: &mut App) -> bool {
    crate::reader_editor::protect_all_for_quit(cx)
}

#[derive(Clone)]
pub struct OpenNoteSyncReader {
    entity: Entity<Reader>,
}

impl OpenNoteSyncReader {
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        dir: &Path,
        profile: u8,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            cx.set_global(reader_window_state::UnitTestDefaults);
            reader_features::test_init(cx);
            bind_keys(cx);
        });
        let root = dir.join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note\n\nbase line\n").unwrap();
        std::fs::write(root.join("sibling.md"), "sibling").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: (profile != 2).then(|| root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(dir.join("index")),
                        session_directory: Some(dir.join("state")),
                        panel_settings_override: Some(dir.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        visual.run_until_parked();
        let entity = reader.unwrap();
        entity.update(visual, |r, _| {
            if profile == 1 {
                assert!(r.share_session().is_some());
            }
            assert_eq!(r.single_file, profile == 2);
        });
        (Self { entity }, visual)
    }

    pub fn settle(
        &self,
        visual: &mut VisualTestContext,
        label: &str,
        done: impl Fn(&Self, &App) -> bool,
    ) {
        let start = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(25));
            visual.executor().advance_clock(Duration::from_millis(100));
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
            visual.run_until_parked();
            if visual.read(|cx| done(self, cx)) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "open-note refresh exceeded five seconds: {label}"
            );
        }
    }

    pub fn note_source(&self, cx: &App) -> String {
        self.entity.read(cx).pane.note_source.clone()
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).selected_file().to_owned()
    }

    pub fn link_notice(&self, cx: &App) -> Option<String> {
        self.entity
            .read(cx)
            .link_notice
            .as_deref()
            .map(str::to_owned)
    }

    pub fn input(&self, cx: &App) -> Entity<EditorState> {
        self.entity.read(cx).open_note_sync_input()
    }

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_source(window, cx));
    }

    pub fn set_live_preview(&self, enabled: bool, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.set_live_preview(enabled, window, cx));
    }

    pub fn conflict_detected(&self, cx: &App) -> bool {
        self.entity.read(cx).open_note_sync_conflict_detected()
    }

    pub fn conflict_copy(&self, cx: &App) -> Option<(SourceStamp, String)> {
        self.entity.read(cx).open_note_sync_conflict_copy()
    }

    pub fn save_pending(&self, cx: &App) -> bool {
        self.entity.read(cx).open_note_sync_save_pending()
    }

    pub fn save_count(&self, cx: &App) -> u64 {
        self.entity.read(cx).open_note_sync_save_count()
    }

    pub fn save_source_explicit(&self, cx: &mut App) -> bool {
        self.entity
            .update(cx, |r, cx| r.open_note_sync_save_source_explicit(cx))
    }

    pub fn request_source_save(&self, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_note_sync_request_source_save(cx));
    }

    pub fn save_source(&self, cx: &mut App) -> bool {
        self.entity
            .update(cx, |r, cx| r.open_note_sync_save_source(cx))
    }

    pub fn resolve_source(&self, reload: bool, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.open_note_sync_resolve_source(reload, window, cx)
        });
    }

    pub fn toggle_compare(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_compare(window, cx));
    }

    /// Compare's view, whether it is open and says the file changed again, and
    /// the latest version read from disk.
    pub fn compare(&self, cx: &App) -> (Entity<EditorState>, bool, bool, Option<String>) {
        self.entity.read(cx).open_note_sync_compare()
    }

    pub fn clear_editing(&self, cx: &mut App) {
        self.entity
            .update(cx, |r, _| r.open_note_sync_clear_editing());
    }

    pub fn focus_tree(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.tree_focus.focus(window, cx));
    }

    pub fn open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_note(rel, None, window, cx));
    }

    pub fn scroll_line_to_top(&self, visual: &mut VisualTestContext, line: usize) {
        self.entity.update(visual, |r, cx| {
            r.open_note_sync_scroll_line_to_top(line, cx)
        });
    }

    pub fn scroll_offset(&self, visual: &VisualTestContext) -> Point<Pixels> {
        self.entity
            .read_with(visual, |r, cx| r.open_note_sync_scroll_offset(cx))
    }

    pub fn top_visible_line(&self, visual: &VisualTestContext) -> Option<usize> {
        self.entity
            .read_with(visual, |r, cx| r.open_note_sync_top_visible_line(cx))
    }

    pub fn cursor_layout(&self, visual: &VisualTestContext) -> Option<(Bounds<Pixels>, Pixels)> {
        self.entity
            .read_with(visual, |r, cx| r.open_note_sync_cursor_layout(cx))
    }

    pub fn start_held_full_scan(
        &self,
        hold: async_channel::Receiver<()>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.entity.update(cx, |r, cx| {
            let mut opts = r.loading.as_ref().unwrap().opts.clone();
            opts.validation_hold = Some(hold);
            opts.force_source_read = true;
            r.start_preparation(
                opts,
                Some(okilum_core::Changes {
                    rescan: true,
                    ..Default::default()
                }),
                window,
                cx,
            );
            let load = r.loading.as_ref().unwrap();
            load.active && load.published
        })
    }

    pub fn start_held_incremental_scan(
        &self,
        hold: async_channel::Receiver<()>,
        changed_rel: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.entity.update(cx, |r, cx| {
            r.incremental_hold = Some(hold);
            r.apply_vault_changes(
                okilum_core::Changes {
                    changed: [changed_rel.into()].into(),
                    ..Default::default()
                },
                window,
                cx,
            );
            r.incremental_active
        })
    }

    pub fn has_open_note_watch(&self, cx: &App) -> bool {
        self.entity.read(cx).has_open_note_watch()
    }

    pub fn loading_active(&self, cx: &App) -> bool {
        self.entity.read(cx).loading.as_ref().unwrap().active
    }

    pub fn incremental_active(&self, cx: &App) -> bool {
        self.entity.read(cx).incremental_active
    }

    pub fn reconcile_inventory_document(
        &self,
        docs: &HashMap<String, String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.entity
            .update(cx, |r, cx| r.reconcile_inventory_document(docs, window, cx));
    }

    #[cfg(target_os = "linux")]
    pub fn sync_note_conflicts_len(&self, cx: &App) -> Option<usize> {
        self.entity
            .read(cx)
            .sync_note_conflicts
            .as_ref()
            .map(|conflicts| conflicts.copies.len())
    }
}
