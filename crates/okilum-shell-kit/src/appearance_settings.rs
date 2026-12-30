//! Serialised Light/Dark/System and theme choice in app config (#349, epic #3241).
use crate::appearance::AppearancePreference;
use crate::brand;

pub fn appearance_settings_json(appearance: &str, theme: brand::ThemeId) -> serde_json::Value {
    serde_json::json!({ "appearance": appearance, "theme": theme.key() })
}

/// Unknown or missing values fall back to System and the default theme; a file
/// written before #349 has no `theme` key.
pub fn parse_appearance_settings(
    value: &serde_json::Value,
) -> (AppearancePreference, brand::ThemeChoice) {
    let mode = match value["appearance"].as_str() {
        Some("light") => Some(gpui_component::ThemeMode::Light),
        Some("dark") => Some(gpui_component::ThemeMode::Dark),
        _ => None,
    };
    let theme = value["theme"]
        .as_str()
        .and_then(brand::ThemeId::from_key)
        .unwrap_or_default();
    (AppearancePreference(mode), brand::ThemeChoice(theme))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_component::ThemeMode;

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
