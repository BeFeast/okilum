//! A jump to a heading is on screen as soon as the work for it is done, for
//! every order of the background tasks (#4250).
use gpui::{TestAppContext, VisualTestContext};
use okilum_shell::reader_editor_live_preview_fixture::{self as harness, LivePreviewReader, Opts};
use std::time::Duration;

/// Lets all tasks finish, without a timer or an input event that would draw
/// another frame, and checks what the last frame shows.
#[track_caller]
fn shows(reader: &LivePreviewReader, visual: &mut VisualTestContext, line: usize, after: &str) {
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_shown(), "{after}: Live Preview stays");
        assert_eq!(r.editing_top_visible_line(cx), Some(line), "{after}");
        assert!(r.link_notice().is_none(), "{after}: {:?}", r.link_notice());
    });
}

// Without the fix the outline or Back fails for every seed, and the link for some.
#[gpui::test(iterations = 8, seeds(13, 25, 37, 48, 56))]
fn issue4250_heading_jumps_are_drawn(cx: &mut TestAppContext) {
    let part = "Public **documentation** paragraph.\n\n".repeat(400);
    let note = format!("# Start\n\n{part}## First\n\n{part}## Second\n\n{part}");
    let line = |heading: &str| {
        let before = &note[..note.find(heading).unwrap()];
        before.bytes().filter(|byte| *byte == b'\n').count()
    };
    let (first, second) = (line("## First"), line("## Second"));
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), &note).unwrap();
    std::fs::write(root.join("target.md"), "# Other\n").unwrap();
    let (reader, visual) = LivePreviewReader::open(
        Opts {
            vault: Some(root.clone()),
            open_path: Some(root.join("note.md")),
            index_dir: Some(directory.path().join("index")),
            session_directory: Some(directory.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();

    reader.update_in(visual, |r, window| {
        r.toggle_live_preview(window);
        r.open_note_at("note.md", Some("First"), window);
    });
    shows(&reader, visual, first, "link to a heading");

    // Back returns to the place the hidden Reader keeps, set on a 50 ms timer.
    visual.executor().advance_clock(Duration::from_millis(51));
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.open_note("target.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), "target.md"));
    reader.update_in(visual, |r, window| r.history_move(-1, window));
    shows(&reader, visual, first, "Back");

    reader.update_in(visual, |r, window| r.open_outline_heading("Second", window));
    shows(&reader, visual, second, "outline");
}
