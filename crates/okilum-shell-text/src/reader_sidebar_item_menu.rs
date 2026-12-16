//! Sidebar tree item context menu below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_sidebar_menu::{batch_selection_menu, writable_item_menu, BatchMenuKind};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use std::collections::BTreeSet;
use std::rc::Rc;

pub type ItemMenuFiles =
    Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
pub type ItemMenuBatch = Rc<dyn Fn(BatchMenuKind, &mut Window, &mut App)>;
pub type ItemMenuPathAction = Rc<dyn Fn(String, &mut Window, &mut App)>;

pub struct SidebarItemMenuProps {
    pub read_only: bool,
    pub relative: String,
    pub selection: BTreeSet<String>,
    pub files_menu: ItemMenuFiles,
    pub on_batch: ItemMenuBatch,
    pub movable: bool,
    pub pin_item: Option<PopupMenuItem>,
    pub trash_label: &'static str,
    pub on_rename: ItemMenuPathAction,
    pub on_move: ItemMenuPathAction,
    pub on_delete: ItemMenuPathAction,
}

pub fn sidebar_item_menu(
    menu: PopupMenu,
    props: SidebarItemMenuProps,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if props.read_only {
        return (props.files_menu)(menu, window, cx);
    }
    if props.selection.len() > 1 && props.selection.contains(&props.relative) {
        return batch_selection_menu(menu, {
            let on_batch = props.on_batch.clone();
            Rc::new(move |kind, window, cx| on_batch(kind, window, cx))
        });
    }
    let menu = (props.files_menu)(menu, window, cx);
    #[cfg(any(unix, windows))]
    let menu = writable_item_menu(
        menu,
        props.movable,
        props.pin_item,
        props.trash_label,
        Rc::new({
            let relative = props.relative.clone();
            let on_rename = props.on_rename.clone();
            move |window, cx| on_rename(relative.clone(), window, cx)
        }),
        Rc::new({
            let relative = props.relative.clone();
            let on_move = props.on_move.clone();
            move |window, cx| on_move(relative.clone(), window, cx)
        }),
        Rc::new({
            let relative = props.relative.clone();
            let on_delete = props.on_delete.clone();
            move |window, cx| on_delete(relative.clone(), window, cx)
        }),
    );
    #[cfg(not(any(unix, windows)))]
    let menu = menu;
    menu
}