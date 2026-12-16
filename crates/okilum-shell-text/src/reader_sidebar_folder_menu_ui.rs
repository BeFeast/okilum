//! Folder tree row context menu items below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_sidebar_tree_row_ui::{SidebarTreeRowOp, TreeRowDispatch};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
pub fn append_folder_tree_menu(
    menu: PopupMenu,
    folder: String,
    make_project: bool,
    project_action_label: &'static str,
    dispatch: TreeRowDispatch,
) -> PopupMenu {
    let menu = menu.when(make_project, |menu| {
        let dispatch = dispatch.clone();
        let folder = folder.clone();
        menu.item(
            PopupMenuItem::new(project_action_label).on_click(move |_, window, cx| {
                dispatch(
                    SidebarTreeRowOp::OpenNewProject(folder.clone()),
                    window,
                    cx,
                );
            }),
        )
        .separator()
    });
    let subtree = |label: &'static str, expand: bool| {
        let dispatch = dispatch.clone();
        let folder = folder.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            dispatch(
                SidebarTreeRowOp::SetFolderSubtree {
                    folder: folder.clone(),
                    expand,
                },
                window,
                cx,
            );
        })
    };
    let create = |label: &'static str, directory: bool| {
        let dispatch = dispatch.clone();
        let folder = folder.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            dispatch(
                SidebarTreeRowOp::CreateInFolder {
                    folder: folder.clone(),
                    directory,
                },
                window,
                cx,
            );
        })
    };
    menu.when(cfg!(any(unix, windows)), |menu| {
        menu.item(create("New File", false))
            .item(create("New Folder", true))
    })
    .separator()
    .item(subtree("Expand all subfolders", true))
    .item(subtree("Collapse all subfolders", false))
}