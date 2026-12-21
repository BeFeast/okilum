//! Fixture entry points for `tests/reader.rs` (`reader_tree_follow`) (#4000, epic #3241).
pub use super::{AUTO_REVEAL_MAX_CHILDREN, TREE_WHEEL_QUIET};
use crate::{
    bind_keys, reader_features, reader_history, reader_layout, reader_ui_state, Opts, Reader,
};
use gpui::{px, size, App, AppContext, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::Root;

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

pub fn tree_auto_reveal(cx: &App) -> bool {
    reader_ui_state::tree_auto_reveal(cx)
}

pub fn set_tree_auto_reveal(on: bool, cx: &mut App) {
    reader_ui_state::set_tree_auto_reveal(on, cx);
}

#[derive(Clone)]
pub struct TreeFollowReader {
    entity: Entity<Reader>,
}

impl TreeFollowReader {
    pub fn standard<'a>(
        cx: &'a mut TestAppContext,
        temp: &tempfile::TempDir,
    ) -> (Self, &'a mut VisualTestContext) {
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Folder/Sub")).unwrap();
        std::fs::create_dir_all(root.join("Other")).unwrap();
        std::fs::create_dir_all(root.join("Big/Deep")).unwrap();
        std::fs::write(root.join("Folder/Sub/Note.md"), "# Note\n\nBody\n").unwrap();
        std::fs::write(root.join("Other/Else.md"), "# Else\n").unwrap();
        std::fs::write(root.join("Big/Deep/Target.md"), "# Target\n").unwrap();
        for ix in 0..AUTO_REVEAL_MAX_CHILDREN {
            std::fs::write(root.join(format!("Big/Item {ix:03}.md")), "# Item\n").unwrap();
        }
        for ix in 0..40 {
            std::fs::create_dir_all(root.join(format!("Pad {ix:02}"))).unwrap();
            std::fs::write(root.join(format!("Pad {ix:02}/Pad.md")), "# Pad\n").unwrap();
        }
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
        visual.simulate_resize(size(px(1400.), px(600.)));
        visual.run_until_parked();
        let reader = Self {
            entity: reader.expect("Reader view was created"),
        };
        reader.prepare_collapsed_tree(visual);
        (reader, visual)
    }

    fn prepare_collapsed_tree(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
            assert_eq!(v.selected_file(), "Folder/Sub/Note.md");
            v.panels.open(reader_layout::Panel::Notes);
            v.tree.collapse_all();
            v.tree.cursor = None;
            cx.notify();
        });
        visual.run_until_parked();
    }

    pub fn selected_file(&self, cx: &App) -> String {
        self.entity.read(cx).selected_file().to_owned()
    }

    pub fn open_note(&self, note: &str, visual: &mut VisualTestContext) {
        let note = note.to_owned();
        self.entity
            .update_in(visual, |v, window, cx| v.open_note(&note, None, window, cx));
        visual.run_until_parked();
        self.entity
            .read_with(visual, |v, _| assert_eq!(v.selected_file(), note.as_str()));
    }

    pub fn tree_expanded(&self, folder: &str, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.tree.expanded_paths().contains(folder))
    }

    pub fn tree_cursor(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |v, _| v.tree.cursor.clone())
    }

    pub fn set_tree_expanded(&self, folder: &str, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
            v.tree.set_expanded(folder, true);
            cx.notify();
        });
    }

    pub fn focus_current_folder(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |v, window, cx| v.focus_current_folder(window, cx));
        visual.run_until_parked();
    }

    pub fn focus_reader(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |v, window, cx| {
            v.focus_handle.focus(window, cx);
        });
    }

    pub fn tree_focused(&self, window: &Window, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.tree_focus.is_focused(window))
    }

    pub fn tree_focused_app(&self, window: &Window, cx: &App) -> bool {
        self.entity.read(cx).tree_focus.is_focused(window)
    }

    pub fn notes_visible_app(&self, width: f32, cx: &App) -> bool {
        self.entity
            .read(cx)
            .panels
            .visible(reader_layout::Panel::Notes, width)
    }

    pub fn close_notes_panel(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |v, cx| {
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

    pub fn tree_wheel_active(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |v, _| v.tree_wheel_at.is_some())
    }
}
