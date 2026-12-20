use ::core::prelude::v1::test;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use okilum_shell::reader_open_fixture::{Switcher, HOLD_DELAY};
use std::{sync::Arc, time::Duration};

fn notes(paths: &[&str]) -> Vec<okilum_core::vault::Note> {
    paths
        .iter()
        .map(|path| okilum_core::vault::Note {
            path: (*path).into(),
            title: (*path).into(),
        })
        .collect()
}

#[test]
fn frozen_mru_wraps_both_ways_and_commits_once() {
    let mut s = Switcher::default();
    for path in ["B.md", "A.md", "B.md", "C.md"] {
        s.remember(path);
    }
    s.begin_history("C.md");
    s.step(1);
    assert_eq!(s.selected(), "B.md");
    s.step(1);
    assert_eq!(s.selected(), "A.md");
    s.step(1);
    assert_eq!(s.selected(), "C.md");
    s.step(-1);
    assert_eq!(s.take().unwrap(), "A.md");
    assert!(s.take().is_none());
}

#[test]
fn cancellation_never_navigates() {
    let mut s = Switcher::default();
    s.begin(&["A.md", "B.md"], "A.md");
    s.step(1);
    s.cancel();
    assert!(s.take().is_none());
}

#[test]
fn gallery_never_commits_through_mru_control_release() {
    let mut switcher = Switcher::with_gallery();
    assert!(switcher.open());
    switcher.step(1);
    assert!(switcher.take().is_none());
    switcher.cancel();
    assert!(!switcher.open());
}

#[gpui::test]
fn gallery_search_inventory_rename_accept_and_reopen_use_one_cached_view(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = crate::reader_temp::directory(cx);
    let root = fixture.join("vault");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    std::fs::write(root.join("A.md"), "# Root").unwrap();
    std::fs::write(root.join("nested/A.md"), "# Nested").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("A.md".into()),
            index_dir: Some(fixture.join("index")),
            session_directory: Some(fixture.join("state")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let cached = reader.update_visual(visual, |reader| {
        reader.set_recent(vec![("A.md".into(), 0), ("nested/A.md".into(), 0)]);
        reader.set_inventory(Some(Arc::new(notes(&["A.md", "nested/A.md"]))));
        reader.toggle_recent_gallery();
        reader.gallery_view()
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("recent-gallery-overlay").is_some(),
        "positive control: real overlay is mounted"
    );
    visual.simulate_input("A");
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    cached.read_with(visual, |gallery, _| {
        assert_eq!(gallery.selected_path(), Some("nested/A.md"))
    });
    // Control release belongs to MRU only, never to this focused overlay.
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(reader.gallery_open());
        assert_eq!(reader.current_rel(), "A.md");
    });
    // Publish an accepted inventory with a deleted neighbour. The Reader's
    // own notification observer must preserve the selected exact path.
    reader.update_visual(visual, |reader| {
        reader.set_inventory(Some(Arc::new(notes(&["nested/A.md"]))));
        reader.notify();
    });
    visual.run_until_parked();
    cached.read_with(visual, |gallery, _| {
        assert_eq!(gallery.selected_path(), Some("nested/A.md"))
    });
    std::fs::rename(root.join("nested/A.md"), root.join("nested/renamed.md")).unwrap();
    reader.update_visual(visual, |reader| {
        // Clearing search permits the renamed filename to remain visible.
        reader.clear_gallery_search(&cached);
        reader.set_recent(vec![("nested/renamed.md".into(), 0)]);
        reader.set_inventory(Some(Arc::new(notes(&["nested/renamed.md"]))));
        reader
            .refresh_recent_gallery_renames(&[("nested/A.md".into(), "nested/renamed.md".into())]);
        reader.notify();
    });
    visual.run_until_parked();
    cached.read_with(visual, |gallery, _| {
        assert_eq!(gallery.selected_path(), Some("nested/renamed.md"))
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert_eq!(reader.current_rel(), "nested/renamed.md");
        assert!(!reader.gallery_open());
    });
    reader.update_visual(visual, |reader| {
        reader.toggle_recent_gallery();
        assert_eq!(reader.gallery_view(), cached);
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| assert!(!reader.switcher_open()));
    assert!(visual.debug_bounds("recent-gallery-overlay").is_none());
}

#[gpui::test]
fn native_release_and_escape_route_from_reader_and_editor(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = crate::reader_temp::directory(cx);
    let root = fixture.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("A.md"), "Alpha").unwrap();
    std::fs::write(root.join("B.md"), "Beta").unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("A.md".into()),
            index_dir: Some(fixture.join("index")),
            session_directory: Some(fixture.join("state")),
            panel_settings_override: Some(fixture.join("panels.json")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.open_note("B.md");
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.open_note("A.md");
    });
    visual.run_until_parked();
    reader.update_visual(visual, |r| {
        r.focus_reader();
        r.activate_window();
    });
    visual.run_until_parked();
    // Escape must work with the physical Control/Shift modifiers held.
    for escape in ["ctrl-escape", "ctrl-shift-escape"] {
        visual.simulate_keystrokes("ctrl-tab");
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.switcher_open()));
        visual.simulate_keystrokes(escape);
        visual.run_until_parked();
        assert!(visual.debug_bounds("recent-switcher").is_none());
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), "A.md"));
    }
    visual.simulate_event(gpui::ModifiersChangedEvent {
        modifiers: gpui::Modifiers {
            control: true,
            ..Default::default()
        },
        ..Default::default()
    });
    visual.simulate_keystrokes("ctrl-tab");
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-switcher").is_none());
    visual.executor().advance_clock(HOLD_DELAY);
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-switcher").is_some());
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), "A.md"));
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), "B.md"));
    let previous_input = reader.update_visual(visual, |r| {
        r.toggle_source();
        r.view().editing_input().unwrap()
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-tab");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.switcher_open()));
    visual.simulate_keystrokes("ctrl-escape");
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), "B.md");
        assert!(r.editing());
    });
    // Wayland can clear Control while the window still reports active,
    // then deliver deactivation. No navigation may happen in between.
    visual.simulate_keystrokes("ctrl-tab");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.switcher_open()));
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), "B.md"));
    visual.deactivate_window();
    visual.run_until_parked();
    reader.update_visual(visual, |r| r.activate_window());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(
            r.current_rel(),
            "B.md",
            "focus loss cancels the queued release"
        );
        assert!(!r.switcher_open());
    });
    // A compositor may deliver the release only after the window returns.
    reader.update_visual(visual, |r| r.activate_window());
    visual.run_until_parked();
    visual.simulate_keystrokes("ctrl-tab");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.switcher_open()));
    visual.deactivate_window();
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(!r.switcher_open()));
    reader.update_visual(visual, |r| r.activate_window());
    visual.run_until_parked();
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert_eq!(r.current_rel(), "B.md"));
    visual.simulate_keystrokes("ctrl-tab");
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    let current_input = reader.read_with(visual, |r, cx| {
        assert_eq!(r.current_rel(), "A.md", "real release accepted the target");
        let editing = r
            .editing_input()
            .expect("file selection restored the chosen editor");
        assert_ne!(editing, previous_input, "the target owns a new editor");
        assert_eq!(r.selected_file(), "A.md", "actual selected editor path");
        assert!(
            !r.source_live_preview(),
            "the chosen Source mode was retained"
        );
        assert_eq!(editing.read(cx).value().as_ref(), "Alpha");
        editing
    });
    visual.simulate_input("mine");
    visual.run_until_parked();
    let dirty_source = reader.read_with(visual, |r, cx| {
        let editing = r.editing_input().unwrap();
        assert_eq!(editing, current_input);
        let source = editing.read(cx).value().to_string();
        assert!(
            source.contains("mine") && source != "Alpha",
            "real keystrokes reached the editor"
        );
        assert!(
            r.source_is_dirty(),
            "real edited buffer is dirty before external change"
        );
        source
    });
    std::fs::write(root.join("A.md"), "external").unwrap();
    visual.simulate_keystrokes("ctrl-tab");
    visual.simulate_event(gpui::ModifiersChangedEvent::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(100));
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert_eq!(
            r.current_rel(),
            "A.md",
            "external conflict refuses real navigation"
        );
        let editing = r.editing_input().unwrap();
        assert_eq!(editing, current_input, "refusal keeps the owned editor");
        assert!(
            r.link_notice_ref()
                .is_some_and(|notice| notice.starts_with("This file changed outside Okilum.")),
            "actual save reports the external conflict"
        );
        assert_eq!(editing.read(cx).value().as_ref(), dirty_source);
    });
    assert_eq!(
        std::fs::read_to_string(root.join("A.md")).unwrap(),
        "external"
    );
}
