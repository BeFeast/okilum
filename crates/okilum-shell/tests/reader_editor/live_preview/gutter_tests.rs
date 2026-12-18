//! #1641: Reader-hosted Live Preview large-note caret reveal regression.
//! Standalone editor geometry and quote-bar tests live in
//! `okilum_shell_text::gutter_tests` (#3241).
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::document_link_landing_fixture::{self as harness, DocReader, Launch};

fn frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn fixture<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (DocReader, &'a mut VisualTestContext, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), text).unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let (reader, visual) = harness::open(
        cx,
        Launch {
            vault: Some(root),
            note: Some("note.md".into()),
            index_dir: Some(dir.path().join("index")),
            session_directory: Some(dir.path().join("state")),
            panel_settings_override: Some(dir.path().join("panels.json")),
            ..Launch::default()
        },
    );
    visual.run_until_parked();
    reader.update(visual, |r| r.toggle_source());
    visual.run_until_parked();
    (reader, visual, dir)
}

/// Kit 1.0 (#4007): Live Preview is painted by the host, so geometry is read
/// from the painted editor through the Reader, not the native input.
fn positions(
    reader: &DocReader,
    cx: &mut VisualTestContext,
    range: std::ops::Range<usize>,
) -> Vec<Point<Pixels>> {
    reader.read_with(cx, |r| {
        let text = r.editing_input().unwrap().read(r.cx()).value();
        text[range.clone()]
            .char_indices()
            .map(|(at, _)| {
                let at = range.start + at;
                r.editing_range_to_bounds(at..at)
                    .expect("painted source byte")
                    .origin
            })
            .collect()
    })
}

fn assert_rows(
    reader: &DocReader,
    cx: &mut VisualTestContext,
    body: std::ops::Range<usize>,
) -> Vec<Point<Pixels>> {
    let positions = positions(reader, cx, body);
    let bounds = reader.read_with(cx, |r| r.editing_bounds().unwrap());
    let first = positions[0];
    let mut rows = std::collections::BTreeMap::<u32, Pixels>::new();
    for position in &positions {
        assert!(
            position.x <= bounds.right() + px(1.),
            "body {position:?} overflows editor {bounds:?}"
        );
        rows.entry(f32::from(position.y).to_bits())
            .and_modify(|left| *left = (*left).min(position.x))
            .or_insert(position.x);
    }
    assert!(
        rows.len() >= 3,
        "positive control: item actually wraps: {rows:?}"
    );
    for left in rows.values() {
        assert!(
            (*left - first.x).abs() <= px(1.),
            "continuation {left:?} must align under item text {first:?}; rows {:?}",
            rows.iter()
                .map(|(y, x)| (f32::from_bits(*y), *x))
                .collect::<Vec<_>>()
        );
    }
    positions
}

#[gpui::test]
fn gutter_large_live_preview_caret_reveal_moves_text_at_most_one_pixel(cx: &mut TestAppContext) {
    let words = "Anchor plain wrapped words with **bold** and `code` ".repeat(6);
    let head = format!(
        "Outside\n\n- {words}\n  - {words}\n\n1. {words}\n\n- [ ] {words}\n\n> {words}\n> > {words}\n\n"
    );
    // Stay below the structural-node cap: thousands of tiny styled paragraphs
    // would deliberately fall back to raw Source and could fake a stable caret.
    let padding = format!("Filler paragraph {}.\n\n", "plain words ".repeat(120));
    let text = format!("{head}{}", padding.repeat(80));
    assert!(
        text.len() > 64 * 1024,
        "large publication path positive control"
    );
    let (reader, visual, _directory) = fixture(cx, &text);
    visual.simulate_resize(size(px(1100.), px(2400.)));
    reader.update(visual, |r| r.toggle_live_preview());
    frame(visual);
    let input = reader.read_with(visual, |r| {
        assert!(r.live_preview_accepted(), "actual worker adopted");
        let input = r.editing_input().unwrap();
        assert_eq!(input.read(r.cx()).value().as_ref(), text);
        input
    });
    let mut line_start = 0;
    let starts = head
        .lines()
        .filter_map(|line| {
            let start = line.find("Anchor").map(|at| line_start + at);
            line_start += line.len() + 1;
            start
        })
        .collect::<Vec<_>>();
    let mut max_shift = 0.0_f32;
    for start in starts {
        input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
        frame(visual);
        let before = assert_rows(&reader, visual, start..start + words.len());
        let marker = start + words.find("**").unwrap();
        let hidden_width = reader.read_with(visual, |r| {
            r.editing_range_to_bounds(marker..marker + 2)
                .unwrap()
                .size
                .width
        });
        assert!(
            hidden_width < px(1.),
            "positive control: Live Preview conceals inline syntax on item {start}: {hidden_width:?}"
        );
        // Enter and leave the marker, body, and the inline raw reveal scope.
        for caret in [start - 1, start, start + words.find("bold").unwrap(), 0] {
            input.update(visual, |i, cx| i.set_selected_range(caret..caret, cx));
            frame(visual);
            assert_rows(&reader, visual, start..start + words.len());
            if caret == marker + 2 {
                let revealed_width = reader.read_with(visual, |r| {
                    r.editing_range_to_bounds(marker..marker + 2)
                        .unwrap()
                        .size
                        .width
                });
                assert!(
                    revealed_width > hidden_width + px(1.),
                    "positive control: item {start}, caret {caret} revealed inline markers: {hidden_width:?} -> {revealed_width:?}"
                );
            }
            let after = positions(&reader, visual, start..start + "Anchor".len());
            for (old, new) in before.iter().zip(after) {
                max_shift = max_shift.max(f32::from((old.x - new.x).abs()));
                assert!(
                    (old.x - new.x).abs() <= px(1.),
                    "caret {caret} moved item text: {old:?} -> {new:?}"
                );
            }
        }
    }
    eprintln!(
        "GUTTER_LARGE_NOTE bytes={} max_text_shift_px={max_shift}",
        text.len()
    );
}
