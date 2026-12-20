use ::core::prelude::v1::test;
use gpui::{TestAppContext, VisualTestContext};
use okilum_core::vault::Resolution;
use okilum_core::Vault;
use okilum_shell::reader_loading_fixture::{
    bind_keys, open_first_session, test_init, Reader, ReaderRef,
};
use std::time::Duration;

const START: &str = "# Start\n\n[[Missing Target]]\n\n[[Ordinary]]\n";

fn resolved(vault: &Vault, target: &str) -> bool {
    matches!(
        vault.resolve_from(target, "Start.md"),
        Resolution::Resolved { .. }
    )
}

fn has_note(reader: &ReaderRef<'_>, path: &str) -> bool {
    reader.vault().notes.iter().any(|note| note.path == path)
}

fn in_inventory(reader: &ReaderRef<'_>, path: &str) -> bool {
    reader
        .quick_open_inventory()
        .as_ref()
        .is_some_and(|inventory| inventory.iter().any(|note| note.path == path))
}

fn in_tree(reader: &ReaderRef<'_>, path: &str) -> bool {
    reader
        .vault()
        .entries
        .iter()
        .any(|entry| entry.path == path)
}

fn hits(reader: &ReaderRef<'_>, word: &str) -> usize {
    reader
        .searcher()
        .as_ref()
        .map_or(0, |searcher| searcher.search(word, 100).unwrap().len())
}

/// Let real time pass for the OS watcher and its quiet window, and the test
/// clock for the Reader's own timers, until `done` holds or ~15 s are up.
fn settle(
    visual: &mut VisualTestContext,
    reader: &Reader,
    what: &str,
    done: impl Fn(&ReaderRef<'_>) -> bool,
) {
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(100));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        if reader.read_with(visual, |reader, _| done(reader)) {
            return;
        }
    }
    panic!("not visible in the same session after 15 s: {what}");
}

#[gpui::test]
fn the_first_session_of_a_fresh_vault_sees_outside_changes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), START).unwrap();
    std::fs::write(root.join("Ordinary.md"), "# Ordinary\n\nordinaryword\n").unwrap();
    // No cache, no recorded state: the first session of a fresh profile.
    let (reader, visual) = open_first_session(cx, &root, &temp.join("cache"));
    reader.read_with(visual, |reader, _| {
        assert!(
            reader.watcher().is_some(),
            "positive control: a watcher is registered"
        );
        assert!(has_note(reader, "Ordinary.md"), "positive control: scanned");
        assert!(!resolved(reader.vault(), "Missing Target"));
    });

    // Create: the link starts to resolve, the tree, quick open and search follow.
    std::fs::write(
        root.join("Missing Target.md"),
        "# Missing Target\n\ntargetword\n",
    )
    .unwrap();
    std::fs::write(
        root.join("External Control.md"),
        "# External\n\ncontrolword\n",
    )
    .unwrap();
    settle(visual, &reader, "created notes", |r| {
        resolved(r.vault(), "Missing Target")
            && has_note(r, "External Control.md")
            && in_inventory(r, "External Control.md")
            && in_tree(r, "External Control.md")
            && hits(r, "controlword") == 1
            && hits(r, "targetword") == 1
    });

    // Rename.
    std::fs::rename(root.join("Ordinary.md"), root.join("Ordinary Two.md")).unwrap();
    settle(visual, &reader, "renamed note", |r| {
        has_note(r, "Ordinary Two.md")
            && !has_note(r, "Ordinary.md")
            && in_tree(r, "Ordinary Two.md")
            && !in_tree(r, "Ordinary.md")
            && !resolved(r.vault(), "Ordinary")
            && hits(r, "ordinaryword") == 1
    });

    // Delete.
    std::fs::remove_file(root.join("Missing Target.md")).unwrap();
    settle(visual, &reader, "deleted note", |r| {
        !has_note(r, "Missing Target.md")
            && !in_tree(r, "Missing Target.md")
            && !resolved(r.vault(), "Missing Target")
            && hits(r, "targetword") == 0
    });
}

#[gpui::test]
fn the_first_session_sees_folders_and_a_sync_burst(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), START).unwrap();
    let (reader, visual) = open_first_session(cx, &root, &temp.join("cache"));
    reader.read_with(visual, |reader, _| {
        assert!(reader.watcher().is_some(), "positive control: watcher");
    });

    // A folder with notes appears, is renamed, then deleted.
    std::fs::create_dir_all(root.join("Folder/Inner")).unwrap();
    std::fs::write(root.join("Folder/A.md"), "# A\n\nfolderword\n").unwrap();
    std::fs::write(root.join("Folder/Inner/B.md"), "# B\n").unwrap();
    settle(visual, &reader, "new folder", |r| {
        has_note(r, "Folder/A.md")
            && has_note(r, "Folder/Inner/B.md")
            && in_tree(r, "Folder/Inner/B.md")
            && hits(r, "folderword") == 1
    });
    std::fs::rename(root.join("Folder"), root.join("Moved")).unwrap();
    settle(visual, &reader, "renamed folder", |r| {
        has_note(r, "Moved/A.md")
            && has_note(r, "Moved/Inner/B.md")
            && !has_note(r, "Folder/A.md")
            && !in_tree(r, "Folder/Inner/B.md")
            && hits(r, "folderword") == 1
    });
    std::fs::remove_dir_all(root.join("Moved")).unwrap();
    settle(visual, &reader, "deleted folder", |r| {
        !has_note(r, "Moved/A.md")
            && !has_note(r, "Moved/Inner/B.md")
            && !in_tree(r, "Moved/Inner/B.md")
            && hits(r, "folderword") == 0
    });

    // A Syncthing pull: 60 files, in folders, within a fraction of a second.
    for index in 0..60 {
        let dir = root.join(format!("Pull/{}", index % 6));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("Note {index}.md")),
            "# Pulled\n\nburstword\n",
        )
        .unwrap();
    }
    settle(visual, &reader, "60 pulled notes", |r| {
        (0..60).all(|index| has_note(r, &format!("Pull/{}/Note {index}.md", index % 6)))
            && hits(r, "burstword") == 60
    });
    reader.read_with(visual, |r, _| {
        assert!(in_tree(r, "Pull/5/Note 59.md"));
        assert!(in_inventory(r, "Pull/0/Note 0.md"));
    });
    std::fs::remove_dir_all(root.join("Pull")).unwrap();
    settle(visual, &reader, "60 pulled notes removed", |r| {
        !(0..60).any(|index| has_note(r, &format!("Pull/{}/Note {index}.md", index % 6)))
            && hits(r, "burstword") == 0
    });
}

/// #1314: the poll timer ran against the Reader's "current window", which
/// is whichever window drew it last. Settings/About draw the Reader, and
/// closing that window leaves the Reader with no current window until its
/// own window draws again; one tick in that gap ended the timer for the
/// session, so nothing outside was ever seen again.
#[gpui::test]
fn closing_settings_does_not_end_the_watcher_poll(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = crate::reader_temp::directory(cx);
    let root = temp.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Start.md"), START).unwrap();
    let (reader, visual) = open_first_session(cx, &root, &temp.join("cache"));
    let reader_window = reader.read_with(visual, |reader, _| reader.reader_window());
    visual.update(|_, cx| reader.show_settings(cx));
    visual.run_until_parked();
    let settings = visual
        .update(|_, cx| {
            cx.windows()
                .into_iter()
                .find(|window| *window != reader_window)
        })
        .expect("positive control: the Settings window opened");
    settings
        .update(visual, |_, window, _| window.remove_window())
        .unwrap();
    // No draw of the Reader's window in between: the gap the timer can hit.
    let current = visual
        .update(|_, cx| cx.with_window(reader.entity_id(), |window, _| window.window_handle()));
    assert!(
        current.is_none(),
        "positive control: the Reader has no current window, as in the failing session"
    );
    for _ in 0..4 {
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
    }
    std::fs::write(
        root.join("External Control.md"),
        "# External\n\ncontrolword\n",
    )
    .unwrap();
    settle(
        visual,
        &reader,
        "a note created after Settings was closed",
        |r| has_note(r, "External Control.md") && hits(r, "controlword") == 1,
    );
}
