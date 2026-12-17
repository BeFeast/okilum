//! Fixture entry points for `tests/reader_tree_preview.rs` (#3988, epic #3241).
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
        (navigation.history.clone(), navigation.history_ix)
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
