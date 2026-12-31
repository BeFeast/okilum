//! Outline GPUI Reader tests, moved from `okilum-shell/src/reader_outline.rs`
//! with unchanged names and assertions (#3517).
use gpui::{
    px, size, Entity, EntityInputHandler, Focusable, Modifiers, TestAppContext, VisualTestContext,
};
use gpui_component::input::EditorState;
use okilum_shell::reader_outline_fixture::{self as outline, OutlineReader, STALE_HEADING};
use std::time::Duration;

#[gpui::test]
fn yaml_document_end_preserves_read_contents_and_source(cx: &mut TestAppContext) {
    outline::init(cx, false);
    let fixture = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let body = "# Introduction\n\nEarly body.\n\nWhat is Markdown?\n=================\n\n```markdown\n---\n# Fenced example\n```\n\n# Later section\n";
    for (name, yaml, closing) in [
        ("ordinary.md", "title: CommonMark\n", "---"),
        ("document-end.md", "title: CommonMark\n", "..."),
        ("invalid.md", "broken: [\n", "..."),
        ("unsupported.md", "- sequence\n", "..."),
    ] {
        std::fs::write(
            fixture.path().join(name),
            format!("---\n{yaml}{closing}\n{body}"),
        )
        .unwrap();
    }
    let (reader, visual) = outline::open(
        cx,
        fixture.path().to_owned(),
        "ordinary.md",
        state.path().to_owned(),
        None,
    );
    visual.run_until_parked();
    for (name, valid) in [
        ("ordinary.md", true),
        ("document-end.md", true),
        ("invalid.md", false),
        ("unsupported.md", false),
    ] {
        let source = std::fs::read_to_string(fixture.path().join(name)).unwrap();
        reader.update(visual, |reader| reader.open_note(name));
        visual.run_until_parked();
        reader.update(visual, |reader| {
            let view = reader.view();
            assert_eq!(view.current_rel(), name);
            assert!(view.input().is_none(), "Read is active");
            assert_eq!(view.note_source(), body);
            assert_eq!(view.note_canonical_source(), Some(source.as_str()));
            assert_eq!(
                view.visible_outline(),
                ["Introduction", "What is Markdown?", "Later section"]
            );
            let (properties_ok, properties) = view.properties();
            assert_eq!(properties_ok, valid, "{name}: {properties}");
            assert_eq!(view.content_scroll_item(), 0);
            reader.toggle_source();
        });
        visual.run_until_parked();
        reader.update(visual, |reader| {
            let view = reader.view();
            let input = view.input().expect("Source is active");
            assert_eq!(input.read(view.cx()).value().as_ref(), source);
            reader.toggle_source();
        });
        visual.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(fixture.path().join(name)).unwrap(),
            source
        );
    }
}

fn edit_and_save_refresh_outline(cx: &mut TestAppContext, live: bool) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("note.md");
    let original = (0..20)
        .map(|index| format!("## Heading {index}\n\nBody\n\n"))
        .collect::<String>();
    std::fs::write(&path, &original).unwrap();
    outline::init(cx, false);
    let (reader, visual) = outline::open(
        cx,
        root.clone(),
        "note.md",
        fixture.path().join("state"),
        Some(fixture.path().join("index")),
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    settle(visual);
    reader.update(visual, |reader| {
        assert_eq!(
            reader.view().saved_outline().len(),
            20,
            "loaded note positive control"
        );
        reader.open_backlinks();
        reader.notify();
        if live {
            reader.open_live_preview();
        } else {
            reader.toggle_source();
        }
    });
    settle(visual);
    let draft = format!("## QA heading\n\n{original}");
    reader.update(visual, |reader| reader.set_draft(&draft));
    visual.executor().advance_clock(Duration::from_millis(100));
    settle(visual);
    reader.update(visual, |reader| {
        let view = reader.view();
        assert_eq!(view.visible_outline().len(), 21);
        assert_eq!(view.visible_outline()[0], "QA heading");
        assert_eq!(view.outline_rows(), 21);
        assert!(reader.save_source(), "explicit save succeeds");
        let view = reader.view();
        assert!(view.input().is_some(), "Source remains open");
        assert_eq!(view.visible_outline()[0], "QA heading");
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), draft);
    settle(visual);
    let row = visual
        .debug_bounds("reader-outline-row-0")
        .expect("new heading is drawn");
    visual.simulate_click(row.center(), Modifiers::default());
    settle(visual);
    reader.read(visual, |view| {
        assert!(view.link_notice().is_none());
        let input = view.input().unwrap();
        assert_eq!(input.read(view.cx()).cursor_position().line, 0);
        assert_eq!(view.current_section(), Some(0));
    });
}

#[gpui::test]
fn source_edit_and_save_refresh_outline_without_leaving_source(cx: &mut TestAppContext) {
    edit_and_save_refresh_outline(cx, false);
}

#[gpui::test]
fn live_edit_and_save_refresh_outline_without_leaving_live(cx: &mut TestAppContext) {
    edit_and_save_refresh_outline(cx, true);
}

struct MountedDraft {
    reader: OutlineReader,
    input: Entity<EditorState>,
    file: std::path::PathBuf,
    original: String,
    _directory: tempfile::TempDir,
}

fn mount_draft(cx: &mut TestAppContext, live: bool) -> (MountedDraft, &mut VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let original = format!(
        "# Existing\r\n\r\n{}## Tail 🎯\r\n\r\n{}",
        "Body Ω paragraph.\r\n\r\n".repeat(80),
        "After target Ω paragraph.\r\n\r\n".repeat(80)
    );
    let file = root.join("note.md");
    std::fs::write(&file, &original).unwrap();
    outline::init(cx, true);
    let (reader, visual) = outline::open(
        cx,
        root,
        "note.md",
        directory.path().join("state"),
        Some(directory.path().join("index")),
    );
    visual.simulate_resize(size(px(1400.), px(760.)));
    settle(visual);
    reader.update(visual, |reader| {
        reader.open_backlinks();
        if live {
            reader.open_live_preview();
        } else {
            reader.toggle_source();
        }
        reader.notify();
    });
    settle(visual);
    let input = reader.update(visual, |reader| {
        assert_eq!(
            reader.view().live_preview_shown(),
            live,
            "requested surface mounted"
        );
        let input = reader.view().input().unwrap();
        let (window, cx) = reader.window_and_cx();
        input.update(cx, |input, cx| input.set_selected_range(0..0, cx));
        input.read(cx).focus_handle(cx).focus(window, cx);
        input
    });
    (
        MountedDraft {
            reader,
            input,
            file,
            original,
            _directory: directory,
        },
        visual,
    )
}

fn assert_draft(
    fixture: &MountedDraft,
    visual: &mut VisualTestContext,
    source: &str,
    headings: &[&str],
) {
    fixture.reader.read(visual, |view| {
        assert_eq!(fixture.input.read(view.cx()).value().as_ref(), source);
        assert_eq!(view.draft_source(), source, "exact accepted input snapshot");
        assert!(!view.draft_pending());
        assert!(!view.draft_worker_running(), "worker completed");
        assert_eq!(view.visible_outline(), headings);
        assert_eq!(view.outline_rows(), headings.len());
        assert_eq!(
            view.saved_outline().len(),
            2,
            "saved Reader inventory remains distinct"
        );
    });
    assert_eq!(
        std::fs::read_to_string(&fixture.file).unwrap(),
        fixture.original,
        "outline refresh does not require a save or an autosave clock advance"
    );
}

fn click_draft_tail(fixture: &MountedDraft, visual: &mut VisualTestContext) {
    let (index, line) = fixture.reader.read(visual, |view| {
        let headings = view.visible_outline();
        let index = headings.len() - 1;
        assert_eq!(headings[index], "Tail 🎯");
        let line = view
            .draft_source()
            .lines()
            .position(|line| line == "## Tail 🎯")
            .expect("expected an authored Tail heading") as u32;
        (index, line)
    });
    let selector = match index {
        1 => "reader-outline-row-1",
        2 => "reader-outline-row-2",
        3 => "reader-outline-row-3",
        _ => panic!("unexpected fixture heading index {index}"),
    };
    let row = visual
        .debug_bounds(selector)
        .expect("current draft heading row is painted");
    visual.simulate_click(row.center(), Modifiers::default());
    settle(visual);
    fixture.reader.read(visual, |view| {
        let input = fixture.input.read(view.cx());
        assert_eq!(input.cursor_position().line, line);
        assert_eq!(view.editor_top_visible_line(), Some(line as usize));
        assert!(
            view.editor_scroll_offset().unwrap().y < px(-100.),
            "visible editor actually scrolled"
        );
        assert_eq!(view.current_section(), Some(index));
        assert!(view.link_notice().is_none());
        assert_eq!(
            view.content_scroll_item(),
            0,
            "hidden saved Reader is not the click destination"
        );
    });
}

fn draft_edit_click_undo_redo(cx: &mut TestAppContext, live: bool) {
    let (fixture, visual) = mount_draft(cx, live);
    assert_draft(
        &fixture,
        visual,
        &fixture.original,
        &["Existing", "Tail 🎯"],
    );
    let edited = format!("## Draft Ω\r\n\r\n{}", fixture.original);
    // One text-input transaction: simulate_input splits its string into
    // individual keystrokes, whose undo grouping is a separate contract.
    fixture.input.update_in(visual, |input, window, cx| {
        input.replace_text_in_range(Some(0..0), "## Draft Ω\r\n\r\n", window, cx);
    });
    visual.executor().advance_clock(Duration::from_millis(100));
    settle(visual);
    assert_draft(
        &fixture,
        visual,
        &edited,
        &["Draft Ω", "Existing", "Tail 🎯"],
    );
    click_draft_tail(&fixture, visual);
    visual.dispatch_action(gpui_component::input::Undo);
    visual.executor().advance_clock(Duration::from_millis(100));
    settle(visual);
    assert_draft(
        &fixture,
        visual,
        &fixture.original,
        &["Existing", "Tail 🎯"],
    );
    click_draft_tail(&fixture, visual);
    visual.dispatch_action(gpui_component::input::Redo);
    visual.executor().advance_clock(Duration::from_millis(100));
    settle(visual);
    assert_draft(
        &fixture,
        visual,
        &edited,
        &["Draft Ω", "Existing", "Tail 🎯"],
    );
    click_draft_tail(&fixture, visual);
}

#[gpui::test]
fn draft_1320_source_refresh_click_undo_redo(cx: &mut TestAppContext) {
    draft_edit_click_undo_redo(cx, false);
}

#[gpui::test]
fn draft_1320_live_refresh_click_undo_redo(cx: &mut TestAppContext) {
    draft_edit_click_undo_redo(cx, true);
}

fn draft_coalescing_and_stale_rows(cx: &mut TestAppContext, live: bool) {
    let (fixture, visual) = mount_draft(cx, live);
    let intermediate = format!("## Intermediate\r\n\r\n{}", fixture.original);
    let (mut first_reached, first_release) = outline::hold_publication(&intermediate);
    visual.simulate_input("## Intermediate\r\n\r\n");
    visual.executor().advance_clock(Duration::from_millis(100));
    settle(visual);
    assert_eq!(
        first_reached.try_recv().unwrap(),
        Some(()),
        "positive control: real parser completed and publication is held"
    );
    let selected = fixture
        .input
        .read_with(visual, |input, _| input.selected_range());
    let stale_row = visual
        .debug_bounds("reader-outline-row-1")
        .expect("previous snapshot row remains painted while refreshing");
    visual.simulate_click(stale_row.center(), Modifiers::default());
    settle(visual);
    fixture.reader.read(visual, |view| {
        assert_eq!(view.link_notice(), Some(STALE_HEADING));
        assert_eq!(
            fixture.input.read(view.cx()).selected_range(),
            selected,
            "stale painted row cannot move the caret"
        );
    });
    fixture
        .input
        .update(visual, |input, cx| input.set_selected_range(0..0, cx));
    visual.simulate_input("# Latest\r\n\r\n");
    let latest = format!("# Latest\r\n\r\n{intermediate}");
    let (mut latest_reached, latest_release) = outline::hold_publication(&latest);
    first_release.send(()).unwrap();
    settle(visual);
    assert_eq!(
        latest_reached.try_recv().unwrap(),
        Some(()),
        "coalesced worker parsed the latest input after rejecting the held result"
    );
    fixture.reader.read(visual, |view| {
        assert_eq!(
            view.draft_source(),
            fixture.original,
            "obsolete parser result was never installed before the latest publication"
        );
        assert!(view.draft_pending());
        assert!(view.draft_worker_running());
        assert_eq!(view.visible_outline().len(), 2);
    });
    latest_release.send(()).unwrap();
    settle(visual);
    assert_draft(
        &fixture,
        visual,
        &latest,
        &["Latest", "Intermediate", "Existing", "Tail 🎯"],
    );
    // Queue a valid landing, then move the caret before that task runs.
    // The deferred handoff must not reclaim the user's newer selection.
    fixture.reader.update(visual, |reader| {
        let last = reader.view().visible_outline().len() - 1;
        assert_ne!(
            fixture.input.read(reader.view().cx()).selected_range(),
            0..0,
            "positive control: the user's new caret differs from the captured selection"
        );
        reader.open_outline_heading(last);
        let (_, cx) = reader.window_and_cx();
        fixture
            .input
            .update(cx, |input, cx| input.set_selected_range(0..0, cx));
    });
    settle(visual);
    fixture
        .input
        .read_with(visual, |input, _| assert_eq!(input.selected_range(), 0..0));
    click_draft_tail(&fixture, visual);
}

#[gpui::test]
fn draft_1320_source_coalesces_and_rejects_stale_rows(cx: &mut TestAppContext) {
    draft_coalescing_and_stale_rows(cx, false);
}

#[gpui::test]
fn draft_1320_live_coalesces_and_rejects_stale_rows(cx: &mut TestAppContext) {
    draft_coalescing_and_stale_rows(cx, true);
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Read,
    Source,
    Live,
}

fn settle(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    // Deliver the finite layout handoff just as a native display does.
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        visual.run_until_parked();
    }
}

fn click_heading(cx: &mut TestAppContext, mode: Mode) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let original = format!(
        "---\r\ntitle: Synthetic Ω\r\n---\r\n# Top\r\n\r\n{}Цель 🎯\r\n-------\r\n\r\n{}## End\r\n\r\n{}",
        "A paragraph before the target.\r\n\r\n".repeat(80),
        "A paragraph after the target.\r\n\r\n".repeat(80),
        "Ending paragraph.\r\n\r\n".repeat(30)
    );
    let path = root.join("note.md");
    std::fs::write(&path, &original).unwrap();
    let target_offset = original.find("Цель 🎯").unwrap();
    let target_line = original[..target_offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count() as u32;
    outline::init(cx, true);
    let (reader, visual) = outline::open(
        cx,
        root.clone(),
        "note.md",
        fixture.path().join("state"),
        Some(fixture.path().join("index")),
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    settle(visual);
    let target_block = reader.update(visual, |reader| {
        let saved = reader.view().saved_outline();
        assert_eq!(saved.len(), 3, "outline inventory positive control");
        assert_eq!(saved[1].0, "Цель 🎯");
        reader.open_backlinks();
        match mode {
            Mode::Read => {}
            Mode::Source => reader.toggle_source(),
            Mode::Live => reader.open_live_preview(),
        }
        reader.notify();
        saved[1].1
    });
    settle(visual);
    let input = reader.read(visual, |view| view.input());
    reader.read(visual, |view| {
        assert_eq!(
            input.is_some(),
            !matches!(mode, Mode::Read),
            "positive control: requested editing mode opened"
        );
        assert_eq!(
            view.live_preview_shown(),
            matches!(mode, Mode::Live),
            "positive control: actual Live Preview state"
        );
    });
    if let Some(input) = &input {
        reader.update(visual, |reader| reader.place_caret(0));
        settle(visual);
        reader.read(visual, |view| {
            let input = input.read(view.cx());
            assert_eq!(input.cursor_position().line, 0);
            assert!(
                view.editor_scroll_offset().unwrap().y >= px(-1.),
                "positive control: editor starts at the top"
            );
        });
    }
    let row = visual
        .debug_bounds("reader-outline-row-1")
        .expect("real outline row is drawn");
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    settle(visual);
    reader.update(visual, |reader| {
        let view = reader.view();
        assert_eq!(view.current_rel(), "note.md");
        assert!(
            view.link_notice().is_none(),
            "{mode:?}: {:?}",
            view.link_notice()
        );
        if let Some(input) = &input {
            let cx = view.cx();
            let input = input.read(cx);
            assert_eq!(
                input.cursor_position().line,
                target_line,
                "{mode:?}: authored CRLF/frontmatter heading line"
            );
            assert_eq!(input.cursor_position().character, 0);
            assert!(
                view.editor_scroll_offset().unwrap().y < px(-100.),
                "{mode:?}: visible editor must actually scroll"
            );
            assert_eq!(
                view.editor_top_visible_line(),
                Some(target_line as usize),
                "{mode:?}: heading reaches the top of the visible editor"
            );
            assert!(input.focus_handle(cx).is_focused(reader.window()));
            assert_eq!(input.value().as_ref(), original);
            assert_eq!(
                view.content_scroll_item(),
                0,
                "{mode:?}: the hidden Reader is not the navigation target"
            );
        } else {
            assert_eq!(
                view.content_scroll_item(),
                target_block,
                "Read retains its block landing"
            );
            assert!(view.input().is_none());
        }
    });
    if let Some(input) = &input {
        // Both jobs begin only after this update returns. The older result
        // must not win even if background completion order changes.
        reader.update(visual, |reader| {
            reader.open_outline_heading(0);
            reader.open_outline_heading(2);
        });
        settle(visual);
        let end_line = original[..original.find("## End").unwrap()]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        reader.read(visual, |view| {
            let input = input.read(view.cx());
            assert_eq!(input.cursor_position().line as usize, end_line);
            assert_eq!(view.editor_top_visible_line(), Some(end_line));
        });
        // A user caret move while parsing is pending cancels the landing.
        reader.update(visual, |reader| {
            reader.open_outline_heading(1);
            reader.place_caret(0);
        });
        settle(visual);
        reader.read(visual, |view| {
            let input = input.read(view.cx());
            assert_eq!(input.cursor_position().line, 0);
            assert_eq!(view.editor_top_visible_line(), Some(0));
            assert_eq!(input.value().as_ref(), original);
        });
    }
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        original,
        "navigation does not edit the note"
    );
}

#[gpui::test]
fn outline_pointer_click_scrolls_source_and_places_caret(cx: &mut TestAppContext) {
    click_heading(cx, Mode::Source);
}
#[gpui::test]
fn outline_pointer_click_scrolls_live_preview_and_places_caret(cx: &mut TestAppContext) {
    click_heading(cx, Mode::Live);
}
#[gpui::test]
fn outline_pointer_click_preserves_read_navigation(cx: &mut TestAppContext) {
    click_heading(cx, Mode::Read);
}

/// An «On this page» jump on a note that is already prepared moves the list
/// at the click, before the 50 ms landing poll could run, so the frame drawn
/// for the click shows the heading on top. On the poll alone the landing
/// raced paint: a large-note probe run saw the previous jump's block for all
/// of its 8 frames (#4052). No clock is advanced here, so only an immediate
/// landing passes.
#[gpui::test]
fn outline_jump_on_a_prepared_note_lands_before_any_timer(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let original = format!(
        "# Top\n\n{}## Middle\n\n{}## End\n\n{}",
        "A paragraph before the middle.\n\n".repeat(80),
        "A paragraph before the end.\n\n".repeat(80),
        "Ending paragraph.\n\n".repeat(30)
    );
    std::fs::write(root.join("note.md"), &original).unwrap();
    outline::init(cx, true);
    let (reader, visual) = outline::open(
        cx,
        root.clone(),
        "note.md",
        fixture.path().join("state"),
        Some(fixture.path().join("index")),
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    settle(visual);
    let targets: Vec<usize> = reader.update(visual, |reader| {
        let saved = reader.view().saved_outline();
        assert_eq!(saved.len(), 3, "outline inventory positive control");
        assert_eq!(reader.view().content_scroll_item(), 0, "starts at the top");
        saved.iter().map(|(_, block)| *block).collect()
    });
    assert!(
        targets[1] > 0 && targets[2] > targets[1],
        "far, distinct targets: {targets:?}"
    );
    // Far jumps in both directions, as the large-note probe makes them.
    for index in [1, 2, 0, 2, 1] {
        reader.update(visual, |reader| reader.open_outline_heading(index));
        reader.read(visual, |view| {
            assert_eq!(
                view.content_scroll_item(),
                targets[index],
                "row {index} lands at the click, without a timer"
            );
        });
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        reader.read(visual, |view| {
            assert_eq!(
                view.content_scroll_item(),
                targets[index],
                "row {index} is on top in the frame drawn for the click"
            );
        });
    }
    // The poll a landing used to need finds nothing left to move.
    visual.executor().advance_clock(Duration::from_millis(300));
    settle(visual);
    reader.read(visual, |view| {
        assert_eq!(view.content_scroll_item(), targets[1]);
        assert!(view.link_notice().is_none(), "{:?}", view.link_notice());
    });
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        original,
        "navigation does not edit the note"
    );
}

#[gpui::test]
fn auto_hidden_outline_notifies_right_panel_on_heading_rename(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let original = "# Alpha\n\nBody paragraph.\n\n## Beta\n\nSecond paragraph.\n";
    std::fs::write(root.join("note.md"), original).unwrap();
    outline::init(cx, false);
    let (reader, visual) = outline::open(
        cx,
        root,
        "note.md",
        fixture.path().join("state"),
        Some(fixture.path().join("index")),
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    settle(visual);
    let ui_state = fixture.path().join("ui-state.json");
    let notifies = Arc::new(AtomicUsize::new(0));
    let _sub = reader.update(visual, |reader| {
        reader.toggle_source();
        reader.reveal_auto_hidden_outline(&ui_state);
        reader.notify();
        reader.observe_right_panel_notifies(notifies.clone())
    });
    settle(visual);
    reader.read(visual, |view| {
        assert!(
            view.right_panel_revealed(),
            "auto-hidden right panel must be revealed"
        );
        assert_eq!(view.visible_outline(), ["Alpha", "Beta"]);
    });
    assert!(
        visual.debug_bounds("reader-outline-row-0").is_some(),
        "revealed auto-hidden outline row must be painted"
    );

    notifies.store(0, Ordering::Relaxed);
    let renamed = "# Alpha renamed\n\nBody paragraph.\n\n## Beta\n\nSecond paragraph.\n";
    reader.update(visual, |reader| reader.set_draft(renamed));
    settle(visual);
    assert_eq!(
        notifies.load(Ordering::Relaxed),
        0,
        "heading edit must not notify side_panels[1] on the hot typing frame before debounce"
    );
    visual.executor().advance_clock(Duration::from_millis(100));
    settle(visual);

    reader.read(visual, |view| {
        assert!(
            view.right_panel_revealed(),
            "auto-hidden right panel stays revealed during heading rename"
        );
        assert_eq!(view.visible_outline(), ["Alpha renamed", "Beta"]);
    });
    assert!(
        notifies.load(Ordering::Relaxed) >= 1,
        "renaming a heading in place while the auto-hidden right panel is revealed must notify side_panels[1]"
    );
}
