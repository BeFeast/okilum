//! #1353: autosave a second after typing stops, off the UI thread
//! (#4093, epic #3241).
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use okilum_core::file_editor::{FileEditor, Save};
use okilum_shell::editor_allocation_work as work;
use okilum_shell::reader_editor_fixture::{
    self as harness, EditorReader, Opts, AUTOSAVE_START_NOTICE, DRAFT_WRITE_NOTICE,
};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

macro_rules! diagnostic_println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

struct Fixture {
    _temp: tempfile::TempDir,
    file: PathBuf,
    reader: EditorReader,
}

fn open<'a>(cx: &'a mut TestAppContext, text: &str) -> (Fixture, &'a mut VisualTestContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), text).unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("note.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    (
        Fixture {
            file: root.join("note.md"),
            reader,
            _temp: temp,
        },
        visual,
    )
}

fn input(f: &Fixture, visual: &mut VisualTestContext) -> Entity<EditorState> {
    f.reader.read_with(visual, |r| r.input())
}

fn type_at_start(f: &Fixture, visual: &mut VisualTestContext, text: &str) {
    let input = input(f, visual);
    visual.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..0), text, window, cx)
        })
    });
    visual.run_until_parked();
}

fn wait(visual: &mut VisualTestContext, millis: u64) {
    visual
        .executor()
        .advance_clock(Duration::from_millis(millis));
    visual.run_until_parked();
}

fn on_disk(f: &Fixture) -> String {
    std::fs::read_to_string(&f.file).unwrap()
}

#[gpui::test]
fn a_pause_saves_typing_continues_and_undo_reaches_past_the_save(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "edit ");
    wait(visual, 500);
    assert_eq!(on_disk(&f), "original", "nothing is saved mid-pause");
    wait(visual, 700);
    assert_eq!(
        on_disk(&f),
        "edit original",
        "saved a second after typing stopped"
    );
    f.reader.read_with(visual, |r| {
        assert!(!r.source_is_dirty(), "no dot once saved");
        assert!(r.link_notice().is_none());
    });
    // A burst of typing is saved once it pauses, not in the middle.
    type_at_start(&f, visual, "a");
    wait(visual, 600);
    type_at_start(&f, visual, "b");
    wait(visual, 600);
    assert_eq!(on_disk(&f), "edit original", "still typing: not saved yet");
    wait(visual, 500);
    assert_eq!(on_disk(&f), "baedit original");
    // Undo goes back past the autosave, and that is saved too.
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    let undone = input(&f, visual).read_with(visual, |v, _| v.value().to_string());
    assert_ne!(undone, "baedit original", "undo works after an autosave");
    wait(visual, 1200);
    assert_eq!(on_disk(&f), undone);
}

#[gpui::test]
fn issue2405_autosave_publication_work_and_prepared_cache(cx: &mut TestAppContext) {
    let mut violations = Vec::new();
    for shared in [false, true] {
        for bytes in [25 * 1024, 130 * 1024, 1024 * 1024] {
            let mut source =
                "# Note [[note]]\r\n\r\n```rust\r\nlet value = 1;\r\n```\r\n\r\n".to_owned();
            source.push_str(&"Ordinary prose with unchanged semantics. ".repeat(bytes / 40 + 1));
            source.truncate(bytes);
            let before_preparation = harness::live_prepares();
            let mut sibling_cx = cx.clone();
            let (f, visual) = open(cx, &source);
            let original = f.reader.update_in(visual, |r, window| {
                r.enable_layout_diagnostics();
                r.set_live_preview(true, window);
                if shared {
                    assert!(r.share_session());
                }
                r.view().vault()
            });
            let sibling = if shared {
                let (session, opts) = f.reader.read_with(visual, |r| {
                    (
                        r.shared_session().unwrap(),
                        Opts {
                            vault: Some(r.vault_root()),
                            note: Some("note.md".into()),
                            session_directory: Some(f._temp.path().join("other-state")),
                            defer_loading: true,
                            ..Default::default()
                        },
                    )
                });
                let (sibling, other_visual) =
                    EditorReader::open_attached(opts, session, "note.md".into(), &mut sibling_cx);
                other_visual.run_until_parked();
                Some((sibling, other_visual))
            } else {
                None
            };
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let prepared = harness::live_prepares();
            assert!(
                prepared > before_preparation,
                "prepared block positive control must fire for each fixture"
            );
            // Real native edit, debounce, worker save, and both publication paths.
            let native = input(&f, visual);
            native.update_in(visual, |i, window, cx| {
                i.replace_text_in_range(Some(0..1), "x", window, cx);
            });
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let prepared = harness::live_prepares();
            // Retain the edited frame: an unchanged autosave correctly
            // performs no new native layout. The final stamp must match.
            work::reset();
            wait(visual, 1200);
            f.reader.update_in(visual, |r, window| {
                if shared {
                    r.poll_shared_session(window);
                }
            });
            visual.run_until_parked();
            let measured = work::take();
            let mut sibling_same = true;
            if let Some((other, other_visual)) = sibling {
                other.update_in(other_visual, |r, window| r.poll_shared_session(window));
                other_visual.run_until_parked();
                sibling_same = other.read_with(other_visual, |r| {
                    assert_eq!(
                        r.note_canonical_source().as_deref(),
                        Some(format!("x{}", &source[1..]).as_str()),
                        "duplicate reader receives the actual edited source, not just its unchanged length"
                    );
                    Arc::ptr_eq(&r.vault(), &original)
                });
                other_visual.update(|window, _| window.remove_window());
                other_visual.run_until_parked();
            }
            let same = f.reader.read_with(visual, |r| {
                assert_eq!(on_disk(&f), format!("x{}", &source[1..]));
                assert!(!r.source_is_dirty());
                assert!(!r.conflict_detected());
                Arc::ptr_eq(&original, &r.vault()) && sibling_same
            });
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let live_epoch = f.reader.read_with(visual, |r| r.live_presentation_epoch());
            let _ = live_epoch;
            let cache_kept = harness::live_prepares() == prepared;
            diagnostic_println!(
                "EDITOR_SAVE_WORK bytes={bytes} shared={shared} measured={measured:?} same_vault={same} cache_kept={cache_kept}"
            );
            if !same
                || !cache_kept
                || measured.largest >= 16 * 1024
                || measured.bytes >= 128 * 1024
                || measured.frees >= 512
            {
                violations.push((bytes, shared, measured, same, cache_kept));
            }
            // The exact legacy UI refresh must expose the same note-size
            // copies even when its timestamp fast path avoids a disk read.
            work::reset();
            f.reader
                .update_in(visual, |r, window| r.refresh_source_from_disk(window));
            let control = work::take();
            assert!(
                control.largest >= bytes && control.bytes >= 2 * bytes,
                "unfired refresh control {control:?}"
            );
            diagnostic_println!(
                "EDITOR_SAVE_CONTROL bytes={bytes} shared={shared} measured={control:?}"
            );
            // Each size owns its windows. Old watcher timers must not join
            // the next fixture's measured autosave after its vault is gone.
            visual.update(|window, _| window.remove_window());
            visual.run_until_parked();
        }
    }
    assert!(
        violations.is_empty(),
        "own-save publication regression: {violations:?}"
    );
}

#[gpui::test]
fn issue2405_external_publication_refreshes_clean_and_conflicts_dirty(cx: &mut TestAppContext) {
    for shared in [false, true] {
        let (f, visual) = open(cx, "\u{feff}base\r\n");
        f.reader.update_in(visual, |r, _| {
            if shared {
                assert!(r.share_session());
            }
        });
        std::fs::write(&f.file, "\u{feff}outside\r\n").unwrap();
        f.reader.update_in(visual, |r, window| {
            r.apply_vault_changes(
                okilum_core::Changes {
                    changed: ["note.md".into()].into(),
                    ..Default::default()
                },
                window,
            )
        });
        visual.run_until_parked();
        if shared {
            f.reader
                .update_in(visual, |r, window| r.poll_shared_session(window));
            visual.run_until_parked();
        }
        assert_eq!(
            input(&f, visual).read_with(visual, |i, _| i.value().to_string()),
            "\u{feff}outside\r\n"
        );
        type_at_start(&f, visual, "mine");
        std::fs::write(&f.file, "\u{feff}external conflict\r\n").unwrap();
        f.reader.update_in(visual, |r, window| {
            r.apply_vault_changes(
                okilum_core::Changes {
                    changed: ["note.md".into()].into(),
                    ..Default::default()
                },
                window,
            )
        });
        visual.run_until_parked();
        if shared {
            f.reader
                .update_in(visual, |r, window| r.poll_shared_session(window));
            visual.run_until_parked();
        }
        f.reader
            .read_with(visual, |r| assert!(r.conflict_detected()));
        assert_eq!(
            input(&f, visual).read_with(visual, |i, _| i.value().to_string()),
            "\u{feff}mineoutside\r\n"
        );
        wait(visual, 1200);
        assert_eq!(on_disk(&f), "\u{feff}external conflict\r\n");
        // Its original timer has exited while the conflict was visible.
        // Returning the confirmed base must restart autosave without a key.
        std::fs::write(&f.file, "\u{feff}outside\r\n").unwrap();
        f.reader.update_in(visual, |r, window| {
            r.apply_vault_changes(
                okilum_core::Changes {
                    changed: ["note.md".into()].into(),
                    ..Default::default()
                },
                window,
            )
        });
        visual.run_until_parked();
        if shared {
            f.reader
                .update_in(visual, |r, window| r.poll_shared_session(window));
            visual.run_until_parked();
        }
        wait(visual, 1200);
        assert_eq!(
            on_disk(&f),
            "\u{feff}mineoutside\r\n",
            "conflict-cleared autosave resumes without new input"
        );
    }
}

#[gpui::test]
fn issue2404_key_has_no_note_sized_foreground_allocation_or_reader_notification(
    cx: &mut TestAppContext,
) {
    let mut violations = Vec::new();
    for bytes in [25 * 1024, 130 * 1024, 1024 * 1024] {
        let mut source = "Ordinary prose line.\r\n\r\n".repeat(bytes / 24 + 1);
        source.truncate(bytes);
        let (f, visual) = open(cx, &source);
        let input = input(&f, visual);
        // The first edit of a clean note enters the sidebar's Open section
        // (#3464), a one-time Reader notify. Make it before measuring a key;
        // the measured key edits a later line, not the row's label line.
        input.update_in(visual, |input, window, cx| {
            input.replace_text_in_range(Some(0..1), "x", window, cx);
        });
        visual.run_until_parked();
        // Warm drawing/observer registrations before measuring a key.
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let notified = Rc::new(std::cell::Cell::new(0));
        let seen = notified.clone();
        let _watch = f.reader.observe(visual, move || seen.set(seen.get() + 1));
        work::reset();
        input.update_in(visual, |input, window, cx| {
            input.replace_text_in_range(Some(24..25), "x", window, cx);
        });
        let measured = work::take();
        if measured.largest >= 16 * 1024
            || measured.bytes >= 128 * 1024
            || measured.frees >= 512
            || measured.inspected >= 16 * 1024
            || notified.get() != 0
        {
            violations.push((bytes, measured, notified.get()));
        }
        // Positive control runs the legacy value/String snapshot operation
        // under the same allocator; it must exceed the key's bound.
        work::reset();
        let flat = input.read_with(visual, |i, _| {
            let _work = work::scope();
            i.value().to_string()
        });
        let control = work::take();
        assert!(
            control.largest >= bytes && control.bytes >= 2 * bytes && control.frees > 0,
            "unfired positive control: {control:?}"
        );
        assert!(flat.starts_with('x'));
        f.reader.read_with(visual, |r| {
            assert_eq!(
                r.store_text(),
                flat,
                "the measured mutation must reach the real persistence subscription"
            );
        });
        diagnostic_println!(
            "EDITOR_KEY_WORK bytes={bytes} measured={measured:?} control={control:?}"
        );
    }
    assert!(
        violations.is_empty(),
        "bounded per-key UI work failed: {violations:?}"
    );
}

#[gpui::test]
fn issue2404_recovery_debounces_then_restores_latest_bom_crlf(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "\u{feff}base\r\n");
    type_at_start(&f, visual, "first");
    wait(visual, 150);
    type_at_start(&f, visual, "latest");
    let path = f.reader.read_with(visual, |r| {
        r.session_directory().unwrap().join("editor-drafts")
    });
    // No recovery write until the pause after the most recent mutation.
    assert!(!FileEditor::has_unsaved_draft(&f.file, &path).unwrap());
    wait(visual, 200);
    assert!(!FileEditor::has_unsaved_draft(&f.file, &path).unwrap());
    wait(visual, 150);
    assert!(FileEditor::has_unsaved_draft(&f.file, &path).unwrap());
    let text = input(&f, visual).read_with(visual, |i, _| i.value().to_string());
    f.reader.update_in(visual, |r, _| {
        r.drop_editing();
    });
    let recovered = FileEditor::open(&f.file, &path).unwrap();
    assert_eq!(recovered.text(), text);
    assert!(recovered.text().starts_with('\u{feff}'));
    assert!(recovered.text().ends_with("\r\n"));
    drop(recovered);
}

#[gpui::test]
fn issue2404_close_and_quit_flush_before_debounce(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "\u{feff}base\r\n");
    type_at_start(&f, visual, "latest");
    let text = input(&f, visual).read_with(visual, |i, _| i.value().to_string());
    let path = f.reader.read_with(visual, |r| {
        r.session_directory().unwrap().join("editor-drafts")
    });
    // Keep Draft closes immediately, before the recovery timer can run.
    f.reader
        .update_in(visual, |r, window| r.park_source(window));
    let recovered = FileEditor::open(&f.file, &path).unwrap();
    assert_eq!(recovered.text(), text);
    assert_eq!(on_disk(&f), "\u{feff}base\r\n");
    drop(recovered);
    f.reader
        .update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    type_at_start(&f, visual, "quit");
    let expected = input(&f, visual).read_with(visual, |i, _| i.value().to_string());
    visual.update(|_, cx| assert!(harness::protect_all_for_quit(cx)));
    assert_eq!(on_disk(&f), expected);
    f.reader.update_in(visual, |r, _| {
        r.drop_editing();
    });
    assert_eq!(FileEditor::open(&f.file, &path).unwrap().text(), expected);
}

/// The drawn GNOME close button (client-side decorations) closes the
/// Reader like a platform close: pending edit saved, origin recorded.
#[cfg(target_os = "linux")]
#[gpui::test]
fn issue2805_title_bar_close_saves_and_records_like_platform_close(cx: &mut TestAppContext) {
    let state = tempfile::tempdir().unwrap();
    cx.update(|cx| harness::record_closes_with_drawn_controls(state.path(), cx));
    let (f, visual) = open(cx, "base");
    type_at_start(&f, visual, "closed ");
    let expected = input(&f, visual).read_with(visual, |i, _| i.value().to_string());
    assert_ne!(on_disk(&f), expected, "the edit must still be pending");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let close = visual
        .debug_bounds("window-control-close")
        .expect("the Reader title bar draws GNOME's close button");
    visual.simulate_click(close.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(on_disk(&f), expected);
    let requested = harness::logged(state.path(), "window_close_requested");
    assert_eq!(requested.len(), 1);
    assert_eq!(requested[0]["details"]["origin"], "title bar close button");
    let closed = harness::logged(state.path(), "window_closed");
    assert_eq!(closed.len(), 1, "the click closed the Reader window");
    assert_eq!(closed[0]["details"]["origin"], "title bar close button");
}

#[gpui::test]
fn issue2404_debounced_worker_failure_is_visible_and_latest_draft_retries(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "base");
    let state = f.reader.read_with(visual, |r| {
        r.session_directory().unwrap().join("editor-drafts")
    });
    // The locked state folder exists already. Replacing its journal file
    // with a directory deterministically refuses the worker's rename.
    use sha2::{Digest, Sha256};
    let key = format!(
        "{:x}",
        Sha256::digest(
            f.file
                .canonicalize()
                .unwrap()
                .as_os_str()
                .as_encoded_bytes()
        )
    );
    let journal = state.join(format!("{key}.json"));
    std::fs::create_dir(&journal).unwrap();
    type_at_start(&f, visual, "latest");
    wait(visual, 350);
    f.reader.read_with(visual, |r| {
        assert!(r.save_failed());
        assert_eq!(r.link_notice().as_deref(), Some(DRAFT_WRITE_NOTICE));
    });
    std::fs::remove_dir(&journal).unwrap();
    f.reader.update_in(visual, |r, _| assert!(r.save_source()));
    assert_eq!(on_disk(&f), "latestbase");
    f.reader
        .read_with(visual, |r| assert!(r.link_notice().is_none()));
}

#[gpui::test]
fn issue2404_save_worker_start_failure_is_visible_and_explicit_save_retries(
    cx: &mut TestAppContext,
) {
    let (f, visual) = open(cx, "base");
    type_at_start(&f, visual, "latest");
    wait(visual, 350);
    harness::fail_next_autosave_copy();
    wait(visual, 800);
    f.reader.read_with(visual, |r| {
        assert!(r.save_failed());
        assert_eq!(r.link_notice().as_deref(), Some(AUTOSAVE_START_NOTICE));
    });
    assert_eq!(on_disk(&f), "base", "failed worker never published");
    f.reader.update_in(visual, |r, _| assert!(r.save_source()));
    assert_eq!(on_disk(&f), "latestbase");
    f.reader
        .read_with(visual, |r| assert!(r.link_notice().is_none()));
}

#[gpui::test]
fn issue2404_save_does_not_cancel_same_revision_context_preparation(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "[id]: https://example.com/old\r\n");
    let input = input(&f, visual);
    input.update_in(visual, |i, window, cx| {
        i.set_value("[id]: https://example.com/new\r\n", window, cx)
    });
    visual.run_until_parked();
    f.reader.update_in(visual, |r, _| assert!(r.save_source()));
    wait(visual, 350);
    f.reader.read_with(visual, |r| {
        let source = r.with_definitions("[label][id]".into());
        assert!(source.contains("https://example.com/new"));
        assert!(!source.contains("https://example.com/old"));
    });
}

#[gpui::test]
fn issue2404_save_acknowledgement_owns_protection_of_newer_typing(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "base");
    type_at_start(&f, visual, "a");
    let saves = autosave_in_flight(&f, visual, "abase");
    type_at_start(&f, visual, "b");
    let path = f.reader.read_with(visual, |r| {
        r.session_directory().unwrap().join("editor-drafts")
    });
    let input_id = input(&f, visual).entity_id();
    f.reader.update(visual, |r| {
        let before = r.view().recovery_epoch();
        r.autosaved(input_id, saves, "abase".into(), Ok(Save::Saved), None);
        let editing = r.view();
        assert!(editing.protecting());
        assert!(
            editing.recovery_epoch() > before,
            "the previous journal worker lost acknowledgement ownership"
        );
    });
    visual.run_until_parked();
    f.reader.read_with(visual, |r| assert!(!r.protecting()));
    // Crash-style release without Save/close flush. The acknowledged draft
    // must contain the typing made after the canonical save's snapshot.
    f.reader.update(visual, |r| {
        r.drop_editing();
    });
    visual.run_until_parked();
    let recovered = FileEditor::open(&f.file, &path).unwrap();
    assert_eq!(recovered.text(), "babase");
    assert_eq!(on_disk(&f), "abase");
}

/// A change made outside Okilum before the autosave is never overwritten:
/// the conflict view opens, the typing stays, and no save is retried.
#[gpui::test]
fn an_outside_change_is_never_overwritten(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "mine ");
    std::fs::write(&f.file, "theirs").unwrap();
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "theirs", "the outside version stays");
    f.reader.read_with(visual, |r| {
        assert!(r.conflict_detected());
        assert_eq!(r.input().read(r.cx()).value().as_ref(), "mine original");
    });
    type_at_start(&f, visual, "more ");
    wait(visual, 3000);
    assert_eq!(
        on_disk(&f),
        "theirs",
        "no autosave while the conflict is open"
    );
}

/// Our own autosave is not an outside change: the next watcher poll
/// replaces nothing, opens no conflict and shows no notice.
#[gpui::test]
fn the_watcher_does_not_echo_an_autosave(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "edit ");
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "edit original");
    let before = input(&f, visual).read_with(visual, |v, _| v.scroll_offset());
    // Several real watcher and poll intervals.
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        wait(visual, 300);
    }
    f.reader
        .update_in(visual, |r, window| r.refresh_source_from_disk(window));
    visual.run_until_parked();
    f.reader.read_with(visual, |r| {
        assert!(!r.conflict_detected(), "no conflict from our own save");
        assert!(r.link_notice().is_none(), "{:?}", r.link_notice());
        assert_eq!(r.input().read(r.cx()).value().as_ref(), "edit original");
        assert!(!r.source_is_dirty());
    });
    let after = input(&f, visual).read_with(visual, |v, _| v.scroll_offset());
    assert_eq!(before, after, "no reload, no scroll jump");
}

/// IME composition is not saved half-way; the commit is.
#[gpui::test]
fn composition_is_saved_only_after_the_commit(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    let input = input(&f, visual);
    visual.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(Some(0..0), "か", None, window, cx)
        })
    });
    visual.run_until_parked();
    wait(visual, 1500);
    assert_eq!(on_disk(&f), "original", "not during composition");
    visual.update(|window, cx| {
        input.update(cx, |input, cx| {
            let marked = input.marked_text_range(window, cx);
            input.replace_text_in_range(marked, "漢", window, cx)
        })
    });
    visual.run_until_parked();
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "漢original", "the committed text is saved");
}

/// Typing while an autosave is still writing: that edit's timer finds the
/// save running and skips; when the save completes it schedules another,
/// so the last edit is saved without a further keystroke (review of #1362).
#[gpui::test]
fn typing_during_an_autosave_is_saved_after_it(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    // A save of «aoriginal» is still in flight.
    let input_id = input(&f, visual).entity_id();
    let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
    type_at_start(&f, visual, "b");
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "original", "the timer found the save running");
    // That save completes (it wrote «aoriginal»).
    std::fs::write(&f.file, "aoriginal").unwrap();
    f.reader.update(visual, |r| {
        r.autosaved(input_id, saves, "aoriginal".into(), Ok(Save::Saved), None)
    });
    visual.run_until_parked();
    wait(visual, 1200);
    assert_eq!(
        on_disk(&f),
        "baoriginal",
        "the edit made during the save is saved"
    );
}

#[gpui::test]
fn edit2803_focus_loss_during_save_follows_up_without_an_idle_delay(cx: &mut TestAppContext) {
    for outcome in 0..3 {
        let (f, visual) = open(cx, "original");
        type_at_start(&f, visual, "a");
        let input_id = input(&f, visual).entity_id();
        let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
        type_at_start(&f, visual, "b");
        f.reader
            .update_in(visual, |r, window| r.save_source_in_background(window));
        visual.run_until_parked();
        assert_eq!(
            on_disk(&f),
            "original",
            "the in-flight save remains serialized"
        );
        let result = match outcome {
            0 => {
                std::fs::write(&f.file, "aoriginal").unwrap();
                Ok(Save::Saved)
            }
            1 => Err(anyhow::anyhow!("injected failed in-flight save")),
            _ => {
                std::fs::write(&f.file, "remote").unwrap();
                Ok(Save::Conflict)
            }
        };
        f.reader.update(visual, |r| {
            r.autosaved(input_id, saves, "aoriginal".into(), result, None)
        });
        visual.run_until_parked();
        if outcome < 2 {
            assert_eq!(
                on_disk(&f),
                "baoriginal",
                "focus request follows Saved/Err immediately"
            );
        } else {
            assert_eq!(
                on_disk(&f),
                "remote",
                "a conflict never overwrites remote bytes"
            );
        }
        f.reader.update(visual, |r| r.drop_editing());
        visual.run_until_parked();
        let recovered =
            FileEditor::open(&f.file, &f._temp.path().join("state/editor-drafts")).unwrap();
        assert_eq!(
            recovered.text(),
            "baoriginal",
            "latest focus-loss text is durable for every outcome"
        );
        drop(recovered);
        visual.update(|window, _| window.remove_window());
    }
}

#[gpui::test]
fn edit2803_unfocused_ime_commit_saves_without_an_idle_delay(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    let entity = input(&f, visual);
    f.reader.update_in(visual, |r, window| {
        let cx = r.cx();
        entity.focus_handle(cx).focus(window, cx);
        entity.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(0..0), "か", Some(1..1), window, cx)
        });
    });
    visual.run_until_parked();
    f.reader.update_in(visual, |r, window| {
        r.focus_tree(window);
        r.save_source_in_background(window);
    });
    visual.run_until_parked();
    assert_eq!(on_disk(&f), "original", "composition is not published");
    f.reader.update_in(visual, |r, window| {
        entity.update(r.cx(), |i, cx| {
            let marked = i.marked_text_range(window, cx);
            i.replace_text_in_range(marked, "漢", window, cx)
        });
    });
    visual.run_until_parked();
    assert_eq!(
        on_disk(&f),
        "漢original",
        "unfocused commit publishes without a timer advance"
    );
}

/// Start an autosave of `text` by hand and let its worker "write" it, the
/// way a watcher can see the file before the save is back (#1376).
fn autosave_in_flight(f: &Fixture, visual: &mut VisualTestContext, text: &str) -> u64 {
    let saves = f.reader.update(visual, |r| r.set_autosaving(text));
    std::fs::write(&f.file, text).unwrap();
    saves
}

fn autosave_back(f: &Fixture, visual: &mut VisualTestContext, saves: u64, text: &str) {
    let input_id = input(f, visual).entity_id();
    f.reader.update(visual, |r| {
        r.autosaved(input_id, saves, text.into(), Ok(Save::Saved), None)
    });
    visual.run_until_parked();
}

fn refresh(f: &Fixture, visual: &mut VisualTestContext) {
    f.reader
        .update_in(visual, |r, window| r.refresh_source_from_disk(window));
    visual.run_until_parked();
}

/// #1376: a refresh that lands while an autosave is writing finds that
/// save's text on disk and newer typing in the buffer. It is our own
/// write, not a conflict: no banner, and every later edit is saved.
#[gpui::test]
fn a_refresh_during_an_autosave_is_not_a_conflict(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    let saves = autosave_in_flight(&f, visual, "aoriginal");
    type_at_start(&f, visual, "b");
    refresh(&f, visual);
    f.reader.read_with(visual, |r| {
        assert!(!r.conflict_detected(), "our own save is not a conflict");
        assert!(r.link_notice().is_none(), "{:?}", r.link_notice());
    });
    autosave_back(&f, visual, saves, "aoriginal");
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "baoriginal", "the edit after it is saved too");
    // Twenty keys, each a pause apart, with a refresh racing every save.
    for _ in 0..20 {
        type_at_start(&f, visual, "x");
        let text = input(&f, visual).read_with(visual, |v, _| v.value().to_string());
        let saves = autosave_in_flight(&f, visual, &text);
        refresh(&f, visual);
        autosave_back(&f, visual, saves, &text);
    }
    // And the real autosave still runs after all of them.
    type_at_start(&f, visual, "end ");
    wait(visual, 1200);
    assert_eq!(on_disk(&f), format!("end {}baoriginal", "x".repeat(20)));
    f.reader.read_with(visual, |r| {
        assert!(!r.conflict_detected());
        assert!(r.link_notice().is_none(), "{:?}", r.link_notice());
        assert!(!r.source_is_dirty());
    });
}

/// A real outside change made while an autosave is writing is still a
/// conflict once the save is back, and both versions are kept.
#[gpui::test]
fn an_outside_change_during_an_autosave_is_still_a_conflict(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    let saves = autosave_in_flight(&f, visual, "aoriginal");
    type_at_start(&f, visual, "b");
    std::fs::write(&f.file, "theirs").unwrap();
    refresh(&f, visual);
    autosave_back(&f, visual, saves, "aoriginal");
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "theirs", "the outside version stays");
    f.reader.read_with(visual, |r| {
        assert!(r.conflict_detected(), "the deferred refresh saw it");
        assert_eq!(r.conflict().as_deref(), Some("theirs"));
        assert_eq!(r.input().read(r.cx()).value().as_ref(), "baoriginal");
        assert!(r.link_notice().is_some());
    });
}

/// A conflict whose outside change is gone again (the file holds the base
/// once more) no longer blocks autosave, and its banner goes (#1376).
#[gpui::test]
fn a_conflict_that_went_away_lets_autosave_go_on(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "mine ");
    std::fs::write(&f.file, "theirs").unwrap();
    wait(visual, 1200);
    f.reader
        .read_with(visual, |r| assert!(r.conflict_detected()));
    std::fs::write(&f.file, "original").unwrap();
    refresh(&f, visual);
    f.reader.read_with(visual, |r| {
        assert!(!r.conflict_detected());
        assert!(r.link_notice().is_none(), "{:?}", r.link_notice());
    });
    wait(visual, 1200);
    assert_eq!(on_disk(&f), "mine original", "the waiting edit is saved");
}

/// A save that fails keeps the text, says so, and is not retried in a loop.
#[cfg(unix)]
#[gpui::test]
fn a_failed_autosave_keeps_the_text_and_says_so(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (f, visual) = open(cx, "original");
    let folder = f.file.parent().unwrap().to_owned();
    type_at_start(&f, visual, "mine ");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    wait(visual, 1200);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if on_disk(&f) == "mine original" {
        // Running as a user that ignores directory permissions.
        return;
    }
    f.reader.read_with(visual, |r| {
        assert!(r.save_failed(), "the failure is shown");
        assert!(r.link_notice().is_some());
        assert_eq!(r.input().read(r.cx()).value().as_ref(), "mine original");
    });
    wait(visual, 3000);
    assert_eq!(on_disk(&f), "original", "no retry loop until the next edit");
}

/// Ctrl+S and its short delay, with every worker it starts run to the end.
fn press_save(f: &Fixture, visual: &mut VisualTestContext) {
    f.reader.update(visual, |r| r.request_source_save());
    visual.run_until_parked();
    wait(visual, 40);
}

fn press(visual: &mut VisualTestContext, key: &str) {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    visual.simulate_keystrokes(&format!("{modifier}-{key}"));
    visual.run_until_parked();
}

fn text(f: &Fixture, visual: &mut VisualTestContext) -> String {
    input(f, visual).read_with(visual, |v, _| v.value().to_string())
}

/// #4430: Save must not write on the UI thread. There it waits for the disk,
/// and for a running autosave, with the window frozen.
#[gpui::test]
fn issue4430_save_leaves_the_writing_to_a_worker(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    f.reader.update(visual, |r| r.request_source_save());
    visual.run_until_parked();
    // The file as it is whenever the window is told to paint. A save on the UI
    // thread is over by its first notification, one on a worker is not.
    let painted = Rc::new(std::cell::RefCell::new(Vec::new()));
    let (seen, file) = (painted.clone(), f.file.clone());
    let _painted = f.reader.observe(visual, move || {
        seen.borrow_mut()
            .push(std::fs::read_to_string(&file).unwrap())
    });
    wait(visual, 40);
    assert_eq!(
        painted.borrow().first().map(String::as_str),
        Some("original"),
        "the window wrote the file itself"
    );
    assert_eq!(on_disk(&f), "aoriginal");
    f.reader.read_with(visual, |r| {
        assert!(!r.source_is_dirty());
        assert!(r.link_notice().is_none(), "{:?}", r.link_notice());
    });
}

/// #4430: Undo, save, Redo, and Save while the automatic save of the redone
/// text is still on the disk. Save waits for it without a second writer and
/// then runs at once: no key and no pause is needed.
#[gpui::test]
fn issue4430_save_after_redo_during_an_autosave_runs_right_after_it(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    wait(visual, 1200);
    press(visual, "z");
    press_save(&f, visual);
    assert_eq!(on_disk(&f), "original");
    let redo = if cfg!(target_os = "macos") {
        "shift-z"
    } else {
        "y"
    };
    press(visual, redo);
    assert_eq!(text(&f, visual), "aoriginal");
    let input_id = input(&f, visual).entity_id();
    let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
    type_at_start(&f, visual, "b");
    press_save(&f, visual);
    assert_eq!(on_disk(&f), "original", "one writer at a time");
    f.reader.read_with(visual, |r| assert!(r.source_is_dirty()));
    std::fs::write(&f.file, "aoriginal").unwrap();
    f.reader.update(visual, |r| {
        r.autosaved(input_id, saves, "aoriginal".into(), Ok(Save::Saved), None)
    });
    visual.run_until_parked();
    assert_eq!(on_disk(&f), "baoriginal", "no key and no pause needed");
    f.reader.read_with(visual, |r| {
        assert!(!r.conflict_detected() && !r.source_is_dirty())
    });
}

/// #4634: an autosave published its text but could not confirm the file's
/// permissions while more was typed. Recovery then carries the published text
/// as its base, so after a restart an outside return to the older text is a
/// conflict and is not overwritten.
#[gpui::test]
fn issue4634_recovery_base_follows_a_published_autosave(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    let input_id = input(&f, visual).entity_id();
    let mut worker = f.reader.update(visual, |r| r.store_copy());
    let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
    type_at_start(&f, visual, "b");
    wait(visual, 1200);
    let failed = worker.save_with_unconfirmed_permissions_for_test();
    assert_eq!(on_disk(&f), "aoriginal");
    drop(worker);
    f.reader.update(visual, |r| {
        r.autosaved(input_id, saves, "aoriginal".into(), failed, None)
    });
    // A refresh may clear the status later; the notice stays.
    f.reader.read_with(visual, |r| assert!(r.save_failed()));
    visual.run_until_parked();
    f.reader.read_with(visual, |r| {
        let notice = r.link_notice().unwrap_or_default();
        assert!(notice.contains("permissions"), "{notice}");
        assert!(!r.protecting(), "the recovery write finished");
    });
    std::fs::write(&f.file, "original").unwrap();
    f.reader.update(visual, |r| r.drop_editing());
    visual.run_until_parked();
    let mut recovered =
        FileEditor::open(&f.file, &f._temp.path().join("state/editor-drafts")).unwrap();
    assert_eq!(recovered.text(), "baoriginal");
    assert_eq!(recovered.save().unwrap(), Save::Conflict);
    assert_eq!(on_disk(&f), "original");
}

/// #4430: a Save asked for during a save that fails is still tried.
#[gpui::test]
fn issue4430_save_during_a_failing_autosave_is_tried(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    let input_id = input(&f, visual).entity_id();
    let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
    press_save(&f, visual);
    assert_eq!(on_disk(&f), "original");
    f.reader.update(visual, |r| {
        let failed = Err(anyhow::anyhow!("injected"));
        r.autosaved(input_id, saves, "aoriginal".into(), failed, None)
    });
    visual.run_until_parked();
    assert_eq!(on_disk(&f), "aoriginal");
    f.reader.read_with(visual, |r| assert!(!r.save_failed()));
}

#[gpui::test]
fn issue4430_two_quick_saves_and_an_edit_in_the_same_turn(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    f.reader.update(visual, |r| r.request_source_save());
    f.reader.update(visual, |r| r.request_source_save());
    wait(visual, 40);
    assert_eq!(on_disk(&f), "aoriginal");
    // Save, and an edit before the save has run: the save takes it along.
    let input = input(&f, visual);
    f.reader.update(visual, |r| r.request_source_save());
    visual.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(0..0), "b", window, cx)
        })
    });
    wait(visual, 40);
    assert_eq!(on_disk(&f), "baoriginal");
    f.reader.read_with(visual, |r| {
        assert!(!r.conflict_detected() && !r.source_is_dirty());
    });
}

/// #4430: an outside change stays, whichever save meets it, and Save keeps
/// both versions.
#[gpui::test]
fn issue4430_an_outside_change_before_a_waiting_save_stays(cx: &mut TestAppContext) {
    for during_autosave in [false, true] {
        let (f, visual) = open(cx, "original");
        type_at_start(&f, visual, "a");
        if during_autosave {
            let input_id = input(&f, visual).entity_id();
            let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
            press_save(&f, visual);
            std::fs::write(&f.file, "theirs").unwrap();
            f.reader.update(visual, |r| {
                r.autosaved(
                    input_id,
                    saves,
                    "aoriginal".into(),
                    Ok(Save::Conflict),
                    None,
                )
            });
            visual.run_until_parked();
        } else {
            std::fs::write(&f.file, "theirs").unwrap();
            press_save(&f, visual);
        }
        assert_eq!(on_disk(&f), "theirs", "never written over");
        f.reader.read_with(visual, |r| {
            assert!(r.conflict_detected());
            assert!(r.link_notice().is_some());
            assert_eq!(r.input().read(r.cx()).value().as_ref(), "aoriginal");
        });
        let copies: Vec<_> = std::fs::read_dir(f.file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| *p != f.file && p.extension().is_some_and(|e| e == "md"))
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        assert_eq!(copies, ["aoriginal"], "Save keeps both versions");
        visual.update(|window, _| window.remove_window());
    }
}

/// #4430: Save with nothing to write looks at the file, not only at what the
/// editor remembers of it.
#[gpui::test]
fn issue4430_a_clean_save_checks_the_file(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    press_save(&f, visual);
    assert_eq!(on_disk(&f), "aoriginal");
    std::fs::write(&f.file, "theirs").unwrap();
    press_save(&f, visual);
    assert_eq!(on_disk(&f), "theirs");
    assert_eq!(text(&f, visual), "theirs", "the window shows the file");
}

/// #4430: a Save the disk does not answer says so, and the notice goes with
/// the answer. The recovery draft holds the newest text meanwhile.
#[gpui::test]
fn issue4430_a_stuck_save_says_why_and_the_draft_has_the_text(cx: &mut TestAppContext) {
    for answered in [true, false] {
        let (f, visual) = open(cx, "original");
        type_at_start(&f, visual, "a");
        let input_id = input(&f, visual).entity_id();
        let saves = f.reader.update(visual, |r| r.set_autosaving("aoriginal"));
        type_at_start(&f, visual, "b");
        press_save(&f, visual);
        wait(visual, 1000);
        f.reader
            .read_with(visual, |r| assert!(r.link_notice().is_none()));
        wait(visual, 1200);
        f.reader.read_with(visual, |r| {
            let notice = r.link_notice().expect("a visible reason");
            assert!(notice.starts_with("Still saving"), "{notice}");
        });
        if answered {
            std::fs::write(&f.file, "aoriginal").unwrap();
            f.reader.update(visual, |r| {
                r.autosaved(input_id, saves, "aoriginal".into(), Ok(Save::Saved), None)
            });
            visual.run_until_parked();
            assert_eq!(on_disk(&f), "baoriginal");
            f.reader
                .read_with(visual, |r| assert!(r.link_notice().is_none()));
        } else {
            // The app dies before the disk answers.
            f.reader.update(visual, |r| r.drop_editing());
            visual.run_until_parked();
            let drafts = f._temp.path().join("state/editor-drafts");
            let recovered = FileEditor::open(&f.file, &drafts).unwrap();
            assert_eq!(recovered.text(), "baoriginal");
        }
        visual.update(|window, _| window.remove_window());
    }
}

/// #4430: a Save that can write neither the note nor the recovery copy says
/// the stronger of the two.
#[cfg(unix)]
#[gpui::test]
fn issue4430_a_save_without_a_recovery_copy_says_so(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    let drafts = f._temp.path().join("state/editor-drafts");
    let set =
        |mode| std::fs::set_permissions(&drafts, std::fs::Permissions::from_mode(mode)).unwrap();
    set(0o555);
    let refused = std::fs::write(drafts.join("probe"), "").is_err();
    press_save(&f, visual);
    set(0o755);
    if !refused {
        // Running as a user that ignores directory permissions.
        return;
    }
    assert_eq!(on_disk(&f), "original");
    f.reader.read_with(visual, |r| {
        assert!(r.save_failed());
        assert_eq!(r.link_notice().as_deref(), Some(DRAFT_WRITE_NOTICE));
    });
    // The next Save works again and takes the notice away.
    press_save(&f, visual);
    assert_eq!(on_disk(&f), "aoriginal");
    f.reader
        .read_with(visual, |r| assert!(r.link_notice().is_none()));
}

fn copies(f: &Fixture) -> Vec<String> {
    std::fs::read_dir(f.file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| *p != f.file && p.extension().is_some_and(|e| e == "md"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect()
}

/// #4430: the key itself, long before the automatic save is due.
#[gpui::test]
fn issue4430_the_save_key_writes_the_note(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    let entity = input(&f, visual);
    visual.update(|window, cx| entity.focus_handle(cx).focus(window, cx));
    visual.run_until_parked();
    assert_eq!(on_disk(&f), "original");
    press(visual, "s");
    wait(visual, 40);
    assert_eq!(on_disk(&f), "aoriginal");
}

/// #4430 review: a Save meets an outside change, and Read or another save on
/// the UI thread comes before the worker's answer. The copy is still made, so
/// Reload cannot take the text away.
#[gpui::test]
fn issue4430_a_save_overtaken_by_another_still_keeps_both(cx: &mut TestAppContext) {
    for waiting in [false, true] {
        for read in [false, true] {
            let (f, visual) = open(cx, "original");
            type_at_start(&f, visual, "a");
            std::fs::write(&f.file, "theirs").unwrap();
            f.reader.update_in(visual, |r, window| {
                r.save_explicit();
                if waiting {
                    r.save_explicit();
                }
                if read {
                    r.toggle_source(window);
                } else {
                    assert!(!r.save_source());
                }
            });
            visual.run_until_parked();
            assert_eq!(on_disk(&f), "theirs");
            assert_eq!(copies(&f), ["aoriginal"], "waiting {waiting}, read {read}");
            f.reader
                .update_in(visual, |r, window| r.resolve_source(true, window));
            visual.run_until_parked();
            assert_eq!(text(&f, visual), "theirs");
            assert_eq!(copies(&f), ["aoriginal"]);
            visual.update(|window, _| window.remove_window());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Commit,
    CancelWithAnEdit,
    /// The input method lets go of the text and reports nothing.
    CancelSilently,
}

/// #4430 review: unfinished input method text stays out of the file, for a
/// Save that waits for another one and for one pressed inside the composition.
/// The Save runs once the composition is over, however it ends.
#[gpui::test]
fn issue4430_a_save_waits_for_the_composition(cx: &mut TestAppContext) {
    for live in [false, true] {
        for waiting in [true, false] {
            for end in [End::Commit, End::CancelWithAnEdit, End::CancelSilently] {
                let case = format!("live {live}, waiting {waiting}, {end:?}");
                let (f, visual) = open(cx, "original");
                if live {
                    f.reader
                        .update_in(visual, |r, window| r.set_live_preview(true, window));
                    visual.run_until_parked();
                }
                type_at_start(&f, visual, "a");
                let entity = input(&f, visual);
                f.reader.update_in(visual, |r, window| {
                    let host = r.live_host();
                    if waiting {
                        r.save_explicit();
                    }
                    if live {
                        host.update(r.cx(), |h, cx| {
                            h.replace_and_mark_text_in_range(Some(0..0), "か", None, window, cx)
                        });
                    } else {
                        entity.update(r.cx(), |i, cx| {
                            i.replace_and_mark_text_in_range(Some(0..0), "か", None, window, cx)
                        });
                    }
                    r.save_explicit();
                });
                visual.run_until_parked();
                // Long enough for the automatic save as well.
                wait(visual, 2500);
                let before = if waiting { "aoriginal" } else { "original" };
                assert_eq!(on_disk(&f), before, "{case}: not the unfinished text");
                f.reader.update_in(visual, |r, window| {
                    let host = r.live_host();
                    let finish = |i: &mut dyn FnMut(&str)| match end {
                        End::Commit => i("漢"),
                        _ => i(""),
                    };
                    if end == End::CancelSilently {
                        if live {
                            host.update(r.cx(), |h, cx| h.unmark_text(window, cx));
                        } else {
                            entity.update(r.cx(), |i, cx| i.unmark_text(window, cx));
                        }
                    } else if live {
                        host.update(r.cx(), |h, cx| {
                            finish(&mut |t| h.replace_text_in_range(None, t, window, cx))
                        });
                    } else {
                        entity.update(r.cx(), |i, cx| {
                            finish(&mut |t| i.replace_text_in_range(None, t, window, cx))
                        });
                    }
                });
                visual.run_until_parked();
                // Before the automatic save can be due.
                wait(visual, 150);
                let after = match end {
                    End::Commit => "漢aoriginal",
                    End::CancelWithAnEdit => "aoriginal",
                    End::CancelSilently => "かaoriginal",
                };
                assert_eq!(text(&f, visual), after, "{case}: control");
                assert_eq!(on_disk(&f), after, "{case}: the Save was kept");
                visual.update(|window, _| window.remove_window());
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Leave {
    /// To Source from Live Preview, or the other way round.
    Mode,
    Find,
    AnotherPanel,
}

/// #4430, second review: an editor that is no longer the input never hears how
/// its composition ended. A Save asked for before or after that is written, and
/// so is the text without any Save.
#[gpui::test]
fn issue4430_a_composition_ends_with_the_editor(cx: &mut TestAppContext) {
    let mut wrong = Vec::new();
    for live in [true, false] {
        for leave in [Leave::Mode, Leave::Find, Leave::AnotherPanel] {
            for save in ["before", "after", "none"] {
                let (f, visual) = open(cx, "original");
                visual.update(|window, _| window.activate_window());
                f.reader
                    .update_in(visual, |r, window| r.set_live_preview(live, window));
                let entity = input(&f, visual);
                visual.update(|window, cx| entity.focus_handle(cx).focus(window, cx));
                visual.run_until_parked();
                f.reader.compose(visual, live, "か");
                visual.run_until_parked();
                if save == "before" {
                    f.reader.update(visual, |r| r.save_explicit());
                }
                f.reader.update_in(visual, |r, window| match leave {
                    Leave::Mode => r.set_live_preview(!live, window),
                    Leave::Find => r.open_source_find(),
                    Leave::AnotherPanel => r.focus_tree(window),
                });
                visual.run_until_parked();
                if save == "after" {
                    f.reader.update(visual, |r| r.save_explicit());
                    visual.run_until_parked();
                }
                // A Save is due at once; the automatic save has its second.
                wait(visual, if save == "none" { 2200 } else { 150 });
                assert_eq!(text(&f, visual), "かoriginal", "control");
                if on_disk(&f) != "かoriginal" {
                    wrong.push(format!("live {live}, {leave:?}, save {save}"));
                }
                visual.update(|window, _| window.remove_window());
            }
        }
    }
    assert!(wrong.is_empty(), "not in the file: {wrong:#?}");
}

/// #4430, second review: a Save inside a composition that goes on says why it
/// waits, writes nothing unfinished, and runs in the end.
#[gpui::test]
fn issue4430_a_long_composition_is_told(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    f.reader.compose(visual, false, "か");
    press_save(&f, visual);
    wait(visual, 4000);
    f.reader
        .read_with(visual, |r| assert!(r.link_notice().is_none()));
    wait(visual, 1200);
    f.reader.read_with(visual, |r| {
        let notice = r.link_notice().expect("a visible reason");
        assert!(notice.contains("composing"), "{notice}");
    });
    assert_eq!(on_disk(&f), "original");
    let entity = input(&f, visual);
    visual.update(|window, cx| {
        entity.update(cx, |i, cx| i.replace_text_in_range(None, "漢", window, cx))
    });
    wait(visual, 150);
    assert_eq!(on_disk(&f), "漢original");
    f.reader
        .read_with(visual, |r| assert!(r.link_notice().is_none()));
}

/// #4430, third review: the answer to a Save is a conflict and a composition
/// is open. The copy is made at once, so Reload loses nothing, and the
/// unfinished text stays out of the note.
#[gpui::test]
fn issue4430_a_conflict_inside_a_composition_makes_the_copy(cx: &mut TestAppContext) {
    for live in [true, false] {
        for waiting in [false, true] {
            let case = format!("live {live}, waiting {waiting}");
            let (f, visual) = open(cx, "original");
            f.reader
                .update_in(visual, |r, window| r.set_live_preview(live, window));
            type_at_start(&f, visual, "a");
            std::fs::write(&f.file, "theirs").unwrap();
            f.reader.update(visual, |r| {
                r.save_explicit();
                if waiting {
                    r.save_explicit();
                }
            });
            // Real worker; the composition starts before its answer is taken.
            f.reader.compose(visual, live, "か");
            visual.run_until_parked();
            assert_eq!(on_disk(&f), "theirs", "{case}");
            assert!(
                copies(&f).iter().any(|c| c.ends_with("aoriginal")),
                "{case}: no copy"
            );
            f.reader
                .update_in(visual, |r, window| r.resolve_source(true, window));
            visual.run_until_parked();
            assert_eq!(text(&f, visual), "theirs", "{case}");
            assert!(
                copies(&f).iter().any(|c| c.ends_with("aoriginal")),
                "{case}"
            );
            visual.update(|window, _| window.remove_window());
        }
    }
}

/// The outside change is gone again when the answer comes: the unfinished text
/// is not written then either.
#[gpui::test]
fn issue4430_a_past_conflict_writes_no_unfinished_text(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    f.reader.update(visual, |r| r.save_explicit());
    // Everything below happens before the real worker's own answer.
    let entity = input(&f, visual);
    let seen = f.reader.update_in(visual, |r, window| {
        entity.update(r.cx(), |i, cx| {
            i.replace_and_mark_text_in_range(Some(0..0), "か", None, window, cx)
        });
        r.save_met_a_conflict("theirs");
        std::fs::read_to_string(&f.file).unwrap()
    });
    assert!(!seen.contains('か'), "{seen}");
    assert_eq!(copies(&f), ["かaoriginal"]);
}

/// Ctrl+S pressed just before the answer keeps its turn: what is typed in its
/// short delay is in a copy too.
#[gpui::test]
fn issue4430_a_conflict_keeps_the_save_in_its_delay(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    std::fs::write(&f.file, "theirs").unwrap();
    f.reader.update(visual, |r| {
        r.save_explicit();
        r.request_source_save();
    });
    visual.run_until_parked();
    assert_eq!(copies(&f), ["aoriginal"]);
    type_at_start(&f, visual, "b");
    wait(visual, 40);
    let mut copies = copies(&f);
    copies.sort();
    assert_eq!(copies, ["aoriginal", "baoriginal"]);
}

/// A conflict found while a Save waits for a composition, and Reload at once.
#[gpui::test]
fn issue4430_reload_during_a_waiting_save_makes_the_copy(cx: &mut TestAppContext) {
    for live in [true, false] {
        let (f, visual) = open(cx, "original");
        f.reader
            .update_in(visual, |r, window| r.set_live_preview(live, window));
        type_at_start(&f, visual, "a");
        f.reader.compose(visual, live, "か");
        f.reader.update(visual, |r| r.save_explicit());
        std::fs::write(&f.file, "theirs").unwrap();
        refresh(&f, visual);
        f.reader
            .read_with(visual, |r| assert!(r.conflict_detected(), "control"));
        f.reader
            .update_in(visual, |r, window| r.resolve_source(true, window));
        visual.run_until_parked();
        assert_eq!(text(&f, visual), "theirs");
        assert_eq!(copies(&f), ["かaoriginal"], "live {live}");
        visual.update(|window, _| window.remove_window());
    }
}

/// #4430, third review: only the window becomes inactive. The input method may
/// still finish in this editor and its text must be there once. If the window
/// comes back with another panel focused, the text counts as typed.
#[gpui::test]
fn issue4430_an_inactive_window_keeps_the_composition(cx: &mut TestAppContext) {
    for live in [true, false] {
        for finish in [true, false] {
            let case = format!("live {live}, finish {finish}");
            let (f, visual) = open(cx, "original");
            visual.update(|window, _| window.activate_window());
            f.reader
                .update_in(visual, |r, window| r.set_live_preview(live, window));
            let entity = input(&f, visual);
            visual.update(|window, cx| entity.focus_handle(cx).focus(window, cx));
            visual.run_until_parked();
            f.reader.compose(visual, live, "か");
            visual.run_until_parked();
            visual.deactivate_window();
            visual.update(|window, _| assert!(!window.is_window_active(), "control"));
            f.reader.update(visual, |r| r.save_explicit());
            wait(visual, 5200);
            assert_eq!(on_disk(&f), "original", "{case}: unfinished");
            f.reader.read_with(visual, |r| {
                let notice = r.link_notice().expect("a visible reason");
                assert!(notice.contains("composing"), "{notice}");
            });
            let after = if finish {
                f.reader.update_in(visual, |r, window| {
                    let host = r.live_host();
                    if live {
                        host.update(r.cx(), |h, cx| {
                            h.replace_text_in_range(None, "漢", window, cx)
                        });
                    } else {
                        entity.update(r.cx(), |i, cx| {
                            i.replace_text_in_range(None, "漢", window, cx)
                        });
                    }
                });
                "漢original"
            } else {
                f.reader.update_in(visual, |r, window| {
                    r.focus_tree(window);
                    window.activate_window();
                });
                visual.run_until_parked();
                "かoriginal"
            };
            wait(visual, 150);
            assert_eq!(text(&f, visual), after, "{case}: once");
            assert_eq!(on_disk(&f), after, "{case}: saved");
            visual.update(|window, _| window.remove_window());
        }
    }
}

#[gpui::test]
fn issue4447_reload_copies_the_composition_without_saving_the_note(cx: &mut TestAppContext) {
    for live in [true, false] {
        let (f, visual) = open(cx, "original");
        f.reader
            .update_in(visual, |r, window| r.set_live_preview(live, window));
        type_at_start(&f, visual, "a");
        f.reader.compose(visual, live, "か");
        f.reader.update(visual, |r| r.save_explicit());
        std::fs::write(&f.file, "theirs").unwrap();
        refresh(&f, visual);
        f.reader
            .read_with(visual, |r| assert!(r.conflict_detected()));
        std::fs::write(&f.file, "original").unwrap();

        f.reader
            .update_in(visual, |r, window| r.resolve_source(true, window));
        assert_eq!(
            on_disk(&f),
            "original",
            "Reload must never save to the note"
        );
        assert_eq!(copies(&f), ["かaoriginal"]);
        assert_eq!(text(&f, visual), "original");
        wait(visual, 6000);
        assert_eq!(
            on_disk(&f),
            "original",
            "the waiting Save was satisfied by the copy"
        );
        visual.update(|window, _| window.remove_window());
    }
}

#[gpui::test]
fn issue4447_reload_reports_an_active_move(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    f.reader.update(visual, |r| r.request_source_save());
    std::fs::write(&f.file, "theirs").unwrap();
    refresh(&f, visual);
    f.reader.update_in(visual, |r, window| {
        r.set_move_applying();
        r.resolve_source(true, window);
    });
    f.reader.read_with(visual, |r| {
        assert!(r
            .link_notice()
            .is_some_and(|notice| notice.contains("move")));
    });
    assert_eq!(on_disk(&f), "theirs");
    assert_eq!(text(&f, visual), "aoriginal");
    assert!(copies(&f).is_empty());
}

#[gpui::test]
fn issue4447_keep_mine_satisfies_a_waiting_save(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    std::fs::write(&f.file, "theirs").unwrap();
    refresh(&f, visual);
    f.reader
        .update_in(visual, |r, window| r.resolve_source(false, window));
    wait(visual, 510);
    assert_eq!(
        on_disk(&f),
        "theirs",
        "comparison opened before replacement"
    );

    f.reader.update_in(visual, |r, window| {
        r.request_source_save();
        r.resolve_source(false, window);
    });
    assert_eq!(on_disk(&f), "aoriginal");
    f.reader.read_with(visual, |r| assert!(!r.save_asked()));
    wait(visual, 6000);
    f.reader
        .read_with(visual, |r| assert!(r.link_notice().is_none()));
}

#[gpui::test]
fn issue4447_keep_mine_cancels_the_slow_save_notice(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    std::fs::write(&f.file, "theirs").unwrap();
    refresh(&f, visual);
    f.reader
        .update_in(visual, |r, window| r.resolve_source(false, window));
    wait(visual, 510);

    f.reader.update_in(visual, |r, window| {
        // The previous writer still has an answer to deliver to the UI.
        r.set_autosaving("aoriginal");
        r.save_explicit();
        assert!(
            r.view().save_asked(),
            "the next Save is waiting for the writer"
        );
        r.resolve_source(false, window);
    });
    assert_eq!(on_disk(&f), "aoriginal");
    wait(visual, 2100);
    f.reader
        .read_with(visual, |r| assert_eq!(r.link_notice(), None));
}

#[gpui::test]
fn issue4447_keep_mine_includes_typing_before_the_mutation_event(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    std::fs::write(&f.file, "theirs").unwrap();
    refresh(&f, visual);
    f.reader
        .update_in(visual, |r, window| r.resolve_source(false, window));
    wait(visual, 510);

    let entity = input(&f, visual);
    f.reader.update_in(visual, |r, window| {
        r.request_source_save();
        entity.update(r.cx(), |i, cx| {
            i.replace_text_in_range(Some(0..0), "new ", window, cx)
        });
        r.resolve_source(false, window);
        assert_eq!(on_disk(&f), "new aoriginal");
    });
}

#[cfg(unix)]
#[gpui::test]
fn issue4447_failed_conflict_copy_keeps_latest_typing_in_the_editor(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (f, visual) = open(cx, "original");
    type_at_start(&f, visual, "a");
    wait(visual, 400);
    let drafts = f._temp.path().join("state/editor-drafts");
    let journal = std::fs::read_dir(drafts)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    let recovery = std::fs::read(&journal).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&recovery).unwrap()["text"],
        "aoriginal"
    );

    std::fs::write(&f.file, "theirs").unwrap();
    let vault = f.file.parent().unwrap();
    let permissions = std::fs::metadata(vault).unwrap().permissions();
    std::fs::set_permissions(vault, std::fs::Permissions::from_mode(0o555)).unwrap();
    let entity = input(&f, visual);
    let notice = f.reader.update_in(visual, |r, window| {
        r.save_explicit();
        entity.update(r.cx(), |i, cx| {
            i.replace_text_in_range(Some(0..0), "new ", window, cx)
        });
        r.save_met_a_conflict("theirs");
        r.view().link_notice().unwrap()
    });
    std::fs::set_permissions(vault, permissions).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&journal).unwrap()).unwrap()
            ["text"],
        "new aoriginal",
        "without a copy the latest typing goes to the recovery draft at once"
    );
    assert!(copies(&f).is_empty(), "the conflict copy was refused");
    assert_eq!(on_disk(&f), "theirs");
    assert_eq!(text(&f, visual), "new aoriginal");
    assert!(notice.contains("Keep this editor open"), "{notice}");
}
