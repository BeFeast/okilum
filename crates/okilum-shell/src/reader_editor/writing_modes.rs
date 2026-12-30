//! Focus and typewriter modes of the note editor (#1643). Pure focus-block
//! scanning lives in `okilum_shell_text::writing_modes` (#3241).
use super::*;
use gpui_base::input::FocusMode;
pub(crate) use okilum_shell_text::writing_modes::focus_lines;
use okilum_shell_text::writing_modes::WASH;

impl Reader {
    /// Turn the editor's focus and typewriter modes on or off to match the
    /// settings. Called on every render; it changes the editor only when a
    /// setting or the theme changed.
    pub(super) fn apply_writing_modes(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = &self.pane.editing else {
            return;
        };
        let typewriter = reader_ui_state::typewriter_mode(cx);
        let wash = reader_ui_state::focus_mode(cx).then(|| cx.theme().background.opacity(WASH));
        let bottom = reader_toast::bottom_space(window, cx);
        editing.input.update(cx, |input, cx| {
            // Use measured leading rather than accumulating an estimated row-height error.
            let line_height = f32::from(input.line_height().unwrap_or(px(20.))).max(1.);
            let mut rows = (f32::from(bottom) / line_height).ceil() as usize;
            // Room below the last line to bring it to the middle of the view.
            if typewriter {
                let half = f32::from(input.input_bounds().size.height) / 2.;
                rows = rows.max((half / line_height).ceil() as usize);
            }
            input.set_scroll_beyond_last_line(Some(rows), window, cx);
            if input.is_typewriter() != typewriter {
                input.set_typewriter(typewriter, cx);
            }
            if input.focus_wash() != wash {
                input.set_focus_mode(wash.map(|wash| FocusMode::new(wash, focus_lines)), cx);
            }
        });
        // Live Preview paints the note in its host, which centres the caret
        // itself (#4007).
        editing.live_host.update(cx, |host, cx| {
            if host.is_typewriter() != typewriter {
                host.set_typewriter(typewriter, cx);
            }
        });
    }
}

/// One app-wide, remembered toggle; every editor follows it.
pub(crate) fn toggle_focus_mode(cx: &mut App) {
    reader_ui_state::set_focus_mode(!reader_ui_state::focus_mode(cx), cx);
    refresh_menus(cx);
}

/// One app-wide, remembered toggle; every editor follows it.
pub(crate) fn toggle_typewriter_mode(cx: &mut App) {
    reader_ui_state::set_typewriter_mode(!reader_ui_state::typewriter_mode(cx), cx);
    refresh_menus(cx);
}

fn refresh_menus(cx: &mut App) {
    #[cfg(all(unix, feature = "brain"))]
    crate::brain::app_quit::set_menus(cx);
    #[cfg(not(all(unix, feature = "brain")))]
    crate::reader_app_menu::set_menus(cx);
}
