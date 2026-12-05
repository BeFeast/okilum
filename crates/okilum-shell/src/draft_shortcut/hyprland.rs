//! Hyprland New draft binding (#3473); the logic lives in
//! `okilum_shell_platform::draft_shortcut_hyprland`.
use super::*;
use okilum_shell_platform::draft_shortcut_hyprland as imp;

pub(crate) use imp::{detected, owned_for_uninstall, remove_for_uninstall, rollback_incomplete};

fn key(shortcut: Shortcut) -> imp::Shortcut {
    imp::Shortcut {
        control: shortcut.control,
        alt: shortcut.alt,
        shift: shortcut.shift,
        super_key: shortcut.super_key,
        key: shortcut.key,
    }
}

fn launch_command() -> anyhow::Result<String> {
    Ok(format!(
        "{} --new-draft",
        shell_words::quote(&super::linux::executable()?)
    ))
}

pub(super) fn set(shortcut: Option<Shortcut>) -> anyhow::Result<()> {
    imp::set(shortcut.map(key), launch_command)
}

pub(super) fn refresh() -> anyhow::Result<()> {
    imp::refresh(launch_command)
}
