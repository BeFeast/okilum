//! App-wide document text zoom helpers and actions (non-Reader core).
//! Pure zoom math, limits and formatting live in `okilum_shell_kit::reader_text_zoom`;
//! the HUD overlay, window wheel/pinch handlers, and `Reader` glue stay in
//! `okilum-shell::reader_text_zoom` (#3235, epic #3241).
use crate::prelude::*;
pub use okilum_shell_kit::reader_text_zoom::{parse_percent, step};

gpui::actions!(note_text_zoom, [ZoomIn, ZoomOut, Reset]);

/// Themed code size at the default text size, scaled like body text
/// (GitHub #7: Settings text size used to leave Read code blocks unchanged).
pub fn code_block_font_size(cx: &App) -> Pixels {
    cx.theme().mono_font_size * (reader_ui_state::font_size(cx) / BODY_FONT_SIZE)
}

/// GPUI Kit's fixed horizontal inline code inset at the default text size.
const INLINE_CODE_PADDING: f32 = 4.;

/// Inline code box padding, scaled like body text. Kit 1.0 pads every inline
/// code span by a fixed 4 px, so without this a zoomed note keeps the same box
/// around larger glyphs (#4007).
pub fn inline_code_style(cx: &App) -> gpui::StyleRefinement {
    use gpui::Styled as _;
    let scale = reader_ui_state::font_size(cx) / BODY_FONT_SIZE;
    gpui::StyleRefinement::default().px(px(INLINE_CODE_PADDING * scale))
}

pub fn modifier(modifiers: gpui::Modifiers, mac: bool) -> bool {
    !modifiers.alt
        && !modifiers.shift
        && if mac {
            modifiers.platform && !modifiers.control
        } else {
            modifiers.control && !modifiers.platform
        }
}

pub fn wheel_delta(delta: gpui::ScrollDelta) -> Option<f32> {
    match delta {
        gpui::ScrollDelta::Lines(lines) => {
            okilum_shell_kit::reader_text_zoom::wheel_line_delta(lines.y)
        }
        gpui::ScrollDelta::Pixels(pixels) => {
            okilum_shell_kit::reader_text_zoom::wheel_pixel_delta(f32::from(pixels.y))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{ScrollDelta, TestAppContext};

    #[gpui::test]
    fn scale_persists_without_changing_base_font_or_other_presentation(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            reader_ui_state::install(temp.path(), cx);
            reader_ui_state::set_reading(20., 960., cx);
            reader_ui_state::set_text_zoom(1.4, cx);
            assert_eq!(reader_ui_state::font_size(cx), 28.);
            assert_eq!(reader_ui_state::base_font_size(cx), 20.);
            reader_ui_state::flush(cx);
            reader_ui_state::install(temp.path(), cx);
            assert_eq!(reader_ui_state::text_zoom(cx), 1.4);
            assert_eq!(reader_ui_state::base_font_size(cx), 20.);
            assert_eq!(reader_ui_state::reading_width(cx), 960.);
            reader_ui_state::set_text_zoom(f32::NAN, cx);
            assert_eq!(reader_ui_state::text_zoom(cx), 1.4);
            reader_ui_state::set_text_zoom(9., cx);
            assert_eq!(reader_ui_state::text_zoom(cx), 3.);
            reader_ui_state::set_text_zoom(1., cx);
            assert_eq!(reader_ui_state::font_size(cx), 20.);
        });
        assert_eq!(wheel_delta(ScrollDelta::Lines(point(0., 1.))), Some(0.1));
        assert_eq!(wheel_delta(ScrollDelta::Lines(point(0., 3.))), Some(0.1));
        assert_eq!(wheel_delta(ScrollDelta::Lines(point(0., 0.))), None);
        assert_eq!(
            wheel_delta(ScrollDelta::Pixels(point(px(0.), px(1000.)))),
            Some(0.1)
        );
        assert_eq!(
            wheel_delta(ScrollDelta::Pixels(point(px(0.), px(4.)))),
            Some(0.01)
        );
        assert!(modifier(
            gpui::Modifiers {
                platform: true,
                ..Default::default()
            },
            true
        ));
        assert!(!modifier(
            gpui::Modifiers {
                control: true,
                ..Default::default()
            },
            true
        ));
        assert!(modifier(
            gpui::Modifiers {
                control: true,
                ..Default::default()
            },
            false
        ));
        assert!(!modifier(
            gpui::Modifiers {
                platform: true,
                ..Default::default()
            },
            false
        ));
    }
}
