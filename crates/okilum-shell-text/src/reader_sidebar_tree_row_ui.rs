//! Sidebar tree body row rendering below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_move_picker;
use crate::reader_sidebar_actions::SideItem;
use okilum_shell_kit::quick_open::NavEntry;
use gpui::FontWeight;
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use okilum_core::vault::EntryKind;
use okilum_shell_kit::{brand, reader_sidebar::tree_chrome::tree_row_base, reader_tree};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub type TreeRowDispatch = Rc<dyn Fn(SidebarTreeRowOp, &mut Window, &mut App)>;
pub type TreeRowDropWrap = Rc<dyn Fn(Stateful<Div>, PathBuf, String) -> Stateful<Div>>;
pub type TreeRowContextMenu = Rc<
    dyn Fn(PopupMenu, String, &mut Window, &mut Context<PopupMenu>) -> PopupMenu,
>;
pub type TreeRowListHover =
    Rc<dyn Fn(Stateful<Div>, &Path, NavEntry, usize) -> AnyElement>;
pub type TreeRowRulesBadge = Rc<dyn Fn(String) -> AnyElement>;
pub type TreeRowDisclosureFn =
    Rc<dyn Fn(&reader_tree::Row, &ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Debug)]
pub enum SidebarTreeRowOp {
    TogglePin(String),
    ChooseCreationTemplate(Option<String>),
    ChooseCreationFolder,
    TreeRowClick {
        row: reader_tree::Row,
        directory: bool,
        control_or_platform: bool,
        shift: bool,
        alt_deep: bool,
        click_count: usize,
    },
    OpenNewProject(String),
    SetFolderSubtree { folder: String, expand: bool },
    CreateInFolder { folder: String, directory: bool },
}

#[derive(Clone)]
pub struct SidebarTreeRowHost {
    pub palette: brand::Palette,
    pub tokens: brand::ReaderPalette,
    pub pinned: Rc<BTreeSet<String>>,
    pub tree_current: String,
    pub tree_focused: bool,
    pub cursor: Option<String>,
    pub selection: Rc<BTreeSet<String>>,
    pub rules_root: PathBuf,
    pub published_generation: u64,
    pub drag_root: Option<PathBuf>,
    pub dispatch: TreeRowDispatch,
    pub folder_drop_target: TreeRowDropWrap,
    pub toggle_disclosure: TreeRowDisclosureFn,
    pub rules_badge: TreeRowRulesBadge,
    pub list_hover: TreeRowListHover,
    pub file_context_menu: TreeRowContextMenu,
    pub folder_context_menu: TreeRowContextMenu,
}

pub fn render_sidebar_tree_row(
    host: &SidebarTreeRowHost,
    item: SideItem,
    ix: usize,
    cx: &App,
) -> AnyElement {
    let row_base = tree_row_base;
    let dispatch = host.dispatch.clone();
    let pin = move |path: String, group: SharedString, on: bool| {
        let dispatch = dispatch.clone();
        div()
            .id(SharedString::from(format!("pin-{group}")))
            .flex_none()
            .opacity(if on { 1. } else { 0. })
            .group_hover(group, |s| s.opacity(1.))
            .child(
                Icon::default()
                    .path(brand::READER_PIN_ICON)
                    .xsmall()
                    .text_color(if on { host.palette.accent } else { host.tokens.text_faint }),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                dispatch(SidebarTreeRowOp::TogglePin(path.clone()), window, cx);
            })
    };
    match item {
        #[cfg(any(unix, windows))]
        SideItem::Rename(input, depth, directory) => row_base("inline-rename-row".into())
            .debug_selector(|| "inline-rename-row".into())
            .key_context("InlineRename")
            // Consume Input's propagated submit before text fallback can
            // replace a selected filename with an empty newline.
            .on_action(|_: &gpui_component::input::Enter, _, cx| {
                cx.stop_propagation();
            })
            .pl(px(18. + depth as f32 * 14.))
            .child(
                Icon::new(if directory {
                    IconName::Folder
                } else {
                    IconName::FileText
                })
                .small(),
            )
            .child(div().flex_1().min_w_0().child(Input::new(&input).small()))
            .into_any_element(),
        #[cfg(any(unix, windows))]
        SideItem::Create(input, depth, directory, ..) => {
            row_base("inline-create-row".into())
                .debug_selector(|| "inline-create-row".into())
                .key_context("InlineCreate")
                .on_action(|_: &gpui_component::input::Enter, _, cx| {
                    cx.stop_propagation();
                })
                .pl(px(18. + depth as f32 * 14.))
                .child(
                    Icon::new(if directory {
                        IconName::Folder
                    } else {
                        IconName::FileText
                    })
                    .small(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "create-name-input".into())
                        .child(Input::new(&input).small()),
                )
                .into_any_element()
        }
        #[cfg(any(unix, windows))]
        SideItem::CreateOptions(depth, directory, templates, selected, destination) => {
            let (destination, destination_tip) = destination;
            let dispatch = host.dispatch.clone();
            let dispatch_picker = host.dispatch.clone();
            let selected_for_menu = selected.clone();
            row_base("inline-create-options".into())
                .debug_selector(|| "inline-create-options".into())
                .pl(px(18. + depth as f32 * 14.))
                .when(!directory, move |row| {
                    let dispatch = dispatch_picker.clone();
                    let selected = selected_for_menu.clone();
                    row.child(
                        Button::new("create-template-picker")
                            .ghost()
                            .small()
                            // Says what it is: «Template» until one is
                            // chosen, then its name (#1351).
                            .label(
                                selected
                                    .as_deref()
                                    .unwrap_or("Template")
                                    .trim_end_matches(".md")
                                    .chars()
                                    .take(10)
                                    .collect::<String>(),
                            )
                            .icon(IconName::ChevronDown)
                            .tooltip(format!(
                                "Template: {}",
                                selected
                                    .as_deref()
                                    .unwrap_or("standard note")
                                    .trim_end_matches(".md")
                            ))
                            .dropdown_menu_with_anchor(
                                Anchor::TopRight,
                                move |menu, _, _| {
                                    let dispatch = dispatch.clone();
                                    let mut menu = menu.item({
                                        let dispatch = dispatch.clone();
                                        PopupMenuItem::new("Standard note")
                                            .checked(selected.is_none())
                                            .on_click(move |_, window, cx| {
                                                dispatch(
                                                    SidebarTreeRowOp::ChooseCreationTemplate(
                                                        None,
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                            })
                                    });
                                    for name in &templates {
                                        let dispatch = dispatch.clone();
                                        let value = Some(name.clone());
                                        let checked = selected.as_ref() == value.as_ref();
                                        menu = menu.item(
                                            PopupMenuItem::new(
                                                name.trim_end_matches(".md").to_owned(),
                                            )
                                            .checked(checked)
                                            .on_click(move |_, window, cx| {
                                                dispatch(
                                                    SidebarTreeRowOp::ChooseCreationTemplate(
                                                        value.clone(),
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        );
                                    }
                                    menu
                                },
                            ),
                    )
                })
                // Where it will be created, changeable before Enter
                // (#1512): «in: /» is the vault (or project) root.
                .child(
                    Button::new("create-destination")
                        .ghost()
                        .small()
                        .label(destination)
                        .dropdown_caret(true)
                        .tooltip(destination_tip)
                        .debug_selector(|| "create-destination".into())
                        .on_click(move |_, window, cx| {
                            dispatch(SidebarTreeRowOp::ChooseCreationFolder, window, cx);
                        }),
                )
                .into_any_element()
        }
        #[cfg(any(unix, windows))]
        SideItem::CreateError(error, depth) => {
            row_base(format!("inline-create-error-{ix}").into())
                .pl(px(38. + depth as f32 * 14.))
                .text_color(host.palette.danger)
                .text_size(px(12.))
                .child(error.clone())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(error.clone()).build(window, cx)
                })
                .into_any_element()
        }
        SideItem::Empty(text) => row_base(SharedString::from(format!("side-empty-{ix}")))
            .pl(px(30.))
            .text_xs()
            .text_color(host.tokens.text_faint)
            .child(text)
            .into_any_element(),
        SideItem::Tree(row) => {
            use okilum_core::vault_descriptor::NestedBoundary;
            let directory = row.kind == EntryKind::Directory;
            let is_selected = host.selection.contains(&row.path);
            let is_current =
                is_selected || (host.selection.len() < 2 && row.path == host.tree_current);
            let is_cursor = host.cursor.as_ref() == Some(&row.path);
            let label = row.label.clone();
            let vault_name = match &row.nested_boundary {
                Some(NestedBoundary::Vault(name)) => Some(name),
                _ => None,
            };
            let icon = match row.kind {
                EntryKind::Directory if vault_name.is_some() => None,
                EntryKind::Directory if row.depth == 0 && row.nested_boundary.is_none() => {
                    None
                }
                EntryKind::Directory if row.expanded => Some(IconName::FolderOpen),
                EntryKind::Directory => Some(IconName::Folder),
                // The folder's index note has its own glyph (#1512).
                EntryKind::Markdown if row.index => Some(IconName::BookOpen),
                EntryKind::Markdown => Some(IconName::FileText),
                EntryKind::Attachment => Some(IconName::File),
            };
            let group = SharedString::from(format!("tree-row-{}", row.path));
            let pinnable =
                row.kind != EntryKind::Attachment && !(directory && row.depth == 0);
            let on = host.pinned.contains(&row.path);
            let path = row.path.clone();
            row_base(group.clone())
                .map(|d| {
                    #[cfg(any(unix, windows))]
                    let d = if let Some(root) = host.drag_root.clone() {
                        let d = if host.selection.len() < 2
                            && (directory || row.kind == EntryKind::Markdown)
                        {
                            reader_move_picker::draggable(
                                d,
                                root.clone(),
                                row.path.clone(),
                                label.clone(),
                            )
                        } else {
                            d
                        };
                        if directory {
                            (host.folder_drop_target)(d, root, row.path.clone())
                        } else {
                            d
                        }
                    } else {
                        d
                    };
                    d
                })
                .debug_selector({
                    let group = group.clone();
                    move || group.to_string()
                })
                .group(group.clone())
                .pl(px(4. + row.depth as f32 * 14.))
                .when(directory, |d| {
                    let path = if let Some(name) = vault_name {
                        format!("Separate vault “{name}”\n{}", row.path)
                    } else if row.agent_shim {
                        format!("{}\nAGENTS.md import shim", row.path)
                    } else {
                        row.path.clone()
                    };
                    d.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(path.clone())
                            .build(window, cx)
                    })
                })
                .cursor_pointer()
                .when(is_current, |d| {
                    d.bg(host.palette.selected).font_weight(FontWeight::MEDIUM)
                })
                .when(!is_current, |d| d.hover(move |d| d.bg(host.tokens.hover)))
                .when(is_cursor && host.tree_focused, |d| {
                    d.border_1().border_color(host.palette.focus)
                })
                .when(is_cursor && !host.tree_focused && !is_current, |d| {
                    d.bg(host.palette.selected.opacity(0.5))
                })
                .when(directory && row.depth == 0, |d| {
                    d.font_weight(FontWeight::SEMIBOLD)
                })
                // Archive stays visible but recedes (#369);
                // hidden items shown on demand too (#395).
                .when((row.archived || row.hidden) && !is_current, |d| {
                    d.text_color(host.palette.text_muted).opacity(0.75)
                })
                // The index note recedes under its folder (#1512).
                .when(row.index && !is_current, |d| d.text_color(host.palette.text_muted))
                .child(if directory {
                    let toggle_disclosure = host.toggle_disclosure.clone();
                    let toggle_row = row.clone();
                    div()
                        .id(SharedString::from(format!(
                            "folder-disclosure-{}",
                            row.path
                        )))
                        .debug_selector({
                            let path = row.path.clone();
                            move || format!("folder-disclosure-{path}")
                        })
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            if event.click_count() != 1 {
                                return;
                            }
                            toggle_disclosure(&toggle_row, event, window, cx);
                        })
                        .child(
                            Icon::new(if row.expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .xsmall()
                            .text_color(host.tokens.text_faint),
                        )
                        .into_any_element()
                } else {
                    div().w(px(14.)).flex_none().into_any_element()
                })
                .when_some(icon, |d, icon| {
                    d.child(Icon::new(icon).small().text_color(host.palette.text_muted))
                })
                .when(vault_name.is_some(), |d| d.child(brand::logo(14., cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(label),
                )
                .when_some(row.agent_rules.clone(), |d, rules| {
                    d.child((host.rules_badge)(rules))
                })
                .when(pinnable, |d| d.child(pin(path, group.clone(), on)))
                .on_click({
                    let dispatch = host.dispatch.clone();
                    let row = row.clone();
                    move |event, window, cx| {
                        let modifiers = event.modifiers();
                        dispatch(
                            SidebarTreeRowOp::TreeRowClick {
                                row: row.clone(),
                                directory,
                                control_or_platform: modifiers.control || modifiers.platform,
                                shift: modifiers.shift,
                                alt_deep: directory && modifiers.alt,
                                click_count: event.click_count(),
                            },
                            window,
                            cx,
                        );
                    }
                })
                .map(|d| {
                    if !directory {
                        let file_rel = row.path.clone();
                        let preview = NavEntry {
                            path: file_rel.clone(),
                            label: row.label.clone(),
                            ..Default::default()
                        };
                        return div()
                            .id(("tree-file-hover", ix))
                            .w_full()
                            .child(
                                (host.list_hover)(d, &host.rules_root, preview, ix),
                            )
                            .context_menu({
                            let file_menu = host.file_context_menu.clone();
                            let file_rel = file_rel.clone();
                            move |menu, window, cx| file_menu(menu, file_rel.clone(), window, cx)
                        })
                            .into_any_element();
                    }
                    let folder = row.path.clone();
                    d.context_menu({
                        let folder_menu = host.folder_context_menu.clone();
                        let folder = folder.clone();
                        move |menu, window, cx| folder_menu(menu, folder.clone(), window, cx)
                    })
                    .into_any_element()
                })
        }
    }
}

pub fn sidebar_tree_row_renderer(
    host: Rc<SidebarTreeRowHost>,
) -> Rc<dyn Fn(SideItem, usize, &App) -> AnyElement> {
    Rc::new(move |item, ix, cx| render_sidebar_tree_row(&host, item, ix, cx))
}
