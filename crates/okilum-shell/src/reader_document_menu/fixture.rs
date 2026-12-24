//! Fixture entry points for `tests/reader.rs` (`reader_document_menu`) (#4000, epic #3241).
use crate::reader_open::fixture::{ReaderMut, ReaderView};
use crate::{
    bind_keys, reader_features, reader_history, reader_layout, reader_ui_state, Opts, Reader,
};
use gpui::{px, size, App, AppContext, Entity, ListOffset, TestAppContext, VisualTestContext};
use gpui_component::Root;
use okilum_shell_kit::reader_actions::FocusCurrentFolder;

pub fn init(state: &std::path::Path, history: &std::path::Path, cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
    bind_keys(cx);
    reader_ui_state::install(state, cx);
    cx.set_global(reader_history::TestSessionDirectory(history.to_path_buf()));
}

#[derive(Clone)]
pub struct RevealReader {
    entity: Entity<Reader>,
}

impl RevealReader {
    pub fn standard<'a>(
        cx: &'a mut TestAppContext,
        temp: &tempfile::TempDir,
    ) -> (Self, &'a mut VisualTestContext) {
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Folder/Sub")).unwrap();
        std::fs::create_dir_all(root.join("Other")).unwrap();
        std::fs::write(root.join("Folder/Sub/Note.md"), "# Note\n\nBody\n").unwrap();
        std::fs::write(root.join("Other/Else.md"), "# Else\n").unwrap();
        cx.update(|cx| init(&temp.path().join("state"), &temp.path().join("history"), cx));
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Folder/Sub/Note.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
                        session_directory: Some(temp.path().join("session")),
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
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        let reader = Self {
            entity: reader.expect("Reader view was created"),
        };
        reader.entity.read_with(visual, |v, _| {
            assert_eq!(v.selected_file(), "Folder/Sub/Note.md");
            assert!(v
                .vault
                .entries
                .iter()
                .any(|entry| entry.path == v.selected_file()));
        });
        (reader, visual)
    }

    pub fn collapse_close_notes(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
            v.tree.collapse_all();
            v.tree.cursor = None;
            v.panels.close(reader_layout::Panel::Notes);
            cx.notify();
        });
        visual.run_until_parked();
    }

    pub fn notes_visible(&self, width: f32, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            v.panels.visible(reader_layout::Panel::Notes, width)
        })
    }

    pub fn tree_cursor(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |v, _| v.tree.cursor.clone())
    }

    pub fn tree_row_expanded(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            v.tree
                .rows
                .iter()
                .any(|row| row.path == path && row.expanded)
        })
    }

    pub fn tree_has_row(&self, path: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| {
            v.tree.rows.iter().any(|row| row.path == path)
        })
    }

    pub fn set_absent_document(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
            v.pane.current_rel = "Absent.md".into();
            v.pane.current_title = "Absent".into();
            v.panels.close(reader_layout::Panel::Notes);
            cx.notify();
        });
        visual.run_until_parked();
    }

    pub fn notes_panel_open(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |v, _| v.panels.notes)
    }

    pub fn selected_file(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |v, _| v.selected_file().to_owned())
    }

    pub fn leave_source_and_close_notes(&self, visual: &mut VisualTestContext) -> bool {
        self.entity.update(visual, |v, cx| {
            let left = v.leave_source(cx);
            v.panels.close(reader_layout::Panel::Notes);
            cx.notify();
            left
        })
    }

    pub fn focus_document_and_dispatch_reveal(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.pane
                .content
                .read(cx)
                .focus_handle()
                .clone()
                .focus(window, cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.dispatch_action(Box::new(FocusCurrentFolder), cx));
        visual.run_until_parked();
    }

    pub fn set_document_scope(&self, path: &str, scope: &str, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
            v.pane.current_rel = path.into();
            v.pane.current_title = path.into();
            v.tree.scope_to(scope);
            v.panels.close(reader_layout::Panel::Notes);
            cx.notify();
        });
        visual.run_until_parked();
    }
}

impl ReaderView<'_> {
    pub fn document_at_top(&self) -> bool {
        self.reader.document_at_top(self.cx)
    }
    pub fn scroll_position(&self) -> ListOffset {
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .logical_scroll_top()
    }
    pub fn source_is_dirty(&self) -> bool {
        self.reader.source_is_dirty(self.cx)
    }
    pub fn load_phase(&self) -> &str {
        &self.reader.loading.as_ref().unwrap().phase
    }
    pub fn backlinks_visible(&self) -> bool {
        self.reader.panels.visible(
            reader_layout::Panel::Backlinks,
            f32::from(self.reader.body_bounds.size.width),
        )
    }
}

impl ReaderMut<'_, '_> {
    pub fn set_live_preview(&mut self, on: bool) {
        self.reader.set_live_preview(on, self.window, self.cx)
    }
    pub fn cancel_creation(&mut self) {
        self.reader.cancel_creation(self.window, self.cx)
    }
    pub fn refresh_inventory(&mut self, changes: okilum_core::Changes) {
        self.reader.refresh_inventory(changes, self.window, self.cx)
    }
    pub fn focus_reader(&mut self) {
        self.reader.focus_handle.focus(self.window, self.cx)
    }
    pub fn navigate_history(&mut self, delta: isize) {
        self.reader.history_move(delta, self.window, self.cx)
    }
    pub fn scroll_to_start(&self) {
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .scroll_to(ListOffset::default())
    }
    pub fn notify(&mut self) {
        self.cx.notify()
    }
    pub fn focus_content(&mut self) {
        self.reader
            .pane
            .content
            .read(self.cx)
            .focus_handle()
            .clone()
            .focus(self.window, self.cx)
    }
}
