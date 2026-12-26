//! Explicit context-scoped relocation UI; opening/previewing never migrates.
use super::*;
use gpui_component::WindowExt as _;
pub(crate) use okilum_shell_kit::reader_service_storage::{
    command_line, OpenServiceStorage, Storage,
};
use std::rc::Rc;

pub(crate) fn new_storage(
    root: PathBuf,
    relative: String,
    state: Option<PathBuf>,
    owner: WeakEntity<Reader>,
    window: &mut Window,
    cx: &mut Context<Storage>,
) -> Storage {
    Storage::new(
        root,
        relative,
        state,
        Rc::new(move |window, cx| {
            let _ = owner.update(cx, |reader, cx| reader.refresh_service_metadata(window, cx));
        }),
        window,
        cx,
    )
}

impl Reader {
    pub(super) fn open_service_storage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.file_menu = None;
        let root = self.vault_root.clone();
        let relative = self
            .project_navigation
            .active
            .as_ref()
            .and_then(|p| p.folder.strip_prefix(&root).ok())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.default_new_project_folder());
        let state = self.session_directory.clone();
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| new_storage(root, relative, state, owner, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Project service storage")
                .width(px(700.))
                .on_ok(|_, _, _| false)
                .child(view.clone())
        });
    }
}
