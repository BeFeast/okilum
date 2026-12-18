use gpui::{
    point, px, size, Action, App, Entity, Focusable as _, ListOffset, MenuItem, Modifiers, Pixels,
    ScrollDelta, ScrollEvent, TestAppContext, TouchPhase, VisualTestContext,
};
use gpui_component::input::EditorState;
use gpui_component::text::TextViewState;
use gpui_component::ActiveTheme as _;
use okilum_shell::reader_text_zoom_fixture::{
    bind_keys, install_ui_state, record_code_styles, take_code_styles, test_init, view_menu,
    ZoomReader, ZoomRef,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_kit::{reader_ui_state, ui_zoom};
use okilum_shell_text::reader_text_zoom::{parse_percent, step, Reset, ZoomIn, ZoomOut};
use std::io::Write as _;
use std::time::Duration;

macro_rules! diagnostic_error {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// The rendered Markdown document of the Reader.
fn content(reader: &ZoomReader, visual: &VisualTestContext) -> Entity<TextViewState> {
    reader.read_with(visual, |r| r.content())
}

/// The Source/Live Preview editor of the Reader.
fn editor(reader: &ZoomReader, visual: &VisualTestContext) -> Entity<EditorState> {
    reader.read_with(visual, |r| r.editor().unwrap())
}

#[gpui::test]
fn keyboard_and_modified_wheel_zoom_only_document_text(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        // Reader::new does not run the application startup that installs
        // the persisted appearance store used by document zoom.
        install_ui_state(&temp.path().join("state"), cx);
        assert!(reader_ui_state::installed(cx));
        test_init(cx);
        bind_keys(cx);
    });
    let vault = temp.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    let source = "Alpha bravo charlie delta echo foxtrot golf hotel india juliet.\n\n".repeat(80);
    std::fs::write(vault.join("start.md"), &source).unwrap();
    let (reader, visual) = ZoomReader::open(
        cx,
        vault.clone(),
        "start.md",
        temp.path().join("state"),
        temp.path().join("index"),
    );
    visual.simulate_resize(size(px(1200.), px(700.)));
    visual.run_until_parked();
    reader.update(visual, |r| r.focus());
    let base = visual.update(|_, cx| reader_ui_state::base_font_size(cx));
    visual.simulate_keystrokes("secondary-=");
    visual.update(|_, cx| {
        assert!(
            (reader_ui_state::text_zoom(cx) - 1.1).abs() < 0.001,
            "keyboard zoom updates the installed store: {}",
            reader_ui_state::text_zoom(cx)
        );
        assert_eq!(reader_ui_state::base_font_size(cx), base);
    });
    visual.simulate_keystrokes("secondary-shift-=->+");
    visual.run_until_parked();
    visual.update(|window, cx| {
        // One default 5% UI step (#3228); note text zoom stays put.
        assert_eq!(reader_ui_state::ui_zoom(cx), 1.05);
        assert_eq!(window.ui_scale(), 1.05);
        assert!((reader_ui_state::text_zoom(cx) - 1.1).abs() < 0.001);
    });
    visual.simulate_keystrokes("secondary-shift-0");
    visual.simulate_keystrokes("secondary-0");
    visual.run_until_parked();
    reader.update(visual, |r| {
        let content = r.view().content();
        content
            .read(r.view().app())
            .list_state()
            .scroll_to(ListOffset {
                item_ix: 8,
                offset_in_item: px(24.),
            });
        r.notify();
    });
    visual.update(|window, cx| window.simulate_next_frame(cx));
    visual.run_until_parked();
    let position = content(&reader, visual).read_with(visual, |state, _| state.bounds().center());
    let anchor = content(&reader, visual).read_with(visual, |state, _| {
        state
            .rendered_source_at(Some(position))
            .expect("rendered geometry positive control")
    });
    visual.simulate_mouse_move(position, None, Default::default());
    let modifiers = if cfg!(target_os = "macos") {
        gpui::Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        gpui::Modifiers {
            control: true,
            ..Default::default()
        }
    };
    visual.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., 1.)),
        modifiers,
        touch_phase: TouchPhase::Moved,
        source: Default::default(),
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(
            reader_ui_state::text_zoom(cx) > 1.,
            "capture-phase wheel positive control"
        )
    });
    visual.update(|window, cx| window.simulate_next_frame(cx));
    visual.run_until_parked();
    let anchored = content(&reader, visual).read_with(visual, |state, _| {
        state
            .rendered_position_for_source(anchor.0, anchor.1)
            .expect("same text remains laid out")
    });
    assert!(
        (anchored.y - anchor.2.y).abs() < px(2.),
        "pointer text y retained: {:?} vs {:?}",
        anchor.2,
        anchored
    );
    visual.simulate_keystrokes("secondary-0");
    visual.update(|_, cx| assert_eq!(reader_ui_state::text_zoom(cx), 1.));
    reader.update(visual, |r| {
        r.toggle_source();
        r.set_live_preview(false);
    });
    visual.run_until_parked();
    let input = editor(&reader, visual);
    visual.update(|window, cx| {
        input.update(cx, |state, cx| {
            state.set_cursor_position(
                gpui_component::input::Position {
                    line: 30,
                    character: 8,
                },
                window,
                cx,
            )
        })
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.simulate_next_frame(cx));
    // cursor_layout reports content coordinates; painting applies the
    // scroll offset afterward. Compare the actual on-screen caret.
    let caret_y = |state: &EditorState, _: &App| {
        state.cursor_layout().unwrap().0.origin.y + state.scroll_offset().y
    };
    let old_y = input.read_with(visual, caret_y);
    input.read_with(visual, |state, _| {
        let bounds = state.input_bounds();
        assert!(
            old_y >= bounds.top() && old_y < bounds.bottom(),
            "visible Source caret positive control: {old_y:?} in {bounds:?}"
        );
    });
    visual.simulate_keystrokes("secondary-=");
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(
            (reader_ui_state::text_zoom(cx) - 1.1).abs() < 0.001,
            "Source keyboard zoom positive control"
        );
    });
    visual.update(|window, cx| window.simulate_next_frame(cx));
    let new_y = input.read_with(visual, caret_y);
    assert!(
        (new_y - old_y).abs() < px(2.),
        "Source caret stays anchored: {:?} vs {:?}",
        old_y,
        new_y
    );
    assert_eq!(
        std::fs::read_to_string(vault.join("start.md")).unwrap(),
        source
    );

    // Even an unreadable PDF retains its own shortcut scope and scale.
    // PDF preview starts real worker and native file-watcher threads.
    visual.executor().allow_parking();
    std::fs::write(vault.join("report.pdf"), b"%PDF-fixture").unwrap();
    reader.update(visual, |r| {
        r.preview_file("report.pdf");
        r.focus();
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.simulate_next_frame(cx));
    let pdf = reader.read_with(visual, |r| r.pdf().unwrap());
    let pdf_zoom = pdf.read_with(visual, |pdf, _| pdf.zoom_step());
    visual.simulate_keystrokes("secondary-=");
    assert_eq!(
        pdf.read_with(visual, |pdf, _| pdf.zoom_step()),
        pdf_zoom + 1
    );
    visual.update(|_, cx| assert!((reader_ui_state::text_zoom(cx) - 1.1).abs() < 0.001));
    visual.simulate_keystrokes("secondary-0");
    assert_eq!(pdf.read_with(visual, |pdf, _| pdf.zoom_step()), pdf_zoom);
    visual.update(|_, cx| assert!((reader_ui_state::text_zoom(cx) - 1.1).abs() < 0.001));
    reader.update(visual, |r| r.close_file_preview());
}

/// A Reader window over one Markdown note, with the zoom store installed.
fn open_note<'a>(
    cx: &'a mut TestAppContext,
    temp: &tempfile::TempDir,
    width: f32,
) -> (ZoomReader, &'a mut VisualTestContext) {
    cx.update(|cx| {
        install_ui_state(&temp.path().join("state"), cx);
        test_init(cx);
        bind_keys(cx);
    });
    let vault = temp.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let source = "Alpha bravo charlie delta echo foxtrot golf hotel india juliet.\n\n".repeat(80);
    std::fs::write(vault.join("start.md"), &source).unwrap();
    let (reader, visual) = ZoomReader::open(
        cx,
        vault.clone(),
        "start.md",
        temp.path().join("state"),
        temp.path().join("index"),
    );
    visual.simulate_resize(size(px(width), px(800.)));
    visual.run_until_parked();
    reader.update(visual, |r| r.focus());
    frame(visual);
    (reader, visual)
}

fn frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.simulate_next_frame(cx));
    visual.run_until_parked();
}

/// Measure actual shaped text, including the mixed-font inline paragraph.
fn read_code_widths(reader: &ZoomRef<'_>) -> [Pixels; 3] {
    let content = reader.content();
    let state = content.read(reader.app());
    let bounds = state.bounds();
    let mut segments = std::collections::BTreeSet::new();
    for y in (0..f32::from(bounds.size.height).min(500.) as usize).step_by(4) {
        if let Some((segment, _, _)) = state.rendered_source_at(Some(point(
            bounds.left() + px(20.),
            bounds.top() + px(y as f32),
        ))) {
            segments.insert(segment);
        }
    }
    let mut paragraph = None;
    let mut fence = None;
    for segment in segments {
        let at = |index| state.rendered_position_for_source(segment, index);
        if let (Some(start), Some(body_end), Some(code_start), Some(code_end), Some(_)) =
            (at(0), at(4), at(5), at(9), at(14))
        {
            paragraph = Some([body_end.x - start.x, code_end.x - code_start.x]);
        } else if let (Some(start), Some(end), None) = (at(0), at(4), at(9)) {
            fence = Some(end.x - start.x);
        }
    }
    let [body, inline] = paragraph.expect("mixed-font paragraph geometry positive control");
    let fence = fence.expect("fenced code geometry positive control");
    assert!(body > px(0.) && inline > px(0.) && fence > px(0.));
    [body, inline, fence]
}

#[gpui::test]
fn code_fonts_follow_document_zoom_in_read_and_live_preview(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    let source = "MMMM `WWWW` MMMM\n\n```text\nWWWW\n```\n\n> [!note]\n> ```text\n> nested code\n> ```\n\nCaret here.\n";
    std::fs::write(vault.join("start.md"), source).unwrap();
    cx.update(|cx| {
        install_ui_state(&temp.path().join("state"), cx);
        test_init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = ZoomReader::open(
        cx,
        vault.clone(),
        "start.md",
        temp.path().join("state"),
        temp.path().join("index"),
    );
    visual.simulate_resize(size(px(1400.), px(1000.)));
    frame(visual);
    let base = reader.read_with(visual, read_code_widths);
    for zoom in [2., 0.5, 1.] {
        record_code_styles();
        reader.update(visual, |r| r.change_zoom(zoom));
        frame(visual);
        let actual = reader.read_with(visual, read_code_widths);
        for (label, (actual, base)) in ["body", "inline code", "fenced code"]
            .into_iter()
            .zip(actual.into_iter().zip(base))
        {
            assert!(
                (actual - base * zoom).abs() < px(1.),
                "{label} must scale with document zoom {zoom}: {actual:?} vs base {base:?}"
            );
        }
        let styles = take_code_styles();
        let expected = visual.update(|_, cx| cx.theme().mono_font_size * zoom);
        assert!(
            !styles.is_empty(),
            "actual Read code block style positive control"
        );
        assert!(styles.iter().all(|size| *size == Some(expected.into())),
            "Read code block font must equal themed base code font times zoom: {styles:?}, expected={expected:?}");
        diagnostic_error!("READ_CODE_STYLE zoom={zoom} expected={expected:?} styles={styles:?}");
    }
    // The caret sits in the top-level fence: the Live Preview host draws a
    // fence that holds the caret as its source rows, whose glyphs are what
    // is measured, while a fence without it is one rendered block whose
    // bounds are the block's (#4007). The callout stays concealed.
    let fence_caret = source.find("\nWWWW\n").unwrap() + 3;
    reader.update(visual, |r| {
        r.open_live_preview();
        r.update_editor(|input, _, cx| {
            input.set_selected_range(fence_caret..fence_caret, cx);
        });
    });
    frame(visual);
    // Font measurements need the measured source rows in the viewport.
    reader.update(visual, |r| r.live_scroll_line_to_top(0));
    frame(visual);
    let lp_identity = reader.read_with(visual, |r| {
        let editor = r.editor().unwrap();
        let input = editor.read(r.app());
        assert_eq!(input.value().as_ref(), source);
        (input.source_stamp(), input.selected_range())
    });
    let ranges = [
        0..4,
        6..10,
        source.find("\nWWWW\n").unwrap() + 1..source.find("\nWWWW\n").unwrap() + 5,
    ];
    let widths = |r: &ZoomRef<'_>| {
        assert!(r.source_live_preview());
        let editor = r.editor().unwrap();
        let input = editor.read(r.app());
        assert_eq!(
            r.live_top_visible_line(),
            Some(0),
            "measured LP rows must be visible"
        );
        assert_eq!(
            (input.source_stamp(), input.selected_range()),
            lp_identity.clone(),
            "zoom and viewport preparation preserve source/selection"
        );
        assert_eq!(input.value().as_ref(), source);
        ranges.clone().map(|range| {
            let bounds = r
                .live_range_to_bounds(&range)
                .expect("actual LP body/inline/fence layout positive control");
            assert!(
                bounds.size.width > px(0.),
                "visible LP glyph width positive control: {range:?}: {bounds:?}"
            );
            bounds.size.width
        })
    };
    let base = reader.read_with(visual, widths);
    assert!(
        base.iter().all(|width| *width > px(0.)),
        "LP baseline geometry positive control: {base:?}"
    );
    diagnostic_error!("LP_GEOMETRY baseline={base:?}");
    for zoom in [2., 0.5, 1.] {
        record_code_styles();
        reader.update(visual, |r| r.change_zoom(zoom));
        frame(visual);
        let before = reader.read_with(visual, |r| {
            let editor = r.editor().unwrap();
            let input = editor.read(r.app());
            (
                input.source_stamp(),
                input.selected_range(),
                r.live_top_visible_line(),
                r.live_viewport(),
            )
        });
        diagnostic_error!("LP_VIEWPORT_BEFORE zoom={zoom} state={before:?}");
        reader.update(visual, |r| r.live_scroll_line_to_top(0));
        frame(visual);
        reader.read_with(visual, |r| {
            let editor = r.editor().unwrap();
            let input = editor.read(r.app());
            assert_eq!(
                (input.source_stamp(), input.selected_range()),
                (before.0, before.1)
            );
        });
        let actual = reader.read_with(visual, widths);
        let styles = take_code_styles();
        let (font_size, stamp, epoch, painted_cursor) = reader.read_with(visual, |r| {
            let editor = r.editor().unwrap();
            let input = editor.read(r.app());
            (
                reader_ui_state::font_size(r.app()),
                input.source_stamp(),
                r.presentation_epoch().unwrap(),
                input.painted_cursor(),
            )
        });
        diagnostic_error!("LP_GEOMETRY zoom={zoom} actual={actual:?} baseline={base:?} font_size={font_size} stamp={stamp:?} epoch={epoch} painted_cursor={painted_cursor:?} block_styles={styles:?}");
        for (label, (actual, base)) in ["body", "inline code", "fenced code"]
            .into_iter()
            .zip(actual.into_iter().zip(base))
        {
            assert!(
                (actual - base * zoom).abs() < px(1.),
                "LP {label} zoom {zoom}: actual={actual:?}, base={base:?}, expected={:?}",
                base * zoom
            );
        }
        assert!(
            !styles.is_empty(),
            "actual LP callout block renderer positive control"
        );
        let expected = visual.update(|_, cx| cx.theme().mono_font_size * zoom);
        assert!(styles.iter().all(|size| *size == Some(expected.into())),
            "LP code block font must equal themed base code font times zoom: {styles:?}, expected={expected:?}");
    }
    assert_eq!(
        std::fs::read_to_string(vault.join("start.md")).unwrap(),
        source
    );
}

/// Width of the first four rendered characters of every visible segment.
fn segment_widths(reader: &ZoomRef<'_>) -> std::collections::BTreeMap<usize, Pixels> {
    let content = reader.content();
    let state = content.read(reader.app());
    let bounds = state.bounds();
    let mut widths = std::collections::BTreeMap::new();
    for y in (0..f32::from(bounds.size.height) as usize).step_by(2) {
        let probe = point(bounds.left() + px(20.), bounds.top() + px(y as f32));
        let Some((segment, _, _)) = state.rendered_source_at(Some(probe)) else {
            continue;
        };
        let at = |index| state.rendered_position_for_source(segment, index);
        if let (Some(start), Some(end)) = (at(0), at(4)) {
            if end.y == start.y && end.x > start.x {
                widths.insert(segment, end.x - start.x);
            }
        }
    }
    widths
}

/// #7 (GitHub): Settings > Text size changed body text while every Read
/// code block stayed at the themed 13 px, scaled by zoom alone.
#[gpui::test]
fn read_code_blocks_follow_text_size_and_zoom_like_body_text(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    let source = "MMMM body\n\n```rust\nWWWW_rust();\n```\n\n~~~\nWWWW tilde\n~~~\n\n    WWWW indented\n\n- item\n\n  ```text\n  WWWW listed\n  ```\n\n> ```js\n> WWWW_quoted();\n> ```\n\n```python\nWWWW = 1\n```\n\nNote[^n] ![[other#^code]]\n\n[^n]: `WWWW` foot\n";
    std::fs::write(vault.join("start.md"), source).unwrap();
    std::fs::write(
        vault.join("other.md"),
        "```text\nWWWW embedded\n```\n^code\n",
    )
    .unwrap();
    cx.update(|cx| {
        install_ui_state(&temp.path().join("state"), cx);
        gpui_component::init(cx);
        bind_keys(cx);
    });
    let (reader, visual) = ZoomReader::open(
        cx,
        vault.clone(),
        "start.md",
        temp.path().join("state"),
        temp.path().join("index"),
    );
    visual.simulate_resize(size(px(1400.), px(2400.)));
    frame(visual);
    let base = reader.read_with(visual, segment_widths);
    let mono = base
        .values()
        .filter(|width| **width < base.values().copied().fold(px(0.), Pixels::max))
        .count();
    // Positive control: body text plus at least the six fenced, indented,
    // listed and quoted code blocks are measured.
    assert!(
        base.len() >= 9 && mono >= 6,
        "every block must be measured at the default size: {base:?}"
    );
    let default = visual.update(|_, cx| reader_ui_state::base_font_size(cx));
    for (text_size, zoom) in [
        (23.25, 1.),
        (12., 1.),
        (23.25, 2.),
        (12., 0.5),
        (default, 1.),
    ] {
        visual.update(|_, cx| {
            let width = reader_ui_state::reading_width(cx);
            reader_ui_state::set_reading(text_size, width, cx);
        });
        reader.update(visual, |r| r.change_zoom(zoom));
        frame(visual);
        let actual = reader.read_with(visual, segment_widths);
        assert_eq!(
            actual.keys().collect::<Vec<_>>(),
            base.keys().collect::<Vec<_>>(),
            "the same blocks are measured at text size {text_size}, zoom {zoom}"
        );
        let scale = text_size / default * zoom;
        for (segment, width) in &actual {
            let expected = base[segment] * scale;
            assert!(
                (*width - expected).abs() < px(1.),
                "segment {segment} must scale with text size {text_size} and zoom {zoom}: {width:?}, expected {expected:?} (base {:?})",
                base[segment]
            );
        }
    }
}

fn zoom_is(visual: &mut VisualTestContext, expected: f32) {
    visual.update(|_, cx| {
        let zoom = reader_ui_state::text_zoom(cx);
        assert!(
            (zoom - expected).abs() < 0.001,
            "zoom {zoom}, expected {expected}"
        );
    });
}

fn source_mode(reader: &ZoomReader, visual: &mut VisualTestContext) -> Entity<EditorState> {
    reader.update(visual, |r| {
        r.toggle_source();
        r.set_live_preview(false);
    });
    frame(visual);
    let input = editor(reader, visual);
    visual.update(|window, cx| {
        input.update(cx, |state, cx| state.focus(window, cx));
    });
    frame(visual);
    input
}

#[test]
fn steps_land_on_whole_tens_and_percent_parses() {
    assert!((step(1., 1.) - 1.1).abs() < 1e-6);
    assert!((step(1.13, 1.) - 1.2).abs() < 1e-6);
    assert!((step(1.13, -1.) - 1.).abs() < 1e-6);
    assert_eq!(parse_percent("150"), Some(1.5));
    assert_eq!(parse_percent(" 75 % "), Some(0.75));
    assert_eq!(parse_percent("abc"), None);
    assert_eq!(parse_percent("0"), None);
    assert_eq!(parse_percent(""), None);
}

#[gpui::test]
fn column_follows_zoom_in_normal_width_and_is_clamped(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open_note(cx, &temp, 2400.);
    let column = |visual: &mut VisualTestContext| {
        frame(visual);
        visual
            .debug_bounds("reader-column")
            .expect("reader column painted")
            .size
            .width
    };
    let pane = visual.debug_bounds("reader-document").unwrap().size.width;
    visual.update(|_, cx| reader_ui_state::set_reading_width(740., cx));
    let normal = column(visual);
    assert!(
        (normal - px(740.)).abs() < px(1.),
        "positive control: {normal:?}"
    );
    assert!(pane > px(1200.), "wide pane positive control: {pane:?}");

    visual.update(|_, cx| reader_ui_state::set_text_zoom(1.5, cx));
    let zoomed = column(visual);
    assert!(
        (zoomed - px(1110.)).abs() < px(1.),
        "740 × 150%: {zoomed:?}"
    );

    // Source/Live Preview text follows the same column through its margins.
    let margin_at = |visual: &mut VisualTestContext, zoom: f32| {
        visual.update(|_, cx| reader_ui_state::set_text_zoom(zoom, cx));
        frame(visual);
        reader.update(visual, |r| r.note_text_margins().0)
    };
    let left_100 = margin_at(visual, 1.);
    let left_150 = margin_at(visual, 1.5);
    assert!(
        ((left_100 - left_150) - px(185.)).abs() < px(1.),
        "editor margins follow the zoomed column: {left_100:?} → {left_150:?}"
    );

    // Never wider than the pane: 3× of 1200 px is clamped like full width.
    visual.update(|_, cx| {
        reader_ui_state::set_reading_width(1200., cx);
        reader_ui_state::set_text_zoom(3., cx);
    });
    let clamped = column(visual);
    assert!(
        clamped < px(3600.) && clamped <= pane,
        "clamped: {clamped:?} in {pane:?}"
    );
    visual.update(|_, cx| reader_ui_state::set_full_note_width(true, cx));
    let full = column(visual);
    assert_eq!(
        clamped, full,
        "a clamped column fills the pane like full width"
    );

    // Full width does not depend on zoom.
    visual.update(|_, cx| reader_ui_state::set_text_zoom(1., cx));
    assert_eq!(column(visual), full, "full width unchanged by zoom");
    visual.update(|_, cx| reader_ui_state::set_text_zoom(1.5, cx));
    assert_eq!(column(visual), full, "full width unchanged by zoom");
}

#[gpui::test]
fn hud_shows_after_zoom_and_hides_after_the_timeout(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open_note(cx, &temp, 1400.);
    let visible = |visual: &mut VisualTestContext| {
        frame(visual);
        let state = reader.read_with(visual, |r| r.hud_visible());
        let painted = visual.debug_bounds("note-zoom-hud").is_some();
        assert_eq!(state, painted, "state and paint agree");
        state
    };
    assert!(!visible(visual), "no overlay before a zoom");
    visual.simulate_keystrokes("secondary-=");
    zoom_is(visual, 1.1);
    assert!(visible(visual), "overlay after a zoom");
    let value = visual.debug_bounds("note-zoom-hud-value").unwrap();
    let document = visual.debug_bounds("reader-document").unwrap();
    assert!(
        value.right() <= document.right()
            && value.bottom() <= document.bottom()
            && value.left() > document.center().x
            && value.top() > document.center().y,
        "bottom right of the note pane: {value:?} in {document:?}"
    );

    visual.executor().advance_clock(Duration::from_secs(2));
    assert!(visible(visual), "still shown at 2 s");
    // Another step pushes the deadline out without hiding in between.
    visual.simulate_keystrokes("secondary-=");
    zoom_is(visual, 1.2);
    visual.executor().advance_clock(Duration::from_secs(2));
    assert!(
        visible(visual),
        "4 s after the first step, 2 s after the last"
    );
    visual.executor().advance_clock(Duration::from_millis(1500));
    assert!(!visible(visual), "hidden 3 s after the last change");

    // Hover keeps it; leaving starts the timeout again.
    visual.simulate_keystrokes("secondary--");
    zoom_is(visual, 1.1);
    assert!(visible(visual));
    let hud = visual.debug_bounds("note-zoom-hud").unwrap();
    visual.simulate_mouse_move(hud.center(), None, Default::default());
    visual.executor().advance_clock(Duration::from_secs(6));
    assert!(visible(visual), "hovered overlay stays");
    visual.simulate_mouse_move(
        document.origin + point(px(40.), px(120.)),
        None,
        Default::default(),
    );
    visual.executor().advance_clock(Duration::from_millis(3500));
    assert!(!visible(visual), "hidden after the pointer leaves");

    // Wheel zoom shows it too.
    let position = visual.debug_bounds("reader-column").unwrap().center();
    visual.simulate_mouse_move(position, None, Default::default());
    let modifiers = if cfg!(target_os = "macos") {
        gpui::Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        gpui::Modifiers {
            control: true,
            ..Default::default()
        }
    };
    visual.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., 1.)),
        modifiers,
        touch_phase: TouchPhase::Moved,
        source: Default::default(),
    });
    zoom_is(visual, 1.2);
    assert!(visible(visual), "overlay after a wheel step");
}

#[gpui::test]
fn exact_value_sets_the_zoom_and_escape_cancels(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open_note(cx, &temp, 1400.);
    visual.simulate_keystrokes("secondary-=");
    frame(visual);
    let exact_input = |visual: &mut VisualTestContext| {
        let value = visual
            .debug_bounds("note-zoom-hud-value")
            .expect("percentage button");
        visual.simulate_click(value.center(), Modifiers::default());
        frame(visual);
        assert!(
            visual.debug_bounds("note-zoom-hud-input").is_some(),
            "exact input shown"
        );
        reader.read_with(visual, |r| r.exact_input().unwrap())
    };
    let input = exact_input(visual);
    visual.update(|window, cx| {
        assert!(
            input.read(cx).focus_handle(cx).is_focused(window),
            "input takes focus"
        );
        assert_eq!(input.read(cx).value().as_ref(), "110");
    });
    // The overlay waits while the value is being typed.
    visual.executor().advance_clock(Duration::from_secs(6));
    frame(visual);
    assert!(visual.debug_bounds("note-zoom-hud-input").is_some());
    visual.update(|window, cx| {
        input.update(cx, |input, cx| input.set_value("150", window, cx));
    });
    visual.simulate_keystrokes("enter");
    frame(visual);
    zoom_is(visual, 1.5);
    assert!(visual.debug_bounds("note-zoom-hud-input").is_none());
    reader.update(visual, |r| {
        assert!(r.is_focused(), "focus goes back to the note");
    });

    let input = exact_input(visual);
    visual.update(|window, cx| {
        input.update(cx, |input, cx| input.set_value("70", window, cx));
    });
    visual.simulate_keystrokes("escape");
    frame(visual);
    zoom_is(visual, 1.5);
    assert!(
        visual.debug_bounds("note-zoom-hud-input").is_none(),
        "Esc closes the input"
    );
    assert!(
        visual.debug_bounds("note-zoom-hud").is_some(),
        "the overlay itself stays"
    );
    reader.update(visual, |r| {
        assert!(r.is_focused());
    });

    // Reset button.
    let reset = visual.debug_bounds("note-zoom-hud-reset").unwrap();
    visual.simulate_click(reset.center(), Modifiers::default());
    zoom_is(visual, 1.);
}

#[gpui::test]
fn exact_zoom_while_editing_restores_caret_and_subsequent_input(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open_note(cx, &temp, 1400.);
    let editor = source_mode(&reader, visual);
    editor.update(visual, |state, cx| state.set_selected_range(6..6, cx));
    visual.simulate_input("before-");
    frame(visual);
    let mut expected = editor.read_with(visual, |state, _| state.text().to_string());
    assert!(
        expected.starts_with("Alpha before-bravo"),
        "typing positive control"
    );
    visual.simulate_keystrokes("secondary-=");
    frame(visual);
    zoom_is(visual, 1.1);

    for (key, value, zoom, suffix) in [
        ("enter", "137", 1.37, "after-enter-"),
        ("escape", "222", 1.37, "after-escape-"),
    ] {
        let caret = editor.read_with(visual, |state, _| state.selected_range());
        assert_eq!(caret.start, caret.end, "collapsed editor caret");
        let value_button = visual.debug_bounds("note-zoom-hud-value").unwrap();
        visual.simulate_click(value_button.center(), Modifiers::default());
        frame(visual);
        let exact = reader.read_with(visual, |r| r.exact_input().unwrap());
        visual.update(|window, cx| {
            assert!(exact.read(cx).focus_handle(cx).is_focused(window));
            assert!(!editor.read(cx).focus_handle(cx).is_focused(window));
        });
        // Route real text input through the focused HUD, not set_value.
        visual.simulate_input(value);
        frame(visual);
        exact.read_with(visual, |state, _| assert_eq!(state.value().as_ref(), value));
        editor.read_with(visual, |state, _| {
            assert_eq!(
                state.text().to_string(),
                expected,
                "HUD input is not note text"
            );
            assert_eq!(state.selected_range(), caret, "HUD preserves the caret");
        });
        visual.simulate_keystrokes(key);
        frame(visual);
        zoom_is(visual, zoom);
        assert!(visual.debug_bounds("note-zoom-hud-input").is_none());
        visual.update(|window, cx| {
            assert!(
                editor.read(cx).focus_handle(cx).is_focused(window),
                "{key} restores editor focus"
            );
            assert_eq!(
                editor.read(cx).selected_range(),
                caret,
                "{key} restores caret"
            );
        });
        // No explicit refocus: continued typing must reach the same caret.
        visual.simulate_input(suffix);
        frame(visual);
        expected.insert_str(caret.start, suffix);
        editor.read_with(visual, |state, _| {
            assert_eq!(
                state.text().to_string(),
                expected,
                "typing after {key} is retained"
            );
            assert_eq!(
                state.selected_range(),
                caret.start + suffix.len()..caret.start + suffix.len()
            );
        });
    }
}

#[gpui::test]
fn view_menu_items_zoom_note_text(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open_note(cx, &temp, 1400.);
    let items = visual.update(|_, cx| view_menu(cx).items);
    let actions = items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Action { name, action, .. } => {
                Some((name.to_string(), action.name().to_string()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    for (label, action) in [
        ("Zoom In", ZoomIn.name()),
        ("Zoom Out", ZoomOut.name()),
        ("Actual Size", Reset.name()),
        ("Zoom In UI", ui_zoom::ZoomIn.name()),
        ("Zoom Out UI", ui_zoom::ZoomOut.name()),
        ("Actual UI Size", ui_zoom::Reset.name()),
    ] {
        assert!(
            actions.contains(&(label.to_string(), action.to_string())),
            "{label} in View: {actions:?}"
        );
    }
    // The menu shows ⌘= / Ctrl+=, ⌘− / Ctrl+− and ⌘0 / Ctrl+0.
    visual.update(|_, cx| {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        let shown = |action: &dyn Action| {
            keymap
                .bindings()
                .rfind(|binding| binding.action().partial_eq(action))
                .map(|binding| binding.keystrokes()[0].unparse(okilum_shell_editor::host_os()))
        };
        let secondary = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        assert_eq!(shown(&ZoomIn), Some(format!("{secondary}-=")));
        assert_eq!(shown(&ZoomOut), Some(format!("{secondary}--")));
        assert_eq!(shown(&Reset), Some(format!("{secondary}-0")));
    });
    // A menu item dispatches its action to the focused Reader.
    reader.update(visual, |r| r.focus());
    visual.dispatch_action(ZoomIn);
    zoom_is(visual, 1.1);
    visual.dispatch_action(ZoomIn);
    zoom_is(visual, 1.2);
    visual.dispatch_action(ZoomOut);
    zoom_is(visual, 1.1);
    visual.dispatch_action(Reset);
    zoom_is(visual, 1.);
    frame(visual);
    assert!(
        visual.debug_bounds("note-zoom-hud").is_some(),
        "menu zoom shows the overlay"
    );
}

#[gpui::test]
fn secondary_zero_resets_zoom_while_editing_and_hud_keeps_editor_focus(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = open_note(cx, &temp, 1400.);
    let source = std::fs::read_to_string(temp.path().join("vault/start.md")).unwrap();
    let input = source_mode(&reader, visual);
    let editor_focused = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| input.read(cx).focus_handle(cx).is_focused(window))
    };
    assert!(editor_focused(visual), "positive control: editor has focus");
    visual.update(|_, cx| reader_ui_state::set_text_zoom(1.4, cx));
    frame(visual);
    visual.simulate_keystrokes("secondary-0");
    frame(visual);
    zoom_is(visual, 1.);
    assert!(editor_focused(visual), "Cmd/Ctrl+0 keeps editing");
    assert_eq!(
        std::fs::read_to_string(temp.path().join("vault/start.md")).unwrap(),
        source,
        "Cmd/Ctrl+0 does not turn a block into a paragraph"
    );
    input.read_with(visual, |state, _| {
        assert_eq!(state.text().to_string(), source, "editor text untouched")
    });

    // Overlay buttons zoom without taking the caret from the editor.
    visual.simulate_keystrokes("secondary-=");
    frame(visual);
    zoom_is(visual, 1.1);
    let plus = visual
        .debug_bounds("note-zoom-hud-in")
        .expect("overlay over Source");
    visual.simulate_click(plus.center(), Modifiers::default());
    frame(visual);
    zoom_is(visual, 1.2);
    assert!(
        editor_focused(visual),
        "overlay click leaves focus in the editor"
    );
    input.read_with(visual, |state, _| {
        assert_eq!(
            state.text().to_string(),
            source,
            "click did not reach the editor"
        )
    });
}
