//! Moved from `okilum-shell/src/theme_picker.rs` (#3241).
use ::core::prelude::v1::test;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use gpui_component::{Root, ThemeMode};
use okilum_shell::reader_settings_fixture as fixture;
use okilum_shell_kit::appearance::AppearancePreference;
use okilum_shell_kit::appearance_settings::{appearance_settings_json, parse_appearance_settings};
use okilum_shell_kit::brand;
use okilum_shell_platform::launch_marker as reader_recovery;

#[gpui::test]
fn cards_select_one_app_wide_theme_in_place(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        cx.set_global(AppearancePreference(Some(ThemeMode::Dark)));
    });
    let (_, visual) = cx.add_window_view(|window, cx| {
        fixture::sync_appearance(window, cx);
        let picker = cx.new(|cx| fixture::new_theme_picker(None, cx));
        Root::new(picker, window, cx)
    });
    visual.run_until_parked();
    visual.update(|_, cx| assert_eq!(brand::theme_id(cx), brand::ThemeId::Okilum));
    let card = |visual: &mut VisualTestContext, theme: brand::ThemeId| {
        visual
            .debug_bounds(format!("theme-picker-{}", theme.key()).leak())
            .expect("theme card rendered")
    };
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
            assert_eq!(fixture::appearance_label(cx), "Dark");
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
    visual.update(|window, cx| fixture::set_theme(brand::ThemeId::Okilum, None, window, cx));
}

/// #956: a start after a crash (safe startup) keeps the saved appearance
/// and theme; only the layout is reset.
#[gpui::test]
fn saved_appearance_survives_a_crash_restart(cx: &mut gpui::TestAppContext) {
    let state = tempfile::tempdir().unwrap();
    let theme = brand::ThemeId::ALL[brand::ThemeId::ALL.len() - 1];
    std::fs::write(
        state.path().join("reader-ui.json"),
        serde_json::json!({ "version": 1, "appearance": "light", "theme": theme.key() })
            .to_string(),
    )
    .unwrap();
    cx.update(|cx| {
        okilum_shell_kit::reader_ui_state::install(state.path(), cx);
        cx.set_global(reader_recovery::RecoveryStartup(true));
        assert!(reader_recovery::is_recovering(cx), "positive control");
        let (mode, choice) = fixture::load_appearance(cx);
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
        let (mode, choice) = parse_appearance_settings(&appearance_settings_json("dark", theme));
        assert!(mode.0 == Some(ThemeMode::Dark));
        assert_eq!(choice.0, theme);
    }
    let (mode, choice) = parse_appearance_settings(&serde_json::json!({ "appearance": "light" }));
    assert!(mode.0 == Some(ThemeMode::Light));
    assert_eq!(choice.0, brand::ThemeId::Okilum);
    let (mode, choice) = parse_appearance_settings(
        &serde_json::json!({ "appearance": "system", "theme": "solarized" }),
    );
    assert!(mode.0.is_none());
    assert_eq!(choice.0, brand::ThemeId::Okilum);
}
