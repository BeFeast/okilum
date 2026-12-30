//! Theme picker (#349): compact swatch cards, one per `brand::ThemeId`.
//!
//! Hosted in Settings → Appearance after its redesign (#623).
//! Selecting a card applies the theme live and stores it app-wide; the
//! light/dark/system mode is left untouched.
use crate::theme_picker_card::{self, SetTheme};
use gpui::*;
use gpui_component::h_flex;
use std::path::PathBuf;

/// Captures the actual UI action's canonical-root guard in tests; preference
/// writes are disabled by the existing test-only `save_appearance` boundary.
#[cfg(all(feature = "test-support", not(test)))]
pub struct ThemeActionVault(pub Option<std::path::PathBuf>);
#[cfg(all(feature = "test-support", not(test)))]
impl Global for ThemeActionVault {}

pub struct ThemePicker {
    set_theme: SetTheme,
    /// Never write presentation state into this vault (see `save_appearance`).
    vault: Option<PathBuf>,
    /// One keyboard stop per card, in `ThemeId::ALL` order.
    focus: Vec<FocusHandle>,
}

impl ThemePicker {
    pub fn new(vault: Option<PathBuf>, set_theme: SetTheme, cx: &mut Context<Self>) -> Self {
        Self {
            set_theme,
            vault,
            focus: crate::brand::ThemeId::ALL
                .map(|_| cx.focus_handle().tab_stop(true))
                .to_vec(),
        }
    }

    /// Settings can rebind to another Reader or its Reader can switch vaults.
    /// Keep the same canonical-root guard as the appearance mode controls.
    pub fn set_vault(&mut self, vault: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.vault != vault {
            self.vault = vault;
            cx.notify();
        }
    }
}

impl Render for ThemePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let set_theme = self.set_theme;
        h_flex().w_full().flex_wrap().gap_3().children(
            crate::brand::ThemeId::ALL
                .into_iter()
                .zip(self.focus.iter())
                .map(|(theme, focus)| {
                    theme_picker_card::card(theme, focus, self.vault.clone(), set_theme, window, cx)
                }),
        )
    }
}
