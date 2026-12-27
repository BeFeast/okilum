//! Folder picker popover and tree drag preview for move/create destinations.
use crate::reader_move::{folder_label, move_error, valid_destination};
use gpui::{
    div, prelude::FluentBuilder as _, px, App, AppContext as _, Context, Div, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_base::ElementExt as _;
use gpui_component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, Icon, IconName, Sizable as _,
};
use okilum_shell_kit::brand;
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

gpui::actions!(
    tree_move,
    [
        MoveToFolder,
        FolderNext,
        FolderPrevious,
        FolderAccept,
        CloseFolderPicker
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::key_binding("enter", FolderAccept, Some("MoveFolderPicker > Input")),
        gpui::key_binding("down", FolderNext, Some("MoveFolderPicker > Input")),
        gpui::key_binding("up", FolderPrevious, Some("MoveFolderPicker > Input")),
        gpui::key_binding(
            "escape",
            CloseFolderPicker,
            Some("MoveFolderPicker > Input"),
        ),
    ]);
}

#[derive(Clone)]
pub struct TreeDrag {
    pub root: PathBuf,
    pub from: String,
    pub label: String,
}

impl Render for TreeDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = brand::palette(cx);
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(p.surface)
            .text_color(p.text)
            .shadow_md()
            .child(self.label.clone())
    }
}

pub type TreeDropFn = Rc<dyn Fn(&TreeDrag, &str, &mut Window, &mut App)>;

/// A folder row (or the Folders header for vault root) is the only drop target.
pub fn drop_target(
    row: Stateful<Div>,
    root: PathBuf,
    folder: String,
    on_drop: TreeDropFn,
) -> Stateful<Div> {
    let allowed_root = root.clone();
    let allowed_folder = folder.clone();
    let highlight_root = root;
    let highlight_folder = folder.clone();
    row.can_drop(move |item, _, _| {
        item.downcast_ref::<TreeDrag>().is_some_and(|drag| {
            drag.root == allowed_root && valid_destination(&drag.from, &allowed_folder)
        })
    })
    .drag_over::<TreeDrag>(move |style, drag, _, cx| {
        if drag.root == highlight_root && valid_destination(&drag.from, &highlight_folder) {
            style
                .bg(brand::palette(cx).selected)
                .border_1()
                .border_color(brand::palette(cx).focus)
        } else {
            style
        }
    })
    .on_drop(move |drag: &TreeDrag, window, cx| on_drop(drag, &folder, window, cx))
}

pub fn draggable(row: Stateful<Div>, root: PathBuf, from: String, label: String) -> Stateful<Div> {
    row.on_drag(TreeDrag { root, from, label }, |drag, _, _, cx| {
        cx.new(|_| drag.clone())
    })
}

/// What a chosen folder is for.
pub enum Purpose {
    /// Move this item into the folder.
    Move(String, Option<[u8; 32]>),
    /// Create the inline New note / New folder there; `scope` is the tree's
    /// root, shown as «/».
    Create { scope: String },
}

/// How the destination list names `folder`: the root is «/», the rest is
/// relative to it.
pub fn creation_folder_label(scope: &str, folder: &str) -> String {
    if folder == scope {
        return if scope.is_empty() {
            "/  Vault root".into()
        } else {
            "/  Project root".into()
        };
    }
    let relative = if scope.is_empty() {
        folder
    } else {
        folder
            .strip_prefix(scope)
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(folder)
    };
    relative.replace('/', " › ")
}

pub type ClosePickerFn = Rc<dyn Fn(bool, bool, &mut Window, &mut App)>;
pub type SetCreationFolderFn = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type MoveToFolderFn = Rc<
    dyn Fn(
        &Path,
        &str,
        &str,
        Option<[u8; 32]>,
        &mut Window,
        &mut App,
    ) -> Result<anyhow::Result<()>, ()>,
>;
pub type RecordRecentFn = Rc<dyn Fn(&Path, &str, &mut App)>;

#[derive(Clone)]
pub struct FolderPickerHost {
    pub close: ClosePickerFn,
    pub set_creation_folder: SetCreationFolderFn,
    pub move_to_folder: MoveToFolderFn,
    pub record_recent: RecordRecentFn,
}

pub struct FolderPicker {
    host: FolderPickerHost,
    root: PathBuf,
    pub purpose: Purpose,
    pub folders: Vec<String>,
    pub matches: Vec<String>,
    pub selected: usize,
    scroll: ScrollHandle,
    focus_on_mount: bool,
    input: Entity<InputState>,
    error: Option<SharedString>,
    _subscription: Subscription,
}

impl FolderPicker {
    pub fn new(
        host: FolderPickerHost,
        root: PathBuf,
        purpose: Purpose,
        folders: Vec<String>,
        selected: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search folders…"));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.filter(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.accept(window, cx),
                _ => {}
            });
        let matches: Vec<String> = folders.iter().take(100).cloned().collect();
        let selected = selected.min(matches.len().saturating_sub(1));
        let scroll = ScrollHandle::new();
        scroll.scroll_to_item(selected);
        Self {
            host,
            root,
            purpose,
            matches,
            folders,
            selected,
            scroll,
            focus_on_mount: true,
            input,
            error: None,
            _subscription: subscription,
        }
    }

    fn label(&self, folder: &str) -> String {
        match &self.purpose {
            Purpose::Move(..) => folder_label(folder),
            Purpose::Create { scope } => creation_folder_label(scope, folder),
        }
    }

    fn filter(&mut self, cx: &App) {
        let query = self.input.read(cx).value().to_lowercase();
        self.matches = self
            .folders
            .iter()
            .filter(|f| {
                f.to_lowercase().contains(&query) || self.label(f).to_lowercase().contains(&query)
            })
            .take(100)
            .cloned()
            .collect();
        self.selected = 0;
        self.scroll.scroll_to_top_of_item(0);
        self.error = None;
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.matches.is_empty() {
            self.selected = self
                .selected
                .saturating_add_signed(delta)
                .min(self.matches.len() - 1);
        }
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn close(&self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let creating = matches!(self.purpose, Purpose::Create { .. });
        (self.host.close)(creating, restore_focus, window, cx);
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.matches.get(self.selected) else {
            return;
        };
        let (from, expected) = match &self.purpose {
            Purpose::Move(from, expected) => (from.clone(), *expected),
            Purpose::Create { .. } => {
                let folder = folder.clone();
                (self.host.set_creation_folder)(&folder, window, cx);
                return;
            }
        };
        let result = (self.host.move_to_folder)(&self.root, &from, folder, expected, window, cx);
        match result {
            Ok(Ok(())) => {
                (self.host.record_recent)(&self.root, folder, cx);
                self.close(true, window, cx);
            }
            Ok(Err(error)) => {
                self.error = Some(move_error(&error));
                cx.notify();
            }
            Err(()) => {
                self.error = Some("The note window closed.".into());
                cx.notify();
            }
        }
    }
}

impl Render for FolderPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_on_mount) {
            let input = self.input.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.focus(window, cx))
            });
        }
        let p = brand::palette(cx);
        let creating = matches!(self.purpose, Purpose::Create { .. });
        let labels: Vec<String> = self.matches.iter().map(|f| self.label(f)).collect();
        v_flex()
            .id("move-folder-popover")
            .debug_selector(|| "move-folder-popover".into())
            .occlude()
            .on_prepaint(gpui_base::GlobalState::record_native_overlay)
            .w(px(if creating { 280. } else { 360. }))
            .p_2()
            .rounded_lg()
            .shadow_lg()
            .bg(p.surface)
            .text_color(p.text)
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(false, window, cx)))
            .key_context("MoveFolderPicker")
            .gap_2()
            .on_action(cx.listener(|this, _: &FolderAccept, window, cx| this.accept(window, cx)))
            .on_action(cx.listener(|this, _: &FolderNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &FolderPrevious, _, cx| this.step(-1, cx)))
            .on_action(
                cx.listener(|this, _: &CloseFolderPicker, window, cx| this.close(true, window, cx)),
            )
            .child(Input::new(&self.input).prefix(Icon::new(IconName::Search).small()))
            .when_some(self.error.clone(), |d, error| {
                d.child(div().text_size(px(12.)).text_color(p.danger).child(error))
            })
            .child(
                v_flex()
                    .id("move-folder-results")
                    .track_scroll(&self.scroll)
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .when(self.matches.is_empty(), |d| {
                        d.child(div().py_2().text_color(p.text_muted).child("—"))
                    })
                    .children(labels.into_iter().enumerate().map(|(i, label)| {
                        h_flex()
                            .id(("move-folder", i))
                            .debug_selector(move || format!("move-folder-{i}"))
                            .px_2()
                            // The destination list is compact (#1512).
                            .when(creating, |d| d.py_1())
                            .when(!creating, |d| d.py_2())
                            .gap_2()
                            .rounded_md()
                            .cursor_pointer()
                            .when(i == self.selected, |d| d.bg(p.selected))
                            .hover(move |d| d.bg(p.selected))
                            .child(Icon::new(IconName::Folder).small())
                            .child(div().flex_1().min_w_0().text_ellipsis().child(label))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected = i;
                                this.accept(window, cx);
                            }))
                    })),
            )
    }
}
