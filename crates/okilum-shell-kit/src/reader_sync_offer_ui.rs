//! Network-root “keep a local copy?” offer above the sidebar tree (epic #3241).
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use std::path::PathBuf;
use std::rc::Rc;

pub type OfferWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type OfferAppAction = Rc<dyn Fn(&mut App)>;
pub struct SyncOfferProps {
    pub vault_root: PathBuf,
    pub drafts_home: Option<PathBuf>,
    pub on_setup_sync: OfferWindowAction,
    pub on_dismiss: OfferAppAction,
    pub open_local_copy: Rc<dyn Fn(PathBuf, bool, &mut App) -> anyhow::Result<()>>,
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub fn render_sync_offer(props: SyncOfferProps, cx: &App) -> AnyElement {
    let SyncOfferProps {
        vault_root,
        drafts_home,
        on_setup_sync,
        on_dismiss,
        open_local_copy,
    } = props;
    v_flex()
        .id("network-sync-offer")
        .flex_none()
        .border_t_1()
        .border_color(cx.theme().border)
        .px_2()
        .py_1()
        .gap_1()
        .text_xs()
        .child("Keep a local copy?")
        .child("Sync can keep a copy on this computer.")
        .child(
            h_flex()
                .flex_wrap()
                .child(
                    Button::new("network-sync-setup")
                        .small()
                        .ghost()
                        .label("Set up Sync")
                        .on_click(move |_, window, cx| on_setup_sync(window, cx)),
                )
                .child(crate::local_copy_dialog::offer_button(
                    vault_root,
                    drafts_home,
                    open_local_copy,
                ))
                .child(
                    Button::new("network-sync-dismiss")
                        .small()
                        .ghost()
                        .label("Not now")
                        .on_click(move |_, _, cx| on_dismiss(cx)),
                ),
        )
        .into_any_element()
}
