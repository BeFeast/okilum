//! Sidebar action mapping and item context menu builders below the okilum
//! app crate (epic #3241). Nothing here knows `Reader`.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_shortcuts;
use crate::reader_sidebar_actions::SidebarAction;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use okilum_shell_kit::reader_actions::{
    CollapseFolders, NewFolder, NewNote, OpenDailyNote, ToggleHiddenFiles,
};
use std::rc::Rc;

pub fn sidebar_action_box(action: SidebarAction) -> Box<dyn Action> {
    match action {
        SidebarAction::NewNote => Box::new(NewNote),
        SidebarAction::DailyNote => Box::new(OpenDailyNote),
        SidebarAction::NewFolder => Box::new(NewFolder),
        SidebarAction::CollapseAll => Box::new(CollapseFolders),
        SidebarAction::ShowHidden => Box::new(ToggleHiddenFiles),
    }
}

pub fn sidebar_action_tooltip(action: SidebarAction, cx: &App) -> SharedString {
    reader_shortcuts::hint(action.label(), sidebar_action_box(action).as_ref(), cx)
}

#[derive(Clone, Copy)]
pub enum BatchMenuKind {
    Move,
    Rename,
    Trash,
}

pub fn batch_selection_menu(
    mut menu: PopupMenu,
    on_batch: Rc<dyn Fn(BatchMenuKind, &mut Window, &mut App)>,
) -> PopupMenu {
    for (label, kind) in [
        ("Move selected…", BatchMenuKind::Move),
        ("Rename selected…", BatchMenuKind::Rename),
        ("Trash selected…", BatchMenuKind::Trash),
    ] {
        let on_batch = on_batch.clone();
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
            on_batch(kind, window, cx);
        }));
    }
    menu
}

pub fn writable_item_menu(
    menu: PopupMenu,
    movable: bool,
    pin_item: Option<PopupMenuItem>,
    trash_label: &'static str,
    on_rename: Rc<dyn Fn(&mut Window, &mut App)>,
    on_move: Rc<dyn Fn(&mut Window, &mut App)>,
    on_delete: Rc<dyn Fn(&mut Window, &mut App)>,
) -> PopupMenu {
    let menu = menu.when(movable, |menu| {
        menu.item(
            PopupMenuItem::new("Rename…").on_click(move |_, window, cx| on_rename(window, cx)),
        )
    });
    let menu = menu.when(movable, |menu| {
        menu.item(PopupMenuItem::new("Move to…").on_click(move |_, window, cx| on_move(window, cx)))
    });
    let menu = match pin_item {
        Some(pin) => menu.item(pin),
        None => menu,
    };
    menu.separator()
        .item(PopupMenuItem::new(trash_label).on_click(move |_, window, cx| on_delete(window, cx)))
}
