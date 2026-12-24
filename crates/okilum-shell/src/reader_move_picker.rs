//! Folder destinations from the loaded inventory; writes use the shared move pipeline.
use super::*;
use gpui_component::WindowExt;
use okilum_core::vault::EntryKind;
use okilum_shell_text::reader_move::{move_error, valid_destination};
pub(super) use okilum_shell_text::reader_move_picker::{
    bind_keys, CloseFolderPicker, FolderAccept, FolderNext, FolderPicker, FolderPickerHost,
    FolderPrevious, MoveToFolder, Purpose,
};
use std::rc::Rc;

pub(crate) fn picker_host(reader: WeakEntity<Reader>) -> FolderPickerHost {
    let close_reader = reader.clone();
    let create_reader = reader.clone();
    let move_reader = reader.clone();
    let recent_reader = reader;
    FolderPickerHost {
        close: Rc::new(move |creating, restore_focus, window, cx| {
            let _ = close_reader.update(cx, |reader, cx| {
                reader.move_picker.active = None;
                if restore_focus {
                    // Back to the name being typed, not away from the row.
                    if let Some(create) = reader.creation.as_ref().filter(|_| creating) {
                        let input = create.input.clone();
                        input.update(cx, |input, cx| input.focus(window, cx));
                    } else {
                        reader.focus_handle.focus(window, cx);
                    }
                }
                cx.notify();
            });
        }),
        set_creation_folder: Rc::new(move |folder, window, cx| {
            let _ = create_reader.update(cx, |reader, cx| {
                reader.move_picker.active = None;
                reader.set_creation_folder(folder, window, cx);
            });
        }),
        move_to_folder: Rc::new(move |root, from, folder, expected, window, cx| {
            move_reader
                .update(cx, |r, cx| {
                    let result = r.move_to_folder(root, from, folder, expected, window, cx);
                    if let Err(error) = &result {
                        r.trace_file_operation(
                            "move",
                            "failed",
                            from,
                            Some(&format!("{error:#}")),
                            cx,
                        );
                    }
                    result
                })
                .map_err(|_| ())
        }),
        record_recent: Rc::new(move |root, folder, cx| {
            let _ = recent_reader.update(cx, |reader, _| {
                let recent = reader
                    .move_picker
                    .recent
                    .entry(root.to_path_buf())
                    .or_default();
                recent.retain(|p| p != folder);
                recent.insert(0, folder.to_owned());
                recent.truncate(8);
            });
        }),
    }
}

/// A folder row (or the Folders header for vault root) is the only drop target.
pub(super) fn drop_target(
    row: Stateful<Div>,
    reader: WeakEntity<Reader>,
    root: PathBuf,
    folder: String,
) -> Stateful<Div> {
    okilum_shell_text::reader_move_picker::drop_target(
        row,
        root,
        folder,
        Rc::new(move |drag, folder, window, cx| {
            let _ = reader.update(cx, |r, cx| {
                if let Err(error) =
                    r.move_to_folder(&drag.root, &drag.from, folder, None, window, cx)
                {
                    r.trace_file_operation(
                        "move",
                        "failed",
                        &drag.from,
                        Some(&format!("{error:#}")),
                        cx,
                    );
                    reader_toast::error(move_error(&error), window, cx);
                }
            });
        }),
    )
}

#[derive(Default)]
pub(super) struct PickerState {
    active: Option<(Entity<FolderPicker>, Point<Pixels>)>,
    recent: std::collections::BTreeMap<PathBuf, Vec<String>>,
}

impl PickerState {
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn active_picker(&self) -> Option<&Entity<FolderPicker>> {
        self.active.as_ref().map(|(picker, _)| picker)
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn set_active(&mut self, picker: Entity<FolderPicker>, position: Point<Pixels>) {
        self.active = Some((picker, position));
    }
}

impl Reader {
    pub(super) fn render_move_picker(&self) -> Option<impl IntoElement> {
        self.move_picker.active.as_ref().map(|(picker, position)| {
            anchored()
                .position(*position)
                .snap_to_window_with_margin(px(12.))
                .child(picker.clone())
        })
    }

    pub(super) fn move_to_folder(
        &mut self,
        root: &Path,
        from: &str,
        folder: &str,
        expected: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(!self.read_only, "This vault is read-only.");
        anyhow::ensure!(root == self.vault_root, "The open vault changed");
        anyhow::ensure!(
            expected.is_none() || self.selected_file() == from,
            "The open note changed"
        );
        anyhow::ensure!(
            [from, folder].iter().all(|p| Path::new(p)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))),
            "Choose a destination inside this vault"
        );
        anyhow::ensure!(
            !self.note_move_pending
                && !self.trash_pending
                && self.renaming.is_none()
                && self.creation.is_none(),
            "Finish the current operation first"
        );
        anyhow::ensure!(valid_destination(from, folder), "Choose another folder");
        let meta = std::fs::symlink_metadata(root.join(from))?;
        anyhow::ensure!(
            meta.is_dir()
                || ((meta.is_file() || meta.file_type().is_symlink())
                    && Path::new(from)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))),
            "Choose a note or folder"
        );
        anyhow::ensure!(
            std::fs::symlink_metadata(root.join(folder))?.is_dir(),
            "Destination folder changed"
        );
        let name = Path::new(from)
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("Missing item name"))?;
        self.start_move_preview(&root.join(folder).join(name), from, expected, window, cx)
    }
    pub(super) fn choose_move_folder(
        &mut self,
        from: String,
        expected: Option<[u8; 32]>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let blocked = if from.is_empty() {
            Some("Select a note or folder first.")
        } else if window.has_active_dialog(cx) {
            Some("Finish the open dialog before moving this item.")
        } else if self.note_move_pending
            || self.trash_pending
            || self.renaming.is_some()
            || self.creation.is_some()
        {
            Some("Finish the current file operation first.")
        } else {
            None
        };
        if let Some(reason) = blocked {
            self.file_operation_blocked("move", &from, reason, cx);
            return;
        }
        let mut folders = vec![String::new()];
        folders.extend(
            self.vault
                .entries
                .iter()
                .filter(|e| e.kind == EntryKind::Directory)
                .filter(|e| self.sidebar.show_hidden || !reader_tree::hidden(&e.path))
                .map(|e| e.path.clone()),
        );
        folders.retain(|folder| valid_destination(&from, folder));
        folders.sort();
        folders.dedup();
        if let Some(recent) = self.move_picker.recent.get(&self.vault_root) {
            folders.sort_by_key(|folder| {
                recent
                    .iter()
                    .position(|p| p == folder)
                    .unwrap_or(usize::MAX)
            });
        }
        let reader = cx.weak_entity();
        let root = self.vault_root.clone();
        let picker = cx.new(|cx| {
            FolderPicker::new(
                picker_host(reader),
                root,
                Purpose::Move(from, expected),
                folders,
                0,
                window,
                cx,
            )
        });
        self.move_picker.active = Some((picker, window.mouse_position()));
        cx.notify();
    }

    /// «in: AI ▾» on the inline New note / New folder row (#1512): the
    /// tree's root first («/», the vault or the project folder), then every
    /// folder below it; typing filters, choosing one moves the row there.
    pub(super) fn choose_creation_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(create) = self.creation.as_ref() else {
            return;
        };
        if window.has_active_dialog(cx) || create.root != self.vault_root {
            return;
        }
        let scope = self.tree.scope().to_owned();
        let mut folders = vec![scope.clone()];
        folders.extend(self.tree.folders().into_iter().filter(|folder| {
            !create
                .templates
                .as_ref()
                .is_some_and(|catalog| catalog.contains_target(Path::new(folder)))
        }));
        let selected = folders
            .iter()
            .position(|folder| *folder == create.folder)
            .unwrap_or(0);
        let reader = cx.weak_entity();
        let root = self.vault_root.clone();
        let picker = cx.new(|cx| {
            FolderPicker::new(
                picker_host(reader),
                root,
                Purpose::Create { scope },
                folders,
                selected,
                window,
                cx,
            )
        });
        self.move_picker.active = Some((picker, window.mouse_position()));
        cx.notify();
    }

    /// Closes the destination list of an inline create row, if one is open.
    pub(super) fn close_creation_folder_picker(&mut self, cx: &App) {
        if self
            .move_picker
            .active
            .as_ref()
            .is_some_and(|(picker, _)| matches!(picker.read(cx).purpose, Purpose::Create { .. }))
        {
            self.move_picker.active = None;
        }
    }
}
