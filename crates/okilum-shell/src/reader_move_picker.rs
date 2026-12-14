//! Folder destinations from the loaded inventory; writes use the shared move pipeline.
use super::*;
use gpui_component::WindowExt;
use okilum_core::vault::EntryKind;
use okilum_shell_text::reader_move::{move_error, valid_destination};
pub(super) use okilum_shell_text::reader_move_picker::{
    bind_keys, CloseFolderPicker, FolderAccept, FolderNext, FolderPicker, FolderPickerHost,
    FolderPrevious, MoveToFolder, Purpose, TreeDrag,
};
use std::rc::Rc;

fn picker_host(reader: WeakEntity<Reader>) -> FolderPickerHost {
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
    .on_drop(move |drag: &TreeDrag, window, cx| {
        let _ = reader.update(cx, |r, cx| {
            if let Err(error) = r.move_to_folder(&drag.root, &drag.from, &folder, None, window, cx)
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
    })
}
pub(super) fn draggable(
    row: Stateful<Div>,
    root: PathBuf,
    from: String,
    label: String,
) -> Stateful<Div> {
    row.on_drag(TreeDrag { root, from, label }, |drag, _, _, cx| {
        cx.new(|_| drag.clone())
    })
}

#[derive(Default)]
pub(super) struct PickerState {
    active: Option<(Entity<FolderPicker>, Point<Pixels>)>,
    recent: std::collections::BTreeMap<PathBuf, Vec<String>>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn picker_and_tree_drop_use_link_move_and_exact_undo(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            super::super::bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Source/Child")).unwrap();
        std::fs::create_dir(root.join("Target")).unwrap();
        std::fs::create_dir(root.join("_Target")).unwrap();
        std::fs::create_dir(root.join("@Target")).unwrap();
        std::fs::write(root.join("Source/Note.md"), "# Note\r\n").unwrap();
        std::fs::write(root.join("Source/data.bin"), [0, 255, 7]).unwrap();
        std::fs::write(root.join("Start.md"), "[[Source/Note]]\n").unwrap();
        let root = root.canonicalize().unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Start.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            // Guards must be visible without starting a write. The remainder of
            // this test positively exercises move, rename and exact Undo.
            r.choose_move_folder(String::new(), None, window, cx);
            assert_eq!(
                r.link_notice.as_deref(),
                Some("Select a note or folder first.")
            );
            assert!(r.move_picker.active.is_none());
            r.note_move_pending = true;
            r.link_notice = None;
            r.choose_move_folder("Source/Note.md".into(), None, window, cx);
            assert_eq!(
                r.link_notice.as_deref(),
                Some("Finish the current file operation first.")
            );
            assert!(r.move_picker.active.is_none());
            r.link_notice = None;
            r.begin_rename("Source/Note.md".into(), window, cx);
            assert_eq!(
                r.link_notice.as_deref(),
                Some("Finish the current file operation first.")
            );
            assert!(r.renaming.is_none());
            r.link_notice = None;
            r.new_note(None, window, cx);
            assert_eq!(
                r.link_notice.as_deref(),
                Some("Finish the current file operation first.")
            );
            assert!(r.creation.is_none());
            r.note_move_pending = false;
            r.link_notice = None;
            assert_eq!(
                std::fs::read(root.join("Source/Note.md")).unwrap(),
                b"# Note\r\n"
            );
            r.choose_move_folder("Source/Note.md".into(), None, window, cx);
            let folders = &r.move_picker.active.as_ref().unwrap().0.read(cx).folders;
            assert!(
                folders.iter().any(|path| path == "_Target"),
                "#2847 ordinary underscore destination"
            );
            assert!(
                !folders.iter().any(|path| path == "@Target"),
                "hidden positive control"
            );
            assert!(
                !window.has_active_dialog(cx),
                "Move picker must not open a modal"
            );
        });
        visual.run_until_parked();
        visual.simulate_input("Target");
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual.debug_bounds("move-folder-0").is_none(),
            "Escape must close the picker"
        );
        assert!(root.join("Source/Note.md").exists());
        assert!(!root.join("Target/Note.md").exists());
        reader.update_in(visual, |r, window, cx| {
            r.choose_move_folder("Source/Note.md".into(), None, window, cx);
            let folders = &r.move_picker.active.as_ref().unwrap().0.read(cx).folders;
            assert!(
                folders.iter().any(|path| path == "_Target"),
                "#2847 ordinary underscore destination"
            );
            assert!(
                !folders.iter().any(|path| path == "@Target"),
                "hidden positive control"
            );
            assert!(
                !window.has_active_dialog(cx),
                "Move picker must not open a modal"
            );
        });
        visual.run_until_parked();
        visual.simulate_input("Target");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(root.join("Target/Note.md").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("Start.md")).unwrap(),
            "[[Target/Note]]\n"
        );
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let undo = visual.debug_bounds("undo-move").expect("move Undo");
        visual.simulate_click(undo.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            std::fs::read(root.join("Source/Note.md")).unwrap(),
            b"# Note\r\n"
        );
        reader.update_in(visual, |r, window, cx| {
            assert!(r
                .move_to_folder(&root, "Source", "Source/Child", None, window, cx)
                .is_err());
            assert!(r
                .move_to_folder(temp.path(), "Source", "Target", None, window, cx)
                .is_err());
            r.reveal_in_tree("Source", window, cx);
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let source = visual
            .debug_bounds("tree-row-Source")
            .expect("source folder")
            .center();
        let target = visual
            .debug_bounds("tree-row-Target")
            .expect("destination folder")
            .center();
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            source + point(px(10.), px(0.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        visual.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(
            !root.join("Source").exists(),
            "the actual drop must move the folder"
        );
        assert_eq!(
            std::fs::read(root.join("Target/Source/data.bin")).unwrap(),
            [0, 255, 7]
        );
        assert_eq!(
            std::fs::read_to_string(root.join("Start.md")).unwrap(),
            "[[Source/Note]]\n"
        );
        reader.read_with(visual, |r, _| {
            assert_eq!(
                r.vault.resolve_from("Source/Note", "Start.md").path(),
                Some("Target/Source/Note.md")
            );
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let undo = visual.debug_bounds("undo-move").expect("folder move Undo");
        visual.simulate_click(undo.center(), Modifiers::default());
        // Check before background index/watcher work can repair the tree. The
        // open note is unrelated to the moved folder (the QA reproduction).
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.current_rel, "Start.md");
            assert!(r.tree.rows.iter().any(|row| row.path == "Source"));
            assert!(!r.tree.rows.iter().any(|row| row.path == "Target/Source"));
        });
        visual.run_until_parked();
        // Recent destinations outrank alphabetical entries; outside click dismisses
        // without intercepting the rest of the window or opening a modal.
        reader.update_in(visual, |r, window, cx| {
            r.choose_move_folder("Source/Note.md".into(), None, window, cx);
            let picker = &r.move_picker.active.as_ref().unwrap().0;
            assert_eq!(picker.read(cx).matches.first().unwrap(), "Target");
            assert!(!window.has_active_dialog(cx));
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = visual.debug_bounds("move-folder-popover").unwrap();
        let outside = if bounds.origin.x > px(10.) {
            point(px(1.), px(1.))
        } else {
            point(bounds.right() + px(10.), px(1.))
        };
        visual.simulate_click(outside, Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.move_picker.active.is_none()));
        // Verify actual arrow bindings with multiple choices, not a one-result query.
        let picker = reader.update_in(visual, |r, window, cx| {
            let picker = cx.new(|cx| {
                FolderPicker::new(
                    picker_host(reader.downgrade()),
                    root.clone(),
                    Purpose::Move("Source/Note.md".into(), None),
                    vec!["Target".into(), "Target alternate".into()],
                    0,
                    window,
                    cx,
                )
            });
            r.move_picker.active = Some((picker.clone(), point(px(20.), px(60.))));
            cx.notify();
            picker
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("down");
        assert_eq!(picker.read_with(visual, |p, _| p.selected), 1);
        visual.simulate_keystrokes("up");
        assert_eq!(picker.read_with(visual, |p, _| p.selected), 0);
        visual.simulate_keystrokes("escape");
        assert!(root.join("Source/Child").is_dir());
        assert_eq!(
            std::fs::read_to_string(root.join("Start.md")).unwrap(),
            "[[Source/Note]]\n"
        );
    }
}
