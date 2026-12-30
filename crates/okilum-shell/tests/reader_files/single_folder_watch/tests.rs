use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_loading_fixture::{
    bind_keys, open_reader, read_selected_source, test_init, Opts, Reader, ReaderRef,
};
use std::{path::Path, time::Duration};

#[test]
fn source_reads_refuse_paths_escaping_the_open_root() {
    let fixture = tempfile::tempdir().unwrap();
    seed(fixture.path());
    let root = fixture.path().join("notes").canonicalize().unwrap();
    let outside = fixture.path().join("outside.md");
    std::fs::write(&outside, "outside bytes").unwrap();
    assert_eq!(
        read_selected_source(&root, "start.md").unwrap(),
        "# Original\n"
    );
    assert!(read_selected_source(&root, "../outside.md").is_err());
    assert!(read_selected_source(&root, outside.to_str().unwrap()).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("redirect.md")).unwrap();
        assert!(read_selected_source(&root, "redirect.md").is_err());
        let outside_root = fixture.path().join("outside-folder");
        std::fs::create_dir(&outside_root).unwrap();
        std::fs::write(outside_root.join("start.md"), "outside selected bytes").unwrap();
        assert_eq!(
            read_selected_source(&outside_root.canonicalize().unwrap(), "start.md").unwrap(),
            "outside selected bytes"
        );
        std::fs::rename(&root, fixture.path().join("old-notes")).unwrap();
        std::os::unix::fs::symlink(outside_root, &root).unwrap();
        assert!(read_selected_source(&root, "start.md").is_err());
    }
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "outside bytes");
}

fn open<'a>(cx: &'a mut TestAppContext, fixture: &Path) -> (Reader, &'a mut VisualTestContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = open_reader(
        cx,
        Opts {
            open_path: Some(fixture.join("notes/start.md")),
            session_directory: Some(fixture.join("state")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    (reader, visual)
}

fn seed(fixture: &Path) {
    std::fs::create_dir(fixture.join("notes")).unwrap();
    std::fs::write(fixture.join("notes/start.md"), "# Original\n").unwrap();
}

fn settle(
    visual: &mut VisualTestContext,
    reader: &Reader,
    done: impl Fn(&ReaderRef, &App) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        // Exercise the installed timer, rather than calling poll_vault.
        std::thread::sleep(Duration::from_millis(25));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        if reader.read_with(visual, |r, cx| done(r, cx)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "single-folder update timed out"
        );
    }
}

fn listed(r: &ReaderRef, path: &str) -> bool {
    r.vault().entries.iter().any(|entry| entry.path == path)
}

#[gpui::test]
fn external_changes_update_exact_document_and_siblings_without_enrollment(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    seed(&fixture);
    let root = fixture.join("notes");
    let (reader, visual) = open(cx, &fixture);
    reader.read_with(visual, |r, _| {
        assert!(
            *r.single_file() && r.watcher().is_some(),
            "native watcher positive control"
        );
        assert!(r.note_source().contains("Original"));
    });
    std::fs::create_dir(root.join("unexpanded")).unwrap();
    std::fs::write(root.join("unexpanded/hidden.md"), "# Hidden").unwrap();
    std::fs::write(root.join("sibling.md"), "# Sibling").unwrap();
    settle(visual, &reader, |r, _| listed(r, "sibling.md"));
    std::fs::rename(root.join("sibling.md"), root.join("renamed.md")).unwrap();
    std::fs::write(root.join("start.md"), "# External edit\n").unwrap();
    settle(visual, &reader, |r, _| {
        listed(r, "renamed.md")
            && !listed(r, "sibling.md")
            && r.note_source().contains("External edit")
    });
    // Rename is path identity: retain the selected deleted note, never
    // silently select the new name or a similarly named sibling.
    std::fs::rename(root.join("start.md"), root.join("moved.md")).unwrap();
    settle(visual, &reader, |r, _| {
        !r.deleted_note_is_none() && listed(r, "moved.md")
    });
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), "start.md");
        assert!(r.note_source().contains("External edit"));
    });
    std::fs::remove_file(root.join("renamed.md")).unwrap();
    settle(visual, &reader, |r, _| !listed(r, "renamed.md"));
    reader.read_with(visual, |r, _| {
        assert!(*r.single_file() && r.searcher().is_none() && r.index_dir().is_none());
        assert!(r.shared_session_is_none());
        assert!(!listed(r, "unexpanded/hidden.md"));
    });
    assert!(!root.join(".okilum").exists());
}

#[gpui::test]
fn folder_launch_tracks_external_nested_changes_without_vault_enrollment(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    seed(&fixture);
    let root = fixture.join("notes");
    std::fs::create_dir_all(root.join("child/unexpanded")).unwrap();
    std::fs::write(root.join("child/unexpanded/hidden.md"), "# Hidden").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = open_reader(
        cx,
        Opts {
            // Keep this shallow watcher fixture explicitly in the
            // single-document quick viewer of a file.
            open_path: Some(root.join("start.md")),
            single_file: true,
            session_directory: Some(fixture.join("state")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(*r.single_file() && listed(r, "child"));
        assert!(!listed(r, "child/unexpanded"));
    });
    reader.update_in(visual, |r, _, cx| r.load_quick_folder("child".into(), cx));
    visual.run_until_parked();
    std::fs::write(
        root.join("child/external.md"),
        "# Nested
",
    )
    .unwrap();
    std::fs::write(root.join("child/image.png"), b"attachment").unwrap();
    settle(visual, &reader, |r, _| {
        listed(r, "child/external.md") && listed(r, "child/image.png")
    });
    reader.update_in(visual, |r, window, cx| {
        r.open_note("child/external.md", None, window, cx)
    });
    visual.run_until_parked();
    // Atomic replacement, as used by external editors, must keep the watch.
    std::fs::write(
        root.join("child/replacement.md"),
        "# Replaced
",
    )
    .unwrap();
    // Remove first so this fixture uses portable filesystem operations on Windows too.
    std::fs::remove_file(root.join("child/external.md")).unwrap();
    std::fs::rename(
        root.join("child/replacement.md"),
        root.join("child/external.md"),
    )
    .unwrap();
    std::fs::rename(root.join("child/image.png"), root.join("child/renamed.png")).unwrap();
    settle(visual, &reader, |r, _| {
        r.note_source().contains("Replaced")
            && listed(r, "child/renamed.png")
            && !listed(r, "child/image.png")
    });
    std::fs::remove_dir_all(root.join("child")).unwrap();
    settle(visual, &reader, |r, _| {
        !listed(r, "child") && !r.deleted_note_is_none()
    });
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), "child/external.md");
        assert!(r.note_source().contains("Replaced"));
        assert!(!listed(r, "child/unexpanded/hidden.md"));
        assert!(*r.single_file() && r.searcher().is_none() && r.index_dir().is_none());
        assert!(r.shared_session_is_none());
    });
    assert!(!root.join(".okilum").exists());
}

#[gpui::test]
fn dirty_external_edit_and_delete_preserve_buffer_and_disk(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    seed(&fixture);
    let path = fixture.join("notes/start.md");
    let (reader, visual) = open(cx, &fixture);
    reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        r.set_editing_value("# My unsaved draft\n", window, cx);
    });
    std::fs::write(&path, "# Other editor\n").unwrap();
    settle(visual, &reader, |r, _| {
        r.link_notice()
            .is_some_and(|notice| notice.contains("changed"))
    });
    reader.read_with(visual, |r, cx| {
        assert_eq!(
            r.editing().unwrap().read(cx).value().as_ref(),
            "# My unsaved draft\n"
        );
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Other editor\n");
    std::fs::remove_file(&path).unwrap();
    settle(visual, &reader, |r, _| !r.deleted_note_is_none());
    reader.read_with(visual, |r, cx| {
        assert_eq!(r.current_rel(), "start.md");
        assert_eq!(
            r.editing().unwrap().read(cx).value().as_ref(),
            "# My unsaved draft\n"
        );
    });
    assert!(
        !path.exists(),
        "watcher cannot implicitly restore a deleted source"
    );
}

#[gpui::test]
fn stale_publications_cannot_replace_current_selection(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    seed(&fixture);
    let (reader, visual) = open(cx, &fixture);
    reader.update_in(visual, |r, window, cx| {
        let current = r.folder_selection();
        assert!(
            r.selection_is_current(&current),
            "publication positive control"
        );
        let mut stale = current.clone();
        stale.watcher = stale.watcher.wrapping_sub(1);
        r.publish_single_folder_document(stale, Some("# Stale watcher".into()), window, cx);
        let mut stale = current.clone();
        stale.root = fixture.join("old-root");
        r.publish_single_folder_document(stale, None, window, cx);
        let mut stale = current.clone();
        stale.rel = "other.md".into();
        r.publish_single_folder_document(stale, None, window, cx);
        let mut stale = current.clone();
        stale.navigation = stale.navigation.wrapping_sub(1);
        r.publish_single_folder_document(stale, None, window, cx);
        let mut stale = current.clone();
        stale.refresh = stale.refresh.wrapping_sub(1);
        r.publish_single_folder_document(stale, Some("# Older refresh".into()), window, cx);
        assert!(r.deleted_note_is_none());
        assert!(r.note_source().contains("Original"));
        r.publish_single_folder_document(current, Some("# Current refresh\n".into()), window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.note_source().contains("Current refresh"))
    });
}

#[gpui::test]
fn old_root_notifications_cannot_publish_after_switch(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    seed(&fixture);
    let old_root = fixture.join("notes");
    let new_root = fixture.join("new-root");
    std::fs::create_dir(&new_root).unwrap();
    std::fs::write(new_root.join("start.md"), "# New root\n").unwrap();
    let (reader, visual) = open(cx, &fixture);
    let (release, hold) = async_channel::bounded(1);
    reader.update_in(visual, |r, window, cx| {
        assert!(r.watcher().is_some(), "old watcher positive control");
        r.set_watcher_poll_hold(hold);
        r.poll_vault(window, cx);
        assert!(r.watcher().is_none(), "old watcher borrowed by worker");
        r.start_loading(
            Opts {
                open_path: Some(new_root.join("start.md")),
                session_directory: Some(fixture.join("state")),
                panel_settings_override: Some(fixture.join("panels.json")),
                ..Default::default()
            },
            window,
            cx,
        );
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.vault_root(), &new_root.canonicalize().unwrap());
        assert!(r.note_source().contains("New root"));
    });
    std::fs::remove_file(old_root.join("start.md")).unwrap();
    std::fs::write(old_root.join("old-only.md"), "# Old event\n").unwrap();
    release.try_send(()).unwrap();
    visual.run_until_parked();
    // A detected event from the new watcher is the positive control for
    // timer progress after releasing the obsolete worker.
    std::fs::write(new_root.join("new-only.md"), "# New event\n").unwrap();
    settle(visual, &reader, |r, _| listed(r, "new-only.md"));
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), "start.md");
        assert!(r.note_source().contains("New root"));
        assert!(!listed(r, "old-only.md"));
        assert!(r.deleted_note_is_none());
        assert!(*r.single_file() && r.searcher().is_none() && r.index_dir().is_none());
    });
}

#[cfg(unix)]
#[gpui::test]
fn external_symlink_redirect_never_publishes_outside_source(cx: &mut TestAppContext) {
    let fixture = crate::reader_temp::directory(cx);
    seed(&fixture);
    let path = fixture.join("notes/start.md");
    let outside = fixture.join("outside.md");
    std::fs::write(&outside, "# Private outside source\n").unwrap();
    let (reader, visual) = open(cx, &fixture);
    // Prove refresh works before asserting an absence after redirection.
    std::fs::write(&path, "# Inside update\n").unwrap();
    settle(visual, &reader, |r, _| {
        r.note_source().contains("Inside update")
    });
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    settle(visual, &reader, |r, _| {
        !r.deleted_note_is_none() || r.link_notice().is_some()
    });
    reader.read_with(visual, |r, _| {
        assert!(!r.note_source().contains("Private outside"))
    });
    assert_eq!(
        std::fs::read_to_string(outside).unwrap(),
        "# Private outside source\n"
    );
}
