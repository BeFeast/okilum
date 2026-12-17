//! Theme picker (#349): compact swatch cards, one per `brand::ThemeId`.
//!
//! Hosted in Settings → Appearance after its redesign (#623).
//! Selecting a card applies the theme live and stores it app-wide; the
//! light/dark/system mode is left untouched.
use super::*;

use okilum_shell_kit::theme_picker_card::card;

/// Captures the actual UI action's canonical-root guard in tests; preference
/// writes are disabled by the existing test-only `save_appearance` boundary.
#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) struct ThemeActionVault(pub Option<PathBuf>);
#[cfg(all(feature = "reader-test-support", not(test)))]
impl Global for ThemeActionVault {}

pub(crate) struct ThemePicker {
    /// Never write presentation state into this vault (see `save_appearance`).
    vault: Option<PathBuf>,
    /// One keyboard stop per card, in `ThemeId::ALL` order.
    focus: Vec<FocusHandle>,
}

impl ThemePicker {
    pub(crate) fn new(vault: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        Self {
            vault,
            focus: brand::ThemeId::ALL
                .map(|_| cx.focus_handle().tab_stop(true))
                .to_vec(),
        }
    }

    /// Settings can rebind to another Reader or its Reader can switch vaults.
    /// Keep the same canonical-root guard as the appearance mode controls.
    pub(crate) fn set_vault(&mut self, vault: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.vault != vault {
            self.vault = vault;
            cx.notify();
        }
    }
}

impl Render for ThemePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().w_full().flex_wrap().gap_3().children(
            brand::ThemeId::ALL
                .into_iter()
                .zip(self.focus.iter())
                .map(|(theme, focus)| {
                    card(theme, focus, self.vault.clone(), set_theme, window, cx)
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_component::ThemeMode;

    #[gpui::test]
    fn cards_select_one_app_wide_theme_in_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            cx.set_global(AppearancePreference(Some(ThemeMode::Dark)));
        });
        let (_, visual) = cx.add_window_view(|window, cx| {
            // As at startup: the themed typography is in place before layout.
            sync_appearance(window, cx);
            let picker = cx.new(|cx| ThemePicker::new(None, cx));
            Root::new(picker, window, cx)
        });
        visual.run_until_parked();
        visual.update(|_, cx| assert_eq!(brand::theme_id(cx), brand::ThemeId::Okilum));
        let card = |visual: &mut VisualTestContext, theme: brand::ThemeId| {
            visual
                .debug_bounds(format!("theme-picker-{}", theme.key()).leak())
                .expect("theme card rendered")
        };
        // Every theme is offered, at one size, and selection never moves a card.
        let before: Vec<_> = brand::ThemeId::ALL
            .into_iter()
            .map(|theme| card(visual, theme))
            .collect();
        assert!(before.iter().all(|b| b.size == before[0].size));
        for theme in [brand::ThemeId::Nord, brand::ThemeId::Paper] {
            let bounds = card(visual, theme);
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
            visual.update(|_, cx| {
                assert_eq!(brand::theme_id(cx), theme);
                // The light/dark choice is independent and kept.
                assert_eq!(appearance_label(cx), "Dark");
                assert_eq!(
                    brand::palette(cx).surface,
                    brand::theme_palette(theme, true).surface
                );
            });
            let after: Vec<_> = brand::ThemeId::ALL
                .into_iter()
                .map(|theme| card(visual, theme))
                .collect();
            assert_eq!(before, after);
        }
        visual.update(|window, cx| set_theme(brand::ThemeId::Okilum, None, window, cx));
    }

    /// #956: a start after a crash (safe startup) keeps the saved appearance
    /// and theme; only the layout is reset.
    #[gpui::test]
    fn saved_appearance_survives_a_crash_restart(cx: &mut gpui::TestAppContext) {
        let state = tempfile::tempdir().unwrap();
        // A non-default theme, so keeping it is distinguishable from a reset.
        let theme = brand::ThemeId::ALL[brand::ThemeId::ALL.len() - 1];
        std::fs::write(
            state.path().join("reader-ui.json"),
            serde_json::json!({ "version": 1, "appearance": "light", "theme": theme.key() })
                .to_string(),
        )
        .unwrap();
        cx.update(|cx| {
            crate::reader_ui_state::install(state.path(), cx);
            cx.set_global(crate::reader_recovery::RecoveryStartup(true));
            assert!(
                crate::reader_recovery::is_recovering(cx),
                "positive control"
            );
            let (mode, choice) = crate::load_appearance(cx);
            assert!(
                mode.0 == Some(ThemeMode::Light),
                "saved Light kept after a crash"
            );
            assert_eq!(choice.0, theme, "saved theme kept");
        });
    }

    #[test]
    fn appearance_settings_round_trip_theme_and_accept_older_files() {
        for theme in brand::ThemeId::ALL {
            let (mode, choice) =
                parse_appearance_settings(&appearance_settings_json("dark", theme));
            assert!(mode.0 == Some(ThemeMode::Dark));
            assert_eq!(choice.0, theme);
        }
        // Written before #349: no theme key keeps the default theme.
        let (mode, choice) =
            parse_appearance_settings(&serde_json::json!({ "appearance": "light" }));
        assert!(mode.0 == Some(ThemeMode::Light));
        assert_eq!(choice.0, brand::ThemeId::Okilum);
        // An unknown theme from a newer build is not guessed at.
        let (mode, choice) = parse_appearance_settings(
            &serde_json::json!({ "appearance": "system", "theme": "solarized" }),
        );
        assert!(mode.0.is_none());
        assert_eq!(choice.0, brand::ThemeId::Okilum);
    }
}
