//! Hyprland New draft binding (#3473); the logic lives in
//! `crate::draft_shortcut_hyprland`.
use super::*;
use crate::{draft_shortcut_hyprland as imp, draft_shortcut_launcher::launch_command};

pub(super) use imp::{detected, installed};
pub use imp::{owned_for_uninstall, remove_for_uninstall};

pub(super) fn set(shortcut: Option<Shortcut>, state: &Path) -> anyhow::Result<()> {
    imp::set(shortcut.map(Shortcut::hyprland), launch_command, state)
}

pub(super) fn refresh(state: &Path) -> anyhow::Result<()> {
    imp::refresh(launch_command, state)
}
