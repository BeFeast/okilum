//! Fixture entry points for `tests/reader.rs` (`reader_shortcuts`) (#4082, epic #3241).
//! Compiled only into the `reader-test-support` library; the shortcut
//! catalog, the Reader keymap installers and `Reader` stay private to the app
//! and are reached through the helpers below. Action types and key constants
//! that live in public split crates are re-exported under the module paths the
//! former in-app suite used.
//!
//! `test_init` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suite.
use crate::{reader_features, reader_history, reader_window_state, Reader};
use gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::{input::InputState, Root};
use std::path::PathBuf;

pub use gpui::{Action, KeyContext, SharedString};
pub use okilum_shell_kit::actions::{CopyFileContent, FindNext, OPEN_IN_TERMINAL_KEY_WINDOWS};
pub use okilum_shell_kit::reader_actions::{
    CopyFilePath, CopyFileWikilink, NewNote, NewUntitled, OpenFileDefault, OpenVaultDashboard,
    QuickLookFile, RevealFile, ToggleBacklinks, COPY_AS_JIRA_KEY, COPY_WITH_FORMATTING_KEY,
    OPEN_VAULT_DASHBOARD_KEY, PASTE_FROM_JIRA_KEY, REVEAL_FILE_KEY_WINDOWS,
};
pub use okilum_shell_platform::platform::labels::Os;
pub use okilum_shell_platform::{note_paste, reader_welcome};
pub use okilum_shell_project::project_terminal;
pub use okilum_shell_text::reader_shortcuts::{
    formatted_keys, hint, keys_for, shortcut, Group, Row,
};
pub use okilum_shell_viewers::reader_code_file;

pub mod reader_read_menu {
    pub use crate::reader_read_menu::{CopyAsJira, CopyAsMarkdown};
    pub const COPY_MARKDOWN_KEY: &str = crate::reader_read_menu::COPY_MARKDOWN_KEY;
}

pub mod reader_open {
    pub const NEW_SCRATCH_KEY: &str = crate::reader_open::NEW_SCRATCH_KEY;

    pub fn install(cx: &mut gpui::App) {
        crate::reader_open::install(cx);
    }

    pub fn file_menu() -> gpui::Menu {
        crate::reader_open::file_menu()
    }
}

pub mod reader_settings {
    pub fn install(cx: &mut gpui::App) {
        crate::reader_settings::install(cx);
    }
}

pub mod reader_editor {
    pub use okilum_shell_kit::actions::{FormatCode, RepairCode, ValidateCode};

    pub mod format {
        pub use okilum_shell_text::reader_editor_format::Paragraph;
    }
}

/// Installs test globals and the app's unit-test Reader defaults.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
    cx.set_global(reader_window_state::UnitTestDefaults);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Every binder of the app, in startup order, then those a view installs when
/// it first opens (#4333).
pub fn install_every_binder(cx: &mut App) {
    crate::bind_keys(cx);
    crate::reader_open::install(cx);
    crate::reader_settings::install(cx);
    crate::reader_feedback::install(cx);
    #[cfg(all(unix, feature = "brain"))]
    {
        crate::brain::bind_keys(cx);
        crate::brain::app_quit::install_without_menus(cx);
    }
    #[cfg(not(all(unix, feature = "brain")))]
    crate::reader_app_menu::install_without_menus(cx);
    crate::reader_editor::fixture::bind_editor_keys(cx);
    okilum_shell_kit::projects_picker::init(cx);
    okilum_shell_kit::command_menu::bind_keys(cx);
}

pub fn set_test_session_directory(dir: PathBuf, cx: &mut App) {
    cx.set_global(reader_history::TestSessionDirectory(dir));
}

/// One shortcut sheet catalog entry.
pub struct Entry {
    pub action: &'static str,
    pub label: &'static str,
    pub group: Group,
    pub default_binding: bool,
}

/// The shortcut sheet catalog, in sheet order.
pub fn catalog() -> Vec<Entry> {
    super::catalog()
        .into_iter()
        .map(|entry| Entry {
            action: entry.action,
            label: entry.label,
            group: entry.group,
            default_binding: entry.default_binding,
        })
        .collect()
}

/// Sheet rows for `keymap` on `os`.
pub fn rows(keymap: &gpui::Keymap, os: Os) -> Vec<Row> {
    super::rows(keymap, os)
}

/// Launch options used by the shortcut sheet test; every other `Opts` field
/// keeps its default.
#[derive(Default, Clone)]
pub struct Opts {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub index_dir: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
}

/// Handle around a private `Reader` entity for the shortcut sheet test.
pub struct ShortcutReader {
    entity: Entity<Reader>,
}

impl ShortcutReader {
    pub fn open(opts: Opts, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    crate::Opts {
                        vault: opts.vault,
                        note: opts.note,
                        index_dir: opts.index_dir,
                        panel_settings_override: opts.panel_settings_override,
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        (
            Self {
                entity: reader.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        let focus = self.entity.read(cx).focus_handle.clone();
        focus.focus(window, cx);
    }

    pub fn sheet_open(&self, cx: &App) -> bool {
        self.entity.read(cx).shortcut_sheet.open
    }

    pub fn sheet_input(&self, cx: &App) -> Entity<InputState> {
        self.entity.read(cx).shortcut_sheet.input.clone()
    }
}
