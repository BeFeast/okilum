use super::*;
use ::core::prelude::v1::test;
use gpui::{font, px};
use std::sync::Arc;

const HEBREW: &str = "\u{5e0}\u{5de}\u{5dc}";
const ARABIC: &str = "\u{645}\u{64a}\u{646}\u{627}\u{621}";
const LOST: [&str; 15] = [
    "2026 ",
    "2026",
    "-5 ",
    "+5 ",
    "10% ",
    "%10 ",
    "12:30 ",
    "2026-12-27 ",
    "27.12.2026 ",
    "$5 ",
    "\u{20aa}5 ",
    "1,000.50 ",
    "1. ",
    "#1 ",
    "\u{663}\u{664} ",
];

/// The text system of the application, over the platform's shaper.
fn shaper() -> Arc<dyn PlatformTextSystem> {
    super::super::text_platform::shaper(gpui_platform::current_platform(true).text_system())
}

fn shape(shaper: &dyn PlatformTextSystem, text: &str, runs: &[(usize, &str)]) -> LineLayout {
    let runs: Vec<_> = runs
        .iter()
        .map(|(len, family)| FontRun {
            len: *len,
            font_id: shaper.font_id(&font(family.to_string())).unwrap(),
        })
        .collect();
    shaper.layout_line(text, px(16.), &runs)
}

fn families(shaper: &dyn PlatformTextSystem) -> [String; 2] {
    let names = shaper.all_font_names();
    let find = |wanted: &str| {
        let sans = |name: &&String| name.contains("Sans") && !name.contains("Emoji");
        let named = names.iter().find(|name| *name == wanted);
        named
            .or_else(|| names.iter().find(sans))
            .expect("a font")
            .clone()
    };
    [find("Noto Sans"), find("DejaVu Sans")]
}

/// The characters without a glyph.
fn missing(text: &str, line: &LineLayout) -> String {
    let glyphs = || line.runs.iter().flat_map(|run| &run.glyphs);
    assert!(glyphs().all(|glyph| text.is_char_boundary(glyph.index)));
    text.char_indices()
        .filter(|(at, _)| !glyphs().any(|glyph| glyph.index == *at))
        .map(|(_, c)| c)
        .collect()
}

#[test]
fn a_number_before_right_to_left_text_keeps_its_glyphs() {
    let shaper = shaper();
    let [family, _] = families(&*shaper);
    let width = |text: &str| shape(&*shaper, text, &[(text.len(), &family)]).width;
    for start in LOST {
        for word in [HEBREW, ARABIC] {
            let text = format!("{start}{word}");
            let line = shape(&*shaper, &text, &[(text.len(), &family)]);
            assert_eq!(missing(&text, &line), "", "{text:?}");
            assert_eq!(line.len, text.len());
            // A space before the number keeps the number in every version.
            let wanted = width(&format!(" {text}")) - width(" ");
            assert!((line.width - wanted).abs() < px(0.1), "{text:?}: the width");
        }
    }
}

#[test]
fn the_number_is_right_of_the_text_it_starts() {
    let shaper = shaper();
    let [family, _] = families(&*shaper);
    let text = format!("2026 {HEBREW}");
    let line = shape(&*shaper, &text, &[(text.len(), &family)]);
    let mut glyphs: Vec<_> = line.runs.iter().flat_map(|run| &run.glyphs).collect();
    glyphs.sort_by(|a, b| a.position.x.partial_cmp(&b.position.x).unwrap());
    let order: Vec<_> = glyphs.iter().map(|glyph| glyph.index).collect();
    assert_eq!(order, [9, 7, 5, 4, 0, 1, 2, 3]);
}

/// Bold in the middle of a number, and one paragraph after another.
#[test]
fn font_runs_and_paragraphs_keep_their_bytes() {
    let shaper = shaper();
    let [one, two] = families(&*shaper);
    let first = format!("2026 {HEBREW}");
    let text = format!("{first}\r12:30 {HEBREW}\r{HEBREW} 7\r5 a");
    let runs = [
        (2, &*two),
        (first.len() - 1, &*one),
        (text.len() - first.len() - 1, &*two),
    ];
    let line = shape(&*shaper, &text, &runs);
    assert_eq!(missing(&text, &line).trim_matches('\r'), "");
    assert_eq!(line.len, text.len());
    assert_eq!(lost_runs(&text), [0, first.len() + 1]);
}

/// Control: other lines go to the shaper as they are.
#[test]
fn other_text_is_not_changed() {
    for start in [
        "",
        " 5 ",
        "(1) ",
        "a1 ",
        "- 5 ",
        "\u{2022} 5 ",
        "\u{1f600} 5 ",
        "\u{200f}5 ",
    ] {
        assert_eq!(lost_runs(&format!("{start}{HEBREW}")), [0; 0], "{start:?}");
    }
    for text in [
        "",
        "2026",
        "2026 harbor",
        "2026 \u{433}\u{430}\u{432}\u{430}\u{43d}\u{44c}",
    ] {
        assert_eq!(lost_runs(text), [0; 0], "{text:?}");
    }
    assert_eq!(lost_runs(&format!("{HEBREW} 2026")), [0; 0]);
}
