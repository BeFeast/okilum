use gpui::{px, App, EntityInputHandler as _, Focusable as _, TestAppContext, VisualTestContext};
use okilum_shell::reader_editor_open_note_sync_fixture::{
    affects_file, conflict_copy_rel, protect_all_for_quit, FileEditor, OpenNoteSyncReader,
    CONFLICT_NOTICE,
};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

fn open<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    profile: u8,
) -> (OpenNoteSyncReader, &'a mut VisualTestContext) {
    OpenNoteSyncReader::open(cx, dir, profile)
}

fn settle(
    visual: &mut VisualTestContext,
    reader: &OpenNoteSyncReader,
    label: &str,
    done: impl Fn(&OpenNoteSyncReader, &App) -> bool,
) {
    reader.settle(visual, label, done);
}

fn replace(root: &Path, text: &str) {
    let mut incoming = tempfile::Builder::new()
        .prefix(".syncthing.note.md.")
        .suffix(".tmp")
        .tempfile_in(root)
        .unwrap();
    incoming.write_all(text.as_bytes()).unwrap();
    incoming.as_file().sync_all().unwrap();
    std::fs::rename(incoming.path(), root.join("note.md")).unwrap();
}

#[test]
fn issue2486_copy_of_syncthing_conflict_never_inherits_its_pruning_marker() {
    for rel in [
        "folder/note.md",
        "folder/note.sync-conflict-20261103-123456-ABCDEFG.md",
        "folder/note.sync-conflict-20261103-123456-ABCDEFG",
    ] {
        let copy = conflict_copy_rel(rel);
        let path = Path::new(&copy);
        assert_eq!(path.parent(), Some(Path::new("folder")));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.contains(".okilum-conflict-"));
        assert!(
            !name.contains(".sync-conflict-"),
            "Syncthing would prune {name}"
        );
    }
}

#[test]
fn issue2486_selected_notifications_ignore_reads_and_siblings() {
    use notify::{
        event::{AccessKind, ModifyKind, RenameMode},
        Event, EventKind,
    };
    let path = Path::new("folder/note.md");
    assert!(!affects_file(
        &Event::new(EventKind::Access(AccessKind::Read)).add_path(path.into()),
        path
    ));
    assert!(!affects_file(
        &Event::new(EventKind::Modify(ModifyKind::Any)).add_path("folder/other.md".into()),
        path
    ));
    assert!(affects_file(
        &Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path("folder/incoming.tmp".into())
            .add_path(path.into()),
        path
    ));
}

#[gpui::test]
fn issue2486_reading_rename_over_and_in_place_append_control(cx: &mut TestAppContext) {
    for profile in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        let (reader, visual) = open(cx, dir.path(), profile);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join("note.md"))
            .unwrap();
        writeln!(file, "append positive control").unwrap();
        drop(file);
        settle(
            visual,
            &reader,
            "in-place append positive control",
            |r, cx| r.note_source(cx).contains("append positive control"),
        );
        replace(&root, "# Note\n\nremote line\n");
        settle(visual, &reader, "reading rename-over", |r, cx| {
            r.note_source(cx).contains("remote line")
        });
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            "# Note\n\nremote line\n"
        );
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }
}

#[gpui::test]
fn issue2486_clean_editor_rename_over_keeps_cursor_and_scroll(cx: &mut TestAppContext) {
    for profile in 0..3 {
        for live in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("vault");
            let (reader, visual) = open(cx, dir.path(), profile);
            let original = format!(
                "# Note\n\n{}",
                (0..120).map(|i| format!("line {i}\n")).collect::<String>()
            );
            replace(&root, &original);
            settle(visual, &reader, "long note positive control", |r, cx| {
                r.note_source(cx).contains("line 119")
            });
            visual.update(|window, cx| {
                reader.toggle_source(window, cx);
                reader.set_live_preview(live, window, cx);
            });
            visual.run_until_parked();
            let editor = visual.read(|cx| reader.input(cx));
            let caret = original.find("line 40").unwrap();
            editor.update(visual, |i, cx| {
                i.enable_layout_diagnostics();
                i.set_selected_range(caret + 4..caret, cx);
            });
            // The painted viewport: the Live Preview host or the input.
            reader.scroll_line_to_top(visual, 35);
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let (scroll, top, caret_y) = (
                reader.scroll_offset(visual),
                reader.top_visible_line(visual),
                reader.cursor_layout(visual).unwrap().0.origin.y,
            );
            assert!(
                scroll.y < px(0.),
                "positive control: editor viewport is scrolled"
            );
            replace(&root, &format!("{original}remote line\n"));
            settle(visual, &reader, "clean editor rename-over", |r, cx| {
                r.input(cx).read(cx).value().contains("remote line")
            });
            editor.read_with(visual, |i, _| {
                assert_eq!(
                    i.cursor(),
                    caret,
                    "clean refresh retains the cursor and selection direction"
                );
                assert_eq!(i.selected_range(), caret..caret + 4);
            });
            // Live Preview can remeasure rows above the viewport. A
            // corrected pixel offset must still retain the same source
            // row and caret on screen, which is the visible scroll state.
            let after = reader.scroll_offset(visual);
            assert_eq!(
                reader.top_visible_line(visual),
                top,
                "profile={profile} live={live}: source row stays visible; before={scroll:?} after={after:?}"
            );
            let after_y = reader.cursor_layout(visual).unwrap().0.origin.y;
            assert!(
                (after_y - caret_y).abs() <= px(1.),
                "profile={profile} live={live}: viewport anchor moved: before={caret_y:?} after={after_y:?}; scroll before={scroll:?} after={after:?}"
            );
            visual.read(|cx| {
                assert!(!reader.conflict_detected(cx));
            });
            replace(&root, &format!("{original}second remote line\n"));
            settle(visual, &reader, "second clean replacement", |r, cx| {
                r.input(cx).read(cx).value().contains("second remote line")
            });
            visual.read(|cx| {
                assert!(
                    !reader.conflict_detected(cx),
                    "a native clean reset is still clean"
                )
            });
            visual.update(|window, _| window.remove_window());
            visual.run_until_parked();
        }
    }
}

#[gpui::test]
fn issue2486_dirty_editor_notice_and_save_keep_both_without_lost_lines(cx: &mut TestAppContext) {
    for profile in 0..3 {
        for live in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("vault");
            let (reader, visual) = open(cx, dir.path(), profile);
            visual.update(|window, cx| {
                reader.toggle_source(window, cx);
                reader.set_live_preview(live, window, cx);
            });
            visual.run_until_parked();
            let editor = visual.read(|cx| reader.input(cx));
            editor.update_in(visual, |i, window, cx| {
                i.replace_text_in_range(Some(0..0), "local unsaved line\n", window, cx)
            });
            let remote = "# Note\n\nbase line\nremote incoming line\n";
            replace(&root, remote);
            settle(visual, &reader, "dirty editor conflict notice", |r, cx| {
                r.conflict_detected(cx)
                    && r.link_notice(cx)
                        .as_deref()
                        .is_some_and(|n| n.starts_with(CONFLICT_NOTICE))
            });
            let local = editor.read_with(visual, |i, _| i.value().to_string());
            assert!(
                local.contains("local unsaved line"),
                "local input positive control"
            );
            assert!(
                !local.contains("remote incoming line"),
                "incoming source never replaces a dirty buffer"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("note.md")).unwrap(),
                remote
            );
            visual.update(|_, cx| {
                assert!(
                    !reader.save_source_explicit(cx),
                    "canonical save remains conflicted"
                )
            });
            let copy = visual.read(|cx| reader.conflict_copy(cx).unwrap().1);
            assert_eq!(std::fs::read_to_string(root.join(&copy)).unwrap(), local);
            assert_eq!(
                std::fs::read_to_string(root.join("note.md")).unwrap(),
                remote,
                "no lost remote line on Save"
            );
            visual.update(|_, cx| {
                reader.save_source_explicit(cx);
            });
            visual.read(|cx| {
                assert_eq!(
                    reader.conflict_copy(cx).unwrap().1,
                    copy,
                    "same saved revision reuses its copy"
                )
            });
            editor.update_in(visual, |i, window, cx| {
                i.replace_text_in_range(Some(0..0), "local after notice\n", window, cx)
            });
            visual.update(|_, cx| {
                reader.save_source_explicit(cx);
            });
            let newer = visual.read(|cx| reader.conflict_copy(cx).unwrap().1);
            assert_ne!(newer, copy);
            let kept = std::fs::read_to_string(root.join(newer)).unwrap();
            assert!(
                kept.contains("local after notice") && kept.contains("local unsaved line"),
                "no lost local line on subsequent Save"
            );
            assert_eq!(
                std::fs::read_to_string(root.join(&copy)).unwrap(),
                local,
                "older conflict copy stays intact"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("note.md")).unwrap(),
                remote
            );
            visual.update(|window, _| window.remove_window());
            visual.run_until_parked();
        }
    }
}

#[gpui::test]
fn issue2486_reload_after_keep_both_preserves_later_typing(cx: &mut TestAppContext) {
    for live in [false, true] {
        for immediate in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("vault");
            let (reader, visual) = open(cx, dir.path(), 0);
            visual.update(|window, cx| {
                reader.toggle_source(window, cx);
                reader.set_live_preview(live, window, cx);
                reader.input(cx).update(cx, |i, cx| {
                    i.replace_text_in_range(Some(0..0), "local before copy\n", window, cx)
                });
            });
            let remote = "# Note\n\nremote incoming line\n";
            replace(&root, remote);
            settle(visual, &reader, "conflict before Keep both", |r, cx| {
                r.conflict_detected(cx)
            });
            visual.update(|_, cx| {
                reader.save_source_explicit(cx);
            });
            let first = visual.read(|cx| reader.conflict_copy(cx).unwrap().1);
            let first_text = std::fs::read_to_string(root.join(&first)).unwrap();
            assert!(first_text.contains("local before copy"));
            visual.update(|window, cx| {
                reader.input(cx).update(cx, |i, cx| {
                    i.replace_text_in_range(Some(0..0), "typed after Keep both\n", window, cx)
                });
                if immediate {
                    // No SourceMutation subscriber has run yet.
                    reader.resolve_source(true, window, cx);
                }
            });
            if !immediate {
                visual.run_until_parked();
                visual.read(|cx| {
                    let notice = reader.link_notice(cx).unwrap();
                    assert!(notice.contains("latest edits are not in the saved copy"));
                    assert!(!notice.contains("Your version was saved"));
                    assert!(!notice.contains("Both versions are kept"));
                });
                visual.update(|window, cx| reader.resolve_source(true, window, cx));
            }
            visual.run_until_parked();
            let latest = visual.read(|cx| {
                assert!(!reader.conflict_detected(cx));
                assert_eq!(reader.input(cx).read(cx).value().as_ref(), remote);
                reader.conflict_copy(cx).unwrap().1
            });
            assert_ne!(latest, first);
            assert_eq!(
                std::fs::read_to_string(root.join(&latest)).unwrap(),
                format!("typed after Keep both\n{first_text}")
            );
            assert_eq!(
                std::fs::read_to_string(root.join(&first)).unwrap(),
                first_text
            );
            assert_eq!(
                std::fs::read_to_string(root.join("note.md")).unwrap(),
                remote
            );
            visual.update(|window, _| window.remove_window());
            visual.run_until_parked();
        }
    }
}

#[gpui::test]
fn issue2486_reload_refuses_when_latest_conflict_copy_cannot_be_written(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    let (reader, visual) = open(cx, dir.path(), 0);
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.input(cx).update(cx, |i, cx| {
            i.replace_text_in_range(Some(0..0), "local\n", window, cx)
        });
    });
    let remote = "remote incoming line\n";
    replace(&root, remote);
    settle(visual, &reader, "conflict before copy failure", |r, cx| {
        r.conflict_detected(cx)
    });
    visual.update(|_, cx| {
        reader.save_source_explicit(cx);
    });
    let first = visual.read(|cx| reader.conflict_copy(cx).unwrap().1);
    let first_text = std::fs::read_to_string(root.join(&first)).unwrap();
    let moved = dir.path().join("moved-vault");
    std::fs::rename(&root, &moved).unwrap();
    visual.update(|window, cx| {
        reader.input(cx).update(cx, |i, cx| {
            i.replace_text_in_range(Some(0..0), "must survive failed Reload\n", window, cx)
        });
        reader.resolve_source(true, window, cx);
        assert!(reader.conflict_detected(cx));
        assert_eq!(
            reader.input(cx).read(cx).value().as_ref(),
            format!("must survive failed Reload\n{first_text}")
        );
        assert!(reader
            .link_notice(cx)
            .as_deref()
            .unwrap()
            .contains("Could not save both versions"));
    });
    assert_eq!(
        std::fs::read_to_string(moved.join(&first)).unwrap(),
        first_text
    );
    assert_eq!(
        std::fs::read_to_string(moved.join("note.md")).unwrap(),
        remote
    );
    std::fs::rename(&moved, &root).unwrap();
    visual.update(|_, cx| {
        reader.clear_editing(cx);
    });
    let recovered = FileEditor::open(
        &root.join("note.md"),
        &dir.path().join("state/editor-drafts"),
    )
    .unwrap();
    assert_eq!(
        recovered.text(),
        format!("must survive failed Reload\n{first_text}")
    );
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}

#[gpui::test]
fn issue2486_implicit_conflict_saves_keep_recovery_without_copies(cx: &mut TestAppContext) {
    for live in [false, true] {
        for copied in [false, true] {
            for signal in 0..4 {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().join("vault");
                let (reader, visual) = open(cx, dir.path(), 0);
                visual.update(|window, cx| {
                    window.activate_window();
                    reader.toggle_source(window, cx);
                    reader.set_live_preview(live, window, cx);
                    reader.input(cx).update(cx, |i, cx| {
                        i.replace_text_in_range(Some(0..0), "local\n", window, cx)
                    });
                });
                let remote = "remote incoming line\n";
                replace(&root, remote);
                settle(
                    visual,
                    &reader,
                    "conflict before lifecycle save",
                    |r, cx| r.conflict_detected(cx),
                );
                if copied {
                    // Exercise the real queued explicit Save entry point.
                    visual.update(|_, cx| reader.request_source_save(cx));
                    visual.run_until_parked();
                    // A lifecycle flush in the next-frame delay must not
                    // publish a copy or swallow the explicit Save request.
                    visual.update(|_, cx| {
                        assert!(!reader.save_source(cx));
                        assert!(reader.conflict_copy(cx).is_none());
                        assert!(reader.save_pending(cx));
                    });
                    visual.executor().advance_clock(Duration::from_millis(40));
                    visual.run_until_parked();
                }
                let before = visual.read(|cx| {
                    let copy = reader.conflict_copy(cx);
                    assert_eq!(copy.is_some(), copied, "explicit Save positive control");
                    copy
                });
                let mut files_before: Vec<_> = std::fs::read_dir(&root)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                files_before.sort();
                visual.update(|window, cx| reader.input(cx).focus_handle(cx).focus(window, cx));
                visual.run_until_parked();
                let saves = visual.read(|cx| reader.save_count(cx));
                let latest = visual.update(|window, cx| {
                    // Lifecycle flush must sample even before recovery debounce.
                    let input = reader.input(cx);
                    input.update(cx, |i, cx| {
                        i.replace_text_in_range(Some(0..0), "latest lifecycle draft\n", window, cx)
                    });
                    input.read(cx).value().to_string()
                });
                match signal {
                    0 => visual.update(|window, cx| reader.focus_tree(window, cx)),
                    1 => {
                        visual.update(|window, _| {
                            assert!(window.is_window_active(), "deactivate positive control")
                        });
                        visual.deactivate_window();
                    }
                    2 => visual.update(|window, cx| reader.open_note("sibling.md", window, cx)),
                    _ => visual.update(|_, cx| assert!(protect_all_for_quit(cx))),
                }
                visual.run_until_parked();
                visual.read(|cx| {
                    assert!(
                        reader.save_count(cx) > saves,
                        "positive control: lifecycle save actually fired (signal {signal})"
                    );
                    assert!(reader.conflict_detected(cx));
                    assert_eq!(reader.conflict_copy(cx), before);
                    assert_eq!(reader.input(cx).read(cx).value().as_ref(), latest);
                    assert_eq!(
                        reader.current_rel(cx),
                        "note.md",
                        "conflicting navigation stays open"
                    );
                });
                let mut files_after: Vec<_> = std::fs::read_dir(&root)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                files_after.sort();
                assert_eq!(files_after, files_before, "implicit saves publish no file");
                assert_eq!(
                    std::fs::read_to_string(root.join("note.md")).unwrap(),
                    remote
                );
                visual.update(|_, cx| {
                    reader.clear_editing(cx);
                });
                let recovered = FileEditor::open(
                    &root.join("note.md"),
                    &dir.path().join("state/editor-drafts"),
                )
                .unwrap();
                assert_eq!(
                    recovered.text(),
                    latest,
                    "latest draft is durable for signal {signal}, copied={copied}"
                );
                drop(recovered);
                visual.update(|window, _| window.remove_window());
                visual.run_until_parked();
            }
        }
    }
}

#[gpui::test]
fn issue2486_conflict_copy_name_uses_local_time_outside_syncthing_pattern(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    let (reader, visual) = open(cx, dir.path(), 0);
    visual.update(|window, cx| {
        reader.toggle_source(window, cx);
        reader.input(cx).update(cx, |i, cx| {
            i.replace_text_in_range(Some(0..0), "local\n", window, cx)
        });
    });
    replace(&root, "remote\n");
    settle(
        visual,
        &reader,
        "conflict before copy name check",
        |r, cx| r.conflict_detected(cx),
    );
    let before = chrono::Local::now();
    visual.update(|_, cx| {
        reader.save_source_explicit(cx);
    });
    let after = chrono::Local::now();
    let copy = visual.read(|cx| reader.conflict_copy(cx).unwrap().1);
    // Syncthing's pruning glob is *.sync-conflict-*, regardless of suffix.
    let syncthing_conflict = |name: &str| name.contains(".sync-conflict-");
    assert!(
        syncthing_conflict("note.sync-conflict-20261103-123456-ABCDEFG.md"),
        "positive control: Syncthing's own copies match"
    );
    assert!(!syncthing_conflict(&copy));
    let suffix = copy.strip_prefix("note.okilum-conflict-").unwrap();
    let timestamp = &suffix[..15];
    assert!(
        (before.timestamp()..=after.timestamp()).any(|second| {
            chrono::DateTime::from_timestamp(second, 0)
                .unwrap()
                .with_timezone(&chrono::Local)
                .format("%Y%m%d-%H%M%S")
                .to_string()
                == timestamp
        }),
        "copy timestamp must use local wall time: {copy}"
    );
    assert!(copy.ends_with(".md"));
    assert!(std::fs::read_to_string(root.join(&copy))
        .unwrap()
        .contains("local"));
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}

#[gpui::test]
fn issue2486_selected_document_does_not_wait_for_indexing(cx: &mut TestAppContext) {
    for full in [false, true] {
        for edit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("vault");
            let (reader, visual) = open(cx, dir.path(), 0);
            if edit {
                visual.update(|window, cx| reader.toggle_source(window, cx));
                visual.run_until_parked();
            }
            let (send, hold) = async_channel::bounded(1);
            visual.update(|window, cx| {
                if full {
                    assert!(
                        reader.start_held_full_scan(hold, window, cx),
                        "positive control: full scan is held with its displayed document retained"
                    );
                } else {
                    std::fs::write(root.join("sibling.md"), "changed sibling").unwrap();
                    assert!(
                        reader.start_held_incremental_scan(hold, "sibling.md", window, cx),
                        "positive control: incremental index worker is held"
                    );
                }
            });
            visual.run_until_parked();
            let remote = "# Note\n\nremote during indexing\n";
            replace(&root, remote);
            let visible = |r: &OpenNoteSyncReader, cx: &App| {
                if edit {
                    r.input(cx)
                        .read(cx)
                        .value()
                        .contains("remote during indexing")
                } else {
                    r.note_source(cx).contains("remote during indexing")
                }
            };
            settle(
                visual,
                &reader,
                "selected note while full/incremental index work is held",
                visible,
            );
            visual.read(|cx| {
                assert!(
                    reader.has_open_note_watch(cx),
                    "positive control: independent selected source owner"
                );
                if full {
                    assert!(reader.loading_active(cx));
                } else {
                    assert!(reader.incremental_active(cx));
                }
            });
            // A late snapshot captured before the Sync delivery must not
            // roll the displayed note back after its source owner saw it.
            visual.update(|window, cx| {
                reader.reconcile_inventory_document(
                    &[("note.md".into(), "# Note\n\nolder inventory bytes\n".into())].into(),
                    window,
                    cx,
                );
            });
            visual.run_until_parked();
            visual.read(|cx| {
                assert!(
                    visible(&reader, cx),
                    "late inventory cannot supersede observed canonical source"
                )
            });
            assert_eq!(
                std::fs::read_to_string(root.join("note.md")).unwrap(),
                remote
            );
            send.try_send(()).unwrap();
            visual.run_until_parked();
            visual.read(|cx| {
                assert!(
                    visible(&reader, cx),
                    "released index work retains the incoming source"
                )
            });
            visual.update(|window, _| window.remove_window());
            visual.run_until_parked();
        }
    }
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2044_sibling_conflict_copies_mount_and_remove_the_note_banner(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    let (reader, visual) = open(cx, directory.path(), 0);
    settle(visual, &reader, "initial conflict inventory", |r, cx| {
        r.sync_note_conflicts_len(cx).is_some()
    });
    assert!(
        visual.debug_bounds("sync-conflict-banner").is_none(),
        "clean-note negative control"
    );
    for marker in ["sync", "okilum"] {
        let copy = root.join(format!("note.{marker}-conflict-20261104-123456-ABC2345.md"));
        std::fs::write(&copy, "other version").unwrap();
        settle(visual, &reader, "sibling conflict banner", |r, cx| {
            r.sync_note_conflicts_len(cx) == Some(1)
        });
        assert!(visual.debug_bounds("sync-conflict-banner").is_some());
        std::fs::remove_file(&copy).unwrap();
        settle(visual, &reader, "removed conflict banner", |r, cx| {
            r.sync_note_conflicts_len(cx) == Some(0)
        });
        assert!(visual.debug_bounds("sync-conflict-banner").is_none());
    }
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        "# Note\n\nbase line\n"
    );
}

/// Opens `rel` in Edit, types "mine " and lets another program write `theirs`.
fn conflicted<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    profile: u8,
    rel: &str,
    theirs: &str,
) -> (OpenNoteSyncReader, &'a mut VisualTestContext) {
    let (reader, visual) = open(cx, dir, profile);
    if rel != "note.md" {
        open_added(visual, &reader, dir, rel, "# Base\n");
    }
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    type_mine(visual, &reader);
    outside(visual, &reader, dir, rel, theirs);
    (reader, visual)
}

/// Adds a file and opens it once the vault lists it.
fn open_added(
    visual: &mut VisualTestContext,
    reader: &OpenNoteSyncReader,
    dir: &Path,
    rel: &str,
    text: &str,
) {
    std::fs::write(dir.join("vault").join(rel), text).unwrap();
    let start = std::time::Instant::now();
    while visual.read(|cx| reader.current_rel(cx)) != rel {
        assert!(start.elapsed() < Duration::from_secs(10), "{rel} opens");
        std::thread::sleep(Duration::from_millis(50));
        visual.executor().advance_clock(Duration::from_millis(250));
        visual.run_until_parked();
        visual.update(|window, cx| reader.open_note(rel, window, cx));
        visual.run_until_parked();
    }
}

fn type_mine(visual: &mut VisualTestContext, reader: &OpenNoteSyncReader) -> String {
    let editor = visual.read(|cx| reader.input(cx));
    editor.update_in(visual, |i, window, cx| {
        i.replace_text_in_range(Some(0..0), "mine ", window, cx)
    });
    editor.read_with(visual, |i, _| i.value().to_string())
}

/// Another program writes the file; returns once the background read saw it.
fn outside(
    visual: &mut VisualTestContext,
    reader: &OpenNoteSyncReader,
    dir: &Path,
    rel: &str,
    text: &str,
) {
    std::fs::write(dir.join("vault").join(rel), text).unwrap();
    settle(visual, reader, "outside change is known", |r, cx| {
        r.conflict_detected(cx) && r.compare(cx).3.as_deref() == Some(text)
    });
}

/// Time to look at what Compare shows.
fn look(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(600));
    visual.run_until_parked();
}

fn keep_mine(visual: &mut VisualTestContext, reader: &OpenNoteSyncReader) {
    visual.update(|window, cx| reader.resolve_source(false, window, cx));
}

fn compared(visual: &VisualTestContext, reader: &OpenNoteSyncReader) -> Option<String> {
    visual.read(|cx| {
        let (view, open, ..) = reader.compare(cx);
        open.then(|| view.read(cx).value().to_string())
    })
}

#[gpui::test]
fn issue4377_keep_mine_replaces_only_the_version_compare_shows(cx: &mut TestAppContext) {
    // Vault window, shared session, single folder; and an agent rules file.
    for (profile, rel) in [
        (0, "note.md"),
        (1, "note.md"),
        (2, "note.md"),
        (0, "AGENTS.md"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vault").join(rel);
        let on_disk = || std::fs::read_to_string(&file).unwrap();
        let (reader, visual) = conflicted(cx, dir.path(), profile, rel, "theirs B\n");
        visual.update(|window, cx| reader.toggle_compare(window, cx));
        look(visual);
        assert_eq!(compared(visual, &reader).as_deref(), Some("theirs B\n"));
        let view = visual.read(|cx| reader.compare(cx).0);
        view.update(visual, |view, cx| view.set_selected_range(2..5, cx));

        // A second change, while B is on screen.
        outside(visual, &reader, dir.path(), rel, "theirs C\n");
        let selection = view.read_with(visual, |view, _| view.selected_range());
        let outdated = visual.read(|cx| reader.compare(cx).2);
        let notice = visual.read(|cx| reader.link_notice(cx));
        let still = compared(visual, &reader);
        keep_mine(visual, &reader);
        assert_eq!(
            on_disk(),
            "theirs C\n",
            "C was never shown: {profile} {rel}"
        );
        assert_eq!(still.as_deref(), Some("theirs B\n"), "B stays while read");
        assert_eq!(selection, 2..5, "the refresh keeps the selection");
        assert!(outdated, "Compare says that the file changed again");
        assert!(notice.unwrap().contains("changed again"));
        assert_eq!(compared(visual, &reader).as_deref(), Some("theirs C\n"));

        // A third change that no background read has seen yet, and more typing.
        look(visual);
        std::fs::write(&file, "theirs D\n").unwrap();
        let mine = type_mine(visual, &reader);
        keep_mine(visual, &reader);
        assert_eq!(
            on_disk(),
            "theirs D\n",
            "D was never shown: {profile} {rel}"
        );
        assert_eq!(compared(visual, &reader).as_deref(), Some("theirs D\n"));

        // #4380: once Compare shows the current version, the notice agrees.
        look(visual);
        outside(visual, &reader, dir.path(), rel, "theirs E\n");
        let notice = visual.read(|cx| reader.link_notice(cx)).unwrap();
        assert!(notice.contains("changed again"), "control: {notice}");
        visual.update(|window, cx| reader.toggle_compare(window, cx));
        assert_eq!(compared(visual, &reader).as_deref(), Some("theirs E\n"));
        let notice = visual.read(|cx| reader.link_notice(cx)).unwrap();
        assert!(notice.starts_with(CONFLICT_NOTICE), "{notice}");
        assert!(!notice.contains("changed again"), "{notice}");

        // E was shown, so this choice is about E.
        look(visual);
        keep_mine(visual, &reader);
        assert_eq!(on_disk(), mine);
        visual.read(|cx| assert!(!reader.conflict_detected(cx)));
        assert_eq!(compared(visual, &reader), None);
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }
}

#[gpui::test]
fn issue4377_keep_mine_with_compare_closed_shows_the_file_first(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("vault/note.md");
    let on_disk = || std::fs::read_to_string(&file).unwrap();
    let (reader, visual) = conflicted(cx, dir.path(), 0, "note.md", "theirs B\n");
    // Compare showed B once and was closed; C and D came later.
    visual.update(|window, cx| reader.toggle_compare(window, cx));
    look(visual);
    visual.update(|window, cx| reader.toggle_compare(window, cx));
    outside(visual, &reader, dir.path(), "note.md", "theirs C\n");
    outside(visual, &reader, dir.path(), "note.md", "theirs D\n");
    let mine = type_mine(visual, &reader);
    keep_mine(visual, &reader);
    assert_eq!(on_disk(), "theirs D\n", "D was never shown");
    assert_eq!(compared(visual, &reader).as_deref(), Some("theirs D\n"));
    keep_mine(visual, &reader);
    assert_eq!(on_disk(), "theirs D\n", "a double-click is one choice");
    look(visual);
    keep_mine(visual, &reader);
    assert_eq!(on_disk(), mine);
}

#[gpui::test]
fn issue4377_keep_mine_after_a_deleted_note_returned_twice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("vault/note.md");
    let (reader, visual) = conflicted(cx, dir.path(), 0, "note.md", "theirs A\n");
    std::fs::remove_file(&file).unwrap();
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(50));
        look(visual);
    }
    outside(visual, &reader, dir.path(), "note.md", "theirs B\n");
    visual.update(|window, cx| reader.toggle_compare(window, cx));
    look(visual);
    assert_eq!(compared(visual, &reader).as_deref(), Some("theirs B\n"));
    outside(visual, &reader, dir.path(), "note.md", "theirs C\n");
    keep_mine(visual, &reader);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs C\n");
    assert_eq!(compared(visual, &reader).as_deref(), Some("theirs C\n"));
}

/// Code files have the same choices in their status line. A Save that finds a
/// newer version must not leave Compare claiming to show the file on disk.
#[gpui::test]
fn issue4377_code_file_compare_says_the_file_changed_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("vault/tool.py");
    let (reader, visual) = open(cx, dir.path(), 0);
    open_added(visual, &reader, dir.path(), "tool.py", "base = 1\n");
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let mine = type_mine(visual, &reader);
    std::fs::write(&file, "theirs = 2\n").unwrap();
    visual.update(|_, cx| assert!(!reader.save_source(cx)));
    visual.update(|window, cx| reader.toggle_compare(window, cx));
    look(visual);
    std::fs::write(&file, "theirs = 3\n").unwrap();
    visual.update(|_, cx| assert!(!reader.save_source(cx)));
    visual.read(|cx| assert!(reader.compare(cx).2, "Compare says it changed again"));
    keep_mine(visual, &reader);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs = 3\n");
    assert_eq!(compared(visual, &reader).as_deref(), Some("theirs = 3\n"));
    look(visual);
    keep_mine(visual, &reader);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
}

/// Loopback Syncthing REST double: "Laptop" sent the version `remote line`.
#[cfg(target_os = "linux")]
fn serve_origin(vault: &Path) -> std::net::SocketAddr {
    use std::io::{BufRead, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let config = serde_json::json!({
        "folders": [{"id": "vault", "path": vault}],
        "devices": [{"deviceID": "AAAAAAA-LOCAL", "name": "Desktop"},
                    {"deviceID": "BBBBBBB-REMOTE", "name": "Laptop"}],
    });
    let version = serde_json::json!({"size": 12, "numBlocks": 1, "version": ["BBBBBBB:1"],
        "modifiedBy": "BBBBBBB", "blocksHash": "TySb+a4YDBNk45oMorddvkviK/qHGlJanSTJWfALCGc="});
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            lines.find(|line| line.as_ref().is_ok_and(String::is_empty));
            let body = match request.split(['?', ' ']).nth(1).unwrap() {
                "/rest/system/status" => serde_json::json!({"myID": "AAAAAAA-LOCAL"}),
                "/rest/system/version" => serde_json::json!({"version": "v2.1.6"}),
                "/rest/config" => config.clone(),
                "/rest/db/file" => serde_json::json!({"local": version, "global": version}),
                other => panic!("unexpected request {other}"),
            }
            .to_string();
            let length = body.len();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
        }
    });
    address
}

/// A save finds a newer version, and Compare versions is chosen before the
/// computer it came from is known: both ask for the name of the same version.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue4380_overlapping_lookups_name_the_computer_once(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (reader, visual) = conflicted(cx, &base, 0, "note.md", "theirs B\n");
    visual.update(|window, cx| reader.toggle_compare(window, cx));
    look(visual);

    let home = base.join("connection");
    std::fs::create_dir(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let address = serve_origin(&base.join("vault"));
    let config = home.join("config.xml");
    std::fs::write(&config, format!(r#"<configuration><gui tls="false"><address>{address}</address><apikey>synthetic</apikey></gui></configuration>"#)).unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(home.join("cert.pem"), b"synthetic certificate").unwrap();
    let controller =
        okilum_sync_controller::direct::Controller::open(base.join("direct"), vec![config])
            .unwrap();
    visual.update(|_, cx| {
        okilum_shell_sync::reader_settings_sync::install_controller(controller, cx)
    });

    std::fs::write(base.join("vault/note.md"), "remote line\n").unwrap();
    let arrived = "A newer version arrived from Laptop.";
    visual.update(|window, cx| {
        assert!(!reader.save_source(cx));
        let notice = reader.link_notice(cx).unwrap();
        assert!(notice.contains("changed again"), "control: {notice}");
        assert!(!notice.contains(arrived), "control: not known yet");
        reader.toggle_compare(window, cx);
    });
    // Both answers, before the file watcher reads the note and starts over.
    visual.run_until_parked();
    let notice = visual.read(|cx| reader.link_notice(cx)).unwrap();
    assert_eq!(notice.matches(arrived).count(), 1, "{notice}");
}

/// #4430, third review: Compare read a newer version before the file watcher.
/// What was said about the older one, such as its copy, is not kept for it.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue4430_a_notice_about_an_older_version_is_replaced(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (reader, visual) = conflicted(cx, &base, 0, "note.md", "theirs B\n");
    visual.update(|_, cx| reader.save_source_explicit(cx));
    let about_b = visual.read(|cx| reader.link_notice(cx)).unwrap();
    assert!(about_b.contains("Both versions are kept"), "{about_b}");
    std::fs::write(base.join("vault/note.md"), "theirs C\n").unwrap();
    visual.update(|window, cx| reader.toggle_compare(window, cx));
    settle(visual, &reader, "a notice about version C", |r, cx| {
        r.link_notice(cx).is_some_and(|n| n != about_b)
    });
}
