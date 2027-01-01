//! Pure (non-GPUI) note text zoom steps, limits, gesture math, and formatting
//! (epic #3241).
use std::time::Duration;

/// Minimum allowed document text zoom factor (50%).
pub const MIN_ZOOM: f32 = 0.5;
/// Maximum allowed document text zoom factor (300%).
pub const MAX_ZOOM: f32 = 3.;
/// Unscaled document text zoom factor (100%).
pub const DEFAULT_ZOOM: f32 = 1.;
/// The overlay stays this long after the last change, hover or exact entry.
pub const HUD_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum relative pinch delta applied per gesture event.
pub const PINCH_DELTA_LIMIT: f32 = 0.2;
/// Maximum zoom change applied per wheel event (10%).
pub const WHEEL_STEP_MAX: f32 = 0.1;
/// Pixel wheel delta corresponding to a 100% zoom change before clamping.
pub const WHEEL_PIXELS_PER_UNIT: f32 = 400.;

/// Clamps a finite zoom factor to the supported `[MIN_ZOOM, MAX_ZOOM]` range.
pub fn clamp_zoom(zoom: f32) -> f32 {
    zoom.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Normalizes a persisted or external zoom value, falling back to [`DEFAULT_ZOOM`]
/// when non-finite.
pub fn sanitize_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        clamp_zoom(zoom)
    } else {
        DEFAULT_ZOOM
    }
}

/// Returns whether `zoom` equals the default 100% scale.
pub fn is_default_zoom(zoom: f32) -> bool {
    zoom == DEFAULT_ZOOM
}

/// Keyboard, menu and overlay steps land on whole 10% values, so a zoom left
/// at 113% by a precision wheel goes to 120% / 110%, not 123% / 103%.
pub fn step(zoom: f32, direction: f32) -> f32 {
    ((zoom * 10.).round() + direction) / 10.
}

/// Resolves a requested zoom target against `current` after clamping.
/// Returns `None` when `target` is non-finite or clamps to `current`.
pub fn resolve_zoom_change(current: f32, target: f32) -> Option<f32> {
    if !target.is_finite() {
        return None;
    }
    let clamped = clamp_zoom(target);
    (clamped != current).then_some(clamped)
}

/// Computes the next zoom target for a pinch gesture delta on macOS, if finite and non-zero.
pub fn pinch_zoom(current: f32, delta: f32, mac: bool) -> Option<f32> {
    (mac && delta.is_finite() && delta != 0.)
        .then(|| current * (1. + delta.clamp(-PINCH_DELTA_LIMIT, PINCH_DELTA_LIMIT)))
}

/// Converts a discrete line-scroll wheel delta into a fixed 10% zoom delta.
/// System line-count preferences must not multiply a physical wheel tick.
pub fn wheel_line_delta(lines_y: f32) -> Option<f32> {
    (lines_y.is_finite() && lines_y != 0.).then(|| lines_y.signum() * WHEEL_STEP_MAX)
}

/// Converts a precision pixel-scroll wheel delta into a smooth zoom delta,
/// bounded to 10% per event.
pub fn wheel_pixel_delta(pixels_y: f32) -> Option<f32> {
    let amount = (pixels_y / WHEEL_PIXELS_PER_UNIT).clamp(-WHEEL_STEP_MAX, WHEEL_STEP_MAX);
    (amount.is_finite() && amount != 0.).then_some(amount)
}

/// "150", "150%" or "150 %" → 1.5. Anything else is not a zoom.
pub fn parse_percent(text: &str) -> Option<f32> {
    let value = text
        .trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f32>()
        .ok()?;
    (value.is_finite() && value > 0.).then_some(value / 100.)
}

/// Formats a zoom factor as a rounded integer percentage without `%` (for input fields).
pub fn format_percent_value(zoom: f32) -> String {
    format!("{:.0}", zoom * 100.)
}

/// Formats a zoom factor as a rounded integer percentage label with `%`.
pub fn format_percent_label(zoom: f32) -> String {
    format!("{:.0}%", zoom * 100.)
}

/// Whether the HUD overlay should schedule an auto-hide timer.
pub fn hud_should_auto_hide(visible: bool, hovered: bool, exact_open: bool) -> bool {
    visible && !hovered && !exact_open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_and_sanitize_enforce_zoom_bounds() {
        assert_eq!(clamp_zoom(0.1), MIN_ZOOM);
        assert_eq!(clamp_zoom(1.25), 1.25);
        assert_eq!(clamp_zoom(9.), MAX_ZOOM);
        assert_eq!(sanitize_zoom(f32::NAN), DEFAULT_ZOOM);
        assert_eq!(sanitize_zoom(f32::INFINITY), DEFAULT_ZOOM);
        assert_eq!(sanitize_zoom(0.2), MIN_ZOOM);
        assert_eq!(sanitize_zoom(4.), MAX_ZOOM);
        assert!(is_default_zoom(1.));
        assert!(!is_default_zoom(1.1));
    }

    #[test]
    fn steps_land_on_whole_tens_and_resolve_changes() {
        assert!((step(1., 1.) - 1.1).abs() < 1e-6);
        assert!((step(1.13, 1.) - 1.2).abs() < 1e-6);
        assert!((step(1.13, -1.) - 1.).abs() < 1e-6);
        assert_eq!(resolve_zoom_change(1., 1.), None);
        assert_eq!(resolve_zoom_change(3., 5.), None);
        assert_eq!(resolve_zoom_change(0.5, 0.1), None);
        assert_eq!(resolve_zoom_change(1., f32::NAN), None);
        assert_eq!(resolve_zoom_change(1., 4.), Some(3.));
        assert_eq!(resolve_zoom_change(1., 0.2), Some(0.5));
    }

    #[test]
    fn pinch_and_wheel_deltas_clamp_and_ignore_invalid_input() {
        assert_eq!(pinch_zoom(1., 0.1, false), None);
        assert_eq!(pinch_zoom(1., 0., true), None);
        assert_eq!(pinch_zoom(1., f32::NAN, true), None);
        assert!((pinch_zoom(1., 0.5, true).unwrap() - 1.2).abs() < 1e-6);
        assert!((pinch_zoom(1., -0.5, true).unwrap() - 0.8).abs() < 1e-6);
        assert_eq!(wheel_line_delta(0.), None);
        assert_eq!(wheel_line_delta(f32::NAN), None);
        assert_eq!(wheel_line_delta(3.), Some(0.1));
        assert_eq!(wheel_line_delta(-2.), Some(-0.1));
        assert_eq!(wheel_pixel_delta(0.), None);
        assert_eq!(wheel_pixel_delta(f32::NAN), None);
        assert_eq!(wheel_pixel_delta(1000.), Some(0.1));
        assert_eq!(wheel_pixel_delta(4.), Some(0.01));
    }

    #[test]
    fn percent_parsing_formatting_and_hud_auto_hide() {
        assert_eq!(parse_percent("150"), Some(1.5));
        assert_eq!(parse_percent(" 75 % "), Some(0.75));
        assert_eq!(parse_percent("abc"), None);
        assert_eq!(parse_percent("0"), None);
        assert_eq!(parse_percent("-10"), None);
        assert_eq!(parse_percent(""), None);
        assert_eq!(format_percent_value(1.25), "125");
        assert_eq!(format_percent_label(1.25), "125%");
        assert!(hud_should_auto_hide(true, false, false));
        assert!(!hud_should_auto_hide(false, false, false));
        assert!(!hud_should_auto_hide(true, true, false));
        assert!(!hud_should_auto_hide(true, false, true));
    }
}
