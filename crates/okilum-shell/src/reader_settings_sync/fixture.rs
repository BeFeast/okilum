//! Fixture entry points for the Sync settings integration harness
//! (`tests/reader.rs` (`reader_settings_sync`), #3981, epic #3241). Compiled only into the
//! `reader-test-support` library on Unix; `Reader` and app globals stay private
//! and are reached through the functions below.
use crate::{
    reader_diagnostics, reader_features, reader_history, reader_layout, reader_open,
    reader_settings, reader_startup, reader_ui_state, vault_name, Opts, Reader,
};
use gpui::{AnyWindowHandle, App, AppContext, Context, Entity, Window};
use gpui_component::Root;
use std::path::{Path, PathBuf};

/// Installs the app's test globals, as the Sync settings unit tests did.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
}

/// Installs the app's key bindings.
pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Installs the feature registry backed by `directory`.
pub fn install_features(directory: &Path, cx: &mut App) {
    okilum_shell_kit::reader_features::install(directory, cx);
}

/// Whether Sync is enabled in the app feature registry.
pub fn sync_enabled(cx: &App) -> bool {
    reader_features::enabled(reader_features::Feature::Sync, cx)
}

/// Whether Agents is enabled in the app feature registry.
pub fn agents_enabled(cx: &App) -> bool {
    reader_features::enabled(reader_features::Feature::Agents, cx)
}

/// Whether Second Brain is enabled in the app feature registry.
pub fn second_brain_enabled(cx: &App) -> bool {
    reader_features::enabled(reader_features::Feature::SecondBrain, cx)
}

/// Sets whether Sync is enabled in the app feature registry.
pub fn set_sync_enabled(enabled: bool, cx: &mut App) {
    reader_features::set_enabled(reader_features::Feature::Sync, enabled, cx);
}

/// Last feature persistence error, if any.
pub fn features_error(cx: &App) -> Option<String> {
    okilum_shell_kit::reader_features::error(cx).map(|e| e.to_string())
}

/// Points Readers at a temporary state directory instead of the user's.
pub fn set_session_directory(directory: PathBuf, cx: &mut App) {
    cx.set_global(reader_history::TestSessionDirectory(directory));
}

/// Installs the open-window registry.
pub fn install_open(cx: &mut App) {
    reader_open::install(cx);
}

/// Dispatches deep-link URLs through the app's URL handler.
pub fn dispatch_urls(urls: Vec<String>, cx: &mut App) {
    reader_open::dispatch_urls(urls, cx);
}

/// Whether no Reader windows are currently open.
pub fn readers_empty(cx: &App) -> bool {
    reader_open::readers(cx).is_empty()
}

/// Window handle of the open Reader for `vault`, if any.
pub fn reader_window_of(vault: &Path, cx: &App) -> Option<AnyWindowHandle> {
    reader_open::reader_of(vault, cx)
        .and_then(|weak| weak.upgrade())
        .map(|reader| reader.read(cx).reader_window)
}

/// Installs the Settings window actions and globals.
pub fn install_settings(cx: &mut App) {
    reader_settings::install(cx);
}

/// Opens the Settings window without an owning Reader.
pub fn show_settings(cx: &mut App) {
    reader_settings::show(None, cx);
}

/// Opens the Sync pairing Settings window owned by `window`.
pub fn show_sync_pairing(window: &mut Window, cx: &mut App) {
    reader_settings::show_sync_pairing(window, cx);
}

/// Installs UI state backed by `directory`.
pub fn install_ui_state(directory: &Path, cx: &mut App) {
    reader_ui_state::install(directory, cx);
}

/// Installs a diagnostic launch trace writing to `directory`.
pub fn install_launch_trace(directory: PathBuf, cx: &mut App) {
    let trace = reader_diagnostics::Trace::new(Some(directory), None);
    cx.set_global(reader_diagnostics::LaunchTrace(trace));
}

/// Launches the startup flow with `session_directory` and optional `index_dir`.
pub fn launch_startup(session_directory: PathBuf, index_dir: Option<PathBuf>, cx: &mut App) {
    reader_startup::launch(
        Opts {
            session_directory: Some(session_directory),
            index_dir,
            ..Default::default()
        },
        cx,
    );
}

/// Recent-vault label shown for `vault`.
pub fn recent_label(vault: &Path, cx: &App) -> String {
    okilum_shell_viewers::reader_startup_data::recent_label(vault, cx)
}

/// Display name shown for `vault`.
pub fn vault_name_shown(vault: &Path, cx: &App) -> String {
    vault_name::shown(vault, cx)
}

/// Records synced catalog labels for vaults.
#[cfg(target_os = "linux")]
pub fn vault_name_remember_sync(entries: Vec<(PathBuf, String)>, cx: &mut App) {
    vault_name::remember_sync(entries, cx);
}

/// Sets an explicit display name for `vault`.
#[cfg(target_os = "linux")]
pub fn vault_name_set(vault: &Path, name: &str, cx: &mut App) {
    vault_name::set(vault, name, cx);
}

/// Builds a default Reader window's root view with both side panels closed (#321).
pub fn open_reader_root(window: &mut Window, cx: &mut Context<Root>) -> Root {
    let reader = cx.new(|cx| {
        let mut reader = Reader::new(Opts::default(), window, cx);
        reader.panels = reader_layout::Panels::default();
        reader
    });
    Root::new(reader, window, cx)
}

/// Builds the Share with Sync menu item for the Reader mounted in `window`.
pub fn share_sync_menu_item(window: &mut Window, cx: &App) -> gpui_component::menu::PopupMenuItem {
    let root = window.root::<Root>().flatten().expect("a Reader window");
    let reader: Entity<Reader> = root
        .read(cx)
        .view()
        .clone()
        .downcast::<Reader>()
        .expect("the root view is a Reader");
    reader_settings::share_sync_menu_item(reader.downgrade())
}
