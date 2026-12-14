//! Hyprland New draft binding (#3473); the logic lives in
//! `okilum_shell_platform::draft_shortcut_hyprland`.
use super::*;
use okilum_shell_platform::draft_shortcut_hyprland as imp;

pub(crate) use imp::{detected, installed, owned_for_uninstall, remove_for_uninstall};

fn launch_command() -> anyhow::Result<String> {
    Ok(format!(
        "{} --new-draft",
        shell_words::quote(&super::linux::executable()?)
    ))
}

pub(super) fn set(shortcut: Option<Shortcut>, state: &Path) -> anyhow::Result<()> {
    imp::set(shortcut.map(Shortcut::hyprland), launch_command, state)
}

pub(super) fn refresh(state: &Path) -> anyhow::Result<()> {
    imp::refresh(launch_command, state)
}
