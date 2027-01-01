//! Fixture entry points for `tests/reader.rs` (`reader_settings`) (#4005, epic #3241).
//! Compiled only into the `reader-test-support` library; Settings and Reader
//! internals stay private to the app and are reached through the helpers below.
use super::*;
use gpui::{AnyWindowHandle, Entity, EntityId, TestAppContext, VisualTestContext, WindowHandle};
use gpui_component::color_picker::ColorPickerState;

pub use super::CloseSettings;
pub use okilum_shell_kit::appearance::AppearancePreference;
pub use okilum_shell_kit::brand;
pub use okilum_shell_kit::reader_features::Feature;
pub use okilum_shell_kit::reader_history;
pub use okilum_shell_kit::reader_layout::READER_MAX_WIDTH;
pub use okilum_shell_kit::reader_settings::{
    log_sources_heading, navigation_label_width, vault_color_swatch_choices, Section,
};
#[cfg(target_os = "macos")]
pub use okilum_shell_kit::settings_caption as caption;
pub use okilum_shell_platform::{reader_confirm, reader_owned_windows};

#[derive(Clone)]
pub struct ReaderHandle(Entity<Reader>);

#[derive(Clone)]
pub struct SettingsHandle(Entity<Settings>);

#[derive(Default)]
pub struct ReaderOpts {
    pub vault: Option<PathBuf>,
    pub open_path: Option<PathBuf>,
    pub note: Option<String>,
    pub single_file: bool,
    pub session_directory: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
}

impl From<ReaderOpts> for Opts {
    fn from(o: ReaderOpts) -> Self {
        Self {
            vault: o.vault,
            open_path: o.open_path,
            note: o.note,
            single_file: o.single_file,
            session_directory: o.session_directory,
            index_dir: o.index_dir,
            panel_settings_override: o.panel_settings_override,
            ..Default::default()
        }
    }
}

pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

pub fn install(cx: &mut App) {
    super::install(cx);
}

pub fn show(cx: &mut App) {
    super::show(None, cx);
}

pub fn show_about(cx: &mut App) {
    super::show_about(cx);
}

pub fn show_updates(cx: &mut App) {
    super::show_updates(cx);
}

pub fn show_vault(cx: &mut App) {
    super::show_vault(None, cx);
}

pub fn show_t3(cx: &mut App) {
    super::show_t3(cx);
}

pub fn about_show_about(window: &mut Window, cx: &mut App) {
    crate::about::show_about(window, cx);
}

pub fn about_show_from_menu(cx: &mut App) {
    crate::about::show_from_menu(cx);
}

pub fn appearance_label(cx: &App) -> &'static str {
    crate::appearance_label(cx)
}

pub fn version_info_report() -> String {
    crate::version_info::report()
}

pub fn features_install(dir: &Path, cx: &mut App) {
    okilum_shell_kit::reader_features::install(dir, cx);
}

pub fn feature_enabled(feature: Feature, cx: &App) -> bool {
    reader_features::enabled(feature, cx)
}

pub fn set_feature_enabled(feature: Feature, enabled: bool, cx: &mut App) {
    reader_features::set_enabled(feature, enabled, cx);
}

pub mod ui_state {
    use super::*;

    pub fn install(dir: &Path, cx: &mut App) {
        reader_ui_state::install(dir, cx);
    }

    pub fn installed(cx: &App) -> bool {
        reader_ui_state::installed(cx)
    }

    pub fn flush(cx: &mut App) {
        reader_ui_state::flush(cx);
    }

    pub fn tree_note_titles(cx: &App) -> bool {
        reader_ui_state::tree_note_titles(cx)
    }

    pub fn toolbar_labels(cx: &App) -> bool {
        reader_ui_state::toolbar_labels(cx)
    }

    pub fn ui_zoom_step(cx: &App) -> u32 {
        reader_ui_state::ui_zoom_step(cx)
    }

    pub fn reading_width(cx: &App) -> f32 {
        reader_ui_state::reading_width(cx)
    }

    pub fn set_reading_width(width: f32, cx: &mut App) {
        reader_ui_state::set_reading_width(width, cx);
    }

    pub fn font_size(cx: &App) -> f32 {
        reader_ui_state::font_size(cx)
    }

    pub fn set_settings_section(key: &str, cx: &mut App) {
        reader_ui_state::set_settings_section(key, cx);
    }

    pub fn vault_color(root: &Path, cx: &App) -> Option<brand::VaultColor> {
        reader_ui_state::vault_color(root, cx)
    }
}

pub fn reminder_settings_load(state: &Path, root: &Path) -> (String, time::Time) {
    let prefs = reader_reminder_settings::load(state, root);
    (prefs.note, prefs.notify_at)
}

pub fn window_options(owner: Option<AnyWindowHandle>, cx: &mut App) -> WindowOptions {
    super::window_options(owner, cx)
}

pub fn reader_open_window_options(cx: &App) -> WindowOptions {
    crate::reader_open::window_options(cx)
}

pub fn theme_action_vault(cx: &App) -> Option<PathBuf> {
    cx.global::<theme_picker::ThemeActionVault>().0.clone()
}

pub fn sync_appearance(window: &mut Window, cx: &mut App) {
    crate::sync_appearance(window, cx);
}

pub fn set_theme(theme: brand::ThemeId, vault: Option<&Path>, window: &mut Window, cx: &mut App) {
    crate::set_theme(theme, vault, window, cx);
}

pub fn load_appearance(cx: &App) -> (AppearancePreference, brand::ThemeChoice) {
    crate::load_appearance(cx)
}

pub fn new_theme_picker(
    vault: Option<PathBuf>,
    cx: &mut gpui::Context<okilum_shell_kit::theme_picker::ThemePicker>,
) -> okilum_shell_kit::theme_picker::ThemePicker {
    okilum_shell_kit::theme_picker::ThemePicker::new(vault, crate::set_theme, cx)
}

#[cfg(target_os = "linux")]
pub fn record_closes_with_drawn_controls(state: &Path, cx: &mut App) {
    reader_diagnostics::record_closes_with_drawn_controls(state, cx);
}

#[cfg(target_os = "linux")]
pub fn logged_window_closed_origin(state: &Path, id: WindowId) -> Option<String> {
    let id = format!("{id:?}");
    reader_diagnostics::logged(state, "window_closed")
        .into_iter()
        .find(|event| event["details"]["window"] == id.as_str())
        .map(|event| event["details"]["origin"].as_str().unwrap().to_owned())
}

#[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
pub fn updater_channel() -> &'static str {
    crate::updater::channel()
}

pub fn settings_window_handle(cx: &App) -> WindowHandle<Root> {
    cx.global::<SettingsWindow>().0.unwrap()
}

pub fn clear_settings_window(cx: &mut App) {
    cx.set_global(SettingsWindow(None));
}

pub fn settings_from_root(root: &Root) -> SettingsHandle {
    SettingsHandle(root.view().clone().downcast::<Settings>().unwrap())
}

pub fn add_bare_settings_window(cx: &mut TestAppContext) -> AnyWindowHandle {
    cx.add_window(|_, cx| Settings::new(None, cx)).into()
}

pub fn add_settings_window(
    reader: Option<&ReaderHandle>,
    section: Option<Section>,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, SettingsHandle) {
    let weak = reader.map(|r| r.0.downgrade());
    let mut settings = None;
    let handle = cx.add_window(|window, cx| {
        let view = cx.new(|cx| {
            let mut s = Settings::new(weak, cx);
            if let Some(section) = section {
                s.section = section;
            }
            s
        });
        settings = Some(SettingsHandle(view.clone()));
        Root::new(view, window, cx)
    });
    (handle, settings.unwrap())
}

pub fn add_settings_window_view<'a>(
    reader: Option<&ReaderHandle>,
    section: Option<Section>,
    cx: &'a mut TestAppContext,
) -> (SettingsHandle, &'a mut VisualTestContext) {
    let weak = reader.map(|r| r.0.downgrade());
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut s = Settings::new(weak, cx);
            if let Some(section) = section {
                s.section = section;
            }
            s
        });
        Root::new(view, window, cx)
    });
    let settings = root.read_with(visual, |root, _| settings_from_root(root));
    (settings, visual)
}

#[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
pub fn add_settings_preview_updates_view(
    cx: &mut TestAppContext,
) -> (SettingsHandle, &mut VisualTestContext) {
    let (root, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let mut s = Settings::new(None, cx);
            s.section = Section::About;
            s.preview_beta = Some(false);
            s
        });
        Root::new(view, window, cx)
    });
    let settings = root.read_with(visual, |root, _| settings_from_root(root));
    (settings, visual)
}

pub fn new_settings_section(cx: &mut App) -> Section {
    let settings = cx.new(|cx| Settings::new(None, cx));
    settings.read(cx).section
}

impl SettingsHandle {
    pub fn section(&self, cx: &App) -> Section {
        self.0.read(cx).section
    }

    pub fn set_section(&self, section: Section, cx: &mut App) {
        self.0.update(cx, |s, cx| {
            s.section = section;
            cx.notify();
        });
    }

    pub fn select_section(&self, section: Section, cx: &mut App) {
        self.0.update(cx, |s, cx| s.select_section(section, cx));
    }

    pub fn set_reader(&self, reader: Option<&ReaderHandle>, cx: &mut App) {
        let weak = reader.map(|r| r.0.downgrade());
        self.0.update(cx, |s, cx| s.set_reader(weak, cx));
    }

    pub fn has_reader(&self, cx: &App) -> bool {
        self.0
            .read(cx)
            .reader
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
    }

    pub fn reader_entity_id(&self, cx: &App) -> Option<EntityId> {
        self.0
            .read(cx)
            .reader
            .as_ref()
            .map(|reader| reader.entity_id())
    }

    pub fn has_vault(&self, cx: &App) -> bool {
        self.0.read(cx).vault(cx).is_some()
    }

    pub fn t3_origin_value(&self, cx: &App) -> Option<String> {
        self.0
            .read(cx)
            .t3
            .as_ref()
            .map(|t3| t3.read(cx).origin_value(cx))
    }

    #[cfg(any(unix, windows))]
    pub fn template_missing(&self, cx: &App) -> bool {
        self.0.read(cx).templates.missing()
    }

    pub fn vault_color_rejected(&self, cx: &App) -> bool {
        self.0
            .read(cx)
            .vault_color
            .as_ref()
            .is_some_and(|colors| colors.read(cx).rejected())
    }

    fn vault_color(&self, cx: &App) -> Entity<VaultColorSettings> {
        self.0.read(cx).vault_color.clone().unwrap()
    }

    pub fn vault_color_input_value(&self, cx: &App) -> String {
        self.vault_color(cx)
            .read(cx)
            .input()
            .read(cx)
            .value()
            .to_string()
    }

    pub fn vault_color_picker(&self, cx: &App) -> Entity<ColorPickerState> {
        self.vault_color(cx).read(cx).picker().clone()
    }

    #[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
    pub fn preview_channel(&self, cx: &App) -> Option<bool> {
        self.0.read(cx).preview_channel()
    }
}

pub fn add_reader_window(
    opts: ReaderOpts,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, ReaderHandle) {
    let mut reader = None;
    let handle = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Reader::new(opts.into(), window, cx));
        reader = Some(ReaderHandle(view.clone()));
        Root::new(view, window, cx)
    });
    (handle, reader.unwrap())
}

pub fn add_reader_window_view(
    opts: ReaderOpts,
    cx: &mut TestAppContext,
) -> (ReaderHandle, &mut VisualTestContext) {
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| Reader::new(opts.into(), window, cx));
        reader = Some(ReaderHandle(view.clone()));
        Root::new(view, window, cx)
    });
    (reader.unwrap(), visual)
}

pub fn add_reader_with_active_project(
    project: okilum_t3::projects::Project,
    cx: &mut TestAppContext,
) -> &mut VisualTestContext {
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            let mut reader = Reader::new(Opts::default(), window, cx);
            reader.project_navigation.active = Some(project);
            reader
        });
        window.activate_window();
        Root::new(reader, window, cx)
    });
    visual
}

pub fn new_reader_in_window(opts: ReaderOpts, window: &mut Window, cx: &mut App) -> ReaderHandle {
    ReaderHandle(cx.new(|cx| Reader::new(opts.into(), window, cx)))
}

pub fn new_synthetic_reader_no_sidebar(
    vault: PathBuf,
    window: &mut Window,
    cx: &mut App,
) -> ReaderHandle {
    ReaderHandle(cx.new(|cx| {
        let mut reader = Reader::new(Opts::default(), window, cx);
        reader.vault_root = vault;
        reader.sidebar_path = None;
        reader
    }))
}

pub struct TreeRenameCheck {
    pub single_file: bool,
    pub vault_index_path: Option<String>,
    pub tree_has_index: bool,
    pub tree_labels: Vec<String>,
    pub current_rel: String,
    pub current_title: String,
    pub first_outline_text: String,
    pub z_label: String,
    pub has_z_backlink_title: bool,
    pub cursor_after_focus: Option<String>,
    pub rename_path: String,
    pub rename_value: String,
    pub vault_root: PathBuf,
}

impl ReaderHandle {
    pub fn entity_id(&self) -> EntityId {
        self.0.entity_id()
    }

    pub fn open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.0
            .update(cx, |reader, cx| reader.open_note(rel, None, window, cx));
    }

    pub fn check_tree_and_rename(&self, window: &mut Window, cx: &mut App) -> TreeRenameCheck {
        self.0.update(cx, |reader, cx| {
            let single_file = reader.single_file;
            let vault_index_path = reader.vault_index_path();
            let tree_has_index = reader.tree.rows.iter().any(|row| row.path == "@index.md");
            let tree_labels = reader.tree.rows.iter().map(|r| r.label.clone()).collect();
            let current_rel = reader.pane.current_rel.clone();
            let current_title = reader.pane.current_title.clone();
            let first_outline_text = reader.pane.outline[0].text.clone();
            let z_label = reader.note_label("z.md");
            let has_z_backlink_title = reader.backlink_titles.contains_key("z.md");
            reader.focus_current_folder(window, cx);
            let cursor_after_focus = reader.tree.cursor.clone();
            reader.begin_rename("z.md".into(), window, cx);
            let (rename_path, rename_value) = {
                let rename = reader
                    .renaming
                    .as_ref()
                    .expect("rename targets the real file");
                (
                    rename.path.clone(),
                    rename.input.read(cx).value().to_string(),
                )
            };
            reader.cancel_rename(window, cx);
            let vault_root = reader.vault_root.clone();
            TreeRenameCheck {
                single_file,
                vault_index_path,
                tree_has_index,
                tree_labels,
                current_rel,
                current_title,
                first_outline_text,
                z_label,
                has_z_backlink_title,
                cursor_after_focus,
                rename_path,
                rename_value,
                vault_root,
            }
        })
    }

    pub fn reminder_note(&self, cx: &App) -> String {
        self.0.read(cx).reminder_prefs.note.clone()
    }

    pub fn reminder_notify_at(&self, cx: &App) -> time::Time {
        self.0.read(cx).reminder_prefs.notify_at
    }

    pub fn set_reminder_note(&self, note: &str, cx: &mut App) {
        self.0.update(cx, |r, cx| {
            let mut prefs = r.reminder_prefs.clone();
            prefs.note = note.into();
            r.set_reminder_prefs(prefs, cx);
        });
    }

    pub fn follow_moved_reminder_note(&self, from: &str, to: &str, cx: &mut App) {
        self.0
            .update(cx, |r, cx| r.follow_moved_reminder_note(from, to, cx));
    }

    pub fn reapply_reminder_prefs_clears_error(&self, cx: &mut App) -> bool {
        self.0.update(cx, |reader, cx| {
            reader.reminder_prefs_error = Some("Choose a Markdown note inside this vault.".into());
            let same = reader.reminder_prefs.clone();
            reader.set_reminder_prefs(same, cx);
            reader.reminder_prefs_error.is_none()
        })
    }

    pub fn set_vault_root(&self, vault: PathBuf, cx: &mut App) {
        self.0.update(cx, |reader, cx| {
            reader.vault_root = vault;
            cx.notify();
        });
    }

    pub fn open_notes_panel_for_vault(&self, vault: PathBuf, cx: &mut App) {
        self.0.update(cx, |v, cx| {
            v.loading = None;
            v.vault_root = vault;
            v.panels.open(reader_layout::Panel::Notes);
            cx.notify();
        });
    }

    pub fn show_hidden_state(&self, cx: &App) -> (bool, bool) {
        let reader = self.0.read(cx);
        (reader.sidebar.show_hidden, reader.tree.show_hidden())
    }

    pub fn check_stignore(&self, window: &mut Window, cx: &mut App) {
        self.0
            .update(cx, |reader, cx| reader.check_stignore(window, cx));
    }
}
