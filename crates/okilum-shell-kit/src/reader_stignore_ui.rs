//! Syncthing `.stignore` Settings row UI extracted from `reader_stignore.rs` (epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, Disableable as _, Sizable as _,
};
use okilum_core::syncthing_ignore::{self, Status};
use std::rc::Rc;

use crate::brand;

pub type WindowCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type AppCallback = Rc<dyn Fn(&mut App)>;

/// The «Syncthing» row of Settings → Vault: nothing for a vault that is not a Syncthing folder.
pub fn render_settings_row(
    status: &Status,
    declined: bool,
    busy: bool,
    on_add: WindowCallback,
    on_offer_again: AppCallback,
    cx: &App,
) -> Option<AnyElement> {
    let p = brand::palette(cx);
    let (help, can_add): (String, bool) = match status {
        Status::NotSyncthing => return None,
        Status::Covered => (
            "Syncthing ignores Okilum's index and temporary files in this vault.".into(),
            false,
        ),
        Status::Missing(missing) => (
            format!(
                "This vault is a Syncthing folder and its .stignore does not list {}. \
                 Syncthing would share them with your other devices. Adding appends one block; \
                 the rest of the file is not touched.",
                missing.join(" and ")
            ),
            true,
        ),
        Status::Include => (
            format!(
                "This vault's .stignore includes other files, which Okilum does not read. Add {} \
                 to your ignore file by hand.",
                syncthing_ignore::PATTERNS.join(" and ")
            ),
            false,
        ),
        Status::Unreadable(error) => (format!("Could not check .stignore: {error}"), false),
    };
    Some(
        v_flex()
            .id("settings-stignore")
            .debug_selector(|| "settings-stignore".into())
            .w_full()
            .gap_1()
            .py_2()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_4()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child("Syncthing")
                            .child(
                                div()
                                    .debug_selector(|| "settings-stignore-help".into())
                                    .text_sm()
                                    .text_color(p.text_muted)
                                    .child(help),
                            ),
                    )
                    .when(can_add, |row| {
                        let on_add = on_add.clone();
                        row.child(
                            div().flex_none().child(
                                Button::new("settings-stignore-add")
                                    .debug_selector(|| "settings-stignore-add".into())
                                    .small()
                                    .label("Add to .stignore")
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| on_add(window, cx)),
                            ),
                        )
                    }),
            )
            .when(can_add && declined, |column| {
                let on_offer_again = on_offer_again.clone();
                column.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.text_muted)
                                .child("Not offered when this vault opens."),
                        )
                        .child(
                            Button::new("settings-stignore-ask")
                                .debug_selector(|| "settings-stignore-ask".into())
                                .small()
                                .ghost()
                                .label("Offer again")
                                .on_click(move |_, _, cx| on_offer_again(cx)),
                        ),
                )
            })
            .into_any_element(),
    )
}
