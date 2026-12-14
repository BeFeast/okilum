//! Theme picker swatch card extracted from `theme_picker.rs` (epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{h_flex, v_flex, Icon, IconName, Theme};
use std::path::{Path, PathBuf};

use crate::brand;

const CARD_WIDTH: f32 = 120.;
const PREVIEW_HEIGHT: f32 = 64.;

/// Applies the theme app-wide, never writing into `vault`.
pub type SetTheme = fn(brand::ThemeId, Option<&Path>, &mut Window, &mut App);

/// The theme's own sidebar, surface, text, muted, link and accent in the
/// variant the window currently shows. Selection is a ring plus a check glyph,
/// both always laid out so selecting never shifts the row.
pub fn card(
    theme: brand::ThemeId,
    focus: &FocusHandle,
    vault: Option<PathBuf>,
    set_theme: SetTheme,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let live = brand::palette(cx);
    let selected = brand::theme_id(cx) == theme;
    let ringed = selected || focus.is_focused(window);
    let t = brand::theme_palette(theme, Theme::global(cx).is_dark());
    let id = format!("theme-picker-{}", theme.key());
    let bar = |width: f32, height: f32, color: Hsla| {
        div()
            .w(px(width))
            .h(px(height))
            .rounded(px(height / 2.))
            .bg(color)
    };
    let key_vault = vault.clone();
    v_flex()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id.clone())
        .group("theme-card")
        .w(px(CARD_WIDTH))
        .gap(px(6.))
        .cursor_pointer()
        .track_focus(focus)
        .on_click(move |_, window, cx| set_theme(theme, vault.as_deref(), window, cx))
        .on_key_down(move |event, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                set_theme(theme, key_vault.as_deref(), window, cx);
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .p(px(2.))
                .rounded(px(12.))
                .border_2()
                .border_color(if ringed {
                    live.focus
                } else {
                    gpui::transparent_black()
                })
                .when(!ringed, |ring| {
                    ring.group_hover("theme-card", |s| s.border_color(live.border))
                })
                .child(
                    h_flex()
                        .h(px(PREVIEW_HEIGHT))
                        .w_full()
                        .rounded(px(8.))
                        .overflow_hidden()
                        .child(div().w(px(22.)).h_full().flex_none().bg(t.sidebar))
                        .child(
                            v_flex()
                                .flex_1()
                                .h_full()
                                .p(px(8.))
                                .gap(px(5.))
                                .bg(t.surface)
                                .child(bar(48., 6., t.text))
                                .child(bar(60., 4., t.text_muted))
                                .child(bar(36., 4., t.link))
                                .child(div().mt_auto().child(bar(22., 8., t.accent))),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .text_sm()
                .text_color(if selected { live.text } else { live.text_muted })
                .child(
                    Icon::new(IconName::Check)
                        .size(px(14.))
                        .text_color(live.accent)
                        .opacity(if selected { 1. } else { 0. }),
                )
                .child(theme.name()),
        )
}
