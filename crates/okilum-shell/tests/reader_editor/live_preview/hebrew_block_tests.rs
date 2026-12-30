//! #4433: arrows cross projected and rendered neighbours without losing
//! a source position, including when entering a block reveals its markup.
use super::typing_cost_tests::{open_note, real_text_context, Note};
use ::core::prelude::v1::test;
use gpui::*;
use unicode_bidi::BidiInfo;

// Each pair puts the target first and last. ASCII letters in the model
// take the same number of presses as the Hebrew letters in the test.
const BLOCKS: &[(&str, &str, &str)] = &[
    ("edges", "@\nhi", "hi\n@"),
    ("heading", "@\n# hi", "hi\n# @"),
    ("bullet", "@\n- hi", "hi\n- @"),
    ("numbered", "@\n1. hi", "hi\n1. @"),
    ("task", "@\n- [ ] hi", "hi\n- [ ] @"),
    ("nested", "@\n- hi\n  - ok", "- hi\n  - @"),
    ("quote", "@\n> hi", "hi\n> @"),
    ("callout", "@\n> [!note] A\n> hi", "> [!note] A\n> hi\n# @"),
    (
        "table",
        "@\n| a | b |\n|---|---|\n| c | d |",
        "| a | b |\n|---|---|\n| c | d |\n# @",
    ),
    ("cell", "| @ |\n|---|\n| hi |", "| hi |\n|---|\n| @ |"),
    ("code", "@\n```\nhi\n```", "```\nhi\n```\n@"),
    ("math", "@\n$$\nx\n$$", "$$\nx\n$$\n@"),
    ("divider", "@\n---\nhi", "---\n@"),
    ("image", "# @\n![[a.png]]", "![[a.png]]\n# @"),
    ("front", "---\n@: x\n---\nhi", "---\nx: y\n---\n@"),
    ("footnote", "@\n[^1]: hi", "[^1]: hi\n@"),
    ("html", "@\n<div>hi</div>", "<div>hi</div>\n@"),
    ("empty", "@\n\n\nhi", "hi\n\n\n@"),
    ("spaces", "@  \nhi", "hi  \n@"),
    ("backslash", "@\\\nhi", "hi\\\n@"),
    ("crlf", "@\r\nhi", "hi\r\n@"),
    ("bold", "**@**\nhi", "hi\n**@**"),
    ("link", "[@](Tower.md)\nhi", "hi\n[@](Tower.md)"),
    (
        "collapsed",
        "@\n> [!note]- A\n> hi",
        "> [!note]- A\n> hi\n# @",
    ),
];

// One edge per glyph and one per newline. Within a line a physical
// arrow follows the glyphs, even through an embedded opposite run.
fn route(text: &str, back: bool, live: bool) -> Vec<(usize, bool)> {
    let mut rows = Vec::new();
    let mut base = 0;
    for line in text.split('\n') {
        let row = line.trim_end_matches('\r');
        let info = BidiInfo::new(row, None);
        let right = back == info.paragraphs.first().is_some_and(|p| p.level.is_rtl());
        let letters: Vec<_> = row.char_indices().collect();
        let mut levels: Vec<_> = letters.iter().map(|(ix, _)| info.levels[*ix]).collect();
        // Live Preview lays out the hanging number in its own gutter.
        // It is entered in source order just as in the Latin model.
        if live && row.starts_with("1. ") && info.paragraphs[0].level.is_rtl() {
            levels[..3].fill(info.paragraphs[0].level);
        }
        let mut order = BidiInfo::reorder_visual(&levels);
        if !right {
            order.reverse();
        }
        let edge = |ix: usize, after: bool| {
            let (i, c) = letters[ix];
            base + i
                + if (right != levels[ix].is_rtl()) == after {
                    c.len_utf8()
                } else {
                    0
                }
        };
        let mut path = vec![(order.first().map_or(base, |&ix| edge(ix, false)), right)];
        path.extend(order.into_iter().map(|ix| (edge(ix, true), right)));
        rows.push(path);
        base += line.len() + 1;
    }
    if back {
        rows.reverse();
    }
    rows.into_iter().flatten().collect()
}

fn walk(note: &mut Note, text: &str, back: bool, shift: bool, live: bool) -> Result<(), String> {
    let path = route(text, back, live);
    let anchor = path[0].0;
    note.place_caret(anchor);
    let input = note.reader.read_with(note.visual, |r, _| r.editing_input());
    // A directional boundary can have two positions for the same
    // source byte. A concealed marker can also have no painted box.
    let host = note
        .reader
        .read_with(note.visual, |r, _| r.editing_live_host());
    let position = |offset: usize, visual: &VisualTestContext| {
        let point = if live {
            host.read_with(visual, |h, cx| h.caret_bounds(cx).map(|b| b.origin))
        } else {
            input.read_with(visual, |i, _| i.cursor_layout().map(|(b, _)| b.origin))
        };
        (offset, point.map(|p| (p.x, p.y)))
    };
    let mut seen = std::collections::BTreeSet::from([position(anchor, note.visual)]);
    for pair in path.windows(2) {
        let [(from, right), (want, _)] = [pair[0], pair[1]];
        let key = match (right, shift) {
            (true, false) => "right",
            (false, false) => "left",
            (true, true) => "shift-right",
            (false, true) => "shift-left",
        };
        note.visual.simulate_keystrokes(key);
        let (head, sel) = input.read_with(note.visual, |input, _| {
            (input.cursor(), input.selected_range())
        });
        let expected = if shift {
            anchor.min(want)..anchor.max(want)
        } else {
            want..want
        };
        if head != want || sel != expected || !seen.insert(position(head, note.visual)) {
            return Err(format!(
                "{from} {key} -> {head} want {want}, {sel:?} vs {expected:?}"
            ));
        }
    }
    let &(limit, right) = path.last().unwrap();
    let key = if right { "right" } else { "left" };
    let key = if shift {
        format!("shift-{key}")
    } else {
        key.to_string()
    };
    note.visual.simulate_keystrokes(&key);
    let landed = input.read_with(note.visual, |i, _| i.cursor());
    if landed != limit {
        return Err(format!("past document edge {key} at {limit} -> {landed}"));
    }
    Ok(())
}

fn block_table(live: bool) {
    let mut failures = vec![];
    for &(name, first, last) in BLOCKS {
        for (side, template) in [("first", first), ("last", last)] {
            for target in ["abc", "אבג"] {
                let text = template.replace('@', target);
                let mut cx = real_text_context();
                {
                    let mut note = open_note(&text, live, &mut cx);
                    let original = note.text();
                    assert_eq!(original, text);
                    if live
                        && target == "אבג"
                        && matches!(
                            name,
                            "table" | "callout" | "code" | "math" | "image" | "collapsed"
                        )
                    {
                        use okilum_shell_editor::editor_ext::EditorSourceExt as _;
                        note.place_caret(text.find(target).unwrap());
                        super::tests::block_draw(note.visual);
                        let ranges = note.reader.read_with(note.visual, |r, cx| {
                            r.live_preview_rendered_blocks(
                                &r.editing_input().read(cx).source_snapshot(),
                            )
                        });
                        let check = match name {
                            "table" => Some("table-cell-0-1"),
                            "collapsed" => Some("reader-callout-fold-0"),
                            "math" => Some("reader-math-formula-0"),
                            "image" => Some("live-image-unavailable"),
                            _ => None,
                        };
                        if !ranges
                            .iter()
                            .any(|r| !r.contains(&text.find(target).unwrap()))
                            || (name == "collapsed"
                                && note.visual.debug_bounds("reader-callout-body-0").is_some())
                            || check.is_some_and(|id| note.visual.debug_bounds(id).is_none())
                        {
                            failures.push(format!("render {name} {side} {ranges:?} {check:?}"));
                        }
                    }
                    for (back, shift) in
                        [(false, false), (true, false), (false, true), (true, true)]
                    {
                        if let Err(error) = walk(&mut note, &text, back, shift, live) {
                            failures.push(format!(
                                "{name} {side} {target} back={back} shift={shift} {error}"
                            ));
                        }
                        assert_eq!(note.text(), text);
                    }
                }
                cx.executor().forbid_parking();
                cx.quit();
            }
        }
    }
    assert!(
        failures.is_empty(),
        "live={live} {} failed walks\n{}",
        failures.len(),
        failures.join("\n")
    );
}
#[test]
fn block_table_live() {
    block_table(true);
}
#[test]
fn block_table_source() {
    block_table(false);
}
