//! Sidebar vault/project title dropdown items below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_sidebar_actions::SidebarNameItem;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use std::path::PathBuf;
use std::rc::Rc;

pub type NameMenuWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type NameMenuAppAction = Rc<dyn Fn(&mut App)>;
pub type NameMenuReveal = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

pub struct SidebarNameMenuHooks {
    pub on_reveal: NameMenuReveal,
    pub on_vault_settings: NameMenuAppAction,
    pub on_switch_project: NameMenuWindowAction,
    pub on_leave_project: NameMenuWindowAction,
    pub on_change_project_icon: NameMenuWindowAction,
}

pub fn build_sidebar_name_menu(
    menu: PopupMenu,
    items: &[SidebarNameItem],
    menu_root: PathBuf,
    hooks: &SidebarNameMenuHooks,
    vault_menu: impl FnOnce(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if !items.contains(&SidebarNameItem::SwitchProject) {
        return vault_menu(menu, window, cx);
    }
    items.iter().fold(menu, |menu, item| {
        let label = item.label();
        let root = menu_root.clone();
        match *item {
            SidebarNameItem::RevealVault | SidebarNameItem::RevealProject => {
                let on_reveal = hooks.on_reveal.clone();
                let reveal_root = root.clone();
                menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    on_reveal(reveal_root.clone(), window, cx)
                }))
            }
            SidebarNameItem::VaultSettings => {
                let on_settings = hooks.on_vault_settings.clone();
                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    on_settings(cx)
                }))
            }
            SidebarNameItem::SwitchProject => {
                let on_switch = hooks.on_switch_project.clone();
                menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    on_switch(window, cx)
                }))
            }
            SidebarNameItem::LeaveProject => {
                let on_leave = hooks.on_leave_project.clone();
                menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    on_leave(window, cx)
                }))
            }
            SidebarNameItem::ChangeProjectIcon => {
                let on_icon = hooks.on_change_project_icon.clone();
                menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    on_icon(window, cx)
                }))
            }
            SidebarNameItem::SwitchVault => menu,
        }
    })
}