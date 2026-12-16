//! Sidebar column frame: open drafts, tree, sync and contextual offers (epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::v_flex;

pub fn render_sidebar_shell(
    contextual_offer_pad: bool,
    open_drafts: Option<AnyElement>,
    tree: AnyElement,
    sync_offer: Option<AnyElement>,
    contextual_offer: Option<AnyElement>,
) -> AnyElement {
    div()
        .relative()
        .size_full()
        .child(
            v_flex()
                .size_full()
                .pb(if contextual_offer_pad {
                    px(32.)
                } else {
                    px(0.)
                })
                .children(open_drafts)
                .child(div().flex_1().min_h_0().w_full().child(tree))
                .when_some(sync_offer, |sidebar, offer| sidebar.child(offer)),
        )
        .when_some(contextual_offer, |view, offer| {
            view.child(div().absolute().bottom_0().left_0().right_0().child(offer))
        })
        .into_any_element()
}
