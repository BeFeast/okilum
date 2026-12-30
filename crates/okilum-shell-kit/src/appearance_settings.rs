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
