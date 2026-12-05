//! Hyprland New draft binding (#3473); the logic lives in
//! `okilum_shell_platform::draft_shortcut_hyprland`.
use super::*;
use okilum_shell_platform::draft_shortcut_hyprland as imp;

pub(crate) use imp::{
    detected, owned_for_uninstall, reload_is_pending, remove_for_uninstall, rollback_incomplete,
};

fn key(shortcut: Shortcut) -> imp::Shortcut {
    imp::Shortcut {
        control: shortcut.control,
        alt: shortcut.alt,
        shift: shortcut.shift,
        super_key: shortcut.super_key,
        key: shortcut.key,
    }
}

/// The key of the binding Okilum installed, when there is one.
pub(super) fn installed() -> Option<Shortcut> {
    imp::installed().map(|key| Shortcut {
        control: key.control,
        alt: key.alt,
        shift: key.shift,
        super_key: key.super_key,
        key: key.key,
    })
}

fn launch_command() -> anyhow::Result<String> {
    Ok(format!(
        "{} --new-draft",
        shell_words::quote(&super::linux::executable()?)
    ))
}

/// Okilum's "reload pending" record, beside `draft-shortcut.json` (`state`):
/// a rewritten binding Hyprland has not been seen to reload.
fn pending(state: &Path) -> PathBuf {
    state.with_file_name("draft-shortcut-hyprland-reload-pending")
}

pub(super) fn set(shortcut: Option<Shortcut>, state: &Path) -> anyhow::Result<()> {
    imp::set(shortcut.map(key), launch_command, &pending(state))
}

pub(super) fn refresh(state: &Path) -> anyhow::Result<()> {
    imp::refresh(launch_command, &pending(state))
}
