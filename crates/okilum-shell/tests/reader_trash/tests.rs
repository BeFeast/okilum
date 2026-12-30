use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::WindowExt;
use okilum_shell::reader_loading_fixture::{
    bind_keys, open_reader as open_window, test_init, Opts, Reader,
};
use okilum_shell_platform::reader_trash_fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
#[gpui::test]
fn trash_during_published_warm_refresh_completes_and_undo_restores(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("Library/Mobile Documents/iCloud~md~obsidian/Documents/Test Vault");
    std::fs::create_dir_all(root.join("Security/Folder")).unwrap();
    std::fs::write(root.join("Security/test.md"), "original").unwrap();
    std::fs::write(root.join("Security/Folder/probe.md"), "folder bytes").unwrap();
    let (reader, visual) = open_window(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("Security/test.md".into()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for relative in ["Security/Folder", "Security/test.md"] {
        reader.update_in(visual, |r, window, cx| {
            r.refresh_inventory(okilum_core::Changes::default(), window, cx);
            let load = r.loading();
            assert!(
                *load.active() && *load.warm() && *load.published(),
                "positive control: real published warm refresh"
            );
            r.delete_path(relative.into(), window, cx);
            assert!(
                r.trash_pending(),
                "Trash request silently dropped during published warm refresh"
            );
        });
        visual.run_until_parked();
        assert!(
            !root.join(relative).exists(),
            "Trash must complete during refresh"
        );
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_pending());
            assert_eq!(r.trash_items().len(), 1);
        });
        reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
        visual.run_until_parked();
        assert!(root.join(relative).exists());
    }
    assert_eq!(
        std::fs::read(root.join("Security/test.md")).unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(root.join("Security/Folder/probe.md")).unwrap(),
        b"folder bytes"
    );
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn delete_and_undo_publish_inventory_search_and_referrers_without_prepare(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("New.md"), "uniquetrashword").unwrap();
    std::fs::write(root.join("Ref.md"), "[[New]]").unwrap();
    let (reader, visual) = open_window(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("New.md".into()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let generation = reader.read_with(visual, |v, _| {
        assert_eq!(v.vault().backlinks("New.md").len(), 1);
        *v.loading().generation()
    });
    reader.update_in(visual, |v, window, cx| {
        v.delete_path("New.md".into(), window, cx)
    });
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("confirm-trash")
        .expect("incoming link confirmation");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.loading().generation(), generation);
        assert!(!v.vault().notes.iter().any(|note| note.path == "New.md"));
        assert!(v.vault().backlinks("New.md").is_empty());
        assert!(v
            .searcher()
            .as_ref()
            .unwrap()
            .search("uniquetrashword", 10)
            .unwrap()
            .is_empty());
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("deleted-note-dont-save").is_none(),
        "our own successful Trash move must not open an external-deletion dialog"
    );
    reader.read_with(visual, |v, _| {
        assert!(v.current_rel().is_empty());
        assert!(!v.deleted_current());
        assert_eq!(v.trash_items().len(), 1);
    });
    let undo = visual
        .debug_bounds("undo-trash")
        .expect("actual Trash Undo action");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(
            v.trash_items().is_empty(),
            "positive control: Undo dispatched and restored at {undo:?}, pending={}, notice={:?}",
            v.trash_pending(),
            v.link_notice()
        );
        assert_eq!(*v.loading().generation(), generation);
        assert!(v.vault().notes.iter().any(|note| note.path == "New.md"));
        assert_eq!(v.vault().backlinks("New.md").len(), 1);
        assert_eq!(
            v.searcher()
                .as_ref()
                .unwrap()
                .search("uniquetrashword", 10)
                .unwrap()
                .len(),
            1
        );
    });
    assert_eq!(
        std::fs::read_to_string(root.join("New.md")).unwrap(),
        "uniquetrashword"
    );
}

#[gpui::test]
fn trash_of_returned_source_keeps_the_earlier_displayed_copy(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    let old = "# Home\n\nonly copy of the earlier displayed version\n";
    let returned = "# Home\n\nexternal returned version\n";
    std::fs::write(root.join("Home.md"), old).unwrap();
    let (reader, visual) = open_reader(cx, &root, &temp);
    std::fs::remove_file(root.join("Home.md")).unwrap();
    reader.update_in(visual, |r, _, cx| {
        assert!(r.track_deleted_note(cx));
    });
    std::fs::write(root.join("Home.md"), returned).unwrap();
    reader.update_in(visual, |r, window, cx| {
        assert!(r.track_deleted_note(cx));
        assert_eq!(r.note_source(), old);
        r.delete_path("Home.md".into(), window, cx);
    });
    visual.run_until_parked();
    assert!(!root.join("Home.md").exists());
    reader.read_with(visual, |r, _| {
        assert_eq!(r.trash_items().len(), 1, "returned version reached Trash");
        assert_eq!(r.current_rel(), "Home.md");
        assert_eq!(
            r.note_source(),
            old,
            "earlier display is still the only copy"
        );
        assert!(r.deleted_current());
    });
    assert!(
        visual.debug_bounds("deleted-note-dont-save").is_some(),
        "a retained external version still requires the explicit leave decision"
    );
    click(visual, "deleted-note-cancel");
    reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("Home.md")).unwrap(),
        returned
    );
    reader.update_in(visual, |r, _, cx| {
        assert!(r.track_deleted_note(cx));
        assert_eq!(
            r.note_source(),
            old,
            "Undo cannot replace the retained display"
        );
        assert_eq!(r.current_rel(), "Home.md");
    });
}

#[gpui::test]
fn trash_toast_expires_at_bottom_and_keyboard_undo_survives_dismissal(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("start.md"), "Keep open").unwrap();
    std::fs::write(root.join("gone.md"), "Exact bytes\r\n").unwrap();
    let (reader, visual) = open_window(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(temp.join("index")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    for dismissal in ["timer", "escape", "close"] {
        let trashed =
            reader_trash_fs::Trashed::test_move(&root, Path::new("gone.md"), &temp.join("Trash"));
        reader.update_in(visual, |r, window, cx| {
            r.push_trash_progress(window, cx);
            let with_progress = window.notifications(cx.app()).len();
            r.push_trashed(trashed);
            r.show_trash_toast(window, cx);
            assert_eq!(
                window.notifications(cx.app()).len(),
                with_progress,
                "result replaces progress without touching unrelated toasts"
            );
            r.reveal_in_tree("start.md", window, cx);
        });
        visual.run_until_parked();
        let bounds = visual
            .debug_bounds("undo-trash")
            .expect("visible Undo action");
        visual.update(|window, _| assert!(bounds.center().y > window.viewport_size().height / 2.));
        match dismissal {
            "timer" => {
                visual
                    .executor()
                    .advance_clock(std::time::Duration::from_secs(7));
                visual.run_until_parked();
                reader.read_with(visual, |r, _| assert!(r.trash_visible()));
                visual
                    .executor()
                    .advance_clock(std::time::Duration::from_secs(1));
                visual.run_until_parked();
            }
            "escape" => visual.simulate_keystrokes("escape"),
            _ => {
                // The stock notification close button invokes this same dismiss method.
                visual.update(|window, cx| {
                    for note in window.notifications(cx).iter() {
                        note.update(cx, |n, cx| n.dismiss(window, cx));
                    }
                });
                visual.run_until_parked();
                // Notification removal completes after its exit transition.
                visual
                    .executor()
                    .advance_clock(std::time::Duration::from_secs(1));
                visual.run_until_parked();
            }
        }
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_visible(), "{dismissal}");
            assert_eq!(r.trash_items().len(), 1);
        });
        visual.simulate_keystrokes("secondary-z");
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(root.join("gone.md")).unwrap(),
            "Exact bytes\r\n"
        );
        reader.read_with(visual, |r, _| assert!(r.trash_items().is_empty()));
    }
}

#[gpui::test]
fn undo_after_vault_switch_keeps_the_other_vault_item_in_trash(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let trash = temp.join("Trash");
    let a = temp.join("a");
    let b = temp.join("b");
    for root in [&a, &b] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
    }
    let a = a.canonicalize().unwrap();
    let b = b.canonicalize().unwrap();
    std::fs::write(a.join("gone.md"), "A bytes\r\n").unwrap();
    std::fs::write(b.join("own.md"), "B bytes").unwrap();
    let opts_for = |root: &Path| Opts {
        vault: Some(root.to_owned()),
        open_path: Some(root.join("start.md")),
        cache_base_override: Some(temp.join("os-cache")),
        session_directory: Some(temp.join("state")),
        ..Default::default()
    };
    let in_trash = |name: &str| -> Vec<String> {
        std::fs::read_dir(trash.join("files"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(name))
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect()
    };
    let notices =
        |visual: &mut VisualTestContext| visual.update(|window, cx| window.notifications(cx).len());
    let undo = |visual: &mut VisualTestContext, keyboard: bool| {
        if keyboard {
            visual.simulate_keystrokes("secondary-z");
        } else {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let button = visual
                .debug_bounds("undo-trash")
                .expect("visible Undo action");
            visual.simulate_click(button.center(), Modifiers::default());
        }
        visual.run_until_parked();
    };
    let (reader, visual) = open_window(cx, opts_for(&a));
    visual.run_until_parked();
    let trashed = reader_trash_fs::Trashed::test_move(&a, Path::new("gone.md"), &trash);
    reader.update_in(visual, |r, window, cx| {
        r.push_trashed(trashed);
        r.show_trash_toast(window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        r.start_loading(opts_for(&b), window, cx)
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_eq!(
            *r.vault_root(),
            b,
            "positive control: the switch published B"
        );
        r.reveal_in_tree("start.md", window, cx);
    });
    visual.run_until_parked();
    // Both the still-visible toast button and the keyboard refuse to cross
    // vaults. The explanation replaces the Undo toast and any earlier
    // explanation (#626): one toast, never a stack.
    let with_toast = notices(visual);
    assert!(with_toast >= 1, "positive control: the Undo toast is shown");
    for keyboard in [false, true, true] {
        undo(visual, keyboard);
        // Let a dismissed toast finish its exit transition before counting.
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
        assert!(!a.join("gone.md").exists(), "keyboard={keyboard}");
        assert!(!b.join("gone.md").exists(), "keyboard={keyboard}");
        assert_eq!(in_trash("gone.md"), ["A bytes\r\n"], "keyboard={keyboard}");
        assert_eq!(
            notices(visual),
            with_toast,
            "keyboard={keyboard}: explained in place of the Undo toast"
        );
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual.debug_bounds("undo-trash").is_none(),
            "keyboard={keyboard}: the Undo toast was replaced"
        );
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_pending());
            assert!(!r.trash_visible());
            assert_eq!(r.trash_items().len(), 1);
        });
    }
    // Positive control: B's own item is undone by the same button in B.
    let own = reader_trash_fs::Trashed::test_move(&b, Path::new("own.md"), &trash);
    reader.update_in(visual, |r, window, cx| {
        r.push_trashed(own);
        r.show_trash_toast(window, cx);
    });
    visual.run_until_parked();
    undo(visual, false);
    assert_eq!(
        std::fs::read_to_string(b.join("own.md")).unwrap(),
        "B bytes"
    );
    assert!(!a.join("gone.md").exists());
    reader.read_with(visual, |r, _| assert_eq!(r.trash_items().len(), 1));
    // Back in A, keyboard Undo restores the scoped item into A.
    reader.update_in(visual, |r, window, cx| {
        r.start_loading(opts_for(&a), window, cx)
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_eq!(*r.vault_root(), a);
        r.reveal_in_tree("start.md", window, cx);
    });
    visual.run_until_parked();
    undo(visual, true);
    assert_eq!(
        std::fs::read_to_string(a.join("gone.md")).unwrap(),
        "A bytes\r\n"
    );
    assert!(!b.join("gone.md").exists());
    assert!(in_trash("gone.md").is_empty());
    reader.read_with(visual, |r, _| assert!(r.trash_items().is_empty()));
}

#[gpui::test]
fn unlinked_folder_moves_without_dialog_and_undo_restores_contents(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir_all(root.join("Folder/Nested")).unwrap();
    std::fs::write(root.join("Home.md"), "# Home").unwrap();
    std::fs::write(root.join("Folder/Nested/Note.md"), "original\r\n").unwrap();
    std::fs::write(root.join("Folder/image.bin"), [0, 255, 42]).unwrap();
    let (reader, visual) = open_window(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("Home.md".into()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        r.delete_path("Folder".into(), window, cx)
    });
    visual.run_until_parked();
    assert!(!root.join("Folder").exists());
    assert!(visual.debug_bounds("confirm-trash").is_none());
    reader.read_with(visual, |r, _| assert_eq!(r.trash_items().len(), 1));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let undo = visual
        .debug_bounds("undo-trash")
        .expect("visible Undo after direct folder Trash");
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(
            !r.trash_pending(),
            "Undo must finish before checking restored bytes"
        );
        // The Undo toast was replaced by the Restored/Redo toast.
        assert_eq!(
            r.trash_redo().len(),
            1,
            "The actual Undo button must dispatch its action"
        );
        assert!(
            r.trash_items().is_empty(),
            "Undo must succeed before checking restored bytes: {:?}",
            r.trash_items()
        );
    });
    assert_eq!(
        std::fs::read(root.join("Folder/Nested/Note.md")).unwrap(),
        b"original\r\n"
    );
    assert_eq!(
        std::fs::read(root.join("Folder/image.bin")).unwrap(),
        [0, 255, 42]
    );
    reader.read_with(visual, |r, _| assert!(r.trash_items().is_empty()));
}

#[gpui::test]
fn incoming_links_require_confirmation_and_cancel_preserves_source(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("target.md"), "# Target\n").unwrap();
    std::fs::create_dir(root.join("Folder")).unwrap();
    std::fs::write(root.join("Folder/first.md"), "first").unwrap();
    std::fs::write(root.join("source.md"), "[[target]]\n[[Folder/first]]\n").unwrap();
    let (reader, visual) = open_window(
        cx,
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("target.md")),
            index_dir: Some(temp.join("index")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx);
        assert!(reader.editing().is_some());
        reader.delete_path("target.md".into(), window, cx)
    });
    visual.run_until_parked();
    let cancel = visual
        .debug_bounds("cancel-trash")
        .expect("incoming links require confirmation");
    assert!(root.join("target.md").exists());
    visual.simulate_click(cancel.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(!reader.trash_pending());
        assert!(reader.editing().is_some());
    });
    assert_eq!(
        std::fs::read_to_string(root.join("target.md")).unwrap(),
        "# Target\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("source.md")).unwrap(),
        "[[target]]\n[[Folder/first]]\n"
    );
    reader.update_in(visual, |reader, window, cx| {
        reader.delete_path("Folder".into(), window, cx)
    });
    visual.run_until_parked();
    let confirm = visual
        .debug_bounds("confirm-trash")
        .expect("folder with incoming links requires confirmation");
    // A new writer arrived after the displayed count and lock set were built.
    std::fs::write(root.join("Folder/new.md"), "new arrival").unwrap();
    visual.simulate_click(confirm.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(!reader.trash_pending());
        assert!(reader.editing().is_some());
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Folder/first.md")).unwrap(),
        "first"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("Folder/new.md")).unwrap(),
        "new arrival"
    );
}

fn open_reader<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    temp: &Path,
) -> (Reader, &'a mut VisualTestContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        okilum_shell::reader_loading_fixture::init_components(cx);
        bind_keys(cx);
    });
    let (reader, visual) = open_window(
        cx,
        Opts {
            vault: Some(root.to_owned()),
            note: Some("Home.md".into()),
            index_dir: Some(temp.join("cache")),
            session_directory: Some(temp.join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    (reader, visual)
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("visible {selector} action"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

/// #1924 regression: a volume without system Trash (NFS/SMB on macOS)
/// moves the note to the vault `.trash`, keeps it out of the tree and
/// search, and Undo/Redo round-trip it through the same vault `.trash`.
/// Before the fix there was no Redo and Undo left empty `.trash` folders.
#[gpui::test]
fn no_volume_trash_uses_vault_trash_with_undo_and_redo(cx: &mut TestAppContext) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(false));
        }
    }
    let _reset = Reset;
    reader_trash_fs::INJECT_NO_VOLUME_TRASH.with(|v| v.set(true));
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir_all(root.join("Projects")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("Home.md"), "# Home").unwrap();
    let note = root.join("Projects/Plan.md");
    let bytes = "uniquenfsword\r\n";
    std::fs::write(&note, bytes).unwrap();
    let (reader, visual) = open_reader(cx, &root, &temp);
    let vault_trash_copies = || -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.join(".trash")];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    };
    let assert_trashed = |reader: &Reader, visual: &mut VisualTestContext| {
        assert!(!note.exists());
        let copies = vault_trash_copies();
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert!(copies[0].ends_with("Projects/Plan.md"), "{copies:?}");
        assert_eq!(std::fs::read_to_string(&copies[0]).unwrap(), bytes);
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_pending());
            let items = r.trash_items();
            let item = items.last().expect("Undo history");
            assert!(item.in_vault_trash(), "fallback selected");
            assert!(r
                .vault()
                .entries
                .iter()
                .all(|e| !e.path.starts_with(".trash")));
            assert!(!r.vault().notes.iter().any(|n| n.path.ends_with("Plan.md")));
            assert!(r
                .searcher()
                .as_ref()
                .unwrap()
                .search("uniquenfsword", 10)
                .unwrap()
                .is_empty());
        });
    };
    let assert_restored = |reader: &Reader, visual: &mut VisualTestContext| {
        assert_eq!(std::fs::read_to_string(&note).unwrap(), bytes);
        assert!(vault_trash_copies().is_empty());
        assert_eq!(
            std::fs::read_dir(root.join(".trash")).unwrap().count(),
            0,
            "Undo left empty folders in vault .trash"
        );
        reader.read_with(visual, |r, _| {
            assert!(!r.trash_pending());
            assert!(r.trash_items().is_empty());
            assert_eq!(r.trash_redo().len(), 1);
            assert!(r.vault().notes.iter().any(|n| n.path == "Projects/Plan.md"));
            assert_eq!(
                r.searcher()
                    .as_ref()
                    .unwrap()
                    .search("uniquenfsword", 10)
                    .unwrap()
                    .len(),
                1
            );
        });
    };
    reader.update_in(visual, |r, window, cx| {
        r.delete_path("Projects/Plan.md".into(), window, cx)
    });
    visual.run_until_parked();
    assert_trashed(&reader, visual);
    // Undo by the toast's own button, Redo by the restored toast's button.
    click(visual, "undo-trash");
    assert_restored(&reader, visual);
    click(visual, "redo-trash");
    assert_trashed(&reader, visual);
    reader.read_with(visual, |r, _| assert!(r.trash_redo().is_empty()));
    // Keyboard Undo and Redo after the toasts are gone.
    reader.update_in(visual, |r, window, cx| {
        r.reveal_in_tree("Home.md", window, cx);
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("secondary-z");
    visual.run_until_parked();
    assert_restored(&reader, visual);
    reader.update_in(visual, |r, window, cx| {
        r.dismiss_trash_toast(window, cx);
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-shift-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-y");
    visual.run_until_parked();
    assert_trashed(&reader, visual);
    // A fresh move starts a new history: Redo has nothing left to redo.
    visual.simulate_keystrokes("secondary-z");
    visual.run_until_parked();
    assert_restored(&reader, visual);
    std::fs::write(root.join("Other.md"), "other").unwrap();
    reader.update_in(visual, |r, window, cx| {
        r.refresh_inventory(okilum_core::Changes::default(), window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        r.delete_path("Other.md".into(), window, cx)
    });
    visual.run_until_parked();
    assert!(!root.join("Other.md").exists());
    reader.read_with(visual, |r, _| assert!(r.trash_redo().is_empty()));
    reader.update_in(visual, |r, window, cx| r.redo_last_trash(window, cx));
    visual.run_until_parked();
    assert_eq!(std::fs::read_to_string(&note).unwrap(), bytes);
}

/// Positive control for the system path: no injection, so the item goes
/// to the freedesktop Trash, and Redo sends it there again.
#[cfg(target_os = "linux")]
#[gpui::test]
fn system_trash_undo_and_redo_never_use_vault_trash(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("Home.md"), "# Home").unwrap();
    std::fs::write(root.join("Local.md"), "local bytes").unwrap();
    let (reader, visual) = open_reader(cx, &root, &temp);
    reader.update_in(visual, |r, window, cx| {
        r.delete_path("Local.md".into(), window, cx)
    });
    visual.run_until_parked();
    assert!(!root.join("Local.md").exists());
    reader.read_with(visual, |r, _| {
        assert!(!r.trash_items().last().unwrap().in_vault_trash())
    });
    click(visual, "undo-trash");
    assert_eq!(
        std::fs::read_to_string(root.join("Local.md")).unwrap(),
        "local bytes"
    );
    click(visual, "redo-trash");
    assert!(!root.join("Local.md").exists());
    assert!(
        !root.join(".trash").exists(),
        "system path used vault .trash"
    );
    reader.read_with(visual, |r, _| {
        assert!(!r.trash_items().last().unwrap().in_vault_trash())
    });
    reader.update_in(visual, |r, window, cx| r.undo_last_trash(window, cx));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(root.join("Local.md")).unwrap(),
        "local bytes"
    );
}
