//! Shared inline completion integration tests (#4079, epic #3241).
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::{EditorState, Undo};
use okilum_shell::reader_editor_link_complete_fixture::{
    self as harness, Hold, LinkCompleteReader, Trigger,
};
use okilum_shell_editor::reader_editor::inline_complete::Kind;
use okilum_shell_text::inline_completion::{catalog, LinkQuery, MAX_ROWS};
use std::path::PathBuf;
use std::sync::Arc;

macro_rules! diagnostic_println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

/// `|` is the caret.
fn at(text: &str) -> (String, usize) {
    let caret = text.find('|').unwrap();
    (text.replacen('|', "", 1), caret)
}

struct Note {
    reader: LinkCompleteReader,
    input: Entity<EditorState>,
    _directory: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
    open_fixture(cx, &[], "\n")
}

fn open_fixture<'a>(
    cx: &'a mut TestAppContext,
    corpus: &[String],
    source: &str,
) -> (Note, &'a mut VisualTestContext) {
    cx.update(|cx| {
        harness::init(cx);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    for folder in ["Projects", "Archive"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::fs::write(root.join("note.md"), source).unwrap();
    let defaults = ["Recipes.md", "Projects/Roadmap.md", "Archive/Roadmap.md"].map(String::from);
    for note in if corpus.is_empty() {
        &defaults[..]
    } else {
        corpus
    } {
        let path = root.join(note);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "# x\n").unwrap();
    }
    let (reader, visual) = LinkCompleteReader::open(
        harness::Opts {
            vault: root.clone(),
            open_path: root.join("note.md"),
            index_dir: directory.path().join("index"),
            session_directory: directory.path().join("state"),
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    let input = reader.editing_input(visual);
    (
        Note {
            reader,
            input,
            _directory: directory,
        },
        visual,
    )
}

fn set(note: &Note, visual: &mut VisualTestContext, text: &str) {
    let (text, caret) = at(text);
    note.input
        .update_in(visual, |i, window, cx| i.set_value(text, window, cx));
    note.input
        .update(visual, |i, cx| i.set_selected_range(caret..caret, cx));
    visual.run_until_parked();
}

fn shown(note: &Note, visual: &mut VisualTestContext) -> String {
    note.input.read_with(visual, |i, _| {
        let mut text = i.value().to_string();
        text.insert(i.selected_range().start, '|');
        text
    })
}

fn typed(visual: &mut VisualTestContext, text: &str) {
    for ch in text.chars() {
        visual.simulate_input(&ch.to_string());
        visual.run_until_parked();
    }
}

fn keys(visual: &mut VisualTestContext, keys: &str) {
    visual.simulate_keystrokes(keys);
    visual.run_until_parked();
}

/// The rows on offer, by path; `None` while the list is closed.
fn offered(note: &Note, visual: &mut VisualTestContext) -> Option<Vec<String>> {
    note.reader.with_open(visual, |open| {
        let open = open?;
        Some(open.items.iter().map(|c| c.path.clone()).collect())
    })
}

fn undo(visual: &mut VisualTestContext) {
    visual.dispatch_action(Undo);
    visual.run_until_parked();
}

fn hold_heading(
    accept: bool,
) -> (
    futures::channel::oneshot::Receiver<()>,
    futures::channel::oneshot::Sender<()>,
) {
    let (ready, reached) = futures::channel::oneshot::channel();
    let (release, held) = futures::channel::oneshot::channel();
    let hold = if accept {
        Hold::HeadingAccept
    } else {
        Hold::HeadingRead
    };
    assert!(harness::hold_is_empty(hold));
    harness::set_hold(hold, (ready, held));
    (reached, release)
}

fn heading_targets(note: &Note, visual: &mut VisualTestContext) -> Vec<String> {
    note.reader.with_open(visual, |open| {
        open.map(|open| open.items.iter().map(|row| row.target.clone()).collect())
            .unwrap_or_default()
    })
}

fn named_path(note: &Note) -> PathBuf {
    note._directory.path().join("vault/Recipes.md")
}

#[gpui::test]
fn named_heading_read_recomputes_a_target_changed_before_publication(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    std::fs::write(named_path(&note), "# Before\n").unwrap();
    let (mut reached, release) = hold_heading(false);
    set(&note, visual, "[[Recipes#|");
    assert_eq!(
        reached.try_recv(),
        Ok(Some(())),
        "actual named-source worker reached hold"
    );
    assert!(
        offered(&note, visual).is_none(),
        "no unvalidated rows published"
    );
    std::fs::write(named_path(&note), "# After\n").unwrap();
    release.send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(heading_targets(&note, visual), ["Recipes#After"]);
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "[[Recipes#After]]|");
    undo(visual);
    assert_eq!(
        shown(&note, visual),
        "[[Recipes#|",
        "one acceptance, one Undo"
    );
}

#[gpui::test]
fn named_heading_accept_rejects_changed_or_deleted_target_and_keeps_draft(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    std::fs::write(named_path(&note), "# Before\n").unwrap();
    set(&note, visual, "[[Recipes#|");
    assert_eq!(
        heading_targets(&note, visual),
        ["Recipes#Before"],
        "positive control"
    );
    std::fs::write(named_path(&note), "# After\n").unwrap();
    keys(visual, "tab");
    assert_eq!(
        shown(&note, visual),
        "[[Recipes#|",
        "stale row does not edit the draft"
    );
    assert_eq!(
        heading_targets(&note, visual),
        ["Recipes#After"],
        "fresh target recomputed"
    );
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "[[Recipes#After]]|");
    undo(visual);
    assert_eq!(shown(&note, visual), "[[Recipes#|");
    // A new input session offers the current target again before deletion.
    set(&note, visual, "next [[Recipes#|");
    assert_eq!(heading_targets(&note, visual), ["Recipes#After"]);
    std::fs::remove_file(named_path(&note)).unwrap();
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "next [[Recipes#|");
    assert!(offered(&note, visual).is_none());
}

#[gpui::test]
fn named_heading_click_and_unsaved_heading_share_undo_in_live_preview(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    note.reader.update_in(visual, |reader, window| {
        reader.set_live_preview(true, window)
    });
    visual.run_until_parked();
    std::fs::write(named_path(&note), "# Goals\r\n").unwrap();
    set(&note, visual, "See [[Recipes#Go|");
    assert_eq!(heading_targets(&note, visual), ["Recipes#Goals"]);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let row = visual
        .debug_bounds("link-complete-0")
        .expect("named heading row is painted");
    visual.simulate_click(row.center(), Modifiers::none());
    visual.run_until_parked();
    assert_eq!(shown(&note, visual), "See [[Recipes#Goals]]|");
    undo(visual);
    assert_eq!(shown(&note, visual), "See [[Recipes#Go|");
    set(&note, visual, "# Unsaved\n\n[[#Un|");
    assert_eq!(heading_targets(&note, visual), ["#Unsaved"]);
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "# Unsaved\n\n[[#Unsaved]]|");
    undo(visual);
    assert_eq!(shown(&note, visual), "# Unsaved\n\n[[#Un|");
    assert!(note.reader.live_preview_enabled(visual));
}

#[gpui::test]
fn named_heading_pending_acceptance_cannot_outlive_escape_source_or_caret(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    std::fs::write(named_path(&note), "# Goals\n").unwrap();
    for action in ["escape", "source", "caret"] {
        let original = format!("{action} [[Recipes#|");
        set(&note, visual, &original);
        assert_eq!(
            heading_targets(&note, visual),
            ["Recipes#Goals"],
            "{action} positive control"
        );
        let (mut reached, release) = hold_heading(true);
        keys(visual, "tab");
        assert_eq!(
            reached.try_recv(),
            Ok(Some(())),
            "accept validation actually started: {action}"
        );
        assert_eq!(shown(&note, visual), original, "no premature edit");
        match action {
            "escape" => keys(visual, "escape"),
            "source" => set(&note, visual, "replacement draft|"),
            "caret" => keys(visual, "left"),
            _ => unreachable!(),
        }
        let retained = shown(&note, visual);
        // Cancellation may already have dropped the receiver; either outcome
        // must leave this exact draft and caret unchanged after worker wake.
        let _ = release.send(());
        visual.run_until_parked();
        assert_eq!(
            shown(&note, visual),
            retained,
            "late {action} result must not edit"
        );
    }
    set(&note, visual, "healthy [[Recipes#|");
    keys(visual, "enter");
    assert_eq!(
        shown(&note, visual),
        "healthy [[Recipes#Goals]]|",
        "uncancelled control"
    );
    undo(visual);
    assert_eq!(shown(&note, visual), "healthy [[Recipes#|");
}

#[gpui::test]
fn source_changes_with_the_same_query_cannot_accept_old_headings(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "# Old goals\n\n[[#|");
    assert!(
        offered(&note, visual).is_some(),
        "positive control: headings loaded"
    );
    note.input.update_in(visual, |input, window, cx| {
        let text = "# New goals\n\n[[#";
        input.set_value(text, window, cx);
        input.set_selected_range(text.len()..text.len(), cx);
    });
    // Before queued refresh/worker publication, the query and caret are
    // unchanged but the candidate belongs to a different source revision.
    note.reader.update_in(visual, |reader, window| {
        assert!(!reader.input_available(window));
        reader.accept(Trigger::Tab, window);
    });
    assert_eq!(shown(&note, visual), "# New goals\n\n[[#|");
    visual.run_until_parked();
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "# New goals\n\n[[#New goals]]|");
}

#[gpui::test]
fn keyboard_reaches_catalog_tail_in_the_same_popup(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for source in [":|", "```r|", "/|"] {
        set(&note, visual, source);
        let target = note.reader.with_open(visual, |open| {
            let open = open.unwrap();
            open.items.last().unwrap().target.clone()
        });
        keys(visual, "up");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let last = note.reader.with_open(visual, |open| {
            let open = open.unwrap();
            assert_eq!(open.selected, open.items.len() - 1);
            open.selected
        });
        assert!(visual
            .debug_bounds(format!("link-complete-{last}").leak())
            .is_some());
        keys(visual, "tab");
        assert!(shown(&note, visual).contains(&target));
        undo(visual);
        assert_eq!(shown(&note, visual), source);
    }
}

fn hold_notes() -> (
    futures::channel::oneshot::Receiver<()>,
    futures::channel::oneshot::Sender<()>,
) {
    let (ready, reached) = futures::channel::oneshot::channel();
    let (release, held) = futures::channel::oneshot::channel();
    harness::set_hold(Hold::NoteRead, (ready, held));
    (reached, release)
}

#[gpui::test]
fn enter_while_changed_note_query_is_pending_accepts_fresh_best_once(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "[[rec|");
    assert_eq!(
        offered(&note, visual).unwrap()[0],
        "Recipes.md",
        "positive control: previous best"
    );
    let (mut reached, release) = hold_notes();
    set(&note, visual, "[[road|");
    assert_eq!(reached.try_recv(), Ok(Some(())), "actual note worker held");
    keys(visual, "enter");
    assert_eq!(
        shown(&note, visual),
        "[[road|",
        "Enter waits without a newline"
    );
    assert!(note.reader.accept_pending(visual));
    release.send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(shown(&note, visual), "[[Archive/Roadmap]]|");
    undo(visual);
    assert_eq!(shown(&note, visual), "[[road|", "one-step Undo");
}

#[gpui::test]
fn pending_enter_with_no_match_returns_to_the_editor(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    let (mut reached, release) = hold_notes();
    set(&note, visual, "[[zzzz|");
    assert_eq!(
        reached.try_recv(),
        Ok(Some(())),
        "positive control: empty search actually ran"
    );
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "[[zzzz|");
    release.send(()).unwrap();
    visual.run_until_parked();
    assert!(
        shown(&note, visual).contains('\n'),
        "no match leaves ordinary Enter available"
    );
    assert!(offered(&note, visual).is_none());
}

#[gpui::test]
fn pending_enter_cannot_outlive_escape_caret_source_or_ime(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for cancel in ["escape", "caret", "source", "ime"] {
        set(&note, visual, "plain|");
        let (mut reached, release) = hold_notes();
        set(&note, visual, "[[road|");
        assert_eq!(
            reached.try_recv(),
            Ok(Some(())),
            "positive control: {cancel} worker held"
        );
        keys(visual, "enter");
        match cancel {
            "escape" => keys(visual, "escape"),
            "caret" => {
                note.input
                    .update(visual, |i, cx| i.set_selected_range(0..0, cx));
                visual.run_until_parked();
            }
            "source" => set(&note, visual, "plain|"),
            "ime" => {
                use gpui::EntityInputHandler as _;
                visual.update(|window, cx| {
                    note.input.update(cx, |i, cx| {
                        i.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx)
                    })
                });
                visual.run_until_parked();
            }
            _ => unreachable!(),
        }
        let draft = shown(&note, visual);
        let _ = release.send(());
        visual.run_until_parked();
        assert_eq!(
            shown(&note, visual),
            draft,
            "{cancel} cancels queued acceptance"
        );
        if cancel == "escape" {
            assert!(offered(&note, visual).is_none());
        }
    }
}

#[gpui::test]
fn popup_waits_during_preedit_and_commit_enter_settle(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "|");
    visual.update(|window, cx| {
        note.input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(None, "[[rec", None, window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        note.input.read_with(visual, |i, _| i.ime_composing()),
        "positive control: preedit is active"
    );
    assert!(offered(&note, visual).is_none());
    visual.update(|window, cx| {
        note.input.update(cx, |i, cx| {
            let marked = i.marked_text_range(window, cx);
            assert!(marked.is_some());
            i.replace_text_in_range(marked, "[[rec", window, cx);
        })
    });
    visual.run_until_parked();
    assert!(
        offered(&note, visual).is_some(),
        "committed trigger is typing"
    );
    note.reader
        .update_in(visual, |r, window| r.accept(Trigger::Enter, window));
    assert_eq!(
        shown(&note, visual),
        "[[rec|",
        "commit Enter does not accept"
    );
    visual
        .executor()
        .advance_clock(std::time::Duration::from_millis(600));
    visual.run_until_parked();
    keys(visual, "enter");
    assert_eq!(
        shown(&note, visual),
        "[[Recipes]]|",
        "positive control: settled Enter accepts"
    );
    undo(visual);
    assert_eq!(shown(&note, visual), "[[rec|", "one acceptance Undo");
}

#[gpui::test]
fn paste_ending_in_a_trigger_stays_closed_but_typing_resumes(cx: &mut TestAppContext) {
    use gpui_component::input::{
        clipboard::{ClipboardReadError, ClipboardReadRequest, ExactClipboardProvider},
        Paste,
    };
    struct Exact(String);
    impl ExactClipboardProvider for Exact {
        fn read_text_now(&self, _: &App) -> Option<Result<Option<String>, ClipboardReadError>> {
            Some(Ok(Some(self.0.clone())))
        }
        fn read_text(
            &self,
            _: ClipboardReadRequest,
            _: &App,
        ) -> Task<Result<Option<String>, ClipboardReadError>> {
            Task::ready(Ok(Some(self.0.clone())))
        }
    }
    let (note, visual) = open(cx);
    for text in ["[[", "[[rec", "/", ":smi", "```ru"] {
        set(&note, visual, "|");
        note.input.update_in(visual, |input, window, cx| {
            input.set_exact_clipboard_provider(Some(Arc::new(Exact(text.into()))), cx);
            input.focus_handle(cx).focus(window, cx);
            window.activate_window();
        });
        visual.dispatch_action(Paste);
        visual.run_until_parked();
        assert_eq!(
            shown(&note, visual),
            format!("{text}|"),
            "actual paste inserted"
        );
        assert!(
            offered(&note, visual).is_none(),
            "paste {text} must not open popup"
        );
    }
    typed(visual, "s");
    assert!(
        offered(&note, visual).is_some(),
        "positive control: typing after pasted trigger opens popup"
    );
    set(&note, visual, "|");
    typed(visual, "[[rec");
    assert!(
        offered(&note, visual).is_some(),
        "positive control: typing opens popup"
    );
}

#[gpui::test]
fn actual_popup_suppresses_code_and_reopens_in_prose(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for source in [
        "`[[rec|`",
        "``[[rec|``",
        "``line\n[[rec|``",
        "```rust\n[[rec|\n```",
        "~~~\n[[rec|\n~~~",
        "    [[rec|",
        "\t[[rec|",
    ] {
        set(&note, visual, source);
        assert!(offered(&note, visual).is_none(), "code: {source}");
    }
    set(&note, visual, "```rust\n[[rec\n````\n[[rec|");
    assert_eq!(
        offered(&note, visual).unwrap()[0],
        "Recipes.md",
        "positive control: after code"
    );
}

/// Exercise the real popup, worker, resolver and Undo with an on-disk
/// synthetic inventory. Rank is measured for named intents, not inferred
/// from a scorer-only fixture or claimed for every possible note title.
#[gpui::test]
fn intended_notes_in_5576_are_selectable_with_three_or_four_characters(cx: &mut TestAppContext) {
    let intents = [
        ("rec", "Kitchen/Recipes.md"),
        ("road", "Projects/Roadmap.md"),
        ("road", "Archive/Roadmap.md"),
        ("mac", "Hardware/Macbook.md"),
        ("quan", "Science/Quantum.md"),
        ("éla", "Writing/Élan.md"),
        ("slee", "Health/Sleep.md"),
        ("w/no", "Work/Notes.md"),
        ("guit", "Music/Guitar.md"),
        ("rus", "Code/Rust.md"),
        ("tok", "Travel/Tokyo.md"),
        ("budg", "Finance/Budget.md"),
    ];
    let mut corpus: Vec<String> = intents.iter().map(|(_, path)| (*path).into()).collect();
    let topics = [
        "biology",
        "calculus",
        "history",
        "design",
        "gardening",
        "photography",
    ];
    while corpus.len() < 5575 {
        let n = corpus.len();
        corpus.push(format!(
            "Library/Group {}/Observation {n:04} about {}.md",
            n % 73,
            topics[n % topics.len()]
        ));
    }
    let (note, visual) = open_fixture(cx, &corpus, "\n");
    assert_eq!(note.reader.vault_notes_len(visual), 5576);
    let mut measurements = Vec::new();
    harness::clear_refresh_times();
    for (query, path) in intents {
        set(&note, visual, "See [[|");
        let start = std::time::Instant::now();
        typed(visual, query);
        let offered = offered(&note, visual).expect("actual worker published candidates");
        let rank = offered
            .iter()
            .position(|p| p == path)
            .expect("intended note found");
        assert!(rank < MAX_ROWS, "{query}: intended {path} at rank {rank}");
        for _ in 0..rank {
            keys(visual, "down");
        }
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            visual
                .debug_bounds(
                    [
                        "link-complete-0",
                        "link-complete-1",
                        "link-complete-2",
                        "link-complete-3",
                        "link-complete-4",
                        "link-complete-5",
                        "link-complete-6",
                        "link-complete-7"
                    ][rank]
                )
                .is_some(),
            "intended row painted"
        );
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        let target = note.reader.target_for(visual, path, "note.md");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), format!("See [[{target}]]|"));
        undo(visual);
        assert_eq!(
            shown(&note, visual),
            format!("See [[{query}|"),
            "single acceptance Undo"
        );
        measurements.push(serde_json::json!({"query": query, "characters": query.chars().count(),
            "intended": path, "rank_one_based": rank + 1, "candidates": offered.len(), "query_to_draw_ms": elapsed}));
    }
    let mut refresh_ms = harness::refresh_times();
    assert!(
        refresh_ms.len() >= intents.len() * 3,
        "positive control: actual UI refresh callbacks sampled"
    );
    refresh_ms.sort_by(f64::total_cmp);
    let max_ms = *refresh_ms.last().unwrap();
    assert!(
        max_ms < 16.0,
        "synchronous refresh_link_complete thread CPU exceeds one 60 Hz frame budget: {max_ms} ms"
    );
    diagnostic_println!(
        "COMPLETION_UI_REFRESH {}",
        serde_json::json!({"notes": 5576, "samples": refresh_ms.len(),
            "p50_ms": refresh_ms[refresh_ms.len()/2], "p95_ms": refresh_ms[refresh_ms.len()*95/100],
            "max_ms": max_ms, "budget_ms": 16,
            "boundary": "synchronous refresh_link_complete thread CPU; ranking/context on background executor"})
    );
    diagnostic_println!(
        "COMPLETION_5576 {}",
        serde_json::json!({"corpus": "synthetic-topic-and-folder-inventory",
        "notes": 5576, "boundary": "GPUI-test-worker-to-popup-draw", "measurements": measurements})
    );
}

#[gpui::test]
fn large_source_pending_worker_keeps_ui_refresh_bounded(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    let mut source = "paragraph\n\n".repeat(((1 << 20) - 8192 - 6) / 11);
    source.push_str(&"x".repeat((1 << 20) - 8192 - 6 - source.len()));
    source.push_str(&"🙂".repeat(2048));
    source.push_str(" [[rec|");
    assert_eq!(source.len() - 1, 1 << 20);
    // The 1 KiB lookbehind starts inside an emoji, far past column 1024.
    assert!(!source.is_char_boundary((1 << 20) - 1024));
    let (mut reached, release) = hold_notes();
    harness::clear_refresh_times();
    set(&note, visual, &source);
    assert_eq!(
        reached.try_recv(),
        Ok(Some(())),
        "positive control: 1 MiB source worker reached hold"
    );
    let samples = harness::refresh_times();
    assert!(!samples.is_empty());
    let max = samples.iter().copied().fold(0.0, f64::max);
    assert!(max < 16.0, "bounded UI query: {max} ms");
    release.send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(
        offered(&note, visual).unwrap()[0],
        "Recipes.md",
        "positive control: query actually published"
    );
    diagnostic_println!(
        "COMPLETION_LARGE_SOURCE_UI {}",
        serde_json::json!({"bytes": source.len()-1, "max_refresh_ms": max, "samples": samples.len(), "boundary": "completion refresh only; Source mode"})
    );
}

/// The languages on offer, as written; `None` while the list is closed.
fn languages(note: &Note, visual: &mut VisualTestContext) -> Option<Vec<String>> {
    note.reader.with_open(visual, |open| {
        let open = open?;
        assert!(matches!(open.query.kind, Kind::Language));
        Some(open.items.iter().map(|c| c.target.clone()).collect())
    })
}

/// The highlighted row's language.
fn chosen(note: &Note, visual: &mut VisualTestContext) -> String {
    note.reader.with_open(visual, |open| {
        let open = open.unwrap();
        open.items[open.selected].target.clone()
    })
}

fn every_language(typed: &str) -> Vec<String> {
    catalog(&LinkQuery {
        start: 3,
        caret: 3 + typed.len(),
        query: typed.into(),
        kind: Kind::Language,
    })
    .into_iter()
    .map(|c| c.target)
    .collect()
}

#[gpui::test]
fn issue2340_ctrl_space_lists_every_fence_language_and_narrows_like_typing(
    cx: &mut TestAppContext,
) {
    let (note, visual) = open(cx);
    let all = every_language("");
    assert!(all.len() > MAX_ROWS, "the full list pages within the popup");
    set(&note, visual, "```|\n```");
    assert_eq!(
        languages(&note, visual),
        None,
        "nothing opens by itself after ```"
    );
    keys(visual, "ctrl-space");
    assert_eq!(
        languages(&note, visual),
        Some(all.clone()),
        "every language"
    );
    assert_eq!(shown(&note, visual), "```|\n```", "the key types nothing");
    typed(visual, "p");
    assert_eq!(languages(&note, visual), Some(every_language("p")));
    typed(visual, "y");
    let narrowed = every_language("py");
    assert!(narrowed.len() < every_language("p").len());
    assert_eq!(languages(&note, visual), Some(narrowed));
    let python = chosen(&note, visual);
    keys(visual, "enter");
    assert_eq!(
        shown(&note, visual),
        format!("```{python}\n|\n```"),
        "the caret goes to the block's first line"
    );
    assert_eq!(languages(&note, visual), None);
    undo(visual);
    assert_eq!(shown(&note, visual), "```py|\n```", "one Undo step");

    // Arrow keys and Tab work on the full list as on a typed one.
    set(&note, visual, "```|\n```");
    keys(visual, "ctrl-space");
    keys(visual, "down");
    assert_eq!(chosen(&note, visual), all[1]);
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), format!("```{}\n|\n```", all[1]));

    // Escape closes it and leaves Enter to enter the block.
    set(&note, visual, "```|\n```");
    keys(visual, "ctrl-space");
    keys(visual, "escape");
    assert_eq!(languages(&note, visual), None);
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "```\n|\n```");
    // Without the key, Enter enters the block as before.
    set(&note, visual, "```|\n```");
    keys(visual, "enter");
    assert_eq!(shown(&note, visual), "```\n|\n```");
}

#[gpui::test]
fn issue2340_ctrl_space_reopens_a_typed_language_filtered(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "```ru|\n```");
    assert_eq!(languages(&note, visual), Some(every_language("ru")));
    keys(visual, "escape");
    assert_eq!(languages(&note, visual), None);
    keys(visual, "ctrl-space");
    assert_eq!(
        languages(&note, visual),
        Some(every_language("ru")),
        "filtered, not the full list"
    );
    #[cfg(target_os = "macos")]
    {
        set(&note, visual, "```|\n```");
        keys(visual, "alt-escape");
        assert_eq!(languages(&note, visual), Some(every_language("")));
    }
}

#[gpui::test]
fn issue2340_ctrl_space_elsewhere_opens_no_language_list(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for source in [
        "Hello|",
        "a ```|",
        " ```|",
        "~~~|",
        "```rust\ncode|\n```",
        "```rust\ncode\n```|",
        "```rust\n```|\n```",
        "```rust {|\n```",
        "Hello\n```|",
    ] {
        set(&note, visual, source);
        keys(visual, "ctrl-space");
        if source == "Hello\n```|" {
            // Positive control: an opening fence after prose.
            assert_eq!(languages(&note, visual), Some(every_language("")));
            continue;
        }
        assert_eq!(languages(&note, visual), None, "{source}");
        assert_eq!(shown(&note, visual), source, "{source}");
    }
}

#[gpui::test]
fn issue3695_arrows_leave_complete_fence_language_unless_requested(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "BeforeFence\n```cpp|\nFirstCodeLine\n```");
    assert_eq!(
        languages(&note, visual),
        None,
        "a complete fence language does not open the popup unrequested"
    );
    keys(visual, "up");
    assert_eq!(
        shown(&note, visual),
        "Before|Fence\n```cpp\nFirstCodeLine\n```",
        "Up leaves the opening fence line"
    );
    keys(visual, "down");
    assert_eq!(
        shown(&note, visual),
        "BeforeFence\n```cpp|\nFirstCodeLine\n```"
    );
    keys(visual, "down");
    assert_eq!(
        shown(&note, visual),
        "BeforeFence\n```cpp\nFirstC|odeLine\n```",
        "Down leaves the opening fence line"
    );
    keys(visual, "up");
    assert_eq!(
        shown(&note, visual),
        "BeforeFence\n```cpp|\nFirstCodeLine\n```"
    );
    keys(visual, "ctrl-space");
    assert_eq!(
        languages(&note, visual),
        Some(every_language("cpp")),
        "Ctrl+Space still opens the filtered language list"
    );
}

#[gpui::test]
fn providers_share_keyboard_acceptance_and_one_step_undo(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    for (source, expected) in [
        ("Hello :smi|", "Hello 😄|"),
        // #2340: a fence language puts the caret on the block's first line.
        ("```rus|\n\n```", "```rust\n|\n```"),
        ("/tas|", "- [ ] |"),
        ("# Goals\n\n[[#Go|", "# Goals\n\n[[#Goals]]|"),
    ] {
        set(&note, visual, source);
        assert!(offered(&note, visual).is_some(), "{source}");
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), expected);
        undo(visual);
        assert_eq!(shown(&note, visual), source, "one Undo step");
    }
    set(&note, visual, "/tas|");
    keys(visual, "escape");
    assert!(offered(&note, visual).is_none());
    typed(visual, "k");
    assert!(
        offered(&note, visual).is_none(),
        "dismissed until leaving this command"
    );
}

#[gpui::test]
fn typing_a_link_name_offers_notes_and_enter_writes_the_link(cx: &mut TestAppContext) {
    let (note, visual) = open(cx);
    set(&note, visual, "See |");
    assert_eq!(
        offered(&note, visual),
        None,
        "positive control: no `[[` yet"
    );
    typed(visual, "[[");
    // Nothing typed yet: every other note is offered, not this one.
    let all = offered(&note, visual).expect("`[[` opens the list");
    assert_eq!(all.len(), 3);
    assert!(!all.contains(&"note.md".to_owned()));
    typed(visual, "rec");
    assert_eq!(
        offered(&note, visual),
        Some(vec!["Recipes.md".into(), "Projects/Roadmap.md".into()]),
        // The shared fuzzy ranker also matches r/e/c in Projects; the
        // direct title match remains first and is the accepted row.
        "title prefix ranks before a fuzzy folder match"
    );
    // The list is painted under the caret.
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let list = visual
        .debug_bounds("link-complete")
        .expect("the list is painted");
    let caret = note.input.read_with(visual, |i, _| {
        let c = i.cursor();
        i.range_to_bounds(&(c..c)).unwrap()
    });
    assert!(list.top() >= caret.bottom(), "{list:?} below {caret:?}");
    keys(visual, "enter");
    // Brackets may have closed themselves; either way one `]]` closes it.
    assert_eq!(shown(&note, visual), "See [[Recipes]]|");
    assert_eq!(offered(&note, visual), None);
    undo(visual);
    let undone = shown(&note, visual);
    assert!(undone.starts_with("See [[rec|"), "one Undo step: {undone}");

    // Namesakes: the folder tells them apart and is written into the link.
    set(&note, visual, "|");
    typed(visual, "[[road");
    assert_eq!(
        offered(&note, visual),
        Some(vec![
            "Archive/Roadmap.md".into(),
            "Projects/Roadmap.md".into()
        ])
    );
    keys(visual, "down");
    assert_eq!(
        shown(&note, visual).matches('|').count(),
        1,
        "the caret stays"
    );
    keys(visual, "tab");
    assert_eq!(shown(&note, visual), "[[Projects/Roadmap]]|");

    // A click on a row writes that row's link.
    set(&note, visual, "|");
    typed(visual, "[[road");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let row = visual
        .debug_bounds("link-complete-1")
        .expect("the second row is painted");
    visual.simulate_click(row.center(), Modifiers::none());
    visual.run_until_parked();
    assert_eq!(shown(&note, visual), "[[Projects/Roadmap]]|");

    // Escape closes the list for this link: Enter is a new line again.
    set(&note, visual, "|");
    typed(visual, "[[rec");
    assert!(offered(&note, visual).is_some());
    keys(visual, "escape");
    assert_eq!(offered(&note, visual), None);
    typed(visual, "i");
    assert_eq!(offered(&note, visual), None, "stays closed for this link");
    keys(visual, "enter");
    assert!(
        shown(&note, visual).contains("\n"),
        "Enter typed a new line"
    );

    // No match: nothing opens, and typing a new name stays plain.
    set(&note, visual, "|");
    typed(visual, "[[Brand new");
    assert_eq!(offered(&note, visual), None);

    // Up and Down outside the list still move the caret (positive control).
    set(&note, visual, "one\ntw|o");
    keys(visual, "up");
    assert_eq!(shown(&note, visual), "on|e\ntwo");
    assert!(std::fs::read_to_string(note._directory.path().join("vault/note.md")).is_ok());
}
