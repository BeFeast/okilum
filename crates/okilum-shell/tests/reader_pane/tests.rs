//! Stage 2 of #773: late document work stays bound to its pane and generation.
//! One pane is visible; replacing its note and closing it (a fresh surface in
//! its place) are the two ways a completion becomes stale.
use ::core::prelude::v1::test;
use gpui::{px, size, ListOffset, Modifiers, MouseButton, VisualContext};
use okilum_shell::reader_editor_note_open_mode_fixture::{init, set_note_open_mode, NoteOpenMode};
use okilum_shell::reader_pane_fixture::{
    dropped_for_closed_pane, install_and_record_ui_state, Destination, PaneExit, PaneId,
    PaneReader, EDITED_ELSEWHERE,
};
use std::path::PathBuf;
use std::time::Duration;

fn settle(visual: &mut gpui::VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
}

fn fixture(
    cx: &mut gpui::TestAppContext,
) -> (PaneReader, &mut gpui::VisualTestContext, tempfile::TempDir) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    std::fs::create_dir(&root).unwrap();
    for name in ["A", "B", "C"] {
        std::fs::write(
            root.join(format!("{name}.md")),
            format!("# {name}\n\nBody {name}.\n"),
        )
        .unwrap();
    }
    let (reader, visual) = PaneReader::open(
        cx,
        root,
        Some("A.md".into()),
        fixture.path().join("state"),
        fixture.path().join("index"),
        true,
    );
    visual.simulate_resize(size(px(1200.), px(800.)));
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "positive control: fixture opened"
    );
    assert!(reader.refused(visual).is_empty());
    (reader, visual, fixture)
}

/// Starts opening `rel` and holds its preparation before it may publish.
fn open_held(
    reader: &PaneReader,
    visual: &mut gpui::VisualTestContext,
    rel: &str,
) -> async_channel::Sender<()> {
    let (release, hold) = async_channel::bounded(1);
    reader.open_note_held(visual, rel, hold);
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "held preparation has not published"
    );
    release
}

#[gpui::test]
fn pane773_held_preparation_publishes_when_still_current(cx: &mut gpui::TestAppContext) {
    // Positive control for the hold itself: nothing replaced, so it lands.
    let (reader, visual, _dir) = fixture(cx);
    let release = open_held(&reader, visual, "B.md");
    release.try_send(()).unwrap();
    settle(visual);
    assert_eq!(reader.current_rel(visual), "B.md");
    assert!(
        reader.refused(visual).is_empty(),
        "a current completion is not refused"
    );
}

#[gpui::test]
fn pane773_late_preparation_after_replace_is_dropped(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let release = open_held(&reader, visual, "B.md");
    let stale = reader.preparation_ticket(visual);
    reader.open_note(visual, "C.md");
    settle(visual);
    assert_eq!(reader.current_rel(visual), "C.md", "replacement published");
    assert!(reader.refused(visual).is_empty(), "B has not completed yet");
    release.try_send(()).unwrap();
    settle(visual);
    assert_eq!(
        reader.refused(visual),
        vec![stale],
        "the late B completion was observed"
    );
    assert_eq!(reader.current_rel(visual), "C.md", "and dropped");
    assert!(reader.note_source(visual).contains("Body C."));
}

#[gpui::test]
fn pane773_late_preparation_after_close_is_dropped(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let release = open_held(&reader, visual, "B.md");
    let stale = reader.preparation_ticket(visual);
    let current = reader.reopen_as_new_pane_checking_generations(visual);
    assert_ne!(current, stale);
    release.try_send(()).unwrap();
    settle(visual);
    // The completion fired and was dropped at the routing boundary for
    // the closed pane, so no ticket check of the new pane ever saw it.
    assert_eq!(
        dropped_for_closed_pane(),
        vec![stale.pane()],
        "the late completion was observed and dropped for its closed pane"
    );
    assert!(
        reader.refused(visual).is_empty(),
        "the new pane never checked it"
    );
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "and never published into the new pane"
    );
    assert!(reader.note_source(visual).contains("Body A."));
}

#[gpui::test]
fn pane773_navigation_ticket_needs_pane_and_generation(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let ticket = reader.navigation_ticket(visual);
    assert!(reader.holds_navigation(visual, ticket), "positive control");
    reader.bump_navigation_generation(visual);
    assert!(!reader.holds_navigation(visual, ticket), "newer navigation");
    let current = reader.navigation_ticket(visual);
    reader.reopen_as_new_pane(visual);
    assert!(!reader.holds_navigation(visual, current), "another pane");
    assert_eq!(reader.refused(visual), vec![ticket, current]);
}

#[gpui::test]
fn pane773_landing_for_another_pane_leaves_this_one_alone(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let start = ListOffset {
        item_ix: 0,
        offset_in_item: px(0.),
    };
    let marker = ListOffset {
        item_ix: 1,
        offset_in_item: px(0.),
    };
    for reopen in [false, true] {
        reader.scroll_and_mark_landing(visual, start, marker, reopen);
        visual.executor().advance_clock(Duration::from_millis(120));
        visual.run_until_parked();
        let pending = reader.take_pending_landing_item(visual);
        if reopen {
            assert_eq!(
                pending,
                Some(marker.item_ix),
                "a landing for another pane leaves this one alone"
            );
        } else {
            assert!(
                pending.is_none(),
                "positive control: a stale landing in the same pane is cleared"
            );
        }
    }
}

#[gpui::test]
fn pane773_completions_run_for_their_own_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.exercise_completion_routing(visual);
}

#[gpui::test]
fn pane773_quit_protection_visits_every_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = reader.vault_root(visual).join("A.md");
    reader.start_editing(visual, "unsaved ");
    visual.run_until_parked();
    let pane = reader.pane_id(visual);
    let visited: Vec<_> = reader
        .save_for_close_each_pane(visual)
        .into_iter()
        .map(|(id, _, saved)| (id, saved))
        .collect();
    assert_eq!(
        visited,
        vec![(pane, true)],
        "each pane once, with its own result"
    );
    visual.run_until_parked();
    assert!(
        std::fs::read_to_string(&a).unwrap().starts_with("unsaved "),
        "the pane's edit is saved through the per-pane quit path"
    );
}

// Stage 3: one editing owner per file, and pane exits through the existing
// save/protect/conflict lifecycle. One pane is visible; the hooks are driven
// directly.

fn note_path(reader: &PaneReader, visual: &mut gpui::VisualTestContext, rel: &str) -> PathBuf {
    reader.vault_root(visual).join(rel)
}

fn start_editing(reader: &PaneReader, visual: &mut gpui::VisualTestContext, typed: &str) {
    reader.start_editing(visual, typed);
    visual.run_until_parked();
}

#[gpui::test]
fn pane773_one_editing_owner_per_file(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    let b = note_path(&reader, visual, "B.md");
    let other = PaneId::next();
    assert_eq!(
        reader.editor_owner(visual, &a),
        None,
        "Read mode owns nothing"
    );
    assert_eq!(
        reader.claim_editor(visual, other, &a),
        Ok(()),
        "positive control: free file"
    );
    start_editing(&reader, visual, "mine ");
    let pane = reader.pane_id(visual);
    assert_eq!(reader.editor_owner(visual, &a), Some(pane));
    assert_eq!(
        reader.claim_editor(visual, pane, &a),
        Ok(()),
        "the owner may keep editing"
    );
    assert_eq!(
        reader.claim_editor(visual, other, &a),
        Err(pane),
        "another pane is refused"
    );
    assert_eq!(
        reader.claim_editor(visual, other, &b),
        Ok(()),
        "a different file is free"
    );
    assert!(reader.leave_source(visual));
    visual.run_until_parked();
    assert_eq!(
        reader.editor_owner(visual, &a),
        None,
        "leaving the editor releases ownership"
    );
    assert_eq!(reader.claim_editor(visual, other, &a), Ok(()));
}

#[gpui::test]
fn pane773_last_pane_close_and_unsplit_keep_editor_and_draft(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    let saved = std::fs::read_to_string(&a).unwrap();
    start_editing(&reader, visual, "draft ");
    let pane = reader.pane_id(visual);
    assert_eq!(
        reader.close_pane(visual, PaneId::next()),
        Err(PaneExit::Missing)
    );
    assert_eq!(reader.close_pane(visual, pane), Err(PaneExit::LastPane));
    assert_eq!(reader.unsplit(visual), Err(PaneExit::LastPane));
    assert!(reader
        .editing_value(visual)
        .expect("editor kept")
        .starts_with("draft "));
    assert_eq!(reader.editor_owner(visual, &a), Some(pane));
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        saved,
        "a refused close saves nothing"
    );
}

#[gpui::test]
fn pane773_pane_exit_saves_or_refuses_through_the_lifecycle(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    // Conflict: the file changed on disk under a dirty editor. The guard
    // refuses and keeps the pane, the editor and the draft.
    start_editing(&reader, visual, "mine ");
    std::fs::write(&a, "external\n").unwrap();
    let pane = reader.pane_id(visual);
    assert_eq!(
        reader.guard_pane_exit(visual, PaneId::next()),
        Err(PaneExit::Missing)
    );
    assert_eq!(reader.guard_pane_exit(visual, pane), Err(PaneExit::Refused));
    assert!(reader
        .editing_value(visual)
        .expect("editor kept on refusal")
        .starts_with("mine "));
    visual.run_until_parked();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
    // Resolved to the disk version and edited again: the guard saves and
    // releases the editor.
    reader.resolve_source_and_insert(visual, true, "saved-");
    visual.run_until_parked();
    let pane = reader.pane_id(visual);
    assert_eq!(reader.guard_pane_exit(visual, pane), Ok(()));
    assert!(reader.editing_value(visual).is_none());
    assert_eq!(reader.editor_owner(visual, &a), None);
    visual.run_until_parked();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "saved-external\n");
}

// Stage 4: the second pane. `Reader::pane` is always the active surface;
// `Reader::split` holds the inactive one beside it.

#[gpui::test]
fn pane773_split_opens_beside_and_focus_keeps_each_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    assert!(
        visual.debug_bounds("reader-inactive-pane").is_none(),
        "one pane at first"
    );
    reader.open_beside(visual, "B.md");
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "the new pane is active and shows B"
    );
    assert_eq!(reader.other_rel(visual), "A.md", "the first pane keeps A");
    assert!(!reader.split_active_left(visual), "B opened on the right");
    assert_eq!(reader.history(visual), ["B.md"]);
    assert!(
        visual.debug_bounds("reader-inactive-pane").is_some(),
        "both panes drawn"
    );
    reader.open_note(visual, "C.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "focus brings A back as it was"
    );
    assert_eq!(reader.history(visual), ["A.md"], "A's history is its own");
    assert_eq!(reader.other_rel(visual), "C.md");
    assert_eq!(
        reader.other_history(visual),
        ["B.md", "C.md"],
        "and the other pane keeps its own"
    );
}

#[gpui::test]
fn pane773_click_on_the_inactive_pane_only_focuses_it(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    let layer = visual
        .debug_bounds("reader-inactive-pane-focus")
        .expect("the inactive pane's focus layer is drawn");
    visual.simulate_click(layer.center(), Modifiers::default());
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "the clicked pane is active"
    );
    assert_eq!(reader.other_rel(visual), "B.md", "and nothing else changed");
}

#[gpui::test]
fn pane773_modified_click_on_a_note_link_opens_it_beside(cx: &mut gpui::TestAppContext) {
    let (reader, visual, dir) = fixture(cx);
    std::fs::write(dir.path().join("notes/C.md"), "# C\n\nSee [[B]].\n").unwrap();
    reader.open_note(visual, "C.md");
    settle(visual);
    let url = reader
        .link_url_for_target(visual, "B")
        .expect("positive control: the link is prepared");
    assert_eq!(
        Destination::of_click(visual.update(|_, cx| gpui::Modifiers::secondary_key(cx))),
        Destination::Beside
    );
    reader.handle_link_to(visual, &url, Destination::Beside);
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "the link opened in the new pane"
    );
    assert_eq!(
        reader.other_rel(visual),
        "C.md",
        "the pane the link was in keeps its note"
    );
    // An ordinary click still navigates in place.
    reader.handle_link(visual, &url);
    settle(visual);
    assert_eq!(reader.other_rel(visual), "C.md");
}

#[gpui::test]
fn pane773_same_note_can_be_edited_in_one_pane_only(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.toggle_split(visual);
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert_eq!(
        reader.other_rel(visual),
        "A.md",
        "the split shows A in both panes"
    );
    reader.focus_other_pane(visual);
    settle(visual);
    start_editing(&reader, visual, "mine ");
    reader.focus_other_pane(visual);
    reader.toggle_source(visual);
    assert!(
        reader.editing_value(visual).is_none(),
        "the second pane is refused"
    );
    assert_eq!(
        reader.link_notice(visual).as_deref(),
        Some(EDITED_ELSEWHERE)
    );
    assert!(
        reader.other_editing_value(visual).is_some(),
        "the owner keeps its editor"
    );
}

#[gpui::test]
fn pane773_unsplit_runs_the_inactive_panes_guard(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "mine ");
    std::fs::write(&a, "external\n").unwrap();
    reader.open_beside(visual, "B.md");
    settle(visual);
    assert_eq!(
        reader.unsplit(visual),
        Err(PaneExit::Refused),
        "A's edit conflicts"
    );
    assert!(reader.has_split(visual), "the layout stays split");
    assert!(reader
        .other_editing_value(visual)
        .expect("A keeps its editor")
        .starts_with("mine "));
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "the active pane is untouched"
    );
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
}

#[gpui::test]
fn pane773_unsplit_keeps_the_active_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    let b = reader.pane_id(visual);
    assert_eq!(reader.unsplit(visual), Ok(()));
    assert!(!reader.has_split(visual));
    assert_eq!(reader.pane_id(visual), b, "the active pane stays");
    assert_eq!(reader.current_rel(visual), "B.md");
    settle(visual);
    assert!(visual.debug_bounds("reader-inactive-pane").is_none());
}

#[gpui::test]
fn pane773_quit_protection_saves_the_inactive_pane_too(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "unsaved ");
    reader.open_beside(visual, "B.md");
    settle(visual);
    let results = reader.save_for_close_each_pane(visual);
    assert_eq!(results.len(), 2, "both panes are visited");
    assert!(results.iter().all(|(_, _, saved)| *saved));
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "order restored after the visit"
    );
    settle(visual);
    assert!(std::fs::read_to_string(&a).unwrap().starts_with("unsaved "));
}

#[gpui::test]
fn pane773_a_pane_loading_in_the_background_publishes_on_activation(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let (release, hold) = async_channel::bounded(1);
    reader.open_beside_held_and_focus_other(visual, "B.md", hold);
    settle(visual);
    release.try_send(()).unwrap();
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "the active pane was never touched"
    );
    assert_eq!(
        reader.other_rel(visual),
        "",
        "B waits while its pane is inactive"
    );
    assert!(
        !reader.other_deferred_empty(visual),
        "positive control: the result was kept"
    );
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "B publishes when its pane is active"
    );
    assert_eq!(reader.other_rel(visual), "A.md");
}

#[gpui::test]
fn pane773_window_close_refuses_while_the_inactive_pane_cannot_save(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "mine ");
    // A conflicts with the disk before leaving for B (active, clean).
    std::fs::write(&a, "external\n").unwrap();
    reader.open_beside(visual, "B.md");
    settle(visual);
    assert!(
        !reader.prepare_window_close(visual),
        "the window stays open while the inactive pane's edit is unsaved"
    );
    assert!(reader
        .other_editing_value(visual)
        .expect("A keeps its editor")
        .starts_with("mine "));
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "pane order restored after the visit"
    );
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
}

#[gpui::test]
fn pane773_window_close_saves_both_clean_panes(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    assert!(
        reader.prepare_window_close(visual),
        "positive control: nothing to refuse"
    );
}

#[gpui::test]
fn pane773_unsplit_leaves_no_window_state_from_the_closed_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, dir) = fixture(cx);
    std::fs::write(
        dir.path().join("notes/B.md"),
        "# B\n\n## One\n\nText.\n\n## Two\n\nText.\n\n## Three\n\nText.\n",
    )
    .unwrap();
    reader.open_beside(visual, "B.md");
    settle(visual);
    start_editing(&reader, visual, "edit ");
    assert!(
        reader.outline_len(visual) > 1,
        "positive control: B has several headings"
    );
    reader.focus_other_pane(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    reader.set_live_preview(visual, true);
    assert_eq!(reader.unsplit(visual), Ok(()), "B's clean edit leaves");
    assert!(!reader.has_split(visual));
    assert_eq!(
        reader.outline_list_count(visual),
        reader.outline_len(visual),
        "«On this page» rows are A's, not the closed pane's"
    );
    assert!(
        reader.live_preview(visual),
        "the closed pane's editor did not change it"
    );
}

/// #3522: a vault saved with a split reopens with both notes, the saved active
/// side and divider; a missing second note leaves the first one alone.
fn restored_split(cx: &mut gpui::TestAppContext, keep_second: bool) -> tempfile::TempDir {
    use okilum_shell_kit::reader_ui_state::{Layout, Position, SplitLayout, Visit};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    // The Reader looks for the layout under the real path of the vault. The
    // temporary folder of macOS and Windows has another spelling (#4486).
    let root = root.canonicalize().unwrap();
    let long = |name: &str| {
        (0..40)
            .map(|i| format!("## {name} {i}\n\n{name} paragraph {i}.\n\n"))
            .collect::<String>()
    };
    std::fs::write(root.join("Meadow.md"), long("Meadow")).unwrap();
    if keep_second {
        std::fs::write(root.join("Cedar.md"), long("Cedar")).unwrap();
    }
    let directory = fixture.path().join("state");
    let saved = Layout {
        note: "Meadow.md".into(),
        position: Position {
            item: 6,
            offset: 0.,
            generated: None,
        },
        history: vec![Visit {
            note: "Meadow.md".into(),
            position: Position {
                item: 6,
                offset: 0.,
                generated: None,
            },
        }],
        split: Some(SplitLayout {
            note: "Cedar.md".into(),
            history: vec![Visit {
                note: "Cedar.md".into(),
                position: Position {
                    item: 11,
                    offset: 0.,
                    generated: None,
                },
            }],
            position: Position {
                item: 11,
                offset: 0.,
                generated: None,
            },
            active_left: false,
            left_ratio: 0.25,
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.update(|cx| install_and_record_ui_state(&directory, &root, saved, cx));
    let (reader, visual) = PaneReader::open(
        cx,
        root,
        None,
        directory,
        fixture.path().join("index"),
        false,
    );
    for _ in 0..20 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        settle(visual);
    }
    assert_eq!(
        reader.current_rel(visual),
        "Meadow.md",
        "the active note is restored"
    );
    assert!(
        !reader.split_restore_pending(visual),
        "the restore finished"
    );
    if keep_second {
        assert!(reader.has_split(visual), "the split is restored");
        assert_eq!(reader.other_rel(visual), "Cedar.md");
        assert!(
            !reader.split_active_left(visual),
            "the active pane stays on the right"
        );
        assert_eq!(reader.split_left_ratio(visual), 0.25);
        assert_eq!(
            reader.other_scroll_top_item(visual),
            11,
            "the other pane lands at its saved section"
        );
        assert_eq!(
            reader.scroll_top_item(visual),
            6,
            "the active pane keeps its own section"
        );
        let recorded = reader.recorded_split(visual).unwrap();
        assert_eq!(recorded.note, "Cedar.md");
        assert!(!recorded.active_left);
        assert_eq!(recorded.position.item, 11);
    } else {
        assert!(
            !reader.has_split(visual),
            "a missing second note restores one pane"
        );
        assert!(
            reader.document_ready(visual),
            "the remaining note is usable"
        );
    }
    fixture
}

#[gpui::test]
fn split3522_relaunch_restores_both_panes(cx: &mut gpui::TestAppContext) {
    let _fixture = restored_split(cx, true);
}

#[gpui::test]
fn split3522_missing_second_note_restores_one_pane(cx: &mut gpui::TestAppContext) {
    let _fixture = restored_split(cx, false);
}

/// A.md | B.md with B.md active and C.md in neither pane. The recent order is
/// B, A, C, so two Ctrl+Tab steps select C.md from either pane.
fn split_recent_fixture(
    cx: &mut gpui::TestAppContext,
) -> (PaneReader, &mut gpui::VisualTestContext, tempfile::TempDir) {
    let (reader, visual, dir) = fixture(cx);
    for rel in ["C.md", "A.md"] {
        reader.open_note(visual, rel);
        settle(visual);
    }
    reader.open_beside(visual, "B.md");
    visual.update(|window, _| window.activate_window());
    settle(visual);
    assert_panes(&reader, visual, "B.md", "A.md");
    (reader, visual, dir)
}

#[track_caller]
fn assert_panes(
    reader: &PaneReader,
    visual: &mut gpui::VisualTestContext,
    active: &str,
    other: &str,
) {
    assert_eq!(reader.current_rel(visual), active, "active pane");
    assert_eq!(reader.other_rel(visual), other, "inactive pane");
}

/// Selects C.md with Control still held: a highlight, not a navigation.
fn select_third_recent(reader: &PaneReader, visual: &mut gpui::VisualTestContext) {
    let before = reader.current_rel(visual);
    visual.simulate_keystrokes("ctrl-tab ctrl-tab");
    visual.run_until_parked();
    assert!(reader.recent_switcher_open(visual), "the gesture started");
    assert_eq!(reader.current_rel(visual), before);
}

fn release_control(visual: &mut gpui::VisualTestContext) {
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
}

#[gpui::test]
fn recent_gesture_is_cancelled_when_another_pane_is_activated(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = split_recent_fixture(cx);
    select_third_recent(&reader, visual);
    // The path a click in the inactive pane takes while Control is held.
    reader.focus_other_pane(visual);
    release_control(visual);
    settle(visual);
    assert_panes(&reader, visual, "A.md", "B.md");
    assert!(!reader.recent_switcher_open(visual));
    // Positive control: a fresh gesture in the new active pane still commits.
    select_third_recent(&reader, visual);
    release_control(visual);
    settle(visual);
    assert_panes(&reader, visual, "C.md", "B.md");
}

#[gpui::test]
fn activating_another_pane_cancels_a_queued_recent_release(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = split_recent_fixture(cx);
    select_third_recent(&reader, visual);
    release_control(visual);
    assert!(
        reader.recent_switcher_open(visual),
        "positive control: the release is still deferred"
    );
    reader.focus_other_pane(visual);
    assert!(!reader.recent_switcher_open(visual));
    settle(visual);
    assert_panes(&reader, visual, "A.md", "B.md");
}

#[gpui::test]
fn guarding_the_other_pane_keeps_the_recent_gesture(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = split_recent_fixture(cx);
    let active = reader.pane_id(visual);
    reader.focus_other_pane(visual);
    let other = reader.pane_id(visual);
    reader.focus_other_pane(visual);
    assert_eq!(reader.pane_id(visual), active);
    settle(visual);
    select_third_recent(&reader, visual);
    // The guard swaps panes temporarily; the user has not changed pane.
    assert_eq!(reader.guard_pane_exit(visual, other), Ok(()));
    assert!(reader.recent_switcher_open(visual));
    release_control(visual);
    settle(visual);
    assert_panes(&reader, visual, "C.md", "A.md");
}

// #4350: both panes of a split draw their document alike.

const NOTE: &str = "---\nstatus: active\n---\n# Title\n\nText with a [[C]] link.\n\n> [!note] Callout\n> Its body.\n\n## Section\n\nMore text.\n\n| One | Two |\n| --- | --- |\n| a | b |\n\n- [ ] A task\n- An item\n\n### Deeper\n\nText.\n\n---\n\nText.\n";

/// Swaps the focus twice; neither pane may move or show anything else.
fn focus_moves_nothing(reader: &PaneReader, visual: &mut gpui::VisualTestContext, case: &str) {
    let before = [true, false].map(|left| reader.drawn(visual, left));
    for (_, _, blocks) in &before {
        assert!(blocks.len() > 1, "{case}: control, the blocks are drawn");
    }
    for turn in 0..2 {
        reader.focus_other_pane(visual);
        settle(visual);
        for (left, before) in [true, false].into_iter().zip(&before) {
            let after = reader.drawn(visual, left);
            assert_eq!(&after, before, "{case}, turn {turn}, left {left}");
        }
    }
}

#[gpui::test]
fn split4350_focus_moves_no_text_of_a_note_in_any_density(cx: &mut gpui::TestAppContext) {
    use okilum_shell::reader_open_fixture::reader_ui_state::{install, set_reading_density};
    use okilum_shell_kit::reading_density::ReadingDensity::{Comfortable, Compact, Spacious};
    let (reader, visual, dir) = fixture(cx);
    let long = format!("{NOTE}{}", "\n## Part\n\nText of this part.\n".repeat(40));
    for name in ["A", "B"] {
        std::fs::write(dir.path().join(format!("notes/{name}.md")), &long).unwrap();
    }
    reader.open_note(visual, "C.md");
    settle(visual);
    reader.open_note(visual, "A.md");
    settle(visual);
    reader.open_beside(visual, "B.md");
    settle(visual);
    visual.update(|_, cx| install(&dir.path().join("ui"), cx));
    let mut heights = Vec::new();
    for density in [Compact, Comfortable, Spacious] {
        visual.update(|_, cx| set_reading_density(density, cx));
        settle(visual);
        let blocks = [true, false].map(|left| reader.drawn(visual, left).2);
        assert_eq!(
            blocks[0].iter().map(|b| b.size).collect::<Vec<_>>(),
            blocks[1].iter().map(|b| b.size).collect::<Vec<_>>(),
            "{density:?}: the same note in both panes"
        );
        heights.push(blocks[0][1].size.height);
        focus_moves_nothing(&reader, visual, &format!("{density:?}"));
    }
    assert!(heights.is_sorted_by(|a, b| a < b), "control: {heights:?}");
    // Read on in one pane, then in the other.
    for _ in 0..2 {
        reader.scroll_active(visual, px(700.));
        settle(visual);
        focus_moves_nothing(&reader, visual, "scrolled");
        reader.focus_other_pane(visual);
        settle(visual);
    }
}

#[gpui::test]
fn split4350_a_page_stays_a_page_without_the_focus(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    let write = |rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let long = "\n## Part\n\nText of this part.\n".repeat(40);
    let vault = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/lifecycle-vault"
    );
    for rel in [
        ".okilum/vault.json",
        "@Schema/fields.yaml",
        "@Schema/frontmatter-schema.yaml",
        "@Schema/tags.yaml",
    ] {
        write(
            rel,
            &std::fs::read_to_string(format!("{vault}/{rel}")).unwrap(),
        );
    }
    write("A.md", &format!("# A\n{long}"));
    write("state/health/sleep/@index.md", &format!("# Sleep\n{long}"));
    write("state/health/sleep/Fresh.md", "# Fresh note\n");
    let view = "---\ntype: view\nview: query\ntitle: Rows\n---\n# Rows\n\n```view\nfrom: notes\nwhere: area = Health\ncols: [title]\nshow: table\n```\n";
    write("@views/rows.md", &format!("{view}{long}"));
    cx.executor().allow_parking();
    let (reader, visual) = PaneReader::open(
        cx,
        root.clone(),
        Some("A.md".into()),
        dir.path().join("state"),
        dir.path().join("index"),
        true,
    );
    visual.simulate_resize(size(px(1200.), px(800.)));
    settle(visual);
    // The right pane has the focus from here on.
    reader.open_beside(visual, "A.md");
    settle(visual);
    for note in ["state/health/sleep/@index.md", "@views/rows.md"] {
        reader.open_note(visual, note);
        // The rows come with the index, and are laid out a frame later.
        for attempt in 0.. {
            settle(visual);
            let (source, top, blocks) = reader.drawn(visual, false);
            if source.contains("Fresh note") && blocks.len() > 1 {
                break;
            }
            assert!(attempt < 200, "{note}: {top:?} {blocks:?} {source}");
            std::thread::sleep(Duration::from_millis(20));
        }
        focus_moves_nothing(&reader, visual, note);
        reader.scroll_active(visual, px(900.));
        settle(visual);
        assert!(reader.drawn(visual, false).1.item_ix > 0, "control");
        focus_moves_nothing(&reader, visual, &format!("{note}, scrolled"));
    }
}

#[gpui::test]
fn split4350_a_link_without_the_focus_only_takes_the_focus(cx: &mut gpui::TestAppContext) {
    let (reader, visual, dir) = fixture(cx);
    std::fs::write(
        dir.path().join("notes/B.md"),
        "# B\n\n[[C|A link as long as a line of text]]\n",
    )
    .unwrap();
    reader.open_note(visual, "B.md");
    settle(visual);
    let click = |reader: &PaneReader, visual: &mut gpui::VisualTestContext, button| {
        // The start of the paragraph that is only the link.
        let link = reader.drawn(visual, true).2[1];
        let at = gpui::point(link.left() + px(80.), link.top() + px(12.));
        visual.simulate_mouse_move(at, None, Modifiers::default());
        visual.simulate_mouse_down(at, button, Modifiers::default());
        visual.simulate_mouse_up(at, button, Modifiers::default());
        settle(visual);
    };
    reader.open_beside(visual, "A.md");
    settle(visual);
    click(&reader, visual, MouseButton::Right);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "a right click does nothing"
    );
    click(&reader, visual, MouseButton::Left);
    assert_eq!(
        reader.current_rel(visual),
        "B.md",
        "focus, but no navigation"
    );
    assert_eq!(reader.other_rel(visual), "A.md");
    click(&reader, visual, MouseButton::Left);
    assert_eq!(
        reader.current_rel(visual),
        "C.md",
        "control: it was the link"
    );
}

/// #4430 review: a second Save waits for the first one, and the other pane is
/// made active before the worker answers. Both texts reach the file with the
/// pane still inactive, and the active pane is not touched.
#[gpui::test]
fn issue4430_a_waiting_save_runs_in_the_inactive_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    let b = note_path(&reader, visual, "B.md");
    reader.open_beside(visual, "B.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    start_editing(&reader, visual, "one ");
    reader.save_type_save_and_leave(visual, Some("two "));
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "B.md", "A is not active");
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "two one # A\n\nBody A.\n"
    );
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "# B\n\nBody B.\n");
    assert!(reader.editing_value(visual).is_none(), "B is not edited");
    assert_eq!(reader.link_notice(visual), None);
    assert!(
        reader.other_is_clean(visual),
        "nothing left over that would block a move"
    );
}

/// The same with an outside change: the copy is made and the window says so,
/// with the pane named. The notice becomes the pane's own when it is active.
#[gpui::test]
fn issue4430_a_conflict_of_the_inactive_pane_is_told(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    reader.open_beside(visual, "B.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    start_editing(&reader, visual, "mine ");
    std::fs::write(&a, "theirs").unwrap();
    reader.save_type_save_and_leave(visual, None);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "theirs");
    let copies = std::fs::read_dir(a.parent().unwrap())
        .unwrap()
        .filter(|e| {
            let text = std::fs::read_to_string(e.as_ref().unwrap().path()).unwrap_or_default();
            text.starts_with("mine ")
        })
        .count();
    assert_eq!(copies, 1);
    assert_eq!(reader.link_notice(visual), None, "not about B");
    let notice = reader.shown_notice(visual).expect("a visible notice");
    assert!(notice.starts_with("In the other pane: "), "{notice}");
    assert!(notice.contains("Both versions are kept"), "{notice}");
    reader.focus_other_pane(visual);
    visual.run_until_parked();
    let own = reader.link_notice(visual).expect("still told");
    assert_eq!(format!("In the other pane: {own}"), notice, "with the copy");
    assert_eq!(reader.shown_notice(visual), Some(own));
}

/// A.md is active and edited on the left, B.md is open on the right.
fn two_panes(reader: &PaneReader, visual: &mut gpui::VisualTestContext, typed: &str) -> PathBuf {
    reader.open_beside(visual, "B.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    start_editing(reader, visual, typed);
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    note_path(reader, visual, "A.md")
}

/// #4514: the pane without the focus shows what its editor holds, at the place
/// of the editor, and its own document again once it is left without an edit.
#[gpui::test]
fn issue4514_the_inactive_pane_shows_its_typed_text(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    start_editing(&reader, visual, "typed words ");
    reader.focus_other_pane(visual);
    let (drawn, _) = reader.other_drawn(visual);
    assert!(!drawn.contains("typed"), "still the document: {drawn}");
    visual.run_until_parked();
    assert_eq!(reader.other_rel(visual), "A.md");
    let (drawn, _) = reader.other_drawn(visual);
    assert!(drawn.contains("typed words # A"), "{drawn}");
    assert!(drawn.contains("Body A."), "{drawn}");

    // A later edit replaces it; a result for the earlier text never returns.
    reader.focus_other_pane(visual);
    reader.type_text(visual, "later ");
    reader.focus_other_pane(visual);
    settle(visual);
    let (drawn, _) = reader.other_drawn(visual);
    assert!(drawn.contains("later "), "{drawn}");
    let held = reader.other_editing_value(visual).expect("still edited");
    assert!(
        held.contains("later ") && held.contains("typed words"),
        "{held}"
    );

    // The other pane is not touched, and Read in the edited one is as before.
    assert_eq!(reader.current_rel(visual), "B.md");
    assert!(!reader.note_source(visual).contains("typed"));
}

/// #4430, second review: the other pane takes the focus in the middle of a
/// composition, in both editors, with a Save asked for or without.
#[gpui::test]
fn issue4430_a_composition_ends_with_the_pane(cx: &mut gpui::TestAppContext) {
    let mut wrong = Vec::new();
    for live in [true, false] {
        for save in ["before", "after", "none"] {
            let (reader, visual, _dir) = fixture(cx);
            reader.set_live_preview(visual, live);
            let a = two_panes(&reader, visual, "one ");
            reader.compose(visual, live, "か");
            visual.run_until_parked();
            if save == "before" {
                reader.request_save(visual);
            }
            reader.focus_other_pane(visual);
            visual.run_until_parked();
            if save == "after" {
                reader.request_save(visual);
            }
            visual.executor().advance_clock(Duration::from_millis(150));
            visual.run_until_parked();
            assert_eq!(reader.current_rel(visual), "B.md");
            let text = std::fs::read_to_string(&a).unwrap();
            if text != "かone # A\n\nBody A.\n" {
                wrong.push(format!("live {live}, save {save}: {text:?}"));
            }
            visual.update(|window, _| window.remove_window());
        }
    }
    assert!(wrong.is_empty(), "not in the file: {wrong:#?}");
}

/// #4430, second review: a Save asked for during a move waits. The move ends
/// while its pane is not active.
#[gpui::test]
fn issue4430_a_save_of_the_inactive_pane_runs_after_a_move(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "one ");
    reader.set_moving(visual, true);
    reader.request_save(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "# A\n\nBody A.\n",
        "nothing is written during the move"
    );
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert!(reader
        .shown_notice(visual)
        .expect("told while it waits")
        .starts_with("In the other pane: Still saving"));
    reader.set_moving(visual, false);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "one # A\n\nBody A.\n");
    assert_eq!(reader.shown_notice(visual), None);
}

/// #4430, second review: every notice stays with its pane, there and back,
/// and both are on screen the whole time.
#[gpui::test]
fn issue4430_each_pane_keeps_its_notice(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "mine ");
    std::fs::write(&a, "theirs").unwrap();
    reader.save_type_save_and_leave(visual, None);
    settle(visual);
    let about_a = reader
        .shown_notice(visual)
        .unwrap()
        .replace("In the other pane: ", "");
    assert!(about_a.contains("Both versions are kept"), "{about_a}");
    reader.set_notice(visual, "Cannot edit: B");
    for _ in 0..2 {
        settle(visual);
        assert_eq!(
            reader.shown_notice(visual).unwrap(),
            format!("Cannot edit: B\n\nIn the other pane: {about_a}")
        );
        reader.focus_other_pane(visual);
        settle(visual);
        assert_eq!(reader.current_rel(visual), "A.md");
        assert_eq!(
            reader.shown_notice(visual).unwrap(),
            format!("{about_a}\n\nIn the other pane: Cannot edit: B")
        );
        reader.focus_other_pane(visual);
    }
    assert_eq!(reader.unsplit(visual), Err(PaneExit::Refused));
}

/// #4430, third review: a notice about the window is over in whichever pane it
/// is, and is not said to be about a note.
#[gpui::test]
fn issue4430_a_window_notice_ends_in_either_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    reader.list_folder(visual, true);
    let refused = "Cannot list folder: Permission denied";
    assert_eq!(reader.shown_notice(visual).as_deref(), Some(refused));
    reader.focus_other_pane(visual);
    settle(visual);
    let shown = reader.shown_notice(visual).expect("still refused");
    assert!(shown.contains(refused), "{shown}");
    reader.list_folder(visual, false);
    assert_eq!(reader.shown_notice(visual), None, "the folder is listed");
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.shown_notice(visual), None, "it does not come back");
    reader.list_folder(visual, true);
    reader.focus_other_pane(visual);
    settle(visual);
    let shown = reader.shown_notice(visual);
    assert_eq!(shown.as_deref(), Some(refused), "without a pane's name");
}

#[gpui::test]
fn issue4447_folder_recovery_clears_both_occurrences(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    let refused = "Cannot list folder: Permission denied";
    reader.list_folder(visual, true);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.shown_notice(visual).as_deref(), Some(refused));
    reader.list_folder(visual, true);
    assert_eq!(reader.link_notice(visual).as_deref(), Some(refused));
    reader.list_folder(visual, false);
    assert_eq!(reader.shown_notice(visual), None);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.shown_notice(visual), None);
}

#[gpui::test]
fn issue4447_note_watcher_notice_is_about_the_window(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_beside(visual, "B.md");
    settle(visual);
    let warning = "Automatic note updates unavailable: Permission denied";
    reader.set_notice(visual, warning);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.link_notice(visual), None);
    assert_eq!(reader.shown_notice(visual).as_deref(), Some(warning));
}

/// #4438: typing while an automatic save is writing and leaving for the other
/// pane must still save the later text while the first pane stays inactive,
/// without touching the active pane.
#[gpui::test]
fn issue4438_autosave_type_and_leave_saves_later_text_in_inactive_pane(
    cx: &mut gpui::TestAppContext,
) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "one ");
    let b = note_path(&reader, visual, "B.md");
    let b_history = reader.other_history(visual);
    reader.autosave_type_and_leave(visual, Some("two "));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "B.md", "A is still inactive");
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "two one # A\n\nBody A.\n",
        "the text typed during the first automatic save reached the file"
    );
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "# B\n\nBody B.\n");
    assert!(reader.editing_value(visual).is_none(), "B is not edited");
    assert_eq!(reader.link_notice(visual), None, "B has no notice");
    assert_eq!(reader.shown_notice(visual), None);
    assert_eq!(reader.history(visual), b_history, "B history untouched");
    assert!(
        reader.other_is_clean(visual),
        "A is clean, nothing left only in the draft"
    );
}

/// #4438: an automatic save that hits a conflict after its pane became
/// inactive reports the conflict without touching the active pane.
#[gpui::test]
fn issue4438_autosave_conflict_in_inactive_pane_is_told(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "mine ");
    std::fs::write(&a, "theirs").unwrap();
    reader.autosave_type_and_leave(visual, None);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "theirs");
    assert_eq!(reader.link_notice(visual), None, "not about B");
    let notice = reader.shown_notice(visual).expect("a visible notice");
    assert!(notice.starts_with("In the other pane: "), "{notice}");
    assert_eq!(reader.unsplit(visual), Err(PaneExit::Refused));
}

/// #4438: an automatic save that fails after its pane became inactive reports
/// the failure without touching the active pane.
#[cfg(unix)]
#[gpui::test]
fn issue4438_autosave_failure_in_inactive_pane_is_told(cx: &mut gpui::TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "one ");
    let parent = a.parent().unwrap().to_path_buf();
    let orig_perms = std::fs::metadata(&parent).unwrap().permissions();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    reader.autosave_type_and_leave(visual, None);
    visual.run_until_parked();
    std::fs::set_permissions(&parent, orig_perms).unwrap();
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(reader.link_notice(visual), None, "not about B");
    let notice = reader.shown_notice(visual).expect("a visible notice");
    assert!(notice.starts_with("In the other pane: "), "{notice}");
}

/// #4438: an automatic save whose pane is unsplit before the worker answers
/// must not overwrite newer text or touch the remaining pane.
#[gpui::test]
fn issue4438_autosave_answer_after_unsplit_is_ignored(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "one ");
    reader.autosave_type_and_leave(visual, Some("two "));
    assert_eq!(reader.unsplit(visual), Ok(()));
    visual.run_until_parked();
    assert!(!reader.has_split(visual));
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "two one # A\n\nBody A.\n"
    );
    assert_eq!(reader.link_notice(visual), None);
}

/// #4438: an automatic save paused by a move must still run in an inactive
/// pane once the move finishes.
#[gpui::test]
fn issue4438_autosave_after_move_runs_in_inactive_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "one ");
    reader.set_moving(visual, true);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "# A\n\nBody A.\n",
        "nothing is written during the move"
    );
    reader.set_moving(visual, false);
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "one # A\n\nBody A.\n");
    assert!(reader.other_is_clean(visual));
    assert_eq!(reader.shown_notice(visual), None);
}

/// #4438: once the text is saved, a later change from outside is the newer
/// version of the file. Closing keeps it without a question, and the inactive
/// pane does what the active one always did.
#[gpui::test]
fn issue4438_a_saved_note_changed_outside_closes_alike_in_both_panes(
    cx: &mut gpui::TestAppContext,
) {
    for inactive in [false, true] {
        let (reader, visual, _dir) = fixture(cx);
        let a = two_panes(&reader, visual, "mine ");
        reader.autosave_type_and_leave(visual, None);
        settle(visual);
        if !inactive {
            reader.focus_other_pane(visual);
            settle(visual);
        }
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "mine # A\n\nBody A.\n",
            "control: saved"
        );
        std::fs::write(&a, "external\n").unwrap();
        assert!(reader.prepare_window_close(visual), "inactive: {inactive}");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
        visual.update(|window, _| window.remove_window());
    }
}

/// #4438, review: another program holds the note. Its editor is retired in the
/// inactive pane, and Contents goes on showing the active one.
#[gpui::test]
fn issue4438_an_editor_retired_in_the_inactive_pane_leaves_contents_alone(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (root, state) = (dir.path().join("notes"), dir.path().join("state"));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("A.md"), "# A\n\nBody A.\n").unwrap();
    std::fs::write(root.join("B.md"), "# B\n\n## One\n\n## Two\n").unwrap();
    cx.update(|cx| init(&state, Some(NoteOpenMode::Edit), cx));
    let index = dir.path().join("index");
    let (reader, visual) = PaneReader::open(
        cx,
        root.clone(),
        Some("A.md".into()),
        state.clone(),
        index,
        true,
    );
    visual.simulate_resize(size(px(1200.), px(800.)));
    settle(visual);
    // B is read: in Edit neither pane has the headings of the reader.
    visual.update(|_, cx| set_note_open_mode(NoteOpenMode::Read, cx));
    reader.open_beside(visual, "B.md");
    settle(visual);
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert!(reader.editing_value(visual).is_some(), "control: opened");
    let held = okilum_core::file_editor::FileEditor::open(
        &root.join("A.md"),
        &state.join("editor-drafts"),
    )
    .unwrap();
    // The refusal of the first key is answered after the pane was left.
    reader.type_text(visual, "lost ");
    reader.focus_other_pane(visual);
    settle(visual);
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(reader.other_editing_value(visual), None, "retired");
    let notice = reader.shown_notice(visual).expect("a visible notice");
    assert!(
        notice.contains("In the other pane: Cannot edit"),
        "{notice}"
    );
    assert_eq!(reader.outline_len(visual), 3, "control: B's headings");
    assert_eq!(reader.outline_list_count(visual), 3, "Contents of B");
    drop(held);
    assert_eq!(
        std::fs::read_to_string(root.join("A.md")).unwrap(),
        "# A\n\nBody A.\n"
    );
}

#[gpui::test]
fn mouse_history_one_step_per_press_and_dialog_keeps_focus(cx: &mut gpui::TestAppContext) {
    use gpui::NavigationDirection::{Back, Forward};
    use gpui_component::WindowExt as _;

    let (reader, visual, _dir) = fixture(cx);
    for rel in ["B.md", "C.md"] {
        reader.open_note(visual, rel);
        settle(visual);
    }
    assert_eq!(reader.history(visual), ["A.md", "B.md", "C.md"]);
    let header = gpui::point(px(200.), px(15.));
    let press = |visual: &mut gpui::VisualTestContext, direction, expected| {
        let button = MouseButton::Navigate(direction);
        visual.simulate_mouse_down(header, button, Modifiers::default());
        settle(visual);
        assert_eq!(reader.current_rel(visual), expected, "press");
        visual.simulate_mouse_up(header, button, Modifiers::default());
        settle(visual);
        assert_eq!(reader.current_rel(visual), expected, "release");
    };
    visual.update(|window, cx| window.open_dialog(cx, |dialog, _, _| dialog.title("History")));
    settle(visual);
    visual.update(|window, cx| assert!(window.has_active_dialog(cx)));
    press(visual, Back, "C.md");
    visual.update(|window, cx| {
        assert!(window.has_active_dialog(cx));
        window.close_dialog(cx);
    });
    settle(visual);
    press(visual, Back, "B.md");
    press(visual, Back, "A.md");
    press(visual, Back, "A.md");
    press(visual, Forward, "B.md");
    press(visual, Forward, "C.md");
    press(visual, Forward, "C.md");
}

#[gpui::test]
fn mouse_history_waits_for_menus_and_name_fields(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    reader.open_note(visual, "B.md");
    settle(visual);
    let press = |visual: &mut gpui::VisualTestContext| {
        let button = MouseButton::Navigate(gpui::NavigationDirection::Back);
        let header = gpui::point(px(600.), px(15.));
        visual.simulate_mouse_down(header, button, Modifiers::default());
        visual.simulate_mouse_up(header, button, Modifiers::default());
        settle(visual);
    };
    let focused = |visual: &mut gpui::VisualTestContext, name: &str| {
        visual.update(|window, _| window.context_stack().iter().any(|c| c.contains(name)))
    };
    for (context, open) in [
        ("ShortcutSheet", Err("secondary-/")),
        ("CommandMenu", Ok("reader-more")),
        ("InlineRename", Err("f2")),
    ] {
        match open {
            Ok(selector) => {
                let trigger = visual.debug_bounds(selector).expect("a menu button");
                visual.simulate_click(trigger.center(), Modifiers::default());
            }
            Err(keys) => visual.simulate_keystrokes(keys),
        }
        settle(visual);
        assert!(focused(visual, context), "control: {context} has focus");
        press(visual);
        assert_eq!(reader.current_rel(visual), "B.md", "{context}");
        assert!(focused(visual, context), "{context} stays open");
        visual.simulate_keystrokes("escape");
        settle(visual);
        assert!(!focused(visual, context), "control: {context} closed");
    }
    press(visual);
    assert_eq!(
        reader.current_rel(visual),
        "A.md",
        "control: Back works again"
    );
}

#[gpui::test]
fn mouse_history_over_inactive_link_keeps_active_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, dir) = fixture(cx);
    std::fs::write(
        dir.path().join("notes/B.md"),
        "# B\n\n[[C|A link as long as a line of text]]\n",
    )
    .unwrap();
    reader.open_note(visual, "B.md");
    settle(visual);
    reader.open_beside(visual, "A.md");
    settle(visual);
    reader.open_note(visual, "C.md");
    settle(visual);
    let link = reader.drawn(visual, true).2[1];
    let at = gpui::point(link.left() + px(80.), link.top() + px(12.));
    visual.simulate_mouse_move(at, None, Modifiers::default());
    let back = MouseButton::Navigate(gpui::NavigationDirection::Back);
    visual.simulate_mouse_down(at, back, Modifiers::default());
    visual.simulate_mouse_up(at, back, Modifiers::default());
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert_eq!(reader.other_rel(visual), "B.md");
    assert!(!reader.split_active_left(visual));
    visual.simulate_click(at, Modifiers::default());
    settle(visual);
    assert_eq!(reader.current_rel(visual), "B.md");
    visual.simulate_click(at, Modifiers::default());
    settle(visual);
    assert_eq!(reader.current_rel(visual), "C.md", "control: hit the link");
}

#[gpui::test]
fn issue4436_typing_during_exit_is_saved_before_navigation(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "first ");
    reader.open_note(visual, "B.md");
    assert_eq!(reader.current_rel(visual), "A.md");
    assert!(reader.editing_value(visual).is_some());
    reader.type_text(visual, "second ");
    let latest = reader.editing_value(visual).expect("still editing A");
    assert!(latest.contains("second "));
    settle(visual);
    assert_eq!(reader.current_rel(visual), "B.md");
    assert_eq!(std::fs::read_to_string(a).unwrap(), latest);
}

#[gpui::test]
fn issue4436_second_navigation_replaces_the_pending_target(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    start_editing(&reader, visual, "draft ");
    reader.open_note(visual, "B.md");
    assert!(reader.editing_value(visual).is_some());
    reader.open_note(visual, "C.md");
    settle(visual);
    assert_eq!(reader.current_rel(visual), "C.md");
    assert!(!reader.history(visual).iter().any(|rel| rel == "B.md"));
}

/// Unix: Windows does not rename the drafts folder while its lock file is open.
#[cfg(unix)]
#[gpui::test]
fn issue4436_failed_recovery_keeps_the_editor_and_reports_failure(cx: &mut gpui::TestAppContext) {
    let (reader, visual, dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    let drafts = dir.path().join("state/editor-drafts");
    start_editing(&reader, visual, "draft ");
    let backed_up = drafts.with_extension("saved");
    std::fs::rename(&drafts, &backed_up).unwrap();
    std::fs::write(&drafts, "unwritable recovery path").unwrap();
    reader.open_note(visual, "B.md");
    assert!(
        reader.link_notice(visual).is_none(),
        "save still on the worker"
    );
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert!(reader.editing_value(visual).unwrap().starts_with("draft "));
    assert_eq!(std::fs::read_to_string(a).unwrap(), "# A\n\nBody A.\n");
    assert!(reader
        .shown_notice(visual)
        .unwrap()
        .contains("recovery copy couldn’t be saved"));
    std::fs::remove_file(&drafts).unwrap();
    std::fs::rename(&backed_up, &drafts).unwrap();
}

#[gpui::test]
fn issue4436_external_change_during_exit_keeps_both_versions(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "mine ");
    reader.open_note(visual, "B.md");
    std::fs::write(&a, "external\n").unwrap();
    settle(visual);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert!(reader.editing_value(visual).unwrap().starts_with("mine "));
    assert_eq!(std::fs::read_to_string(a).unwrap(), "external\n");
    assert!(reader
        .shown_notice(visual)
        .unwrap()
        .contains("changed outside Okilum"));
}

#[gpui::test]
fn issue4436_closing_an_inactive_pane_waits_for_its_edit(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "draft ");
    reader.focus_other_pane(visual);
    assert_eq!(reader.current_rel(visual), "B.md");
    assert!(!reader.other_is_clean(visual));
    let b = reader.pane_id(visual);
    reader.toggle_split(visual);
    assert!(
        reader.has_split(visual),
        "A stays open while its save is pending"
    );
    assert_eq!(reader.pane_id(visual), b);
    settle(visual);
    assert!(!reader.has_split(visual));
    assert_eq!(reader.pane_id(visual), b);
    assert_eq!(
        std::fs::read_to_string(a).unwrap(),
        "draft # A\n\nBody A.\n"
    );
}

#[gpui::test]
fn issue4436_moving_or_trashing_a_during_exit_cancels_navigation(cx: &mut gpui::TestAppContext) {
    for moved_in_vault in [true, false] {
        let (reader, visual, dir) = fixture(cx);
        let a = note_path(&reader, visual, "A.md");
        let destination = if moved_in_vault {
            a.with_file_name("Renamed.md")
        } else {
            dir.path().join("Trashed.md")
        };
        start_editing(&reader, visual, "draft ");
        reader.open_note(visual, "B.md");
        std::fs::rename(&a, &destination).unwrap();
        settle(visual);
        assert_eq!(reader.current_rel(visual), "A.md");
        assert!(reader.editing_value(visual).unwrap().starts_with("draft "));
        assert!(!a.exists(), "the save must not resurrect the old path");
        assert_eq!(
            std::fs::read_to_string(destination).unwrap(),
            "# A\n\nBody A.\n"
        );
    }
}

fn settle_app(cx: &mut gpui::TestAppContext) {
    for _ in 0..4 {
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn issue4436_quit_saves_typing_during_wait_before_quitting(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "first ");
    visual.update(|_, cx| try_quit(cx));
    assert_eq!(QUITS.load(Ordering::SeqCst), 0, "waiting for worker save");
    reader.type_text(visual, "second ");
    let latest = reader.editing_value(visual).expect("still editing A");
    assert!(latest.contains("second "));
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 1, "quit completes once saved");
    assert_eq!(std::fs::read_to_string(a).unwrap(), latest);
}

#[gpui::test]
fn issue4436_second_quit_during_wait_completes_once(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "once ");
    visual.update(|_, cx| {
        try_quit(cx);
        try_quit(cx);
    });
    assert_eq!(QUITS.load(Ordering::SeqCst), 0);
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read_to_string(a).unwrap(), "once # A\n\nBody A.\n");
}

#[cfg(unix)]
#[gpui::test]
fn issue4436_quit_failed_recovery_does_not_loop_and_keeps_editor(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    let drafts = dir.path().join("state/editor-drafts");
    start_editing(&reader, visual, "draft ");
    let backed_up = drafts.with_extension("saved");
    std::fs::rename(&drafts, &backed_up).unwrap();
    std::fs::write(&drafts, "unwritable recovery path").unwrap();
    visual.update(|_, cx| try_quit(cx));
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 0);
    assert!(reader.editing_value(visual).unwrap().starts_with("draft "));
    assert_eq!(std::fs::read_to_string(a).unwrap(), "# A\n\nBody A.\n");
    assert!(reader
        .shown_notice(visual)
        .unwrap()
        .contains("recovery copy couldn’t be saved"));
    std::fs::remove_file(&drafts).unwrap();
    std::fs::rename(&backed_up, &drafts).unwrap();
}

#[gpui::test]
fn issue4436_quit_external_change_during_wait_refuses_without_loop(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "mine ");
    visual.update(|_, cx| try_quit(cx));
    std::fs::write(&a, "external\n").unwrap();
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 0);
    assert!(reader.editing_value(visual).unwrap().starts_with("mine "));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "external\n");
    assert!(reader
        .shown_notice(visual)
        .unwrap()
        .contains("changed outside Okilum"));
}

#[gpui::test]
fn issue4436_window_close_and_quit_save_inactive_pane(cx: &mut gpui::TestAppContext) {
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "inactive ");
    reader.focus_other_pane(visual);
    assert_eq!(reader.current_rel(visual), "B.md");
    let handle = visual.window_handle();
    assert!(
        !reader.prepare_window_close(visual),
        "waits for inactive pane save"
    );
    settle(visual);
    assert!(
        !cx.windows().contains(&handle),
        "window closed once inactive pane saved"
    );
    assert_eq!(
        std::fs::read_to_string(a).unwrap(),
        "inactive # A\n\nBody A.\n"
    );
}

#[gpui::test]
fn issue4436_quit_saves_unsaved_text_in_second_window(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("A.md"), "# A\n\nBody A.\n").unwrap();
    std::fs::write(root.join("B.md"), "# B\n\nBody B.\n").unwrap();
    let (_r1, v1) = PaneReader::open(
        cx,
        root.clone(),
        Some("A.md".into()),
        dir.path().join("state"),
        dir.path().join("index"),
        true,
    );
    let _w1 = v1.window_handle();
    settle_app(cx);
    let (r2, v2) = PaneReader::open(
        cx,
        root.clone(),
        Some("B.md".into()),
        dir.path().join("state"),
        dir.path().join("index"),
        false,
    );
    let w2 = v2.window_handle();
    settle_app(cx);
    {
        let mut v2 = gpui::VisualTestContext::from_window(w2, cx);
        start_editing(&r2, &mut v2, "win2 ");
    }
    cx.update(try_quit);
    assert_eq!(QUITS.load(Ordering::SeqCst), 0);
    settle_app(cx);
    assert_eq!(QUITS.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_to_string(root.join("B.md")).unwrap(),
        "win2 # B\n\nBody B.\n"
    );
}

#[gpui::test]
fn issue4436_close_one_window_of_two_leaves_other_open(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("A.md"), "# A\n\nBody A.\n").unwrap();
    std::fs::write(root.join("B.md"), "# B\n\nBody B.\n").unwrap();
    let (r1, v1) = PaneReader::open(
        cx,
        root.clone(),
        Some("A.md".into()),
        dir.path().join("state"),
        dir.path().join("index"),
        true,
    );
    let w1 = v1.window_handle();
    settle_app(cx);
    let (r2, v2) = PaneReader::open(
        cx,
        root.clone(),
        Some("B.md".into()),
        dir.path().join("state"),
        dir.path().join("index"),
        false,
    );
    let w2 = v2.window_handle();
    settle_app(cx);
    {
        let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
        r1.toggle_source(&mut v1);
    }
    {
        let mut v2 = gpui::VisualTestContext::from_window(w2, cx);
        r2.toggle_source(&mut v2);
    }
    settle_app(cx);
    {
        let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
        r1.type_text(&mut v1, "win1 ");
    }
    {
        let mut v2 = gpui::VisualTestContext::from_window(w2, cx);
        r2.type_text(&mut v2, "win2 ");
    }
    {
        let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
        assert!(!r1.prepare_window_close(&mut v1));
    }
    settle_app(cx);
    assert!(!cx.windows().contains(&w1), "closed window 1");
    assert!(cx.windows().contains(&w2), "window 2 remains open");
    assert_eq!(
        std::fs::read_to_string(root.join("A.md")).unwrap(),
        "win1 # A\n\nBody A.\n"
    );
    let mut v2 = gpui::VisualTestContext::from_window(w2, cx);
    assert!(r2.editing_value(&mut v2).unwrap().starts_with("win2 "));
}

#[gpui::test]
fn issue4436_deleted_note_asks_instead_of_quitting(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "gone ");
    std::fs::remove_file(&a).unwrap();
    visual.update(|_, cx| try_quit(cx));
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 0);
    assert!(!a.exists(), "deleted note must not be resurrected");
    assert!(reader.editing_value(visual).unwrap().starts_with("gone "));
}

#[gpui::test]
fn issue4436_close_then_quit_and_quit_then_close_complete_once(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    for close_first in [true, false] {
        QUITS.store(0, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("notes");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("A.md"), "# A\n\nBody A.\n").unwrap();
        std::fs::write(root.join("B.md"), "# B\n\nBody B.\n").unwrap();
        let (r1, v1) = PaneReader::open(
            cx,
            root.clone(),
            Some("A.md".into()),
            dir.path().join("state"),
            dir.path().join("index"),
            true,
        );
        let w1 = v1.window_handle();
        settle_app(cx);
        let (r2, v2) = PaneReader::open(
            cx,
            root.clone(),
            Some("B.md".into()),
            dir.path().join("state"),
            dir.path().join("index"),
            false,
        );
        let w2 = v2.window_handle();
        settle_app(cx);
        {
            let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
            r1.toggle_source(&mut v1);
        }
        {
            let mut v2 = gpui::VisualTestContext::from_window(w2, cx);
            r2.toggle_source(&mut v2);
        }
        settle_app(cx);
        {
            let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
            r1.type_text(&mut v1, "w1 ");
        }
        {
            let mut v2 = gpui::VisualTestContext::from_window(w2, cx);
            r2.type_text(&mut v2, "w2 ");
        }
        if close_first {
            let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
            assert!(!r1.prepare_window_close(&mut v1));
            v1.update(|_, cx| try_quit(cx));
        } else {
            cx.update(try_quit);
            let mut v1 = gpui::VisualTestContext::from_window(w1, cx);
            assert!(!r1.prepare_window_close(&mut v1));
        }
        settle_app(cx);
        assert_eq!(QUITS.load(Ordering::SeqCst), 1, "close_first={close_first}");
        assert_eq!(
            std::fs::read_to_string(root.join("A.md")).unwrap(),
            "w1 # A\n\nBody A.\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("B.md")).unwrap(),
            "w2 # B\n\nBody B.\n"
        );
        for w in [w1, w2] {
            if cx.windows().contains(&w) {
                let _ = cx.update(|cx| w.update(cx, |_, window, _| window.remove_window()));
            }
        }
    }
}

/// A Quit takes over from a note exit that waits for its save: the app quits
/// once, and the note asked for before does not open meanwhile.
#[gpui::test]
fn issue4436_quit_takes_over_from_a_waiting_note_exit(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, _dir) = fixture(cx);
    let a = note_path(&reader, visual, "A.md");
    start_editing(&reader, visual, "leaving ");
    reader.open_note(visual, "B.md");
    visual.update(|_, cx| try_quit(cx));
    reader.type_text(visual, "more ");
    let latest = reader.editing_value(visual).expect("still editing A");
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 1);
    assert_eq!(reader.current_rel(visual), "A.md");
    assert_eq!(std::fs::read_to_string(a).unwrap(), latest);
}

/// A move takes over a running automatic save and cannot start its own: the
/// answer of the first one is ignored, and a later Quit must not wait for it
/// for ever.
#[gpui::test]
fn issue4436_quit_after_a_save_that_could_not_start(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    QUITS.store(0, Ordering::SeqCst);
    let (reader, visual, _dir) = fixture(cx);
    let a = two_panes(&reader, visual, "kept ");
    // The pane that loses the focus starts its save; no task has run yet.
    reader.focus_other_pane(visual);
    okilum_shell::reader_editor_fixture::fail_next_autosave_copy();
    reader.move_note(visual, "A.md", "Moved.md");
    // The refused move tries once more to save the other pane.
    okilum_shell::reader_editor_fixture::fail_next_autosave_copy();
    settle(visual);
    assert!(a.exists(), "control: the move was refused");
    visual.update(|_, cx| try_quit(cx));
    settle(visual);
    assert_eq!(QUITS.load(Ordering::SeqCst), 1, "the app can be quit");
    assert_eq!(std::fs::read_to_string(a).unwrap(), "kept # A\n\nBody A.\n");
}

/// A Quit replaces the close of a window, whichever was asked for first. When
/// a conflict refuses it, no window closes later by itself: the text is saved
/// and the window closes when the person asks again.
#[gpui::test]
fn issue4436_a_refused_quit_closes_no_window_later(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static QUITS: AtomicUsize = AtomicUsize::new(0);
    fn try_quit(cx: &mut gpui::App) {
        if okilum_shell::reader_pane_fixture::request_quit(try_quit, cx) {
            QUITS.fetch_add(1, Ordering::SeqCst);
        }
    }
    for close_first in [true, false] {
        QUITS.store(0, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("notes");
        std::fs::create_dir(&root).unwrap();
        let mut open = Vec::new();
        for name in ["A", "B"] {
            let file = root.join(format!("{name}.md"));
            std::fs::write(file, format!("# {name}\n\nBody {name}.\n")).unwrap();
        }
        for name in ["A", "B"] {
            let (reader, visual) = PaneReader::open(
                cx,
                root.clone(),
                Some(format!("{name}.md")),
                dir.path().join("state"),
                dir.path().join("index"),
                name == "A",
            );
            open.push((reader, visual.window_handle()));
            settle_app(cx);
        }
        for (reader, window) in &open {
            reader.toggle_source(&mut gpui::VisualTestContext::from_window(*window, cx));
        }
        settle_app(cx);
        for (reader, window) in &open {
            let mut visual = gpui::VisualTestContext::from_window(*window, cx);
            reader.type_text(&mut visual, "mine ");
        }
        std::fs::write(root.join("B.md"), "external\n").unwrap();
        let mut first = gpui::VisualTestContext::from_window(open[0].1, cx);
        if !close_first {
            first.update(|_, cx| try_quit(cx));
        }
        assert!(!open[0].0.prepare_window_close(&mut first), "waits");
        if close_first {
            first.update(|_, cx| try_quit(cx));
        }
        settle_app(cx);
        let state = format!("close_first={close_first}");
        assert_eq!(
            QUITS.load(Ordering::SeqCst),
            0,
            "{state}: the conflict refuses"
        );
        assert!(cx.windows().contains(&open[0].1), "{state}: A stays");
        assert!(cx.windows().contains(&open[1].1), "{state}: B stays");
        let saved = std::fs::read_to_string(root.join("A.md")).unwrap();
        assert_eq!(saved, "mine # A\n\nBody A.\n");
        let mut second = gpui::VisualTestContext::from_window(open[1].1, cx);
        let notice = open[1].0.shown_notice(&mut second).unwrap();
        assert!(
            notice.contains("changed outside Okilum"),
            "{state}: {notice}"
        );
        let mut first = gpui::VisualTestContext::from_window(open[0].1, cx);
        assert!(open[0].0.prepare_window_close(&mut first), "{state}: again");
        first.update(|window, _| window.remove_window());
        let mut second = gpui::VisualTestContext::from_window(open[1].1, cx);
        let text = open[1].0.editing_value(&mut second).unwrap();
        assert!(text.starts_with("mine "), "{state}");
        second.update(|window, _| window.remove_window());
        settle_app(cx);
    }
}

/// A Quit that first asks about a deleted note in one window also replaces the
/// close of another window: that one does not go while the dialog is open.
#[gpui::test]
fn issue4436_a_quit_that_asks_first_closes_no_other_window(cx: &mut gpui::TestAppContext) {
    fn never(_: &mut gpui::App) {}
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    std::fs::create_dir(&root).unwrap();
    for name in ["A", "B"] {
        let file = root.join(format!("{name}.md"));
        std::fs::write(file, format!("# {name}\n\nBody {name}.\n")).unwrap();
    }
    let mut open = Vec::new();
    for name in ["A", "B"] {
        let (reader, visual) = PaneReader::open(
            cx,
            root.clone(),
            Some(format!("{name}.md")),
            dir.path().join("state"),
            dir.path().join("index"),
            name == "A",
        );
        open.push((reader, visual.window_handle()));
        settle_app(cx);
    }
    for (reader, window) in &open {
        reader.toggle_source(&mut gpui::VisualTestContext::from_window(*window, cx));
    }
    settle_app(cx);
    for (reader, window) in &open {
        let mut visual = gpui::VisualTestContext::from_window(*window, cx);
        reader.type_text(&mut visual, "mine ");
    }
    std::fs::remove_file(root.join("B.md")).unwrap();
    let mut first = gpui::VisualTestContext::from_window(open[0].1, cx);
    assert!(!open[0].0.prepare_window_close(&mut first), "A waits");
    let quits = cx.update(|cx| okilum_shell::reader_pane_fixture::request_quit(never, cx));
    assert!(!quits, "B asks about its deleted note");
    settle_app(cx);
    assert!(cx.windows().contains(&open[0].1), "A stays");
    assert!(cx.windows().contains(&open[1].1), "B stays");
    let saved = std::fs::read_to_string(root.join("A.md")).unwrap();
    assert_eq!(saved, "mine # A\n\nBody A.\n");
    assert!(!root.join("B.md").exists());
    for (_, window) in &open {
        cx.update(|cx| window.update(cx, |_, window, _| window.remove_window()))
            .unwrap();
    }
}
