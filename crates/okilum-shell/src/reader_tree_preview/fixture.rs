//! Fixture entry points for `tests/reader.rs` (`reader_tree_preview`) (#3988, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `QuickLookReader`.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use gpui_component::input::EditorState;

pub use readonly::Preview;

/// Installs the app's test globals, key bindings, fonts and the UI state
/// store under `state`, as the Quick Look unit tests did.
pub fn init(state: &Path, cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
    reader_fonts::install(cx);
    reader_ui_state::install(state, cx);
}

/// Where a Reader reads its vault and keeps its state.
#[derive(Clone)]
pub struct Launch {
    pub vault: PathBuf,
    pub note: String,
    pub session_directory: PathBuf,
    pub index_dir: PathBuf,
    pub panel_settings_override: PathBuf,
}

impl Launch {
    fn opts(self) -> Opts {
        Opts {
            vault: Some(self.vault),
            note: Some(self.note),
            session_directory: Some(self.session_directory),
            index_dir: Some(self.index_dir),
            panel_settings_override: Some(self.panel_settings_override),
            ..Default::default()
        }
    }
}

/// Handle around a private `Reader` entity for the Tree Quick Look tests.
pub struct QuickLookReader {
    entity: Entity<Reader>,
}

impl QuickLookReader {
    /// Opens a Reader window with both side panels closed (#321), as in the
    /// app's unit tests.
    pub fn open(launch: Launch, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(launch.opts(), window, cx);
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    /// Starts loading `launch` into the existing Reader (a root rebind).
    pub fn start_loading(&self, launch: Launch, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.start_loading(launch.opts(), window, cx)
        });
    }

    pub fn document_ready(&self, cx: &App) -> bool {
        self.entity.read(cx).document_ready()
    }

    pub fn vault_root(&self, cx: &App) -> PathBuf {
        self.entity.read(cx).vault_root.clone()
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    /// The navigation history and its position.
    pub fn navigation(&self, cx: &App) -> (Vec<String>, usize) {
        let navigation = &self.entity.read(cx).pane.navigation;
        (
            navigation.history.paths().to_vec(),
            navigation.history.index(),
        )
    }

    /// The Read document view's identity.
    pub fn content_id(&self, cx: &App) -> EntityId {
        self.entity.read(cx).pane.content.entity_id()
    }

    pub fn file_preview_is_none(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.file_preview.is_none()
    }

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |reader, cx| reader.toggle_source(window, cx));
    }

    pub fn editing_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .map(|editing| editing.input().clone())
    }

    pub fn source_is_dirty(&self, cx: &App) -> bool {
        self.entity.read(cx).source_is_dirty(cx)
    }

    /// Reveals `rel` in the Tree, puts the Tree cursor on it and focuses the Tree.
    pub fn select_in_tree(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.reveal_in_tree(rel, window, cx);
            reader.tree.cursor = Some(rel.into());
            reader.tree_focus.focus(window, cx);
            cx.notify();
        });
    }

    /// Moves only the Tree cursor, without a new preview selection.
    pub fn set_tree_cursor(&self, rel: &str, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.tree.cursor = Some(rel.into());
            cx.notify();
        });
    }

    pub fn tree_cursor(&self, cx: &App) -> Option<String> {
        self.entity.read(cx).tree.cursor.clone()
    }

    pub fn tree_focused(&self, window: &Window, cx: &App) -> bool {
        self.entity.read(cx).tree_focus.is_focused(window)
    }

    pub fn tree_preview_open(&self, cx: &App) -> bool {
        self.entity.read(cx).tree_preview.is_open()
    }

    /// The Tree-owned preview: its relative path and entity.
    pub fn tree_preview(&self, cx: &App) -> Option<(String, Entity<Preview>)> {
        self.entity.read(cx).tree_preview.preview.clone()
    }
}

/// Tree keyboard dispatch tests (#4000), formerly `keyboard_tests.rs`.
type NativeQuickLookPresenter = std::rc::Rc<dyn Fn(&std::path::Path) -> anyhow::Result<bool>>;

#[derive(Clone)]
pub struct TreeKeyboardReader {
    entity: Entity<Reader>,
}

impl TreeKeyboardReader {
    pub fn mount<'a>(
        cx: &'a mut TestAppContext,
        directory: &std::path::Path,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.update(|cx| {
            crate::reader_features::test_init(cx);
            crate::bind_keys(cx);
        });
        let root = directory.join("vault");
        std::fs::create_dir_all(root.join("Folder")).unwrap();
        for (name, text) in [
            ("Start.md", "# Start"),
            ("Folder/@index.md", "# Folder"),
            ("Folder/Child.md", "# Child"),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-core/tests/fixtures/viewers/images");
        std::fs::copy(fixtures.join("bitmap.bmp"), root.join("Alpha.bmp")).unwrap();
        std::fs::copy(fixtures.join("photo.jpg"), root.join("Beta.jpg")).unwrap();
        std::fs::write(root.join("Unknown.bin"), [0, 1, 2]).unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Start.md".into()),
                        index_dir: Some(directory.join("index")),
                        session_directory: Some(directory.join("state")),
                        panel_settings_override: Some(directory.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(860.)));
        visual.run_until_parked();
        (
            Self {
                entity: reader.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    pub fn focus_reader(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.focus_handle.focus(window, cx));
    }

    pub fn focus_tree_path(&self, path: &str, visual: &mut VisualTestContext) {
        let path = path.to_owned();
        self.entity.update_in(visual, |r, window, cx| {
            r.reveal_in_tree(&path, window, cx);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("sidebar-tree-body").is_some());
        self.entity.update_in(visual, |r, window, _| {
            assert_eq!(r.tree.cursor.as_deref(), Some(path.as_str()));
            assert!(r.tree_focus.is_focused(window));
        });
    }

    pub fn teardown(self, visual: &mut VisualTestContext, directory: tempfile::TempDir) {
        drop(self);
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
        directory.close().unwrap();
    }

    pub fn tree_cursor(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, _| r.tree.cursor.clone())
    }

    pub fn tree_focused(&self, window: &Window, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.tree_focus.is_focused(window))
    }

    pub fn tree_focused_app(&self, window: &Window, cx: &App) -> bool {
        self.entity.read(cx).tree_focus.is_focused(window)
    }

    pub fn tree_preview_open_app(&self, cx: &App) -> bool {
        self.entity.read(cx).tree_preview.is_open()
    }

    pub fn current_rel_app(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    pub fn file_preview_none_app(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.file_preview.is_none()
    }

    pub fn navigation_history_app(&self, cx: &App) -> Vec<String> {
        self.entity
            .read(cx)
            .pane
            .navigation
            .history
            .paths()
            .to_vec()
    }

    pub fn notifications_empty_app(&self, window: &mut Window, cx: &mut App) -> bool {
        use gpui_component::WindowExt as _;
        window.notifications(cx).is_empty()
    }

    pub fn current_rel(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.pane.current_rel.clone())
    }

    pub fn file_preview_none(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.pane.file_preview.is_none())
    }

    pub fn selected_file(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.selected_file().to_owned())
    }

    pub fn preview_is_image(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.pane.file_preview.as_ref().unwrap().image)
    }

    pub fn preview_is_not_image(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| !r.pane.file_preview.as_ref().unwrap().image)
    }

    pub fn renaming_active(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.renaming.is_some())
    }

    pub fn notifications_empty(&self, _window: &Window, visual: &mut VisualTestContext) -> bool {
        visual.update(|window, cx| self.notifications_empty_app(window, cx))
    }

    pub fn folder_collapsed(&self, folder: &str, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            !r.tree
                .rows
                .iter()
                .find(|row| row.path == folder)
                .unwrap()
                .expanded
        })
    }

    pub fn set_native_presenter(
        &self,
        visual: &mut VisualTestContext,
        presenter: NativeQuickLookPresenter,
    ) {
        self.entity.update(visual, |r, _| {
            r.tree_preview.native_presenter = Some(presenter);
        });
    }

    pub fn navigation_history(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |r, _| r.pane.navigation.history.paths().to_vec())
    }

    pub fn tree_preview_open(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.tree_preview.is_open())
    }

    pub fn tree_preview_path(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity.read_with(visual, |r, _| {
            r.tree_preview
                .preview
                .as_ref()
                .map(|preview| preview.0.clone())
        })
    }
}
