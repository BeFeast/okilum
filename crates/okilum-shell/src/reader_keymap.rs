//! App wiring and Settings UI for user key bindings.
use super::*;
use okilum_shell_platform::reader_keymap as keymap;

pub(crate) mod panel;
pub(crate) use panel::KeyboardSettings;
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

use keymap::Hooks;
pub(crate) use keymap::{default_path, is_recording, stop_recording, Prepared};

const HOOKS: Hooks = Hooks {
    action_label: reader_shortcuts::action_label,
    #[cfg(all(unix, feature = "brain"))]
    update_menus: brain::app_quit::set_menus,
    #[cfg(not(all(unix, feature = "brain")))]
    update_menus: reader_app_menu::set_menus,
};

pub(crate) fn install_prepared(prepared: Prepared, update_menus: bool, cx: &mut App) {
    keymap::install_prepared(prepared, update_menus, HOOKS, cx);
}

fn install_at(path: Option<PathBuf>, cx: &mut App) {
    keymap::install_at(path, HOOKS, cx);
}
