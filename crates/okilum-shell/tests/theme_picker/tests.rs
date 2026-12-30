//! Theme picker tests that mount Reader (`tests/reader.rs`, `mod theme_picker`) (#3241).
use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::{Root, ThemeMode};
use okilum_shell::reader_settings_fixture as fixture;
use okilum_shell_kit::appearance::AppearancePreference;
use okilum_shell_kit::brand;
use okilum_shell_platform::launch_marker as reader_recovery;

#[gpui::test]
fn cards_select_one_app_wide_theme_in_place(cx: &mut TestAppContext) {
    cx.update(|cx| {
        fixture::test_init(cx);
        cx.set_global(AppearancePreference(Some(ThemeMode::Dark)));
    });
    let (_, visual) = cx.add_window_view(|window, cx| {
        // As at startup: the themed typography is in place before layout.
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
    // A non-default theme, so keeping it is distinguishable from a reset.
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
