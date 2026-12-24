//! Rows 9-15 of the #4192 regression matrix.

use super::*;
use crate::records::{
    area_home::{self, Presentation, Scope},
    FieldSchema, Projection, Source,
};
use std::sync::Arc;

const HOME: &str = "state/health/sleep/@index.md";
const TASK: (&str, &str) = ("state/health/sleep/plan.md", "# Plan\n\n- [ ] Pack\n");
const VALID: &str = "# Context\n\n<!-- okilum:home:start -->\n## Ждёт\n\nWait.\n## Сегодня\n\nNow.\n## Ключевые знания\n\nRead.\n## Изменилось за 7 дней\n\nChanged.\n<!-- okilum:home:end -->\n\nOriginal text.\n";

fn vault() -> Vault {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/lifecycle-vault");
    Vault::scan(&root).unwrap()
}

fn page(source: &str, notes: &[(&str, &str)]) -> Presentation {
    let vault = vault();
    let layout = vault.folders().layout().unwrap();
    let projection = Projection::build(
        Arc::new(FieldSchema::for_area_home(layout).unwrap()),
        notes.iter().map(|(path, source)| Source {
            path,
            bytes: source.as_bytes(),
            mtime: None,
        }),
    );
    let scope = Scope::for_path(layout, HOME).unwrap();
    let page = area_home::document(&vault, HOME, &scope, source, Some(Ok(&projection)));
    assert!(!page.markdown.contains(MARK), "{}", page.markdown);
    page
}

fn origins(page: &Presentation) -> &Origins {
    let origins = page.origins.as_ref().expect("exact origins");
    assert!(origins
        .windows(2)
        .all(|pair| pair[0].0.end <= pair[1].0.start));
    origins
}

/// The rendered blocks with their origins.
fn blocks(page: &Presentation) -> Vec<(&str, &Origin)> {
    origins(page)
        .iter()
        .map(|(range, origin)| (&page.markdown[range.clone()], origin))
        .collect()
}

fn rendered<'a>(page: &'a Presentation, origin: &Origin) -> &'a str {
    let found = blocks(page).into_iter().find(|(_, found)| *found == origin);
    found.unwrap_or_else(|| panic!("no {origin:?}")).0
}

/// The origin of the `nth` occurrence of `text` in the note body.
fn authored(body: &str, text: &str, nth: usize) -> Origin {
    let start = body.match_indices(text).nth(nth).unwrap().0;
    Origin::Authored {
        source: start..start + text.len(),
    }
}

fn heading(section: Section) -> Origin {
    Origin::Generated {
        section,
        part: Part::Heading,
    }
}

fn block(section: Section, index: usize) -> Origin {
    Origin::Generated {
        section,
        part: Part::Block(index),
    }
}

fn at(origin: Origin, offset: usize) -> Place<usize> {
    Place::Block { origin, offset }
}

/// The body rendered on its own, checked against the reader's normal render.
fn raw(source: &str) -> Option<(String, Origins)> {
    let vault = vault();
    let document = render::reader_document_from_source(&vault, HOME, source);
    let origins = note_origins(&vault, HOME, source, &document.rendered)?;
    Some((document.rendered, origins))
}

#[test]
fn row_9_paragraphs_keep_their_origin_when_waiting_appears_above() {
    let source = "---\nkind: project\n---\n# Title\n\nFirst.\n\nSecond.\n\nThird.\n";
    let body = render::without_frontmatter(source);
    let old = page(source, &[]);
    let new = page(source, &[TASK]);
    assert!(!old.markdown.contains("## Waiting"));
    assert_eq!(rendered(&new, &heading(Section::Waiting)), "## Waiting");
    let (raw_text, raw_origins) = raw(source).unwrap();
    for text in ["# Title", "First.", "Second.", "Third."] {
        let origin = authored(body, text, 0);
        assert_eq!(rendered(&old, &origin), text);
        assert_eq!(rendered(&new, &origin), text);
        // The raw note, shown before the page is ready, has the same origins.
        let (range, _) = raw_origins.iter().find(|(_, o)| *o == origin).unwrap();
        assert_eq!(&raw_text[range.clone()], text);
        for from in [origins(&old), &raw_origins] {
            assert_eq!(
                map_place(from, origins(&new), at(origin.clone(), 3)),
                Some(at(origin.clone(), 3))
            );
        }
    }
}

#[test]
fn row_10_authored_sections_named_like_generated_ones_stay_distinct() {
    // One of the two is due today even if the day changes during the test.
    let day = |days| (chrono::Utc::now() + chrono::Duration::days(days)).format("%Y-%m-%d");
    let due = |days| format!("---\nnext_check: {}\n---\n# Check\n", day(days));
    let (today, tomorrow) = (due(0), due(1));
    let source = "# Title\n\n## Today\n\nMine.\n\n## All notes\n\nAlso mine.\n";
    let page = page(
        source,
        &[
            ("state/health/sleep/today.md", today.as_str()),
            ("state/health/sleep/tomorrow.md", tomorrow.as_str()),
        ],
    );
    for (name, section) in [
        ("## Today", Section::Today),
        ("## All notes", Section::AllNotes),
    ] {
        assert_eq!(page.markdown.matches(name).count(), 2);
        let own = authored(source, name, 0);
        assert_eq!(rendered(&page, &own), name);
        assert_eq!(rendered(&page, &heading(section)), name);
        let order: Vec<_> = blocks(&page)
            .into_iter()
            .filter(|(text, _)| *text == name)
            .map(|(_, origin)| origin.clone())
            .collect();
        // Generated Today is above the authored text, All notes below it.
        let expected = if section == Section::Today {
            [heading(section), own]
        } else {
            [own, heading(section)]
        };
        assert_eq!(order, expected);
    }
}

#[test]
fn row_11_authored_sections_with_one_name_stay_distinct() {
    let source = "# Title\n\n## Log\n\nSame.\n\n## Log\n\nSame.\n";
    let page = page(source, &[TASK]);
    for text in ["## Log", "Same."] {
        let expected = [authored(source, text, 0), authored(source, text, 1)];
        let found: Vec<_> = blocks(&page)
            .into_iter()
            .filter(|(found, _)| *found == text)
            .map(|(_, origin)| origin.clone())
            .collect();
        assert_eq!(found, expected);
    }
}

#[test]
fn row_12_a_vanished_section_hands_over_to_the_next_surviving_block() {
    let source = "# Title\n\nText.\n";
    let old = page(source, &[TASK]);
    let new = page(source, &[("state/health/sleep/plan.md", "# Plan\n")]);
    assert!(!new.markdown.contains("## Waiting"));
    for gone in [heading(Section::Waiting), block(Section::Waiting, 0)] {
        assert_eq!(
            map_place(origins(&old), origins(&new), at(gone, 7)),
            Some(at(authored(source, "Text.", 0), 0))
        );
    }
}

#[test]
fn places_map_forward_then_back_and_never_to_the_top() {
    let table = |origins: &[Origin]| -> Origins {
        let ranges = origins.iter().enumerate();
        ranges.map(|(n, o)| (n..n + 1, o.clone())).collect()
    };
    let [a, b, c, d] = [0, 1, 2, 3].map(|n| block(Section::AllNotes, n));
    let old = table(&[a.clone(), b.clone(), c.clone(), d.clone()]);
    let go = |new: &[Origin], place: Place<usize>| map_place(&old, &table(new), place);
    assert_eq!(go(std::slice::from_ref(&a), Place::Top), Some(Place::Top));
    assert_eq!(go(&[], Place::Top), Some(Place::Top));
    let new = [a.clone(), d.clone()];
    assert_eq!(go(&new, at(a.clone(), 5)), Some(at(a.clone(), 5)));
    assert_eq!(go(&new, at(b.clone(), 5)), Some(at(d.clone(), 0)));
    // Nothing follows: the nearest previous block, not the first one.
    let new = [a.clone(), b.clone()];
    assert_eq!(go(&new, at(d.clone(), 5)), Some(at(b.clone(), 0)));
    assert_eq!(go(&[], at(b.clone(), 5)), None);
    assert_eq!(go(&new, at(heading(Section::Today), 5)), None);
}

#[test]
fn row_13_rewrites_keep_exact_origins() {
    let source = concat!(
        "# Title\n\n",
        "Claim[^1] and ^[inline].\n\n",
        "[^1]: The definition.\n",
        "## After definition\n\n",
        "%%hidden%%\n\n",
        "Before %%a\n\nb%% after ==marked==. ^block\n\n",
        "![[knowledge/quiet-room]]\n\n",
        "[Link][ref] and [[knowledge/evening-light]].\n\n",
        "[ref]: https://example.com\n\n",
        "<table>\n<tr><td>Cell</td></tr>\n</table>\n\n",
        "    [[code]]\n\n",
        "Last.\n",
    );
    let page = page(source, &[TASK]);
    for (written, shown) in [
        ("## After definition", "## After definition"),
        (
            "<table>\n<tr><td>Cell</td></tr>\n</table>",
            "<table>\n<tr><td>Cell</td></tr>\n</table>",
        ),
        ("    [[code]]", "    [[code]]"),
        ("Last.", "Last."),
    ] {
        assert_eq!(rendered(&page, &authored(source, written, 0)), shown);
    }
    let claim = rendered(&page, &authored(source, "Claim[^1] and ^[inline].", 0));
    assert!(claim.contains("okilum://footnote/1"), "{claim}");
    let embed = rendered(&page, &authored(source, "![[knowledge/quiet-room]]", 0));
    assert!(
        embed
            .trim_start_matches('~')
            .starts_with("embed knowledge/quiet-room.md"),
        "{embed}"
    );
    let split = rendered(&page, &authored(source, "Before %%a", 0));
    assert!(split.contains("<mark>marked</mark>"), "{split}");
    // Hidden comments have no block, footnotes belong to none.
    let hidden = authored(source, "%%hidden%%", 0);
    assert!(blocks(&page).iter().all(|(_, origin)| **origin != hidden));
    let last = origins(&page).last().unwrap().0.end;
    assert!(page.markdown[last..].starts_with("\n\n---\n\n~~~~footnote 1 "));
}

#[test]
fn row_13_each_construct_is_exact_or_has_no_origins() {
    for (source, last) in [
        // A trailing block that vanishes in front of the footnotes.
        ("Text.[^1]\n\n[^1]: Note.\n\n%%gone%%\n", "Text."),
        ("Text.[^1]\n\n\n\n%%a%%\n\n%%b%%\n\n[^1]: Note.\n", "Text."),
        ("Text.\n\n%%gone%%", "Text."),
        ("Text.\n\n```md\n[[open]]\n\n# Not a heading\n", "```md"),
        ("# Title `a\n[[x]] b`\n", "[[x]]"),
        ("Text.\r\n\r\n- a\r\n\r\n      code\r\n", "- a"),
        ("\u{feff}# Title\n\nText.\n", "Text."),
        ("$$\na\n\nb\n$$\n\nText.\n", "Text."),
        ("[^1]: Unused.\n\nText.\n", "Text."),
        ("Text.\n\n[ref]: https://example.com\n", "Text."),
    ] {
        let (rendered, origins) = raw(source).unwrap_or_else(|| panic!("{source:?}"));
        let (range, origin) = origins.last().unwrap();
        let Origin::Authored { source: written } = origin else {
            panic!("{origin:?}");
        };
        assert!(source[written.clone()].starts_with(last), "{source:?}");
        if !last.starts_with("[[") {
            assert!(rendered[range.clone()].starts_with(last), "{source:?}");
        }
    }
    let crlf = "<div>\r\na\r\nb\r\n</div>\r\n\r\nText.\r\n\r\nMore.\r\n";
    let (_, origins) = raw(crlf).unwrap();
    let found: Vec<_> = origins.into_iter().map(|(_, origin)| origin).collect();
    let expected = ["<div>\r\na\r\nb\r\n</div>", "Text.", "More."];
    assert_eq!(found, expected.map(|text| authored(crlf, text, 0)));
    // The footnote definition swallows the next block: no exact answer.
    assert_eq!(raw("Text.[^1]\n\n[^1]: Note.\n<div>x</div>\n"), None);
    // The note contains a marker itself.
    assert_eq!(raw("<!--okilum-origin-0-->\n\nText.\n"), None);
}

#[test]
fn row_13_an_unclosed_fence_swallows_all_notes() {
    let source = "# Title\n\nText.\n\n```md\nopen\n";
    let page = page(source, &[TASK]);
    let fence = rendered(&page, &authored(source, "```md\nopen", 0));
    assert!(fence.contains("## All notes"), "{fence}");
    assert!(blocks(&page)
        .iter()
        .all(|(_, origin)| **origin != heading(Section::AllNotes)));
}

#[test]
fn a_changed_copy_has_no_origins() {
    let mut page = Page::default();
    page.source("One.\n\nTwo.\n", 0..11);
    let vault = vault();
    let origins = |rendered| page.origins(&vault, HOME, "", rendered);
    assert_eq!(origins("One.\n\nTwo.\n").unwrap().len(), 2);
    assert_eq!(origins("One.\n\nTwo!\n"), None);
}

#[test]
fn row_14_a_generated_list_does_not_merge_with_an_authored_list() {
    for between in ["", "%%hidden%%\n\n", "[^1]: Unused note.\n\n"] {
        let source = format!("# Title\n\n{between}- Mine\n- Too\n");
        let page = page(&source, &[TASK]);
        let own = rendered(&page, &authored(&source, "- Mine\n- Too", 0));
        assert_eq!(own, "- Mine\n- Too");
        let generated = rendered(&page, &block(Section::Waiting, 0));
        assert!(generated.starts_with("* [Pack]("), "{generated}");
        let arena = Arena::new();
        let root = parse_document(&arena, &page.markdown, &render::comrak_options());
        let lists = root
            .children()
            .filter(|node| matches!(node.data.borrow().value, NodeValue::List(_)))
            .count();
        assert_eq!(lists, 3, "Waiting, authored, All notes: {}", page.markdown);
    }
    // Other authored markers already separate the lists.
    for source in ["# Title\n\n* Mine\n", "# Title\n\nText.\n"] {
        let page = page(source, &[TASK]);
        let generated = rendered(&page, &block(Section::Waiting, 0));
        assert!(generated.starts_with("- [Pack]("), "{generated}");
    }
}

#[test]
fn row_15_text_before_the_home_block_and_an_authored_waiting() {
    let source = format!(
        "{}\n## Waiting\n\n- Oleg's answer\n",
        VALID.replace("# Context\n", "# Context\n\nIntro.\n")
    );
    let page = page(&source, &[TASK]);
    assert_eq!(rendered(&page, &heading(Section::Waiting)), "## Waiting");
    let notice = rendered(&page, &block(Section::Notice, 0));
    assert!(notice.contains("home block is malformed"), "{notice}");
    for text in [
        "# Context",
        "Intro.",
        "Original text.",
        "## Waiting",
        "- Oleg's answer",
    ] {
        assert_eq!(rendered(&page, &authored(&source, text, 0)), text);
    }
    // Everything on the page is accounted for.
    let headings: Vec<_> = blocks(&page)
        .into_iter()
        .filter(|(text, _)| *text == "## Waiting")
        .collect();
    assert_eq!(headings.len(), 2);
}

#[test]
fn a_valid_home_block_is_authored_and_matches_the_raw_note() {
    let page = page(VALID, &[TASK]);
    let (_, raw) = raw(VALID).unwrap();
    for (written, shown) in [
        ("## Ждёт", "## Waiting"),
        ("Wait.", "Wait."),
        ("## Изменилось за 7 дней", "## Changed in 7 days"),
        ("Changed.", "Changed."),
        ("Original text.", "Original text."),
    ] {
        let origin = authored(VALID, written, 0);
        assert_eq!(rendered(&page, &origin), shown);
        assert!(raw.iter().any(|(_, found)| *found == origin), "{written}");
    }
}

/// The page of `source` before the vault's records are read.
fn early(source: &str) -> Presentation {
    let vault = vault();
    let scope = Scope::for_path(vault.folders().layout().unwrap(), HOME).unwrap();
    area_home::document(&vault, HOME, &scope, source, None)
}

fn map(page: &Presentation) -> PageMap {
    PageMap::new(&page.markdown, origins(page).clone())
}

/// The list item that starts with `text`.
fn item(page: &Presentation, text: &str) -> usize {
    let found = map(page)
        .block_ranges()
        .position(|range| page.markdown[range].starts_with(text));
    found.unwrap_or_else(|| panic!("no {text:?} in {}", page.markdown))
}

#[test]
fn an_early_page_has_the_sections_of_its_note_and_announces_the_list() {
    let (early, ready) = (early(VALID), page(VALID, &[TASK]));
    let (body, list) = early.markdown.split_once("## All notes").unwrap();
    let (ready_body, _) = ready.markdown.split_once("## All notes").unwrap();
    assert_eq!(body.trim_end(), ready_body.trim_end());
    assert!(body.contains("## Waiting") && !body.contains("## Ждёт"));
    assert!(list.contains("Preparing the list"));
    assert!(!early.markdown.contains("unavailable"));
    assert!(early.origins.is_some());
}

#[test]
fn a_place_stays_on_its_block_when_sections_appear_above() {
    let source = "# Title\n\nIntro.\n\n## Today\n\nMine.\n\nLast.\n";
    let (early, ready) = (early(source), page(source, &[TASK]));
    assert!(!early.markdown.contains("## Waiting"));
    let (old, new) = (map(&early), map(&ready));
    for text in ["# Title", "Intro.", "## Today", "Mine.", "Last."] {
        let (from, to) = (item(&early, text), item(&ready, text));
        assert_eq!(old.carry(&new, from, 7), Some((to, 7)), "{text}");
        assert_eq!(new.carry(&old, to, 7), Some((from, 7)), "{text}");
        assert!(old.survives(&new, from));
    }
    assert!(item(&ready, "Intro.") > item(&early, "Intro."));
    // A generated block that is gone hands over to the text after it.
    let waiting = item(&ready, "## Waiting");
    assert!(!new.survives(&old, waiting));
    let intro = item(&early, "Intro.");
    assert_eq!(new.carry(&old, waiting, 7), Some((intro, 0)));
}

#[test]
fn a_place_in_a_section_named_like_a_generated_one_stays_in_it() {
    let day = |days| (chrono::Utc::now() + chrono::Duration::days(days)).format("%Y-%m-%d");
    let due = |days| format!("---\nnext_check: {}\n---\n# Check\n", day(days));
    // One of the two is due today even if the day changes during the test.
    let (today, tomorrow) = (due(0), due(1));
    let source = "# Title\n\n## Today\n\nMine.\n\n## All notes\n\nAlso mine.\n";
    let notes = [
        ("state/health/sleep/today.md", today.as_str()),
        ("state/health/sleep/tomorrow.md", tomorrow.as_str()),
    ];
    let (early, ready) = (early(source), page(source, &notes));
    let (old, new) = (map(&early), map(&ready));
    let find = |map: &PageMap, origin: &Origin| {
        (0..map.starts.len()).find(|at| map.origin_of(*at).is_some_and(|(_, o)| o == origin))
    };
    // Only the ready page has a generated Today, above the authored one.
    assert_eq!(find(&old, &heading(Section::Today)), None);
    let generated = find(&new, &heading(Section::Today)).unwrap();
    for origin in [
        authored(source, "## Today", 0),
        authored(source, "Mine.", 0),
        authored(source, "## All notes", 0),
        authored(source, "Also mine.", 0),
        heading(Section::AllNotes),
    ] {
        let from = find(&old, &origin).unwrap();
        let to = find(&new, &origin).unwrap();
        assert!(to > from && to > generated, "{origin:?}");
        assert_eq!(old.carry(&new, from, 7), Some((to, 7)), "{origin:?}");
        assert_eq!(new.carry(&old, to, 7), Some((from, 7)), "{origin:?}");
    }
}

#[test]
fn a_saved_generated_block_is_found_on_another_version_of_the_page() {
    let source = "# Title\n\nIntro.\n\n## Today\n\nMine.\n\nLast.\n";
    let (early, ready) = (early(source), page(source, &[TASK]));
    let (old, new) = (map(&early), map(&ready));
    let waiting = item(&ready, "## Waiting");
    let saved = new.generated(waiting).unwrap();
    assert_eq!(new.find_generated(saved), Some(waiting));
    assert_eq!(old.find_generated(saved), None, "not there without records");
    assert_eq!(new.generated(item(&ready, "Intro.")), None, "authored");
    // The list is at another item of each page.
    let (from, to) = (item(&early, "## All notes"), item(&ready, "## All notes"));
    assert_ne!(from, to);
    let saved = old.generated(from).unwrap();
    assert_eq!(new.find_generated(saved), Some(to));
}

#[test]
fn a_place_with_no_surviving_block_is_unknown() {
    let [a, b] = [0, 1].map(|n| block(Section::AllNotes, n));
    let old = PageMap::new("One.\n\nTwo.\n", vec![(0..4, a), (6..10, b)]);
    let other = vec![(0..4, block(Section::Today, 0))];
    let new = PageMap::new("New.\n", other);
    assert_eq!(old.carry(&new, 1, 7), None);
    assert_eq!(old.carry(&PageMap::new("", Vec::new()), 1, 7), None);
    assert_eq!(old.carry(&new, 9, 7), None, "past the end");
}

#[test]
fn a_place_inside_a_long_origin_and_in_the_footnotes_is_kept() {
    let [a, b] = [0, 1].map(|n| block(Section::AllNotes, n));
    // `b` covers three blocks, and a footnote list follows it.
    let text = "B1.\n\nB2.\n\nB3.\n\nNote.\n";
    let old = PageMap::new(text, vec![(0..13, b.clone())]);
    let new = PageMap::new(
        &format!("A.\n\n{text}"),
        vec![(0..2, a.clone()), (4..17, b.clone())],
    );
    assert_eq!(old.carry(&new, 2, 7), Some((3, 7)));
    assert_eq!(old.carry(&new, 3, 7), Some((4, 7)), "the footnotes");
    let short = PageMap::new("A.\n\nB1.\n", vec![(0..2, a), (4..7, b)]);
    assert_eq!(old.carry(&short, 2, 7), Some((1, 0)));
    assert_eq!(old.carry(&short, 3, 7), None);
}

#[test]
fn a_search_match_keeps_its_block_when_matches_appear_above() {
    let [a, b, c] = [0, 1, 2].map(|n| block(Section::AllNotes, n));
    let old = PageMap::new("B.\n\nC.\n", vec![(0..2, b.clone()), (4..6, c.clone())]);
    let ranges = vec![(0..2, a), (4..6, b), (8..10, c)];
    let new = PageMap::new("A.\n\nB.\n\nC.\n", ranges);
    assert_eq!(old.carry_match(&new, &[1, 2], &[3, 1, 2], 0), Some((0, 3)));
    assert_eq!(old.carry_match(&new, &[1, 2], &[3, 1, 2], 2), Some((1, 5)));
    assert_eq!(old.carry_match(&new, &[1, 2], &[0, 0, 0], 2), Some((1, 0)));
    assert_eq!(old.carry_match(&new, &[1, 2], &[3, 1, 2], 3), None);
}
