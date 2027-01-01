//! Live Preview editor integration tests (#4073, epic #3241).
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use gpui_component::{ActiveTheme as _, Theme};
use okilum_shell::reader_editor_live_preview_fixture::{
    self as harness, brand, reader_fonts, CachedProvider, LivePreviewReader, Opts,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_editor::projection::{
    ActiveSource, ProjectionProvider as _, SourceByte, SourceProjection, SourceSnapshot,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

macro_rules! diagnostic_println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

macro_rules! diagnostic_error {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

pub(super) mod viewport {
    use gpui::{Bounds, Pixels, Point, VisualTestContext};
    use okilum_shell::reader_editor_live_preview_fixture::LivePreviewReader;
    use std::ops::Range;

    pub fn range_to_bounds(
        reader: &LivePreviewReader,
        visual: &VisualTestContext,
        range: &Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        reader.read_with(visual, |r, cx| r.editing_range_to_bounds(range, cx))
    }

    pub fn scroll_offset(reader: &LivePreviewReader, visual: &VisualTestContext) -> Point<Pixels> {
        reader.read_with(visual, |r, cx| r.editing_scroll_offset(cx))
    }

    pub fn set_scroll_offset(
        reader: &LivePreviewReader,
        visual: &mut VisualTestContext,
        offset: Point<Pixels>,
    ) {
        reader.update(visual, |r| r.editing_set_scroll_offset(offset));
    }

    pub fn input_bounds(reader: &LivePreviewReader, visual: &VisualTestContext) -> Bounds<Pixels> {
        reader.read_with(visual, |r, cx| r.editing_input_bounds(cx))
    }

    pub fn visible_row_range(
        reader: &LivePreviewReader,
        visual: &VisualTestContext,
    ) -> Option<Range<usize>> {
        reader.read_with(visual, |r, cx| r.editing_visible_row_range(cx))
    }

    pub fn scroll_line_to_top(
        reader: &LivePreviewReader,
        visual: &mut VisualTestContext,
        line: usize,
    ) {
        reader.update(visual, |r| r.editing_scroll_line_to_top(line));
    }
}

#[gpui::test]
fn issue3147_live_preview_headings_use_the_reader_heading_colour(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        for mode in [
            gpui_component::ThemeMode::Light,
            gpui_component::ThemeMode::Dark,
        ] {
            Theme::change(mode, None, cx);
            brand::apply_theme(cx);
            let heading = brand::reader_palette(cx).heading;
            assert_ne!(heading, brand::palette(cx).text, "headings are coloured");
            let colors = harness::projection_colors(cx);
            assert!((1..=6).all(|level| colors.heading(level) == heading));
        }
    });
}

#[gpui::test]
fn issue3153_live_preview_heading_levels_match_the_reader(cx: &mut TestAppContext) {
    cx.update(|cx| {
        harness::test_init(cx);
        cx.set_global(brand::ThemeChoice(brand::ThemeId::Obsidianite));
        for mode in [
            gpui_component::ThemeMode::Light,
            gpui_component::ThemeMode::Dark,
        ] {
            Theme::change(mode, None, cx);
            brand::apply_theme(cx);
            // The Reader takes the same palette (brand.rs
            // selected_theme_drives_palette_and_native_tokens).
            let reader = brand::reader_palette(cx).headings;
            let colors = harness::projection_colors(cx);
            for level in 1..=6u8 {
                assert_eq!(
                    colors.heading(level),
                    reader[usize::from(level) - 1],
                    "H{level}"
                );
            }
            assert_ne!(
                colors.heading(1),
                colors.heading(2),
                "Obsidianite H1 differs"
            );
        }
    });
}

#[test]
fn latency_fence_fixture_forces_raw_tail_after_local_remap_refuses() {
    use okilum_core::{
        source_classifier::{classify, RetainedPresentation},
        source_projection::Snapshot,
    };
    let source = include_str!("../../../../../scripts/perf/editor/raw-tail-60k.md");
    assert_eq!(source.len(), 60 * 1024);
    let original = Snapshot::new("raw-tail-latency", 1, source);
    let retained = RetainedPresentation::new(&classify(&original));
    let edited = Snapshot::new("raw-tail-latency", 2, format!("{source}\n"));
    assert!(
        retained.remap(&edited).is_none(),
        "the latency workload must exercise the fallback, not a local remap"
    );
    assert!(
        retained.remap_raw_tail(&edited).is_some(),
        "Enter at EOF inside this unclosed fence must run remap_raw_tail"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[gpui::test]
fn latency_diagnostics_require_opt_in_and_trace(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("notes");
    let state = fixture.path().join("state");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("Note.md"), "# Note\n\nBody\n").unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
        harness::install_ui_state(&state, cx);
        harness::set_test_session_directory(fixture.path().join("history"), cx);
    });
    let (reader, visual) = LivePreviewReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some("Note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| {
        reader.toggle_source(window);
        reader.set_diagnostics_trace(None);
        reader.install_editor_latency_diagnostics(true, window);
        assert!(!reader.has_latency_subscriptions());
        reader.set_diagnostics_trace(Some((state.clone(), vault.clone())));
        reader.install_editor_latency_diagnostics(false, window);
        assert!(!reader.has_latency_subscriptions());
    });
    visual.simulate_keystrokes("x");
    visual.run_until_parked();
    assert!(
        !std::fs::read_to_string(state.join("reader-diagnostic.log"))
            .unwrap_or_default()
            .contains("editor_latency_frame")
    );
    reader.update_in(visual, |reader, window| {
        reader.install_editor_latency_diagnostics(true, window);
        assert!(reader.has_latency_subscriptions());
    });
    visual.simulate_keystrokes("y");
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
    // Diagnostics are asynchronous; wait only for the writer, outside the
    // measured path. A positive control proves the disabled assertion above.
    let log = state.join("reader-diagnostic.log");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let events: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        if events.iter().any(|event| {
            event["phase"] == "editor_latency_frame"
                && event["details"]["purpose"] == "edit"
                && event["details"]["outcome"] == "painted"
        }) {
            let measured = events
                .iter()
                .find(|event| {
                    event["phase"] == "editor_latency_frame"
                        && event["details"]["purpose"] == "edit"
                        && event["details"]["outcome"] == "painted"
                })
                .unwrap();
            // The probes read these fields by name on every platform.
            let fields: std::collections::BTreeSet<&str> = measured["details"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                fields,
                std::collections::BTreeSet::from([
                    "current_document",
                    "current_generation",
                    "document",
                    "frame_start_ns",
                    "generation",
                    "key_boundary",
                    "key_received_ns",
                    "limited",
                    "live",
                    "monotonic_ns",
                    "mutation_ns",
                    "outcome",
                    "presentation_epoch",
                    "presented_ns",
                    "purpose",
                ])
            );
            let key_ns = measured["details"]["key_received_ns"].as_u64().unwrap();
            let mutation_ns = measured["details"]["mutation_ns"].as_u64().unwrap();
            assert!(
                key_ns > 0 && key_ns <= mutation_ns,
                "the app key-dispatch positive control must precede mutation"
            );
            // #3564 phase stamps: the carrying frame starts after the
            // mutation and before the post-frame endpoint.
            let frame_ns = measured["details"]["frame_start_ns"].as_u64().unwrap();
            let end_ns = measured["details"]["monotonic_ns"].as_u64().unwrap();
            assert!(mutation_ns <= frame_ns && frame_ns <= end_ns);
            let presented_ns = measured["details"]["presented_ns"].as_u64().unwrap();
            assert!(presented_ns == 0 || (frame_ns..=end_ns).contains(&presented_ns));
            assert!(
                events
                    .iter()
                    .any(|event| event["phase"] == "editor_latency_frame"
                        && event["details"]["outcome"] == "superseded"),
                "the older open generation must not become a latency sample"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "enabled frame event missing"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #4016: the perf probe waits for a painted `live` frame once Live
/// Preview has classified the note. Classification finishes on a
/// background task and only updates the host, so the trace must not
/// depend on the source input being notified again afterwards.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[gpui::test]
fn latency_live_frame_follows_background_classification(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("notes");
    let state = fixture.path().join("state");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(
        vault.join("Note.md"),
        "# Note\n\nBody with **bold** and `code`.\n\n- item\n",
    )
    .unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
        harness::install_ui_state(&state, cx);
        harness::set_test_session_directory(fixture.path().join("history"), cx);
    });
    let (reader, visual) = LivePreviewReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some("Note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    // As at a Live Preview launch: diagnostics are installed while the
    // classification is still pending (the positive control below).
    reader.update_in(visual, |reader, window| {
        reader.toggle_source(window);
        reader.set_live_preview(true, window);
        reader.set_diagnostics_trace(Some((state.clone(), vault.clone())));
        assert!(reader.live_preview_enabled());
        assert!(
            reader.live_preview_accepted().is_none(),
            "positive control: classification is still pending at install"
        );
        reader.install_editor_latency_diagnostics(true, window);
    });
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
    reader.read_with(visual, |reader, _| {
        let accepted = reader.live_preview_accepted();
        assert!(
            accepted
                .as_ref()
                .is_some_and(|provider| !provider.limited()),
            "positive control: the small note was classified in full"
        );
    });
    let log = state.join("reader-diagnostic.log");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let events: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let frame = |purpose: &str| {
            events.iter().find(|event| {
                event["phase"] == "editor_latency_frame" && event["details"]["purpose"] == purpose
            })
        };
        if let (Some(open), Some(live)) = (frame("open"), frame("live")) {
            assert_eq!(open["details"]["live"], true, "{open}");
            assert_eq!(live["details"]["outcome"], "painted", "{live}");
            assert_eq!(live["details"]["live"], true, "{live}");
            assert_eq!(live["details"]["limited"], false, "{live}");
            assert!(
                events
                    .iter()
                    .any(|event| event["phase"] == "live_preview_accepted"),
                "the accepted classification is traced"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no full Live Preview frame after classification: {:?}",
            events
                .iter()
                .filter(|event| event["phase"] == "editor_latency_frame"
                    || event["phase"]
                        .as_str()
                        .is_some_and(|p| p.starts_with("live_preview")))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
#[gpui::test]
fn mode_segments_follow_labels_preference_and_switch_editor_presentation(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let vault = fixture.path().join("Personal knowledge — 研究");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("Note.md"), "# Note\n\nBody text\n").unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
        harness::install_ui_state(&fixture.path().join("state"), cx);
        harness::set_test_session_directory(fixture.path().join("history"), cx);
    });
    let (reader, visual) = LivePreviewReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some("Note.md".into()),
            index_dir: Some(fixture.path().join("index")),
            panel_settings_override: Some(fixture.path().join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    let icon_width = visual.debug_bounds("reader-edit").unwrap().size.width;
    visual.update(|_, cx| harness::set_toolbar_labels(true, cx));
    visual.run_until_parked();
    let edit = visual.debug_bounds("reader-edit").unwrap();
    assert!(
        edit.size.width > icon_width,
        "labels change the actual rendered control"
    );
    visual.simulate_click(edit.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| assert!(reader.is_editing()));
    assert!(
        visual.debug_bounds("source-save").is_none(),
        "clean source needs no Save glyph"
    );
    let live = visual.debug_bounds("reader-live-preview").unwrap();
    visual.simulate_click(live.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| assert!(reader.live_preview_enabled()));
    let source = visual.debug_bounds("reader-source").unwrap();
    visual.simulate_click(source.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| assert!(!reader.live_preview_enabled()));
    // The editor offers only Read, never a second, selected Edit (#992).
    assert!(visual.debug_bounds("reader-edit").is_none());
    let read = visual.debug_bounds("reader-read").unwrap();
    visual.simulate_click(read.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(!reader.is_editing());
        assert!(!reader.is_renaming());
    });
    // Reader offers only Edit: the pencil, never Rename (#871).
    assert!(visual.debug_bounds("reader-read").is_none());
    let pencil = visual.debug_bounds("reader-edit").unwrap();
    visual.simulate_click(pencil.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(reader.is_editing(), "pencil enters the editor");
        assert!(!reader.source_live_preview());
    });
    reader.update_in(visual, |reader, window| {
        reader.set_live_preview(true, window)
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(!reader.is_editing());
        assert!(
            reader.ui_state_live_preview(),
            "Reader retains the last editor mode"
        );
    });
    reader.update(visual, |reader| {
        assert!(reader.leave_source(), "repeated leave is a no-op");
        assert!(reader.ui_state_live_preview());
    });
    let pencil = visual.debug_bounds("reader-edit").unwrap();
    visual.simulate_click(pencil.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(reader.is_editing(), "pencil re-enters the editor");
        assert!(reader.source_live_preview());
    });
    let read = visual.debug_bounds("reader-read").unwrap();
    visual.simulate_click(read.center(), Modifiers::default());
    visual.run_until_parked();
    // One mode button and one mode toggle leave room for labels at 480px (#992).
    visual.simulate_resize(size(px(360.), px(900.)));
    reader.update_in(visual, |reader, window| reader.toggle_source(window));
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("reader-read").unwrap().size.width,
        icon_width,
        "optional labels yield to glyphs in a narrow editor"
    );
    visual.simulate_keystrokes("f2");
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| assert!(reader.renaming_in_header()));
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let title = visual.debug_bounds("reader-document-root").unwrap();
    visual.simulate_click(title.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| {
        assert!(reader.renaming_in_header(), "title click renames");
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let header = visual.debug_bounds("document-header").unwrap();
    assert!(visual.debug_bounds("reader-edit").is_none());
    assert!(visual.debug_bounds("reader-live-preview").is_none());
    for control in [
        "reader-history-back",
        "reader-history-forward",
        "reader-read",
        "reader-source",
        "document-more",
    ] {
        let bounds = visual.debug_bounds(control).unwrap();
        assert!(
            bounds.left() >= header.left() && bounds.right() <= header.right(),
            "{control} stays inside narrow header"
        );
    }
    visual.simulate_resize(size(px(1100.), px(900.)));
    reader.update(visual, |reader| {
        reader.open_notes_panel(200.);
    });
    visual.run_until_parked();
    let panel = visual.debug_bounds("reader-notes-panel").unwrap();
    // The current Tree header keeps its creation and folder actions
    // permanent, including in the narrow Notes panel.
    for selector in [
        "tree-vault-index",
        "sidebar-new-note",
        "sidebar-new-folder",
        "sidebar-collapse-all",
        "sidebar-show-hidden",
    ] {
        let bounds = visual.debug_bounds(selector).unwrap();
        assert!(
            bounds.left() >= panel.left() && bounds.right() <= panel.right(),
            "{selector} stays inside the narrow Notes panel: {bounds:?}"
        );
    }
    let title = visual.debug_bounds("tree-vault-index").unwrap();
    let new_note = visual.debug_bounds("sidebar-new-note").unwrap();
    assert!(
        title.right() <= new_note.left(),
        "the title cannot cover an action"
    );
    assert!(
        visual.debug_bounds("sidebar-reveal-current").is_none(),
        "Reveal belongs to the file context menu"
    );
}

const ORIGINAL: &str =
    "\u{feff}# Привет 🧠\r\n\r\n**Жирный** e\u{301} и `code` [[target|ссылка]]\r\n\r\nTail\r\n";

fn fixture<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (
    LivePreviewReader,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), text).unwrap();
    std::fs::write(root.join("target.md"), "# Other\n\n**target**\n").unwrap();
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
    (reader, visual, directory)
}

/// Same-process renderer evidence. This is not physical display latency or
/// acceptance of the weak-Linux/M4 frame budgets.
#[gpui::test]
fn short_note_native_typing_ime_undo_and_scroll(cx: &mut TestAppContext) {
    check_large_note(cx, 25 * 1024);
}

#[gpui::test]
fn large_note_native_typing_ime_undo_and_scroll(cx: &mut TestAppContext) {
    check_large_note(cx, 1024 * 1024);
}

#[gpui::test]
fn long_note_native_typing_ime_undo_and_scroll(cx: &mut TestAppContext) {
    check_large_note(cx, 130 * 1024);
}

fn check_large_note(cx: &mut TestAppContext, bytes: usize) {
    let block = format!("Paragraph **bold** {}\r\n\r\n", "a".repeat(2048));
    let mixed = "# Large note\r\n\r\n- [ ] task\r\n\r\n> quote\r\n\r\n```rust\r\nfn main() {}\r\n```\r\n\r\n";
    let mut original = format!("{block}{mixed}");
    for row in 0..bytes / block.len() {
        let next = format!("Row {row} {block}");
        if original.len() + next.len() > bytes {
            break;
        }
        original.push_str(&next);
    }
    original.push_str(&"z".repeat(bytes - original.len()));
    let (reader, visual, directory) = fixture(cx, &original);
    let input = reader.read_with(visual, |r, _| r.editing_input());
    reader.update_in(visual, |r, window| {
        input.update(r.cx(), |i, _| i.enable_layout_diagnostics());
        r.toggle_live_preview(window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        let provider = r.live_preview_accepted().expect("actual worker adopted");
        let frame = provider
            .compose(provider.source(), &ActiveSource::default())
            .unwrap();
        assert!(!frame.text().contains("**"), "real Markdown concealed");
        assert_eq!(input.read(cx).value().as_ref(), original);
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let mutation = Rc::new(Cell::new(None::<std::time::Instant>));
    let seen = mutation.clone();
    let _subscription = reader.update_in(visual, |r, window| {
        r.subscribe_input_change(&input, window, move || {
            seen.set(Some(std::time::Instant::now()));
        })
    });
    okilum_core::source_projection::revision::reset_work();
    okilum_shell_editor::projection::take_flattened_bytes();
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            i.set_selected_range(0..0, cx);
            i.replace_text_in_range(Some(0..1), "x", window, cx);
        });
    });
    let started = mutation.get().expect("SourceMutation positive control");
    // Draw before allowing deferred reclassification: unchanged paragraphs
    // must remain projected in the immediate edit frame.
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    let elapsed = started.elapsed().as_secs_f64() * 1000.;
    let work = okilum_core::source_projection::revision::take_work();
    let native_flat = okilum_shell_editor::projection::take_flattened_bytes();
    assert_eq!(
        native_flat, 0,
        "compose and anchors must retain the native Rope"
    );
    assert_eq!(
        work.flattened_bytes, 0,
        "no contiguous core source on the input thread"
    );
    assert_eq!(
        work.display_builds, 0,
        "display must carry predecessor nodes"
    );
    assert!(
        work.scanned_bytes < 64 * 1024,
        "bounded source scans at {bytes}: {work:?}"
    );
    assert!(
        work.display_bytes < 64 * 1024,
        "bounded display edits at {bytes}: {work:?}"
    );
    {
        use std::io::Write as _;
        writeln!(
            std::io::stdout().lock(),
            "ROPE_KEY_WORK bytes={bytes} native_flat={native_flat} work={work:?}"
        )
        .unwrap();
    }
    // Old input construction really is visible to the same counter.
    let control = input.read_with(visual, |i, _| i.source_snapshot());
    let _flattened = control.text.as_ref();
    assert!(okilum_shell_editor::projection::take_flattened_bytes() >= bytes);

    input.read_with(visual, |i, _| {
        assert_eq!(i.value().as_ref(), format!("x{}", &original[1..]));
        assert_eq!(i.selected_range(), 1..1);
        diagnostic_println!(
            "LARGE_LP_RENDERER source_bytes={} SourceMutation_to_draw_ms={elapsed:.3}",
            original.len()
        );
    });
    visual.run_until_parked();
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    input.read_with(visual, |i, _| assert_eq!(i.value().as_ref(), original));
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-shift-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-y");
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        assert_eq!(i.value().as_ref(), format!("x{}", &original[1..]))
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            i.replace_and_mark_text_in_range(Some(0..3), "中", Some(0..1), window, cx);
            assert_eq!(i.marked_text_range(window, cx), Some(0..1));
            i.unmark_text(window, cx);
        });
    });
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        assert_eq!(i.value().as_ref(), format!("中{}", &original[3..]))
    });
    input.update(visual, |i, cx| i.set_selected_range(0..bytes, cx));
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-c");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-c");
    visual.update(|_, cx| {
        let expected = format!("中{}", &original[3..]);
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some(expected.as_str()),
            "large projected Copy preserves exact authored CRLF bytes"
        );
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-down");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-end");
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        assert!(
            i.cursor() > original.len() / 2,
            "navigation reached distant source"
        );
    });
    // A distant visible edit exercises the 1 MiB anchor admission too.
    use okilum_shell_text::input_anchor_tests::assert_held;
    let at = input.read_with(visual, |i, _| i.cursor() - 1);
    input.update(visual, |i, cx| i.set_selected_range(at..at, cx));
    visual.run_until_parked();
    let reference = at.saturating_sub(16);
    draw_live(&reader, reference, visual);
    let before = draw_live(&reader, reference, visual);
    let scroll = {
        let y = viewport::scroll_offset(&reader, visual).y;
        assert!(y < px(-200.), "scrolled positive control");
        viewport::scroll_offset(&reader, visual)
    };
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            let utf16 = i.text().byte_to_utf16_idx(at);
            i.replace_text_in_range(Some(utf16..utf16 + 1), "q", window, cx);
        });
    });
    let immediate = draw_live(&reader, reference, visual);
    assert_held(&before, &immediate, "distant immediate edit");
    input.read_with(visual, |i, _| {
        assert_eq!(i.selected_range(), at + 1..at + 1);
    });
    {
        assert!(
            (f32::from(viewport::scroll_offset(&reader, visual).y - scroll.y)).abs() < 0.5,
            "first visible row stays at the same pixel"
        );
    }
    visual.run_until_parked();
    let adopted = draw_live(&reader, reference, visual);
    assert_held(&immediate, &adopted, "distant classification adoption");
    let _provider = reader.read_with(visual, |r, _| r.live_preview_accepted().unwrap());
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            i.set_value("x".repeat(1024 * 1024 + 1), window, cx);
        });
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(
            r.live_preview_accepted().is_none(),
            "the real Reader refuses an above-limit source revision"
        );
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    input.read_with(visual, |i, _| {
        assert_eq!(i.value().as_ref(), "x".repeat(1024 * 1024 + 1));
    });
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
        original
    );
}

#[gpui::test]
fn code_fences_reveal_on_focus_and_undo_keeps_authored_containers(cx: &mut TestAppContext) {
    for (block, offset) in [
        ("```c\nint x;\n```", 0),
        ("- ```c\n  int x;\n  ```", 2),
        ("> ```c\n> int x;\n> ```", 2),
        ("- item\n\n  ```c\n  int x;\n  ```", 0),
        ("100. item\n\n     ```c\n     int x;\n     ```", 0),
        ("> 100. item\n>\n>      ```c\n>      int x;\n>      ```", 2),
    ] {
        let note = format!("before\n\n{block}\n\ntail\n");
        let (reader, visual, directory) = fixture(cx, &note);
        visual.simulate_resize(size(px(1000.), px(800.)));
        reader.update_in(visual, |reader, window| {
            if !reader.live_preview_enabled() {
                reader.toggle_live_preview(window);
            }
        });
        let input = reader.read_with(visual, |reader, _| reader.editing_input());
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        draw(visual);
        // The pinned GPUI test API takes &'static str selectors.
        let (copy, language) = match offset {
            0 => ("reader-code-copy-0", "reader-code-language-0"),
            2 => ("reader-code-copy-2", "reader-code-language-2"),
            _ => unreachable!("fixture code starts at byte 0 or 2"),
        };
        assert!(
            visual.debug_bounds(copy).is_some(),
            "rendered code positive control: {block:?}"
        );
        assert!(visual.debug_bounds(language).is_some(), "language glyph");
        visual.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()))
        });
        let button = visual.debug_bounds(copy).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        draw(visual);
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("int x;\n"),
                "Live Copy excludes fences and container indentation: {block:?}"
            )
        });
        input.read_with(visual, |input, _| {
            assert_eq!(
                input.selected_range(),
                note.len()..note.len(),
                "Copy must not move the caret into the code block"
            );
            assert_eq!(input.value().as_ref(), note);
        });
        let stamp = input.read_with(visual, |input, _| input.source_stamp());
        for body in [false, true] {
            let glyph = visual
                .debug_bounds(language)
                .expect("rendered language glyph");
            let position = if body {
                point(glyph.left() - px(24.), button.center().y)
            } else {
                glyph.center()
            };
            if body {
                visual.update(|window, cx| {
                    let background: gpui::Background = brand::reader_palette(cx).code_bg.into();
                    assert!(
                        window.painted_quads().iter().any(|quad| {
                            quad.background == background
                                && quad.bounds.size.width > quad.bounds.size.height
                                && quad.bounds.contains(&position.scale(window.scale_factor()))
                        }),
                        "body click positive control: inside the painted code surface"
                    );
                });
            }
            visual.simulate_click(position, Modifiers::default());
            draw(visual);
            assert!(
                visual.debug_bounds(language).is_none(),
                "language/body click reveals authored source"
            );
            let opener = note.find("```c").unwrap();
            let start = note[..opener].rfind('\n').map_or(0, |at| at + 1);
            let end = note.rfind("```").unwrap() + 3;
            input.read_with(visual, |input, _| {
                assert!(
                    (start..=end).contains(&input.cursor()),
                    "click puts the caret in the code block"
                );
                assert_eq!(input.source_stamp(), stamp);
                assert_eq!(input.value().as_ref(), note);
            });
            input.update(visual, |input, cx| {
                input.set_selected_range(note.len()..note.len(), cx)
            });
            draw(visual);
        }
        let at = note.find("int x").unwrap();
        reader.update_in(visual, |r, window| {
            let cx = r.cx();
            input.focus_handle(cx).focus(window, cx)
        });
        input.update(visual, |input, cx| input.set_selected_range(at..at, cx));
        draw(visual);
        assert!(
            visual.debug_bounds(copy).is_none(),
            "focused block shows native source"
        );
        input.read_with(visual, |input, _| {
            assert_eq!(input.value().as_ref(), note);
            assert_eq!(input.source_stamp(), stamp, "focus is not a source edit");
        });
        reader.update_in(visual, |r, window| {
            let cx = r.cx();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(at..at), "unsigned ", window, cx)
            });
        });
        draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(
                input.value().as_ref(),
                note.replacen("int x", "unsigned int x", 1)
            )
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        draw(visual);
        input.read_with(visual, |input, _| assert_eq!(input.value().as_ref(), note));
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        draw(visual);
        assert!(
            visual.debug_bounds(copy).is_some(),
            "unfocused again after Undo"
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            note
        );
    }
}

#[gpui::test]
fn live_code_font_and_syntax_follow_settings_theme_and_undo(cx: &mut TestAppContext) {
    use gpui_base::input::HighlightStyleResolver as _;
    use gpui_component::highlighter::{HighlightTheme, SyntaxHighlighter};
    let note = "# Heading\n\n```c#\nclass Demo { public int N = 7; }\n```\n\nprose\n";
    let (reader, visual, directory) = fixture(cx, note);
    visual.update(|_, cx| {
        brand::load_fonts(cx).unwrap();
        reader_fonts::install(cx);
        harness::install_ui_state(&directory.path().join("font-state"), cx);
        harness::set_selected_font(reader_fonts::Role::Note, brand::SANS_FONT, cx);
    });
    reader.update_in(visual, |reader, window| {
        if !reader.live_preview_enabled() {
            reader.toggle_live_preview(window);
        }
    });
    let input = reader.read_with(visual, |reader, _| reader.editing_input());
    let at = note.find("class").unwrap();
    input.update(visual, |input, cx| input.set_selected_range(at..at, cx));
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    let assert_code = |visual: &mut VisualTestContext, expected_font: &str| {
        reader.read_with(visual, |reader, cx| {
            assert!(reader.live_preview_enabled());
            assert_eq!(reader.live_preview_code_font().as_ref(), expected_font);
            let theme = cx.theme().highlight_theme.clone();
            assert!(reader
                .live_preview_syntax_theme()
                .as_ref()
                .is_some_and(|published| Arc::ptr_eq(published, &theme)));
            let accepted = reader.live_preview_accepted().unwrap();
            let projection = accepted
                .clone()
                .with_code_syntax(
                    harness::projection_colors(cx),
                    reader_fonts::code(cx).to_string(),
                    theme.clone(),
                )
                .compose(
                    accepted.source(),
                    &ActiveSource {
                        anchor: SourceByte(at),
                        head: SourceByte(at),
                        ..Default::default()
                    },
                )
                .unwrap();
            let pos = projection
                .to_projected(
                    SourceByte(at),
                    okilum_shell_editor::projection::ConcealBias::Left,
                )
                .unwrap()
                .0;
            assert!(
                projection.styles().iter().any(|style| {
                    style.range.start.0 <= pos
                        && pos < style.range.end.0
                        && style.font_family.as_deref() == Some(expected_font)
                }),
                "active block uses Settings code font, independently of prose"
            );
            let color = projection
                .styles()
                .iter()
                .rev()
                .filter(|style| style.range.start.0 <= pos && pos < style.range.end.0)
                .find_map(|style| style.color);
            let body = "class Demo { public int N = 7; }\n";
            let mut reader_code = SyntaxHighlighter::new("csharp");
            reader_code.update(None, &gpui_component::Rope::from_str(body), None);
            let (_, capture) = reader_code
                .semantic_spans(&(0..body.len()))
                .into_iter()
                .rev()
                .find(|(range, _)| range.contains(&0))
                .expect("positive control: Reader captures the C# keyword");
            assert_eq!(capture.as_ref(), "keyword");
            let reader_color = reader_code
                .styles(&(0..body.len()), &*theme)
                .into_iter()
                .find_map(|(range, style)| range.contains(&0).then_some(style.color).flatten());
            assert_eq!(
                reader_color,
                theme.style(&capture).and_then(|style| style.color),
                "Reader positive control: class is a C# keyword"
            );
            assert_eq!(color, reader_color, "Live matches Reader in the same theme");
            assert!(
                color.is_some(),
                "actual semantic keyword color positive control"
            );
            assert_eq!(input.read(cx).value().as_ref(), note);
        });
    };
    // GPUI's NoopTextSystem ignores families in glyph metrics. Verify the
    // actual Settings publication and projection font, not fake equal widths.
    for theme in [
        HighlightTheme::default_light(),
        HighlightTheme::default_dark(),
    ] {
        for font in [brand::SANS_FONT, brand::MONO_FONT] {
            visual.update(|window, cx| {
                cx.global_mut::<Theme>().highlight_theme = theme.clone();
                harness::set_selected_font(reader_fonts::Role::Code, font, cx);
                window.refresh();
            });
            draw(visual);
            assert_code(visual, font);
        }
    }
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.focus_handle(cx).focus(window, cx);
        input.update(cx, |input, cx| {
            input.replace_text_in_range(Some(at..at), "// local\n", window, cx)
        });
    });
    draw(visual);
    input.read_with(visual, |input, _| {
        assert!(input.value().contains("// local\nclass"))
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    draw(visual);
    assert_code(visual, brand::MONO_FONT);
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
        note
    );
}

#[gpui::test]
fn document_fonts_refresh_open_live_styles_without_changing_text(cx: &mut TestAppContext) {
    let note = "iiiiiiiiiiii\n\n`code`\n\nTail\n";
    let (reader, visual, directory) = fixture(cx, note);
    visual.update(|_, cx| {
        brand::load_fonts(cx).unwrap();
        reader_fonts::install(cx);
        harness::install_ui_state(&directory.path().join("font-state"), cx);
    });
    reader.update_in(visual, |reader, window| {
        if reader.live_preview_enabled() {
            reader.toggle_live_preview(window);
        }
    });
    let input = reader.read_with(visual, |reader, _| reader.editing_input());
    input.update(visual, |input, cx| input.set_selected_range(12..12, cx));
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(visual);
    // GPUI 0.3.3 uses a family-insensitive NoopTextSystem. Assert the
    // live provider publication and source authority here, not fake pixel metrics.
    visual
        .update(|_, cx| harness::set_selected_font(reader_fonts::Role::Code, brand::SANS_FONT, cx));
    draw(visual);
    visual.update(|_, cx| assert_eq!(reader_fonts::code(cx), brand::SANS_FONT));
    reader.update_in(visual, |reader, window| reader.toggle_live_preview(window));
    draw(visual);
    let accepted = reader.read_with(visual, |reader, _| reader.live_preview_accepted().unwrap());
    visual
        .update(|_, cx| harness::set_selected_font(reader_fonts::Role::Note, brand::MONO_FONT, cx));
    draw(visual);
    visual.update(|_, cx| assert_eq!(reader_fonts::note(cx), brand::MONO_FONT));
    reader.read_with(visual, |reader, _| {
        assert_eq!(
            reader.live_preview_code_font().as_ref(),
            brand::SANS_FONT,
            "positive control: the open Live provider used the first selected code font"
        );
    });
    visual
        .update(|_, cx| harness::set_selected_font(reader_fonts::Role::Code, brand::MONO_FONT, cx));
    draw(visual);
    reader.read_with(visual, |reader, cx| {
        assert!(
            Arc::ptr_eq(reader.live_preview_accepted().as_ref().unwrap(), &accepted),
            "font change reuses classification"
        );
        assert_eq!(reader.live_preview_code_font().as_ref(), brand::MONO_FONT);
        let display = accepted
            .clone()
            .with_code_font(
                harness::projection_colors(cx),
                reader_fonts::code(cx).to_string(),
            )
            .compose(
                accepted.source(),
                &ActiveSource {
                    anchor: SourceByte(note.len()),
                    head: SourceByte(note.len()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            display
                .styles()
                .iter()
                .any(|style| style.font_family.as_deref() == Some(brand::MONO_FONT)),
            "inline code is a positive control"
        );
    });
    input.read_with(visual, |input, _| {
        assert_eq!(input.value().as_ref(), note);
        assert_eq!(input.selected_range(), 12..12);
    });
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
        note
    );
}

/// #1192: in Live Preview a callout's chevron folds and unfolds the
/// rendered callout; the press does not reveal its source.
#[gpui::test]
fn live_preview_callout_chevron_toggles_fold_without_revealing(cx: &mut TestAppContext) {
    let note = "# Callouts\n\n> [!note]- First callout\n> FIRST BODY\n\n\
        > [!tip]- Second callout\n> SECOND BODY\n\nControl **bold**\n";
    let (reader, visual, _directory) = fixture(cx, note);
    reader.update_in(visual, |r, window| {
        if !r.live_preview_enabled() {
            r.toggle_live_preview(window);
        }
    });
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    input.update(visual, |input, cx| {
        input.set_selected_range(note.len()..note.len(), cx)
    });
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(visual);
    // Positive control: both callouts are rendered and folded.
    let chevron = visual
        .debug_bounds("reader-callout-fold-0")
        .expect("a rendered callout chevron");
    assert!(visual.debug_bounds("reader-callout-body-0").is_none());
    visual.simulate_click(chevron.center(), Modifiers::default());
    draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(
            input.selected_range(),
            note.len()..note.len(),
            "caret stays"
        );
        assert_eq!(input.value().as_ref(), note);
    });
    assert!(
        visual.debug_bounds("reader-callout-body-0").is_some(),
        "the first callout unfolds, rendered"
    );
}

/// Live Preview on, caret at the note's end, blocks drawn and measured.
pub(super) fn live_fixture<'a>(
    cx: &'a mut TestAppContext,
    note: &str,
) -> (
    LivePreviewReader,
    Entity<EditorState>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let (reader, visual, directory) = fixture(cx, note);
    visual.simulate_resize(size(px(1000.), px(700.)));
    reader.update_in(visual, |r, window| {
        if !r.live_preview_enabled() {
            r.toggle_live_preview(window);
        }
    });
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    let end = note.len();
    input.update_in(visual, |input, window, cx| {
        input.focus(window, cx);
        input.set_selected_range(end..end, cx)
    });
    block_draw(visual);
    (reader, input, visual, directory)
}

fn draw_live(
    reader: &LivePreviewReader,
    reference: usize,
    visual: &mut VisualTestContext,
) -> okilum_shell_text::input_anchor_tests::Frame {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    reader.read_with(visual, |r, cx| {
        let cursor = r.editing_input().read(cx).cursor();
        okilum_shell_text::input_anchor_tests::Frame {
            view: r.editing_input_bounds(cx),
            caret: r.editing_range_to_bounds(&(cursor..cursor), cx),
            reference: r
                .editing_range_to_bounds(&(reference..reference), cx)
                .map(|bounds| bounds.top()),
            line: r.editing_cursor_layout(cx).expect("a painted caret").1,
        }
    })
}

#[gpui::test]
fn math_2684_live_array_renders_and_reveals_unchanged_source(cx: &mut TestAppContext) {
    let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../okilum-core/tests/fixtures/tex-environments.json"
    ))
    .unwrap();
    for fixture in fixtures {
        let endings: &[&str] = if fixture["name"] == "reported-jupyter-triple-backslash-newline" {
            &["\n", "\r\n"]
        } else {
            &["\r\n"]
        };
        for newline in endings {
            for delimiter in ["$$", "$"] {
                let tex = fixture["tex"].as_str().unwrap().replace('\n', newline);
                let formula = format!("{delimiter}{tex}{delimiter}");
                if delimiter == "$"
                    && okilum_core::tex::single_dollar_environment(&formula).is_none()
                {
                    continue;
                }
                let note =
                    format!("Before.{newline}{newline}{formula}{newline}{newline}End.{newline}");
                let start = note.find(delimiter).unwrap();
                let (_reader, input, visual, directory) = live_fixture(cx, &note);
                assert!(
                    visual.debug_bounds("reader-math-formula-0").is_some(),
                    "{} {delimiter}",
                    fixture["name"]
                );
                assert!(
                    visual.debug_bounds("math-array").is_some(),
                    "{}",
                    fixture["name"]
                );
                assert!(visual.debug_bounds("reader-math-error-0").is_none());
                input.update(visual, |input, cx| {
                    let caret = start + delimiter.len();
                    input.set_selected_range(caret..caret, cx)
                });
                block_draw(visual);
                assert!(visual.debug_bounds("reader-math-formula-0").is_none());
                assert_eq!(input.read_with(visual, |i, _| i.value().to_string()), note);
                input.update(visual, |input, cx| {
                    input.set_selected_range(note.len()..note.len(), cx)
                });
                block_draw(visual);
                assert!(visual.debug_bounds("math-array").is_some());
                assert_eq!(
                    std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
                    note
                );
                visual.update(|window, _| window.remove_window());
            }
        }
    }
}

#[gpui::test]
fn math_2596_live_display_renders_and_reveals_exact_source(cx: &mut TestAppContext) {
    for formula in ["$$\\frac{a}{b^2}$$", "$$\r\n\\sum_{i=1}^n i\r\n$$"] {
        let note = format!("Before $x^2$; pay $5 and $2$.\r\n\r\n{formula}\r\n\r\nEnd.\r\n");
        let start = note.find("$$").unwrap();
        let range = start..start + formula.len();
        let (reader, input, visual, directory) = live_fixture(cx, &note);
        assert!(
            visual.debug_bounds("reader-math-formula-0").is_some(),
            "inactive display math uses the shared two-dimensional renderer"
        );
        reader.read_with(visual, |r, cx| {
            assert!(r
                .live_preview_rendered_blocks(&input.read(cx).source_snapshot())
                .contains(&range));
        });
        input.update(visual, |input, cx| {
            input.set_selected_range(start + 2..start + 2, cx)
        });
        block_draw(visual);
        assert!(
            visual.debug_bounds("reader-math-formula-0").is_none(),
            "caret reveals the source"
        );
        assert_eq!(input.read_with(visual, |i, _| i.value().to_string()), note);
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        block_draw(visual);
        assert!(visual.debug_bounds("reader-math-formula-0").is_some());
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            note
        );
    }
}

pub(super) fn block_draw(visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.run_until_parked();
}

fn press(visual: &mut VisualTestContext, at: Point<Pixels>, count: usize) {
    press_with_modifiers(visual, at, count, Modifiers::default());
}

fn press_with_modifiers(
    visual: &mut VisualTestContext,
    at: Point<Pixels>,
    count: usize,
    modifiers: Modifiers,
) {
    visual.simulate_event(gpui::MouseDownEvent {
        position: at,
        button: MouseButton::Left,
        click_count: count,
        first_mouse: false,
        modifiers,
    });
    visual.simulate_event(gpui::MouseUpEvent {
        position: at,
        button: MouseButton::Left,
        click_count: count,
        modifiers,
    });
}

const TABLE_NOTE: &str = "Intro line above the table.\n\n\
    | Name | Count |\n|---|---|\n| apple | 3 |\n| pear | 12 |\n\nText after the table.\n";

/// #1642: a click on a rendered table cell puts the caret in that cell's
/// source; Esc draws the table rendered again with a focus ring and the
/// editor open; Enter opens it again with its whole source selected and
/// inserts nothing; Esc returns the caret where Enter found it. Once the
/// caret moves, Enter is a new line again.
#[gpui::test]
fn modified_table_cell_click_esc_and_enter_open_and_close_the_rendered_table(
    cx: &mut TestAppContext,
) {
    let note = TABLE_NOTE;
    let table = note.find("| Name").unwrap()..note.find("| 12 |").unwrap() + "| 12 |".len();
    let (reader, input, visual, _directory) = live_fixture(cx, note);
    // Positive control: the table is rendered, no focus ring yet.
    let cell = visual
        .debug_bounds("table-cell-2-1")
        .expect("a rendered table cell");
    assert!(visual.debug_bounds("live-block-focus").is_none());
    // A plain click now opens the persistent grid. A modified click keeps
    // the source-entry hook whose Esc/Enter round trip is exercised here.
    press_with_modifiers(
        visual,
        cell.center(),
        1,
        Modifiers {
            control: true,
            ..Default::default()
        },
    );
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.selected_range(), {
            let at = note.find("12 |").unwrap();
            at..at
        });
    });
    assert!(
        visual.debug_bounds("table-cell-2-1").is_none(),
        "the table shows its source"
    );

    visual.simulate_keystrokes("escape");
    block_draw(visual);
    let after = table.end + 1;
    input.read_with(visual, |input, _| {
        assert_eq!(
            input.selected_range(),
            after..after,
            "the line after the table"
        );
        assert_eq!(input.value().as_ref(), note);
    });
    assert!(
        reader.read_with(visual, |r, _| r.is_editing()),
        "Esc kept the editor"
    );
    assert!(
        visual.debug_bounds("table-cell-2-1").is_some(),
        "rendered again"
    );
    assert!(
        visual.debug_bounds("live-block-focus").is_some(),
        "with a focus ring"
    );

    visual.simulate_keystrokes("enter");
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.value().as_ref(), note, "Enter inserted nothing");
        assert_eq!(
            input.selected_range(),
            table.clone(),
            "the whole table is selected"
        );
        assert_eq!(input.cursor(), table.start);
    });
    assert!(visual.debug_bounds("table-cell-2-1").is_none());

    visual.simulate_keystrokes("escape");
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(
            input.selected_range(),
            after..after,
            "back where Enter found it"
        );
    });
    assert!(visual.debug_bounds("live-block-focus").is_some());

    // The caret moves: the focus is gone and Enter is the editor's.
    visual.simulate_keystrokes("right enter");
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.value().len(), note.len() + 1, "a new line");
    });
    assert!(visual.debug_bounds("live-block-focus").is_none());
}

/// #1642: F2 next to a rendered image opens its source with the embed
/// selected; Esc puts the caret back. Away from any block F2 still
/// renames the note.
#[gpui::test]
fn f2_next_to_a_rendered_image_opens_its_source(cx: &mut TestAppContext) {
    let note = "Intro\n\n![[missing-picture.png]]\n\nEnd of note\n";
    let image = note.find("![[").unwrap()..note.find("]]").unwrap() + 2;
    let (reader, input, visual, _directory) = live_fixture(cx, note);
    let rendered = |visual: &mut VisualTestContext| {
        reader.read_with(visual, |r, cx| {
            r.live_preview_concealed_text().is_some()
                && r.live_preview_rendered_blocks(&input.read(cx).source_snapshot())
                    == [image.clone()]
        })
    };
    assert!(
        rendered(visual),
        "positive control: the image is a rendered block"
    );
    input.update(visual, |input, cx| input.set_selected_range(5..5, cx));
    visual.simulate_keystrokes("f2");
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.selected_range(), image.clone());
        assert_eq!(input.value().as_ref(), note);
    });
    #[cfg(any(unix, windows))]
    assert!(
        reader.read_with(visual, |r, _| !r.is_renaming()),
        "no rename"
    );
    visual.simulate_keystrokes("escape");
    block_draw(visual);
    input.read_with(visual, |input, _| assert_eq!(input.selected_range(), 5..5));

    // Text between the caret and the image: F2 is Rename, as before.
    let inside = note.find("of note").unwrap();
    input.update(visual, |input, cx| {
        input.set_selected_range(inside..inside, cx)
    });
    visual.simulate_keystrokes("f2");
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.selected_range(), inside..inside)
    });
    #[cfg(any(unix, windows))]
    assert!(
        reader.read_with(visual, |r, _| r.is_renaming()),
        "F2 renames"
    );
}

/// Pointer entry is exact; keyboard entry is the only select-block gesture.
/// Exercise every cell, including non-ASCII source before and inside it.
#[gpui::test]
fn rendered_table_clicks_and_double_clicks_keep_exact_cell_offsets(cx: &mut TestAppContext) {
    let note = "α Intro\n\n| Name | Count |\n|---|---|\n| яблоко | 3 |\n| pear | 12 |\n\nEnd\n";
    let (_reader, input, visual, _directory) = live_fixture(cx, note);
    input.update(visual, |i, _| i.enable_layout_diagnostics());
    for (count, first_press) in [(1, false), (2, false), (2, true)] {
        for (row, col, text, selector) in [
            (0, 0, "Name", "table-cell-0-0"),
            (0, 1, "Count", "table-cell-0-1"),
            (1, 0, "яблоко", "table-cell-1-0"),
            (1, 1, "3 |", "table-cell-1-1"),
            (2, 0, "pear", "table-cell-2-0"),
            (2, 1, "12 |", "table-cell-2-1"),
        ] {
            // This short fixture must expose the reference paragraph. The
            // source bounds API cannot prove stability for an offscreen row.
            input.update(visual, |i, cx| {
                i.set_scroll_offset(point(px(0.), px(0.)), cx)
            });
            block_draw(visual);
            let cell = visual
                .debug_bounds(selector)
                .expect("positive control: the target cell is rendered");
            let reference =
                input.read_with(visual, |i, _| i.range_to_bounds(&(0..0)).unwrap().origin);
            input.read_with(visual, |i, _| {
                assert!(
                    i.input_bounds().contains(&reference),
                    "positive control: reference paragraph is visible"
                )
            });
            // Include both actual presses with the grid repainted between
            // them, as well as the direct double-click event.
            if first_press {
                press(visual, cell.center(), 1);
                block_draw(visual);
                assert!(
                    visual.debug_bounds("editable-table-grid").is_some(),
                    "positive control: the first press opened the persistent grid"
                );
                input.read_with(visual, |i, _| {
                    assert_eq!(
                        i.range_to_bounds(&(0..0)).unwrap().origin,
                        reference,
                        "first grid press, cell {row}/{col}: paragraph stays put"
                    )
                });
            }
            // Modified single clicks use the source hook; ordinary single
            // clicks retain the persistent table grid's existing contract.
            press_with_modifiers(
                visual,
                cell.center(),
                count,
                Modifiers {
                    control: count == 1,
                    ..Default::default()
                },
            );
            block_draw(visual);
            input.read_with(visual, |i, _| {
                let at = note.find(text).unwrap();
                assert_eq!(
                    i.selected_range(),
                    at..at,
                    "click {count}, cell {row}/{col}"
                );
                assert_eq!(i.value().as_ref(), note);
                assert_eq!(
                    i.range_to_bounds(&(0..0)).unwrap().origin,
                    reference,
                    "click {count}, first_press={first_press}, cell {row}/{col}: paragraph above stays put"
                );
            });
            assert!(visual.debug_bounds(selector).is_none());
            visual.simulate_keystrokes("escape");
            block_draw(visual);
            assert_eq!(
                visual.debug_bounds(selector),
                Some(cell),
                "return restores the exact rendered geometry"
            );
        }
    }
}

/// The full Reader key routing, provider and GPUI layout participate. Each
/// absence check has a rendered/source/focus or source-edit positive control.
#[gpui::test]
fn enter_and_f2_select_rendered_block_contents_without_source_work_or_layout_shift(
    cx: &mut TestAppContext,
) {
    let tall_table = format!(
        "| Name | Count |\n|---|---|\n{}",
        (0..30)
            .map(|i| format!("| row {i} | {i} |\n"))
            .collect::<String>()
    )
    .trim_end()
    .to_owned();
    for source in [
        "| Name | Count |\n|---|---|\n| pear | 12 |",
        "![[missing-picture.png]]",
        "> [!note] Title\n> callout body",
        tall_table.as_str(),
    ] {
        let prefix = format!("{}Above marker α\n\n", "Earlier paragraph\n\n".repeat(30));
        let note = format!("{prefix}{source}\n\n{}", "End of note\n\n".repeat(30));
        let reference_at = note.find("Above marker").unwrap();
        let reference_line = note[..reference_at].bytes().filter(|&b| b == b'\n').count();
        let block = note.find(source).unwrap()..note.find(source).unwrap() + source.len();
        let (reader, input, visual, _directory) = live_fixture(cx, &note);
        let stamp = input.read_with(visual, |i, _| i.source_stamp());
        input.update(visual, |i, cx| {
            i.set_selected_range(block.start..block.start, cx)
        });
        block_draw(visual);
        visual.simulate_keystrokes("escape");
        block_draw(visual);
        let held = reader.read_with(visual, |r, cx| r.valid_block_focus(cx).unwrap());
        assert_eq!(
            held.block, block,
            "positive control: Esc holds the rendered block"
        );
        // Explicitly expose the reference source row: an offscreen range
        // is not evidence of stable painted geometry.
        let painted = |visual: &mut VisualTestContext| {
            viewport::range_to_bounds(&reader, visual, &(reference_at..reference_at))
                .unwrap()
                .origin
        };
        viewport::scroll_line_to_top(&reader, visual, reference_line);
        block_draw(visual);
        assert!(
            viewport::visible_row_range(&reader, visual)
                .unwrap()
                .contains(&reference_line),
            "positive control: the actual reference source row is laid out"
        );
        assert!(viewport::input_bounds(&reader, visual).contains(&painted(visual)));
        let reference = painted(visual);
        let scroll = viewport::scroll_offset(&reader, visual);
        assert!(
            scroll.y < px(-200.),
            "positive control: the editor is scrolled"
        );
        for key in ["enter", "f2", "enter"] {
            harness::take_source_work_bytes();
            visual.simulate_keystrokes(key);
            block_draw(visual);
            assert_eq!(
                harness::take_source_work_bytes(),
                0,
                "{key}: presentation entry retains native Rope source"
            );
            input.read_with(visual, |i, _| {
                assert_eq!(i.selected_range(), block, "{key}: whole {source} selected");
                assert_eq!(i.cursor(), block.start);
                assert_eq!(i.source_stamp(), stamp, "entry changes no authored bytes");
            });
            assert_eq!(painted(visual), reference);
            harness::take_source_work_bytes();
            visual.simulate_keystrokes("escape");
            block_draw(visual);
            assert_eq!(
                harness::take_source_work_bytes(),
                0,
                "Escape retains native Rope source"
            );
            reader.read_with(visual, |r, cx| {
                assert_eq!(r.valid_block_focus(cx), Some(held.clone()))
            });
            input.read_with(visual, |i, _| {
                assert_eq!(i.selected_range(), held.caret..held.caret);
                assert_eq!(i.value().as_ref(), note);
            });
            assert_eq!(painted(visual), reference);
        }
        visual.simulate_keystrokes("enter");
        block_draw(visual);
        visual.simulate_input("R");
        block_draw(visual);
        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), note.replacen(source, "R", 1))
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        block_draw(visual);
        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), note, "Undo restores exact source")
        });
    }
}

#[gpui::test]
fn block_round_trip_retains_typewriter_view_and_arrow_resumes_follow(cx: &mut TestAppContext) {
    let source = "![[missing-picture.png]]";
    let note = format!(
        "{}Above marker α\n\n{source}\n\nAfter marker\n\n{}",
        "Earlier paragraph\n\n".repeat(40),
        "Later paragraph\n\n".repeat(40),
    );
    let block = note.find(source).unwrap()..note.find(source).unwrap() + source.len();
    let reference = note.find("Above marker").unwrap();
    let (reader, input, visual, directory) = live_fixture(cx, &note);
    visual.update(|_, cx| {
        harness::install_ui_state(&directory.path().join("writing-state"), cx);
        harness::set_typewriter_mode(true, cx);
    });
    input.update(visual, |state, cx| {
        state.set_selected_range(block.start..block.start, cx)
    });
    block_draw(visual);
    // Read from the painted editor, the Live Preview host (#4007).
    let position = |visual: &mut VisualTestContext| {
        assert!(
            visual.update(|_, cx| harness::typewriter_mode(cx)),
            "positive control: continuous centring is enabled"
        );
        assert!(
            reader.read_with(visual, |r, cx| r.editing_is_typewriter(cx)),
            "positive control: the painted editor centres"
        );
        let position = viewport::range_to_bounds(&reader, visual, &(reference..reference))
            .unwrap()
            .origin;
        assert!(
            viewport::input_bounds(&reader, visual).contains(&position),
            "positive control: the unchanged reference is visible"
        );
        assert!(
            viewport::scroll_offset(&reader, visual).y < px(-200.),
            "the editor is scrolled"
        );
        position
    };
    let before = position(visual);
    visual.simulate_keystrokes("escape");
    block_draw(visual);
    assert!(
        reader.read_with(visual, |r, cx| r.valid_block_focus(cx).is_some()),
        "Escape holds the rendered block"
    );
    assert_eq!(
        position(visual),
        before,
        "Escape preserves an actively followed view"
    );
    for key in ["enter", "f2"] {
        harness::take_source_work_bytes();
        visual.simulate_keystrokes(key);
        block_draw(visual);
        assert_eq!(
            input.read_with(visual, |state, _| state.selected_range()),
            block
        );
        assert_eq!(position(visual), before, "{key}: retain the view");
        visual.simulate_keystrokes("escape");
        block_draw(visual);
        assert_eq!(position(visual), before);
        assert_eq!(
            harness::take_source_work_bytes(),
            0,
            "typewriter block transitions do no whole-note source work"
        );
    }
    // A real caret movement ends the presentation pause. The fixture is
    // far from either document edge, so centring must visibly move it.
    let held_scroll = viewport::scroll_offset(&reader, visual);
    visual.simulate_keystrokes("right");
    block_draw(visual);
    assert!(visual.update(|_, cx| harness::typewriter_mode(cx)));
    let scroll = viewport::scroll_offset(&reader, visual);
    assert!(
        (scroll.y - held_scroll.y).abs() > px(1.),
        "positive control: arrow movement resumes typewriter centring"
    );
    let caret = input.read_with(visual, |state, _| state.cursor());
    let bounds = viewport::range_to_bounds(&reader, visual, &(caret..caret)).unwrap();
    let view = viewport::input_bounds(&reader, visual);
    assert!(view.contains(&bounds.origin));
    assert!(
        (bounds.center().y - view.center().y).abs() < px(32.),
        "the moved caret is centred again"
    );
    input.read_with(visual, |state, _| assert_eq!(state.value().as_ref(), note));
    visual.update(|_, cx| harness::set_typewriter_mode(false, cx));
}

/// #4526: an edit that arrives while the person types elsewhere, such as the
/// title of a pasted link, leaves the caret, a selection and its direction alone.
#[gpui::test]
fn a_late_edit_keeps_the_caret_where_the_person_types(cx: &mut TestAppContext) {
    let note = "See https://a.example now\n\nTyping here\n";
    let link = "[A long title of the page](https://a.example)";
    let (_reader, input, visual, _directory) = live_fixture(cx, note);
    let url = 4..21;
    assert_eq!(&note[url.clone()], "https://a.example");
    let grown = link.len() - url.len();
    let typing = note.find(" here").unwrap();
    input.update_in(visual, |state, window, cx| {
        state.set_selected_range(typing..typing, cx);
        assert!(state.replace_source_range(url.clone(), link, window, cx));
        assert_eq!(state.selected_range(), typing + grown..typing + grown);
        state.trigger_undo(window, cx);
    });
    input.update_in(visual, |state, window, cx| {
        assert_eq!(state.value().as_ref(), note, "one undo step");
        // Before the edit nothing moves, and a selection made backwards stays so.
        state.set_selected_range_with_direction(0..3, true, cx);
        assert!(state.replace_source_range(url.clone(), link, window, cx));
        assert_eq!(state.selected_range(), 0..3);
        assert!(state.is_selection_reversed());
        // A finished paste at the end of a selected word stays out of the
        // selection: the next key would delete it.
        state.set_selected_range(0..3, cx);
        assert!(state.replace_source_range(3..3, " also", window, cx));
        assert_eq!(state.selected_range(), 0..3);
        // Text put in at the caret goes before it.
        state.set_selected_range(0..0, cx);
        assert!(state.replace_source_range(0..0, "Now: ", window, cx));
        assert_eq!(state.selected_range(), 5..5);
    });
}

#[gpui::test]
fn block_status_reuses_paint_facts_and_observes_native_edits_before_save(cx: &mut TestAppContext) {
    let note = "Intro\n\n![[missing-picture.png]]\n\nEnd\n";
    let (reader, input, visual, directory) = live_fixture(cx, note);
    reader.read_with(visual, |r, cx| assert!(!r.source_indicator_dirty(cx)));
    harness::take_source_work_bytes();
    block_draw(visual);
    reader.read_with(visual, |r, cx| assert!(!r.source_indicator_dirty(cx)));
    assert_eq!(
        harness::take_source_work_bytes(),
        0,
        "unchanged paint does neither source copies nor status comparisons"
    );
    reader.update_in(visual, |r, window| {
        input.update(r.cx(), |state, cx| {
            assert!(state.replace_source_range(0..5, "Changed", window, cx));
        });
        // Query before the deferred SourceMutation subscriber adopts text.
        assert!(
            r.source_indicator_dirty(),
            "native revision is already dirty"
        );
        assert!(r.source_is_dirty(), "the independent action guard agrees");
    });
    assert_eq!(
        harness::take_source_work_bytes(),
        0,
        "a new authored revision uses shared revision facts, without scanning status bytes"
    );
    input.read_with(visual, |i, _| {
        let _ = i.value();
    });
    assert!(
        harness::take_source_work_bytes() >= note.len(),
        "positive control: legacy native materialization is still observed"
    );
    block_draw(visual);
    reader.update(visual, |r| {
        let stamp = input.read(r.cx()).source_stamp();
        assert!(r.source_indicator_dirty());
        assert!(r.save_source());
        assert_eq!(
            input.read(r.cx()).source_stamp(),
            stamp,
            "Save changes only the baseline"
        );
        assert!(
            !r.source_indicator_dirty(),
            "the saved baseline invalidates paint facts"
        );
        assert!(!r.source_is_dirty());
    });
    block_draw(visual);
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    block_draw(visual);
    reader.read_with(visual, |r, cx| {
        assert!(
            r.source_indicator_dirty(cx),
            "Undo differs from the saved baseline"
        );
        assert!(r.source_is_dirty(cx));
        assert_eq!(input.read(cx).value().as_ref(), note);
    });
    let saved = std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap();
    assert_eq!(saved, note.replacen("Intro", "Changed", 1));
}

#[gpui::test]
fn block_keys_leave_ime_composition_and_commit_settle_alone(cx: &mut TestAppContext) {
    let note = "Intro\n\n![[missing.png]]\n\nEnd\n";
    let (reader, input, visual, _directory) = live_fixture(cx, note);
    input.update(visual, |i, cx| i.set_selected_range(5..5, cx));
    visual.simulate_keystrokes("f2");
    block_draw(visual);
    assert!(
        !input.read_with(visual, |i, _| i.selected_range().is_empty()),
        "positive control: F2 opens the image without an IME"
    );
    visual.simulate_keystrokes("escape");
    block_draw(visual);
    input.update_in(visual, |i, window, cx| {
        i.replace_and_mark_text_in_range(None, "か", None, window, cx);
    });
    block_draw(visual);
    for composing in [true, false] {
        let before = input.read_with(visual, |i, _| (i.value().to_string(), i.selected_range()));
        visual.simulate_keystrokes("f2");
        reader.update(visual, |r| {
            r.enter_focused_block(false, false);
            assert!(r.close_rendered_block());
        });
        block_draw(visual);
        input.read_with(visual, |i, cx| {
            assert_eq!(i.ime_composing(), composing);
            assert!(i.ime_settling(cx));
            assert_eq!((i.value().to_string(), i.selected_range()), before);
        });
        assert!(reader.read_with(visual, |r, _| !r.is_renaming()));
        if composing {
            input.update_in(visual, |i, window, cx| {
                let marked = i.marked_text_range(window, cx);
                assert!(marked.is_some(), "positive control: real preedit");
                i.replace_text_in_range(marked, "漢", window, cx);
            });
            block_draw(visual);
        }
    }
    visual
        .executor()
        .advance_clock(harness::ime_settle() + std::time::Duration::from_millis(100));
    visual.simulate_keystrokes("f2");
    block_draw(visual);
    input.read_with(visual, |i, _| {
        let text = i.value();
        let start = text.find("![[").unwrap();
        assert_eq!(
            i.selected_range(),
            start..start + "![[missing.png]]".len(),
            "positive control: F2 works again after settle"
        );
    });
}

/// #1642: a press on a rendered image lands on its embed's source, not on
/// the raw text that happens to lie under the pointer.
#[gpui::test]
fn a_press_on_a_rendered_image_lands_on_its_embed(cx: &mut TestAppContext) {
    let note = "Intro\n\n![[a-missing-picture-with-a-long-name.png]]\n\nEnd\n";
    let embed = note.find("![[").unwrap();
    let (_reader, input, visual, _directory) = live_fixture(cx, note);
    let image = visual
        .debug_bounds("live-image-unavailable")
        .expect("positive control: the image block is rendered");
    // Right of the start, where the raw source under the pointer is the
    // middle of the embed.
    press(visual, point(image.center().x, image.center().y), 1);
    block_draw(visual);
    input.read_with(visual, |input, _| {
        assert_eq!(input.selected_range(), embed..embed);
    });
}

/// #1621: Enter on the blank lines after a long CSS fence at the end of a
/// note, below a heading, a long link, a table and a callout. Each edit
/// frame is drawn before the background classification returns, as on a
/// slow machine. That frame drew the whole note as source with no anchor:
/// the rows above changed height and the view jumped on every Enter.
#[gpui::test]
fn enter_after_a_fence_below_rendered_blocks_keeps_the_view(cx: &mut TestAppContext) {
    use okilum_shell_text::input_anchor_tests::assert_held;
    let css: String = (0..60)
        .map(|i| format!("  .rule-{i} {{ padding: {i}px; }}\n"))
        .collect();
    let note = format!(
        "# Days Gone\n\n## Section\n\n[a long link label](https://example.com/{})\n\n\
         | a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n> [!note] Callout\n> body\n\n\
         ```css\n{css}```\n\n",
        "x".repeat(300)
    );
    let (reader, visual, _directory) = fixture(cx, &note);
    visual.simulate_resize(size(px(1000.), px(600.)));
    reader.update_in(visual, |r, window| {
        if !r.live_preview_enabled() {
            r.toggle_live_preview(window);
        }
    });
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    input.update(visual, |input, cx| {
        input.set_selected_range(note.len()..note.len(), cx)
    });
    let bounds = viewport::input_bounds(&reader, visual);
    visual.simulate_event(ScrollEvent {
        position: bounds.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
        ..Default::default()
    });
    visual.run_until_parked();
    // The closing fence line, a few rows above the caret.
    let reference = note.rfind("```").unwrap();
    draw_live(&reader, reference, visual);
    visual.run_until_parked();
    let mut before = draw_live(&reader, reference, visual);
    assert!(
        viewport::scroll_offset(&reader, visual).y < px(-200.),
        "positive control: the editor is scrolled"
    );
    input.read_with(visual, |input, _| {
        assert!(input.value().starts_with("# Days Gone"));
    });
    assert!(before.caret.is_some() && before.reference.is_some());
    for key in 1..=8 {
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        });
        let edit = draw_live(&reader, reference, visual);
        input.read_with(visual, |input, _| {
            assert_eq!(
                input.value().len(),
                note.len() + key,
                "Enter {key} reached the editor"
            )
        });
        assert_held(
            &before,
            &edit,
            &format!("Enter {key}, before classification"),
        );
        visual.run_until_parked();
        let adopted = draw_live(&reader, reference, visual);
        assert_held(
            &edit,
            &adopted,
            &format!("Enter {key}, classification adopted"),
        );
        // Blocks measured in that frame take their height in the next one.
        visual.run_until_parked();
        let settled = draw_live(&reader, reference, visual);
        assert_held(&adopted, &settled, &format!("Enter {key}, settled"));
        before = settled;
    }
}

#[gpui::test]
fn save_echo_batches_preserve_editor_projection_and_viewport(cx: &mut TestAppContext) {
    let original = format!(
        "# Echo\n\n{}",
        "**Bold** wrapped paragraph with [[target|label]].\n\n".repeat(80)
    );
    let (reader, visual, dir) = fixture(cx, &original);
    reader.update_in(visual, |r, window| {
        r.toggle_live_preview(window);
        let input = r.editing_input();
        input.update(r.cx(), |input, cx| {
            input.enable_layout_diagnostics();
            input.set_value(format!("{original}Saved\n"), window, cx);
        });
        assert!(r.save_source());
    });
    visual.run_until_parked();
    viewport::set_scroll_offset(&reader, visual, point(px(0.), px(-120.)));
    visual.run_until_parked();
    let snapshot = |r: &harness::ReaderView<'_>, cx: &App| {
        let input_entity = r.editing_input();
        let input = input_entity.read(cx);
        (
            input_entity.entity_id(),
            input.source_stamp(),
            r.editing_presentation_epoch(cx),
            input.selected_range(),
            r.editing_scroll_offset(cx),
            input.value().to_string(),
        )
    };
    let before = reader.read_with(visual, snapshot);
    let work = reader.read_with(visual, |r, _| r.live_preview_completed_navigation_bytes());
    assert!(
        !work.is_empty(),
        "actual classification worker positive control"
    );
    let accepted = reader.read_with(visual, |r, _| r.live_preview_accepted().unwrap());
    assert!(
        before.4.y < px(0.),
        "positive control: genuinely scrolled editor"
    );
    for _ in 0..3 {
        // Same bytes, new metadata: includes sync/save echo that must still be indexed.
        let path = dir.path().join("vault/note.md");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, bytes).unwrap();
        reader.update_in(visual, |r, window| {
            r.apply_vault_changes(
                okilum_core::Changes {
                    changed: ["note.md".to_owned()].into(),
                    directories: [String::new()].into(),
                    ..Default::default()
                },
                window,
            )
        });
        visual.run_until_parked();
        assert_eq!(reader.read_with(visual, snapshot), before);
        reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.live_preview_completed_navigation_bytes(),
                work,
                "same-byte metadata echo cannot reparse classification"
            );
            let (_, report) = okilum_core::open_diagnostics::capture(|| {
                assert!(r.live_preview_checked_origin_provider(cx).is_some());
            });
            assert!(!report.counts.contains_key("link_parse_bytes"));
            assert!(!report.phases.contains_key("parse"));
        });
        reader.read_with(visual, |r, _| {
            assert!(Arc::ptr_eq(
                &accepted,
                r.live_preview_accepted().as_ref().unwrap()
            ))
        });
    }
    // Different bytes must not be hidden by the echo guard.
    std::fs::write(dir.path().join("vault/note.md"), "# Real external change\n").unwrap();
    reader.update_in(visual, |r, window| {
        r.apply_vault_changes(
            okilum_core::Changes {
                changed: ["note.md".to_owned()].into(),
                ..Default::default()
            },
            window,
        )
    });
    visual.run_until_parked();
    let after = reader.read_with(visual, snapshot);
    assert_ne!(after.1, before.1);
    assert_eq!(after.5, "# Real external change\n");
}

#[gpui::test]
fn layout_counter_sampling_does_not_request_presentation_changes(cx: &mut TestAppContext) {
    let (reader, visual, _) = fixture(cx, ORIGINAL);
    reader.update_in(visual, |r, window| {
        let input = r.editing_input();
        input.update(r.cx(), |input, _| input.enable_layout_diagnostics());
        r.toggle_live_preview(window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        let input_entity = r.editing_input();
        let input = input_entity.read(cx);
        let counts = input.layout_diagnostics().unwrap();
        let epoch = r.editing_presentation_epoch(cx);
        for _ in 0..100 {
            assert_eq!(input.layout_diagnostics(), Some(counts));
            assert_eq!(r.editing_presentation_epoch(cx), epoch);
        }
    });
}

#[gpui::test]
fn find_returns_to_source_and_live_preview_closes_source_search(cx: &mut TestAppContext) {
    let (reader, visual, _) = fixture(cx, ORIGINAL);
    reader.update_in(visual, |r, window| {
        r.open_source_find();
        let input = r.editing_input();
        assert!(input.read(r.cx()).search_session().open);
        r.toggle_live_preview(window);
        let input = r.editing_input();
        assert!(!input.read(r.cx()).search_session().open);
        // Positive control: native search must be disabled while projected.
        input.update(r.cx(), |input, cx| input.open_search(false, cx));
        assert!(!input.read(r.cx()).search_session().open);
        let stamp = input.read(r.cx()).source_stamp();
        r.open_source_find();
        assert!(!r.live_preview_enabled());
        assert!(input.read(r.cx()).search_session().open);
        assert_eq!(input.read(r.cx()).source_stamp(), stamp);
        assert_eq!(input.read(r.cx()).value().as_ref(), ORIGINAL);
    });
}

#[gpui::test]
fn closing_find_restores_live_preview_but_preserves_source(cx: &mut TestAppContext) {
    let (reader, visual, _) = fixture(cx, ORIGINAL);
    reader.update_in(visual, |r, window| r.toggle_live_preview(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    let stamp = input.read_with(visual, |input, _| input.source_stamp());
    // The menu action, including repeated activation, must remember Live Preview.
    reader.update_in(visual, |r, window| {
        r.open_find(window);
        r.open_find(window);
        assert!(!r.live_preview_enabled());
        assert!(input.read(r.cx()).search_session().open);
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(!input.read(cx).search_session().open);
        assert!(r.live_preview_enabled());
        assert_eq!(input.read(cx).source_stamp(), stamp);
        assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
    });
    // The toolbar close uses this same EditorState close notification.
    reader.update_in(visual, |r, window| r.open_find(window));
    input.update(visual, |input, cx| input.close_search(cx));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(r.live_preview_enabled()));
    reader.update_in(visual, |r, window| {
        r.toggle_live_preview(window);
        r.open_find(window);
    });
    input.update(visual, |input, cx| input.close_search(cx));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(!r.live_preview_enabled()));
}

/// #2484: a successful Source search must keep its actual glyph position
/// when the large document returns to projected layout. The caret remains
/// elsewhere: Find does not move the editing selection.
#[gpui::test]
fn issue2484_large_find_close_keeps_match_visible(cx: &mut TestAppContext) {
    use gpui_component::WindowExt as _;
    let query = "Concurrent identical first submissions";
    let block = "## Section\n\nA public **paragraph** with `code` and enough text to wrap. ".to_owned()
        + &"More documentation text. ".repeat(12)
        + "\n\n> A quoted explanation.\n\n- First list entry\n- Second list entry\n\n```rust\nfn example() {}\n```\n\n";
    let note = format!(
        "# Large public note\n\n{}## Acceptance\n\n1. {query} return one original conversation.\n\n{}",
        block.repeat(220), block.repeat(90)
    );
    assert!(note.len() >= 120 * 1024);
    let (reader, visual, _directory) = fixture(cx, &note);
    visual.simulate_resize(size(px(1600.), px(1000.)));
    reader.update_in(visual, |r, window| r.toggle_live_preview(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    let untouched = input.read_with(visual, |i, _| (i.source_stamp(), i.selected_range()));
    let at = note.find(query).unwrap();
    reader.update_in(visual, |r, window| {
        // A cold heading/Back handoff can finish after Find is opened.
        // Search leaves the editing selection unchanged, so revision and
        // selection alone cannot cancel that earlier placement.
        r.place_editor_at_reader_block(2, window);
        r.open_find(window);
    });
    visual.run_until_parked();
    input.update(visual, |i, cx| {
        i.set_search_query(query, false, cx);
        assert_eq!(i.next_search_match(cx), Some(at..at + query.len()));
        assert_eq!(i.search_session().matcher.len(), 1);
        assert_eq!(i.search_session().matcher.current_match_index(), 0);
    });
    visual.run_until_parked();
    let before = input.read_with(visual, |i, _| {
        let bounds = i
            .range_to_bounds(&(at..at + query.len()))
            .expect("Source match has painted geometry");
        assert!(
            i.input_bounds().contains(&bounds.center()),
            "1/1 match is visible in Source"
        );
        diagnostic_error!("ISSUE2484_FIND_POSITIVE_CONTROL=1/1 y={:?}", bounds.top());
        bounds.top() - i.input_bounds().top()
    });
    input.update(visual, |i, cx| i.close_search(cx));
    visual.run_until_parked();
    for _ in 0..4 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_shown());
        assert!(
            r.link_notice().is_none(),
            "reachable landing: {:?}",
            r.link_notice()
        );
        let i = input.read(cx);
        assert_eq!(i.value().as_ref(), note);
        assert_eq!(
            (i.source_stamp(), i.selected_range()),
            untouched,
            "Find and projection do not edit or move the editing caret"
        );
        let bounds = i
            .range_to_bounds(&(at..at + query.len()))
            .expect("#2484: match must remain laid out after Find closes");
        assert!(
            i.input_bounds().contains(&bounds.center()),
            "#2484: match must remain visible"
        );
        let after = bounds.top() - i.input_bounds().top();
        assert!(
            (after - before).abs() < px(1.),
            "#2484: matched row moved: {before:?} -> {after:?}"
        );
    });
    reader.update(visual, |r| {
        r.set_link_notice(Some("The document did not finish rendering at the requested position. Heading/Back landing failed; try again.".into()));
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            window.notifications(cx).len(),
            1,
            "positive control: the stale landing error is actually displayed"
        )
    });
    input.update_in(visual, |i, window, cx| {
        i.set_selected_range(at..at, cx);
        i.replace_text_in_range(None, "x", window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(
            r.link_notice().is_none(),
            "an obsolete landing error must not remain while editing"
        )
    });
    reader.read_with(visual, |r, _| {
        assert!(
            !r.has_displayed_notice(),
            "typing immediately retires the presented landing notice"
        );
    });
    // The existing notification lifecycle keeps an exiting toast mounted
    // for 200 ms, ticking every 50 ms. No further edit or autosave (300 ms)
    // is needed to finish its normal dismissal.
    visual.executor().advance_clock(Duration::from_millis(250));
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(
            window.notifications(cx).is_empty(),
            "editing must retire the displayed toast, not just its backing field"
        )
    });
    visual.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    });
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        assert_eq!(i.value().as_ref(), note, "Undo after returning from Find")
    });
}

#[gpui::test]
fn issue2484_large_heading_landing_prepares_without_painted_list(cx: &mut TestAppContext) {
    let note = format!(
        "# Start\n\n{}## Landing\n\n{}",
        "A paragraph of public documentation.\n\n".repeat(2600),
        "Tail.\n\n".repeat(4500)
    );
    assert!(note.len() >= 120 * 1024);
    let (reader, visual, _directory) = fixture(cx, &note);
    let block = reader.read_with(visual, |r, _| r.outline_block("Landing").unwrap());
    reader.update(visual, |r| {
        // Session restoration can publish a prepared replacement while the
        // editor is already visible. This new list has never been painted.
        assert_eq!(r.replace_pane_content_markdown(&note), 0);
        r.scroll_to_block(block);
    });
    for _ in 0..105 {
        visual.executor().advance_clock(Duration::from_millis(50));
        visual.run_until_parked();
    }
    reader.read_with(visual, |r, cx| {
        assert!(!r.has_pending_landing(), "reachable heading must finish");
        assert!(
            r.link_notice().is_none(),
            "#2484: hidden Reader landing failed: {:?}",
            r.link_notice()
        );
        assert_eq!(r.content_scroll_top_item_ix(cx), block);
    });
}

#[gpui::test]
fn issue2484_large_live_heading_and_back_land_on_visible_editor(cx: &mut TestAppContext) {
    let note = format!(
        "# Start\n\n{}## Landing\n\n{}",
        "Public **documentation** paragraph.\n\n".repeat(3200),
        "Following paragraph.\n\n".repeat(900)
    );
    assert!(note.len() >= 120 * 1024);
    let line = note[..note.find("## Landing").unwrap()]
        .bytes()
        .filter(|b| *b == b'\n')
        .count();
    let (reader, visual, _directory) = fixture(cx, &note);
    reader.update_in(visual, |r, window| {
        r.toggle_live_preview(window);
        r.open_note_at("note.md", Some("Landing"), window);
    });
    for _ in 0..8 {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(50));
    }
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_shown(), "heading keeps Live Preview");
        let input = r.editing_input();
        let i = input.read(cx);
        assert_eq!(
            r.editing_top_visible_line(cx),
            Some(line),
            "large heading is visible"
        );
        assert_eq!(i.cursor_position().line as usize, line);
        assert!(r.link_notice().is_none(), "{:?}", r.link_notice());
    });
    reader.update_in(visual, |r, window| r.open_note("target.md", window));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.current_rel(), "target.md", "navigation positive control")
    });
    reader.update_in(visual, |r, window| r.history_move(-1, window));
    for _ in 0..110 {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(50));
    }
    reader.read_with(visual, |r, cx| {
        assert_eq!(r.current_rel(), "note.md");
        assert!(r.live_preview_shown(), "Back keeps Live Preview");
        assert_eq!(
            r.editing_top_visible_line(cx),
            Some(line),
            "Back restores the large-note heading"
        );
        assert!(!r.has_pending_landing());
        assert!(
            r.link_notice().is_none(),
            "Back must not time out: {:?}",
            r.link_notice()
        );
    });
}

#[gpui::test]
fn issue2484_closed_find_supersedes_pending_editor_handoff(cx: &mut TestAppContext) {
    let (reader, visual, _directory) = fixture(cx, ORIGINAL);
    let input = reader.read_with(visual, |r, _| r.editing_input());
    let untouched = input.read_with(visual, |i, _| (i.source_stamp(), i.selected_range()));
    reader.update_in(visual, |r, window| {
        r.place_editor_at_reader_block(1, window);
        let activation = input.read(r.cx()).search_activation_revision();
        r.open_find(window);
        assert!(
            input.read(r.cx()).search_activation_revision() > activation,
            "positive control: Find really opened"
        );
        input.update(r.cx(), |i, cx| i.close_search(cx));
        assert!(
            !input.read(r.cx()).search_session().open,
            "Find closed before the old placement can complete"
        );
    });
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        assert_eq!((i.source_stamp(), i.selected_range()), untouched, "a completed Find supersedes the old Reader position even without an edit or caret move");
        assert_eq!(i.value().as_ref(), ORIGINAL);
    });
}

#[gpui::test]
fn issue2484_editor_handoff_preserves_later_sidebar_focus(cx: &mut TestAppContext) {
    let (reader, visual, _directory) = fixture(cx, ORIGINAL);
    let input = reader.read_with(visual, |r, _| r.editing_input());
    reader.update_in(visual, |r, window| {
        r.place_editor_at_reader_block(1, window);
        r.focus_sidebar_search(window);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| {
        assert_eq!(
            input.read(r.cx()).cursor_position().line,
            2,
            "positive control: the Reader-to-editor placement completed"
        );
        assert!(
            r.sidebar_search_is_focused(window),
            "a late landing must not steal focus from the next action"
        );
        assert_eq!(input.read(r.cx()).value().as_ref(), ORIGINAL);
    });
}

#[gpui::test]
fn theme_changes_reuse_classification_without_editing_source(cx: &mut TestAppContext) {
    let (reader, visual, directory) = fixture(cx, ORIGINAL);
    reader.update_in(visual, |r, window| r.toggle_live_preview(window));
    visual.run_until_parked();
    let (accepted, stamp, height) = reader.read_with(visual, |r, cx| {
        let input = r.editing_input();
        (
            r.live_preview_accepted().unwrap(),
            input.read(cx).source_stamp(),
            input.read(cx).line_height(),
        )
    });
    for mode in [
        gpui_component::ThemeMode::Dark,
        gpui_component::ThemeMode::Light,
    ] {
        visual.update(|window, cx| harness::set_appearance(Some(mode), None, window, cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        reader.read_with(visual, |r, cx| {
            let input = r.editing_input();
            assert!(Arc::ptr_eq(
                &accepted,
                r.live_preview_accepted().as_ref().unwrap()
            ));
            assert_eq!(
                r.live_preview_colors(),
                Some(harness::projection_colors(cx))
            );
            assert_eq!(input.read(cx).source_stamp(), stamp);
            assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
            assert_eq!(input.read(cx).line_height(), height);
            assert!(!r.editing_store_dirty());
        });
        let epoch = reader.read_with(visual, |r, cx| r.editing_presentation_epoch(cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.editing_presentation_epoch(cx),
                epoch,
                "unchanged palette must not reinstall its provider on redraw"
            );
        });
    }
    assert_eq!(
        std::fs::read(directory.path().join("vault/note.md")).unwrap(),
        ORIGINAL.as_bytes()
    );
}

#[gpui::test]
fn latest_only_classification_rejects_stale_notes_and_preserves_large_source(
    cx: &mut TestAppContext,
) {
    let (reader, visual, directory) = fixture(cx, ORIGINAL);
    let input = reader.update_in(visual, |r, window| {
        r.toggle_live_preview(window);
        assert!(
            r.live_preview_in_flight(),
            "positive control: actual background classification started"
        );
        let input = r.editing_input();
        input.update(r.cx(), |s, cx| {
            s.replace_text_in_range(Some(0..0), "first ", window, cx)
        });
        input.update(r.cx(), |s, cx| {
            s.replace_text_in_range(Some(0..0), "latest ", window, cx)
        });
        input
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(!r.live_preview_in_flight() && !r.live_preview_queued());
        let p = r.live_preview_accepted().unwrap();
        assert_eq!(p.source().stamp, input.read(cx).source_stamp());
        assert_eq!(
            p.source().text.as_ref(),
            ORIGINAL.replacen('\u{feff}', "\u{feff}latest first ", 1)
        );
        let display = p.compose(p.source(), &ActiveSource::default()).unwrap();
        assert_ne!(
            display.text(),
            p.source().text.as_ref(),
            "positive control: non-active Markdown is concealed"
        );
    });
    reader.update_in(visual, |r, window| {
        input.update(r.cx(), |s, cx| {
            s.replace_text_in_range(Some(0..0), "pending ", window, cx)
        });
        r.schedule_live_preview();
        assert!(r.live_preview_in_flight());
        assert!(r.leave_source());
        r.open_note("target.md", window);
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert_eq!(
            r.current_rel(),
            "target.md",
            "actual next note was accepted"
        );
        assert!(r.is_editing(), "chosen editor restored after selection");
        assert_ne!(
            r.editing_input(),
            input,
            "the next note owns a new actual editor"
        );
        assert!(
            r.source_live_preview(),
            "actual note selection restores the chosen Live Preview mode"
        );
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        let current_input = r.editing_input();
        assert_ne!(current_input, input);
        assert_eq!(
            r.live_preview_accepted().unwrap().source().text.as_ref(),
            "# Other\n\n**target**\n"
        );
        assert_eq!(
            current_input.read(cx).value().as_ref(),
            "# Other\n\n**target**\n"
        );
    });
    let large = format!(
        "# {}\r\n",
        "🧠".repeat(okilum_core::source_classifier::MAX_BYTES / 4 + 1)
    );
    reader.update_in(visual, |r, window| {
        let current_input = r.editing_input();
        current_input.update(r.cx(), |s, cx| s.set_value(large.clone(), window, cx));
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_accepted().is_none());
        assert_eq!(r.editing_input().read(cx).value().as_ref(), large);
    });
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/target.md")).unwrap(),
        "# Other\n\n**target**\n"
    );
}

#[gpui::test]
fn glyph_toggle_preserves_buffer_undo_copy_and_durable_conflict(cx: &mut TestAppContext) {
    let (reader, visual, directory) = fixture(cx, ORIGINAL);
    let input = reader.read_with(visual, |r, _| r.editing_input());
    let stamp = input.read_with(visual, |i, _| i.source_stamp());
    let toggle = visual.debug_bounds("reader-live-preview").unwrap().center();
    visual.simulate_click(toggle, Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_enabled());
        assert_eq!(input.read(cx).source_stamp(), stamp);
        assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
        assert!(!r.editing_store_dirty());
    });
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            i.set_selected_range(0..ORIGINAL.len(), cx);
            assert_eq!(
                i.text_for_range(0..ORIGINAL.encode_utf16().count(), &mut None, window, cx)
                    .as_deref(),
                Some(ORIGINAL)
            );
        })
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-c");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-c");
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some(ORIGINAL)
        )
    });
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            i.set_selected_range(0..0, cx);
            i.replace_text_in_range(Some(0..0), "local ", window, cx);
        })
    });
    visual.run_until_parked();
    // Actual toolbar clicks must not save on focus loss or create history
    // transactions. The single mode toggle offers the other mode (#992).
    for id in ["reader-source", "reader-live-preview"] {
        assert!(visual
            .debug_bounds(if id == "reader-source" {
                "reader-live-preview"
            } else {
                "reader-source"
            })
            .is_none());
        let toggle = visual.debug_bounds(id).unwrap().center();
        visual.simulate_click(toggle, Modifiers::default());
        visual.run_until_parked();
    }
    reader.read_with(visual, |r, _| assert!(r.live_preview_enabled()));
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
        ORIGINAL
    );
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    input.read_with(visual, |i, _| assert_eq!(i.value().as_ref(), ORIGINAL));
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-shift-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-y");
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        assert_eq!(
            i.value().as_ref(),
            ORIGINAL.replacen('\u{feff}', "\u{feff}local ", 1)
        )
    });
    std::fs::write(directory.path().join("vault/note.md"), "external").unwrap();
    reader.update(visual, |r| {
        assert!(!r.save_source());
        assert!(r.editing_conflict_detected());
    });
    let journal = std::fs::read_dir(directory.path().join("state/editor-drafts"))
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|x| x == "json"))
        .unwrap()
        .path();
    let draft: serde_json::Value =
        serde_json::from_slice(&std::fs::read(journal).unwrap()).unwrap();
    assert_eq!(
        draft["text"].as_str(),
        Some(ORIGINAL.replacen('\u{feff}', "\u{feff}local ", 1).as_str())
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
        "external"
    );
}
#[gpui::test]
fn native_reveal_drag_graphemes_and_ime_bridge_keep_source_coordinates(cx: &mut TestAppContext) {
    let original = "# Title\n\n**Ж** e\u{301} 🧠\n\nend\n";
    let (reader, visual, _directory) = fixture(cx, original);
    reader.update_in(visual, |r, window| r.toggle_live_preview(window));
    visual.run_until_parked();
    let input = reader.read_with(visual, |r, _| r.editing_input());
    let start = original.find('Ж').unwrap();
    let end = original.find('🧠').unwrap();
    let from = viewport::range_to_bounds(&reader, visual, &(start..start + 2))
        .unwrap()
        .center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let to = {
        let bounds = viewport::range_to_bounds(&reader, visual, &(end..end + 4)).unwrap();
        point(bounds.right(), bounds.center().y)
    };
    visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    input.read_with(visual, |i, _| {
        let selection = i.selected_range();
        assert!(
            original.is_char_boundary(selection.start) && original.is_char_boundary(selection.end)
        );
        assert!(
            original[selection].contains("e\u{301} 🧠"),
            "drag selects authored Unicode through reveal"
        );
        assert_eq!(i.value().as_ref(), original);
    });
    let combining = original.find("e\u{301}").unwrap();
    reader.update(visual, |r| {
        let cx = r.cx();
        input.update(cx, |i, cx| i.set_selected_range(combining..combining, cx))
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("right");
    input.read_with(visual, |i, _| {
        assert_eq!(i.cursor(), combining + "e\u{301}".len())
    });
    visual.simulate_keystrokes("left");
    input.read_with(visual, |i, _| assert_eq!(i.cursor(), combining));
    visual.simulate_keystrokes("home");
    input.read_with(visual, |i, _| {
        assert_eq!(i.cursor(), original.find("**Ж").unwrap())
    });
    visual.simulate_keystrokes("end");
    input.read_with(visual, |i, _| assert_eq!(i.cursor(), end + 4));
    reader.update_in(visual, |r, window| {
        let cx = r.cx();
        input.update(cx, |i, cx| {
            let eof = original.encode_utf16().count();
            i.replace_and_mark_text_in_range(Some(eof..eof), "中", Some(0..1), window, cx);
            assert_eq!(i.marked_text_range(window, cx), Some(eof..eof + 1));
            assert_eq!(i.value().as_ref(), format!("{original}中"));
            i.unmark_text(window, cx);
        })
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.toggle_live_preview(window));
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-z");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-z");
    visual.run_until_parked();
    input.read_with(visual, |i, _| assert_eq!(i.value().as_ref(), original));
}
fn legacy_equivalent(actual: &dyn SourceProjection, expected: &dyn SourceProjection) {
    use okilum_shell_editor::projection::{ConcealBias, ProjectedByte, SourceByte};
    assert_eq!(actual.source().stamp, expected.source().stamp);
    assert_eq!(actual.text(), expected.text());
    assert_eq!(actual.styles(), expected.styles());
    assert_eq!(actual.line_scales(), expected.line_scales());
    assert_eq!(actual.blocks(), expected.blocks());
    assert_eq!(
        format!("{:?}", actual.markers()),
        format!("{:?}", expected.markers())
    );
    for offset in 0..=actual.source().text.len() {
        for bias in [ConcealBias::Left, ConcealBias::Right] {
            assert_eq!(
                actual.to_projected(SourceByte(offset), bias),
                expected.to_projected(SourceByte(offset), bias)
            );
        }
    }
    for offset in 0..=actual.text().len() {
        for bias in [ConcealBias::Left, ConcealBias::Right] {
            assert_eq!(
                actual.to_source(ProjectedByte(offset), bias),
                expected.to_source(ProjectedByte(offset), bias)
            );
        }
    }
    for marker in actual.markers() {
        assert_eq!(
            actual.marker_scope_is_raw(&marker.scope),
            expected.marker_scope_is_raw(&marker.scope)
        );
    }
}

#[gpui::test]
fn actual_latest_inputs_keep_legacy_metadata_and_one_navigation_producer(cx: &mut TestAppContext) {
    let original = "# Heading\r\n\r\n| a | b |\r\n| - | - |\r\n| c | d |\r\n\r\n**tail** e\u{301} 👩‍💻 [[target|alias]]\r\n";
    let (reader, visual, _dir) = fixture(cx, original);
    reader.update_in(visual, |r, window| r.set_live_preview(true, window));
    visual.run_until_parked();
    let held = reader.read_with(visual, |r, _| r.live_preview_accepted().unwrap());
    let expected = CachedProvider::classify(held.source().clone());
    for insert in ["x", "y"] {
        reader.update_in(visual, |r, window| {
            let input = r.editing_input();
            input.update(r.cx(), |i, cx| {
                let at = i.value().find("** e").unwrap();
                i.set_selected_range(at..at, cx);
                i.replace(insert, window, cx);
            });
            r.schedule_live_preview();
            assert!(Arc::ptr_eq(
                r.live_preview_accepted().as_ref().unwrap(),
                &held
            ));
            let snapshot = input.read(r.cx()).source_snapshot();
            let active = ActiveSource {
                anchor: okilum_shell_editor::projection::SourceByte(snapshot.text.len()),
                head: okilum_shell_editor::projection::SourceByte(snapshot.text.len()),
                ..Default::default()
            };
            let actual = held.compose(&snapshot, &active).unwrap();
            let reference = expected.compose(&snapshot, &active).unwrap();
            legacy_equivalent(actual.as_ref(), reference.as_ref());
            assert!(
                !actual.blocks().is_empty(),
                "rendered table above dirty tail remains rendered"
            );
        });
    }
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        let source = r.editing_input().read(cx).value();
        assert!(source.contains("tailxy"));
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
        let reports = r.live_preview_worker_reports();
        assert_eq!(
            reports.len(),
            3,
            "initial cold, old physical job, latest queued job"
        );
        assert_eq!(reports[0].counts["link_parse_bytes"], original.len() as u64);
        assert_eq!(
            reports[1].counts["link_parse_bytes"],
            (original.len() + 1) as u64
        );
        assert_eq!(reports[2].counts["link_parse_bytes"], source.len() as u64);
        assert!(reports.iter().all(|r| r.phases["parse"].calls > 0));
        assert!(!r.live_preview_in_flight() && !r.live_preview_queued());
    });
}

#[gpui::test]
fn actual_refusal_restore_and_binding_checks_do_not_adopt_old_work(cx: &mut TestAppContext) {
    let (reader, visual, _dir) = fixture(cx, ORIGINAL);
    reader.update_in(visual, |r, window| {
        r.set_live_preview(true, window);
        let old_key = r.live_preview_running_key().unwrap();
        r.set_live_preview(false, window); // Refusal supersedes before return.
        r.set_live_preview(true, window); // Same bytes, distinct new attempt.
        let live = r.live_preview_input().unwrap();
        assert!(!r.live_preview_is_pending(&old_key, Some(&live)));
        assert!(r.live_preview_queued());
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        let root = r.vault_root();
        let path = r.current_rel().to_owned();
        assert!(r.live_preview_checked_self_provider().is_some());
        r.set_vault_root(root.join("different-owner-root"));
        r.schedule_live_preview();
        assert!(r.live_preview_checked_self_provider().is_none());
        r.set_vault_root(root);
        r.set_current_rel("foreign.md".into());
        r.schedule_live_preview();
        assert!(r.live_preview_checked_self_provider().is_none());
        r.set_current_rel(path);
        // An exact held legacy snapshot is reusable, not fresh Nav admission.
        assert!(r.live_preview_checked_self_provider().is_some());
        let live = r.live_preview_input().unwrap();
        assert!(r.live_preview_session_current_is_none(Some(&live)));
    });
}

#[gpui::test]
async fn real_park_resume_failed_move_and_deferred_save_echo_keep_delivery_owned(
    cx: &mut TestAppContext,
) {
    let original =
        "# Heading\n\n| a | b |\n| - | - |\n| c | d |\n\n[target](target.md)\n\n**tail**\n";
    let (reader, visual, dir) = fixture(cx, original);
    std::fs::create_dir(dir.path().join("vault/New")).unwrap();
    reader.update_in(visual, |r, window| r.set_live_preview(true, window));
    visual.run_until_parked();
    let baseline = reader.read_with(visual, |r, _| r.live_preview_accepted().unwrap());
    let preview = okilum_core::link_rewrite::Preview::prepare(
        &dir.path().join("vault"),
        "target.md",
        "New/target.md",
    )
    .unwrap();
    assert!(
        preview.editor_paths().contains(&"note.md".to_owned()),
        "explicit Markdown destination actually changes, so the real move must park this note"
    );
    let old = reader.update_in(visual, |r, window| {
        let input = r.editing_input();
        // A real reset changes generation even though the final bytes return.
        input.update(r.cx(), |i, cx| {
            i.set_value(format!("{original} "), window, cx)
        });
        input.update(r.cx(), |i, cx| i.set_value(original, window, cx));
        r.schedule_live_preview();
        let old = r.live_preview_pending_marker().unwrap();
        assert!(
            old.get(),
            "actual classification task pending before real park"
        );
        old
    });
    let task = reader.update_in(visual, |r, window| {
        assert!(r.save_source());
        assert!(!r.source_is_dirty());
        let input = r.editing_input();
        let task = r.apply_link_move(&preview, window).unwrap();
        assert!(
            r.move_applying() && !r.is_editing(),
            "actual Editing::park path"
        );
        assert!(!input.read(r.cx()).is_editable());
        task
    });
    assert!(task.await.unwrap());
    assert!(
        !old.get(),
        "canceled pre-poll job settles its OWN marker; no parse is claimed for it"
    );
    reader.update_in(visual, |r, window| {
        r.finish_move_editor();
        r.sync_move_input(window); // The real complete_move synchronization hook.
        assert!(
            r.live_preview_in_flight(),
            "explicit resume starts latest work"
        );
        assert!(Arc::ptr_eq(
            r.live_preview_accepted().as_ref().unwrap(),
            &baseline
        ));
        let input = r.editing_input();
        let text = input.read(r.cx()).value();
        assert!(text.contains("New/target"));
        let expected = CachedProvider::classify(baseline.source().clone());
        let snapshot = SourceSnapshot {
            stamp: input.read(r.cx()).source_stamp(),
            text: okilum_shell_editor::projection::SourceText::from(text.as_ref()),
        };
        let active = ActiveSource::default();
        legacy_equivalent(
            baseline.compose(&snapshot, &active).unwrap().as_ref(),
            expected.compose(&snapshot, &active).unwrap().as_ref(),
        );
        input.update(r.cx(), |i, _| i.enable_layout_diagnostics());
        let before_echo = {
            let epoch = r.editing_presentation_epoch();
            let i = input.read(r.cx());
            (i.source_stamp(), epoch, i.selected_range(), i.scroll_offset(), i.value())
        };
        let flight = r.live_preview_pending_marker().unwrap();
        let file = dir.path().join("vault/note.md");
        std::fs::write(&file, std::fs::read(&file).unwrap()).unwrap();
        r.apply_vault_changes(
            okilum_core::Changes {
                changed: ["note.md".into()].into(),
                ..Default::default()
            },
            window,
        );
        let after_echo = {
            let epoch = r.editing_presentation_epoch();
            let i = input.read(r.cx());
            (i.source_stamp(), epoch, i.selected_range(), i.scroll_offset(), i.value())
        };
        assert_eq!(
            after_echo, before_echo,
            "same-byte echo while resumed work is pending does not reinstall/reset native presentation"
        );
        assert!(
            Rc::ptr_eq(&flight, &r.live_preview_pending_marker().unwrap()),
            "echo cannot launch a second classification worker"
        );
        // A real autosave starts while resumed classification is pending.
        input.update(r.cx(), |i, cx| i.replace("x", window, cx));
    });
    let saved_text = reader.update_in(visual, |r, window| {
        let saved_text = r
            .trigger_autosave(window)
            .expect("REAL autosave worker is pending");
        let sources = std::collections::HashMap::from([(
            r.current_rel().to_owned(),
            std::fs::read_to_string(r.editing_store_path()).unwrap(),
        )]);
        // Separate consumer-boundary proof: deliver the EXISTING publication
        // callback during an actual save. apply_vault_changes is asynchronous;
        // the full entry/echo regression above and its drained test stay separate.
        r.reconcile_inventory_document(&sources, window);
        assert!(
            r.editing_refresh_deferred(),
            "DELIVERED consumer callback defers behind the REAL pending save"
        );
        saved_text
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(!r.editing_refresh_deferred() && !r.editing_conflict_detected());
        assert_eq!(r.editing_input().read(cx).value().as_ref(), &*saved_text);
        assert_eq!(
            std::fs::read_to_string(r.editing_store_path()).unwrap(),
            saved_text
        );
        assert_eq!(
            *r.live_preview_completed_navigation_bytes().last().unwrap(),
            saved_text.len() as u64
        );
        let reports = r.live_preview_worker_reports();
        assert!(reports.last().unwrap().phases["parse"].calls > 0);
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
        assert!(!r.live_preview_in_flight());
        assert!(
            reports.len() >= 2,
            "actual baseline/resumed cold worker controls"
        );
    });
    // A destination race fails a REAL move, then the real resume hook recovers.
    let failed = okilum_core::link_rewrite::Preview::prepare(
        &dir.path().join("vault"),
        "New/target.md",
        "target.md",
    )
    .unwrap();
    std::fs::write(dir.path().join("vault/target.md"), "destination raced").unwrap();
    let task = reader.update_in(visual, |r, window| {
        r.apply_link_move(&failed, window).unwrap()
    });
    let outcome = task.await;
    assert!(!matches!(outcome, Ok(true)));
    reader.update_in(visual, |r, window| {
        r.finish_move_editor();
        r.sync_move_input(window);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
        assert!(!r.live_preview_in_flight());
    });
}

#[gpui::test]
fn real_close_and_different_root_reopen_retire_only_the_old_flight(cx: &mut TestAppContext) {
    let (reader, visual, _dir) = fixture(cx, ORIGINAL);
    let old = reader.update_in(visual, |r, window| {
        r.set_live_preview(true, window);
        r.live_preview_pending_marker().unwrap()
    });
    assert!(old.get());
    visual.update(|window, _| window.remove_window());
    drop(reader);
    let (reader, visual, _other_dir) = fixture(cx, ORIGINAL);
    let new = reader.update_in(visual, |r, window| {
        r.set_live_preview(true, window);
        r.live_preview_pending_marker().unwrap()
    });
    assert!(!Rc::ptr_eq(&old, &new));
    visual.run_until_parked();
    assert!(!old.get() && !new.get());
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
    });
}

#[gpui::test]
fn real_own_path_rename_recreates_the_reader_editing_owner(cx: &mut TestAppContext) {
    let (reader, visual, dir) = fixture(cx, ORIGINAL);
    reader.update_in(visual, |r, window| r.set_live_preview(true, window));
    visual.run_until_parked();
    // Persist the LP preference through the REAL exit/reopen path first.
    reader.update_in(visual, |r, window| r.toggle_source(window));
    visual.run_until_parked();
    reader.update_in(visual, |r, window| r.open_live_preview(window));
    visual.run_until_parked();
    let owner = reader.read_with(visual, |r, _| r.live_preview_owner());
    reader.update_in(visual, |r, window| {
        r.rename_note_title(window);
        r.set_renaming_value("renamed.md", window);
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert_eq!(r.current_rel(), "renamed.md");
        assert!(!dir.path().join("vault/note.md").exists());
        assert!(
            r.live_preview_owner() != owner,
            "actual rename/complete_move retires old Editing"
        );
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
    });
}
#[gpui::test]
fn real_find_refusal_before_first_poll_requires_new_delivery_on_restore(cx: &mut TestAppContext) {
    let (reader, visual, _dir) = fixture(cx, ORIGINAL);
    let (old, latest) = reader.update_in(visual, |r, window| {
        r.set_live_preview(true, window);
        let old_key = r.live_preview_running_key().unwrap();
        let old_busy = r.live_preview_pending_marker().unwrap();
        let live = r.live_preview_input().unwrap();
        r.open_source_find(); // Real direct enabled=false/source-clear path.
        assert!(r.live_preview_input().is_none());
        assert!(!r.live_preview_is_pending(&old_key, Some(&live)));
        let input = r.editing_input();
        assert!(input.read(r.cx()).search_session().open);
        r.toggle_live_preview(window); // Actual restore path closes native Find.
        let latest_key = r.live_preview_running_key().unwrap();
        let latest_busy = r.live_preview_pending_marker().unwrap();
        assert!(!Rc::ptr_eq(&old_busy, &latest_busy));
        assert!(r.live_preview_is_pending(&latest_key, Some(&live)));
        (old_busy, latest_busy)
    });
    visual.run_until_parked();
    assert!(!old.get() && !latest.get());
    reader.read_with(visual, |r, cx| {
        assert_eq!(
            r.live_preview_completed_navigation_bytes(),
            vec![ORIGINAL.len() as u64],
            "the canceled pre-poll request is not a completed immutable parse"
        );
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
    });
}
#[gpui::test]
fn refused_actual_reader_inputs_have_zero_snapshot_construction_calls(cx: &mut TestAppContext) {
    let (reader, visual, _dir) = fixture(cx, ORIGINAL);
    let snapshot_construction_calls = |r: &okilum_core::open_diagnostics::Report| {
        r.phases
            .get("reader_projection_snapshot")
            .map_or(0, |phase| phase.calls)
    };
    reader.update_in(visual, |r, window| {
        let input = r.editing_input();
        assert!(!r.live_preview_enabled());
        let (_, source_work) = okilum_core::open_diagnostics::capture(|| {
            input.update(r.cx(), |i, cx| i.replace("x", window, cx));
            r.schedule_live_preview();
        });
        assert_eq!(
            snapshot_construction_calls(&source_work),
            0,
            "ordinary Source mode has zero snapshot construction calls"
        );
        let large = format!(
            "# {}\n",
            "🧠".repeat(okilum_core::source_classifier::MAX_BYTES / 4 + 1)
        );
        assert!(large.len() > okilum_core::source_classifier::MAX_BYTES);
        let (_, refused_work) = okilum_core::open_diagnostics::capture(|| {
            input.update(r.cx(), |i, cx| i.set_value(large, window, cx));
            r.schedule_live_preview();
            r.set_live_preview(true, window); // Oversized LP also refuses before copying.
            r.schedule_live_preview();
        });
        assert_eq!(
            snapshot_construction_calls(&refused_work),
            0,
            "oversized refusal has zero snapshot construction calls"
        );
        assert!(!r.live_preview_running_is_some());
        let (_, admitted_work) = okilum_core::open_diagnostics::capture(|| {
            input.update(r.cx(), |i, cx| i.set_value(ORIGINAL, window, cx));
            r.schedule_live_preview();
        });
        assert!(
            snapshot_construction_calls(&admitted_work) > 0,
            "positive control: actual bounded LP snapshot construction calls are observed"
        );
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        assert!(r.live_preview_checked_origin_provider(cx).is_some());
        assert_eq!(
            *r.live_preview_completed_navigation_bytes().last().unwrap(),
            ORIGINAL.len() as u64
        );
    });
}

/// #4162: in Edit mode a double click selects the word under the pointer
/// and a triple click its source line, also inside concealed bold markers.
/// A single click (the control) only moves the caret.
#[gpui::test]
fn double_click_selects_word_and_triple_click_selects_line(cx: &mut TestAppContext) {
    let note = "Papa quebec **romeo** sierra\n\nSecond line here\n";
    let (reader, input, visual, _directory) = live_fixture(cx, note);
    let point_in = |visual: &mut VisualTestContext, word: &str| {
        let at = note.find(word).unwrap() + 2;
        block_draw(visual);
        let caret = viewport::range_to_bounds(&reader, visual, &(at..at))
            .expect("positive control: the word is laid out");
        point(
            caret.origin.x + px(2.),
            caret.origin.y + caret.size.height / 2.,
        )
    };
    let range_of = |word: &str| {
        let at = note.find(word).unwrap();
        at..at + word.len()
    };

    // Control: one click places a caret inside the word, nothing selected.
    let quebec = point_in(visual, "quebec");
    press(visual, quebec, 1);
    block_draw(visual);
    let caret = input.read_with(visual, |i, _| i.selected_range());
    assert!(caret.is_empty(), "single click selects nothing: {caret:?}");
    assert!(range_of("quebec").contains(&caret.start));

    // The second press of the same gesture selects the word.
    press(visual, quebec, 2);
    block_draw(visual);
    input.read_with(visual, |i, _| {
        assert_eq!(i.selected_range(), range_of("quebec"), "double click");
    });

    // A word inside concealed markers: the word alone, without `**`.
    let romeo = point_in(visual, "romeo");
    press(visual, romeo, 1);
    press(visual, romeo, 2);
    block_draw(visual);
    input.read_with(visual, |i, _| {
        assert_eq!(
            i.selected_range(),
            range_of("romeo"),
            "double click in bold"
        );
    });

    // Triple click selects the source line of the clicked word.
    let here = point_in(visual, "here");
    press(visual, here, 1);
    press(visual, here, 2);
    press(visual, here, 3);
    block_draw(visual);
    input.read_with(visual, |i, _| {
        let line = i.selected_range();
        assert_eq!(
            &note[line.start..line.end].trim_end_matches('\n'),
            &"Second line here",
            "triple click"
        );
        assert_eq!(i.value().as_ref(), note, "selection does not edit");
    });
}
