//! The Recent gallery overlay frame: title row, search field and the gallery
//! view slot (epic #3241). The app crate keeps the session, its keys and
//! the handlers.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_actions::NewUntitled;
use gpui_component::{
    input::{Input, InputState},
    Icon, IconName,
};

pub type Click = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub struct Gallery<'a> {
    pub title: String,
    /// «All vaults», offered while the gallery shows one vault.
    pub on_all_vaults: Option<Click>,
    /// The archived drafts menu, when there are any.
    pub archived: Option<AnyElement>,
    /// The previews/list toggle.
    pub mode: AnyElement,
    pub on_new_untitled: Click,
    pub input: &'a Entity<InputState>,
    /// Recent files are still loading.
    pub loading: bool,
    /// The gallery view, once it can show.
    pub view: Option<AnyElement>,
}

/// `actions` adds the overlay's own mouse, arrow and key handlers.
pub fn gallery(
    gallery: Gallery<'_>,
    actions: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
    cx: &App,
) -> AnyElement {
    let Gallery {
        title,
        on_all_vaults,
        archived,
        mode,
        on_new_untitled,
        input,
        loading,
        view,
    } = gallery;
    let palette = brand::palette(cx);
    div()
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .items_start()
        .pt(px(64.))
        .child(
            actions(
                v_flex()
                    .id("recent-gallery-overlay")
                    .debug_selector(|| "recent-gallery-overlay".into())
                    .occlude()
                    .w(px(800.))
                    .max_w_full()
                    .rounded(px(12.))
                    .shadow_lg()
                    .bg(palette.surface),
            )
            .child(
                h_flex()
                    .p_4()
                    .pb_0()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "recent-gallery-title".into())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(title),
                    )
                    .when_some(on_all_vaults, |row, on_all_vaults| {
                        row.child(
                            Button::new("recent-gallery-all-vaults")
                                .small()
                                .ghost()
                                .label("All vaults")
                                .on_click(move |event, window, cx| {
                                    on_all_vaults(event, window, cx)
                                }),
                        )
                    })
                    .when_some(archived, |row, archived| row.child(archived))
                    .child(div().flex_1())
                    .child(mode)
                    .child(
                        Button::new("recent-gallery-new-untitled")
                            .small()
                            .ghost()
                            .icon(IconName::Plus)
                            .label("New scratch")
                            .tooltip_with_action("New scratch", &NewUntitled, None)
                            .debug_selector(|| "recent-gallery-new-untitled".into())
                            .on_click(move |event, window, cx| on_new_untitled(event, window, cx)),
                    ),
            )
            .child(
                div()
                    .p_4()
                    .child(Input::new(input).prefix(Icon::new(IconName::Search).small())),
            )
            .when(loading, |view| {
                view.child(div().p_4().child("Recent files are loading…"))
            })
            .when_some(view, |overlay, view| overlay.child(view)),
        )
        .into_any_element()
}
