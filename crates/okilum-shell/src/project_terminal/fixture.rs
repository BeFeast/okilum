//! Fixture entry points for `tests/reader.rs` (`project_terminal`) (#3999, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays
//! private to the app and is reached through `ProjectTerminalReader`.
use crate::*;
use gpui::{TestAppContext, VisualTestContext};

pub use okilum_shell_project::project_terminal::{
    command, excluded, folder_for, folder_launch, initial_for_project, open_project, process,
    setting_file, Launches, OpenInTerminal, OpenTerminal,
};
pub use okilum_shell_viewers::reader_files::{FileAction, LinkScope, TERMINAL_LABEL};

pub const OPEN_IN_TERMINAL_KEY: &str = crate::OPEN_IN_TERMINAL_KEY;

pub fn row_items(
    root: &Path,
    rel: &str,
    scope: LinkScope,
) -> Vec<gpui_component::menu::PopupMenuItem> {
    crate::reader_files::row_items(root, rel, scope)
}

pub fn run_file_action(
    action: FileAction,
    root: &Path,
    rel: &str,
    window: &mut Window,
    cx: &mut App,
) {
    crate::reader_files::run(action, root, rel, window, cx);
}

pub fn open_in_terminal_shortcut_count(keymap: &gpui::Keymap) -> usize {
    let rows = reader_shortcuts::rows(keymap, platform::labels::Os::CURRENT);
    rows.iter()
        .find(|row| row.label == TERMINAL_LABEL)
        .expect("Open in terminal is in the shortcut catalog")
        .keys
        .len()
}

pub fn has_open_in_terminal_shortcuts(cx: &App) -> bool {
    !reader_shortcuts::all_shortcuts(&OpenInTerminal, cx).is_empty()
}

pub fn test_init_and_bind_keys(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

pub fn toggle_inline_code_action_name() -> &'static str {
    reader_editor::format::ToggleInlineCode::name_for_type()
}

pub fn open_terminal_shortcut_count(keymap: &gpui::Keymap) -> usize {
    let rows = reader_shortcuts::rows(keymap, platform::labels::Os::CURRENT);
    rows.iter()
        .find(|row| row.label == "Open terminal")
        .unwrap()
        .keys
        .len()
}

pub fn has_open_terminal_shortcuts(cx: &App) -> bool {
    !reader_shortcuts::all_shortcuts(&OpenTerminal, cx).is_empty()
}

#[derive(Clone)]
pub struct ProjectTerminalReader {
    entity: Entity<Reader>,
}

impl ProjectTerminalReader {
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        index_dir: PathBuf,
        session_directory: PathBuf,
        panel_settings_override: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        let note = note.to_owned();
        cx.update(|cx| {
            test_init_and_bind_keys(cx);
            cx.set_global(Launches::default());
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note),
                        index_dir: Some(index_dir),
                        session_directory: Some(session_directory),
                        panel_settings_override: Some(panel_settings_override),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        visual.run_until_parked();
        (
            Self {
                entity: reader.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn set_active_project_and_focus(&self, root: &Path, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |this, cx| {
            this.project_navigation.active =
                Some(okilum_t3::projects::Project::read(root).unwrap());
            this.focus_handle.focus(window, cx);
        });
    }

    pub fn open_quick_open_with_query(&self, query: &str, window: &mut Window, cx: &mut App) {
        let query = query.to_owned();
        self.entity.update(cx, |this, cx| {
            this.open_quick_open(false, window, cx);
            this.quick_open
                .input
                .update(cx, |input, cx| input.set_value(query, window, cx));
            this.refresh_quick_open(cx);
        });
    }

    pub fn palette_has_terminal_entries(&self, cx: &App) -> (bool, bool) {
        let items = self.entity.read(cx).palette_items();
        let has_open = items
            .iter()
            .any(|(_, item)| matches!(item, quick_open::PaletteItem::OpenTerminal));
        let has_settings = items
            .iter()
            .any(|(_, item)| matches!(item, quick_open::PaletteItem::TerminalSettings));
        (has_open, has_settings)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |this, cx| {
            window.focus(&this.focus_handle, cx);
        });
    }

    pub fn open_palette_terminal_item(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |this, cx| {
            let ix = this
                .palette_items()
                .iter()
                .position(|(_, item)| matches!(item, quick_open::PaletteItem::OpenTerminal))
                .unwrap();
            this.open_palette_item(ix, window, cx);
        });
    }

    pub fn open_palette_open_in_terminal(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |this, cx| {
            let ix = this
                .palette_items()
                .iter()
                .position(|(_, item)| matches!(item, quick_open::PaletteItem::OpenInTerminal))
                .expect("palette lists Open in terminal");
            this.open_palette_item(ix, window, cx);
        });
    }
}
