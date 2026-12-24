//! A topic page keeps its place, selection and search when it is replaced.
use super::*;
use gpui::{
    div, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext, VisualTestContext,
};
use gpui_component::text::TextView;
use okilum_core::records::origin::{Origin, Part, Section};
use okilum_shell_kit::reader_ui_state::Position;

const PARTS: usize = 200;

fn authored(part: usize) -> Origin {
    Origin::Authored {
        source: part * 100..part * 100 + 50,
    }
}

/// A page large enough to be parsed in the background: `above` generated
/// blocks and then the authored paragraphs `parts`.
fn page(above: usize, parts: std::ops::Range<usize>) -> (String, PageMap) {
    let generated = (0..above).map(|block| {
        let origin = Origin::Generated {
            section: Section::Changed,
            part: Part::Block(block),
        };
        (origin, format!("Generated text {block} of this topic."))
    });
    let written = parts.map(|part| {
        let text = format!("Paragraph {part} of this topic, long enough to fill the page.");
        (authored(part), text)
    });
    page_of(generated.chain(written))
}

fn page_of(blocks: impl Iterator<Item = (Origin, String)>) -> (String, PageMap) {
    let (mut markdown, mut origins) = (String::new(), Vec::new());
    for (origin, text) in blocks {
        let start = markdown.len();
        markdown.push_str(&text);
        origins.push((start..markdown.len(), origin));
        markdown.push_str("\n\n");
    }
    let map = PageMap::new(&markdown, origins);
    (markdown, map)
}

fn content((markdown, map): (String, PageMap), cx: &mut App) -> Content {
    let mut content = new_content(cx);
    content.map = Some(Arc::new(map));
    content
        .text
        .update(cx, |state, cx| state.set_text(&markdown, cx));
    content.markdown = markdown.into();
    content
}

struct Fixture {
    cache: Entity<Cache>,
    note: Entity<TextViewState>,
    shown: Content,
    navigation: Navigation,
}

impl Fixture {
    /// `shown` is on screen and `next` is prepared, but not parsed yet.
    fn new(shown: (String, PageMap), next: (String, PageMap), cx: &mut VisualTestContext) -> Self {
        let shown = cx.update(|_, cx| content(shown, cx));
        cx.run_until_parked();
        let note = cx.update(|_, cx| new_content(cx)).text;
        let cache = cx.new(|_| Cache::default());
        cache.update(cx, |cache, cx| {
            cache.content = Some(shown.clone());
            let next = content(next, cx);
            assert!(next.text.read(cx).preparation_status().is_none());
            prepare_next(cache, next, cx);
        });
        Self {
            cache,
            note,
            shown,
            navigation: Navigation::default(),
        }
    }

    fn show(&self, find: Option<&str>, cx: &mut VisualTestContext) -> Entity<TextViewState> {
        let find = find.map(|term| (term.to_owned(), false));
        self.cache.update_in(cx, |cache, window, cx| {
            show_next(cache, &self.navigation, &self.note, find, window, cx)
        });
        self.cache.read_with(cx, |cache, _| {
            let content = cache.content.as_ref();
            content.map_or_else(|| self.note.clone(), |content| content.text.clone())
        })
    }

    fn scroll(&self, item_ix: usize, cx: &mut VisualTestContext) {
        self.shown.text.update(cx, |state, cx| {
            assert!(state.scroll_to_prepared_position(at(item_ix), cx));
        });
    }
}

fn at(item_ix: usize) -> ListOffset {
    ListOffset {
        item_ix,
        offset_in_item: px(5.),
    }
}

fn top(text: &Entity<TextViewState>, cx: &mut VisualTestContext) -> (usize, gpui::Pixels) {
    text.read_with(cx, |state, _| {
        let top = state.list_state().logical_scroll_top();
        (top.item_ix, top.offset_in_item)
    })
}

#[gpui::test]
fn text_added_above_does_not_move_the_block_being_read(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    fixture.scroll(90, cx);
    assert_eq!(fixture.show(None, cx), fixture.shown.text, "still parsing");
    // A jump made while the next version is parsed counts.
    fixture.scroll(40, cx);
    cx.run_until_parked();
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.shown.text);
    assert_eq!(top(&text, cx), (47, px(5.)));
    assert!(fixture.cache.read_with(cx, |cache, _| cache.next.is_none()));
}

#[gpui::test]
fn a_page_at_its_top_stays_there(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    cx.run_until_parked();
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.shown.text);
    assert_eq!(top(&text, cx), (0, px(0.)));
}

#[gpui::test]
fn an_unknown_place_keeps_its_position_and_never_goes_to_the_top(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    // No block of the old page is on the new one, so `map_place` has no answer.
    let (old, new) = (page(0, 0..PARTS), page(0, PARTS..2 * PARTS));
    assert_eq!(old.1.carry(&new.1, 40, px(5.)), None);
    let fixture = Fixture::new(old, new, cx);
    fixture.scroll(40, cx);
    cx.run_until_parked();
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.shown.text);
    assert_eq!(top(&text, cx), (40, px(5.)));
    // The same without exact origins, and past the end of a shorter page.
    let (_, map) = page(0, 0..PARTS);
    let same = |old, new| {
        let place = carry(old, new, at(40));
        (place.item_ix, place.offset_in_item)
    };
    assert_eq!(same(None, Some(&map)), (40, px(5.)));
    assert_eq!(same(Some(&map), None), (40, px(5.)));
    let fixture = Fixture::new(page(0, 0..PARTS), page(0, PARTS..PARTS + 100), cx);
    fixture.scroll(150, cx);
    cx.run_until_parked();
    let text = fixture.show(None, cx);
    assert_eq!(top(&text, cx).0, 99, "the end, not the top");
}

#[gpui::test]
fn the_next_page_waits_for_a_selection_and_asks_for_a_frame(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    fixture.scroll(40, cx);
    let shown = &fixture.shown.text;
    shown.update(cx, |state, cx| state.select_all(cx));
    cx.run_until_parked();
    assert_eq!(&fixture.show(None, cx), shown);
    shown.read_with(cx, |state, _| assert!(!state.selected_text().is_empty()));

    let frames = std::rc::Rc::new(std::cell::Cell::new(0));
    let _asked = cx.update(|_, cx| {
        let frames = frames.clone();
        cx.observe(&fixture.cache, move |_, _| frames.set(frames.get() + 1))
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(frames.get(), 0, "no frames while text stays selected");
    shown.update(cx, |state, cx| state.clear_selection(cx));
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    assert_eq!(frames.get(), 1);
    let text = fixture.show(None, cx);
    assert_ne!(&text, shown);
    assert_eq!(top(&text, cx), (47, px(5.)));
}

#[gpui::test]
fn an_open_search_keeps_its_match(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let term = "OF THIS topic";
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    let shown = &fixture.shown.text;
    shown.update(cx, |state, cx| {
        state.set_search_query(term, cx);
        state.step_search_match(40, cx);
    });
    cx.run_until_parked();
    // Scrolled away from the match: a swap would scroll back to it.
    fixture.scroll(90, cx);
    assert_eq!(&fixture.show(Some(term), cx), shown);
    fixture.scroll(40, cx);
    let text = fixture.show(Some(term), cx);
    assert_ne!(&text, shown);
    text.read_with(cx, |state, _| {
        assert_eq!(state.search_status(), (47, PARTS + 7), "the same paragraph");
    });
}

/// A search scrolls to its match, so a match that only the next page has would
/// take the reader away from the place.
#[gpui::test]
fn a_match_only_on_the_next_page_does_not_move_the_reader(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let term = "generated text";
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    let shown = fixture.shown.text.clone();
    shown.update(cx, |state, cx| {
        state.set_search_query(term, cx);
        assert_eq!(state.search_status(), (0, 0));
    });
    cx.run_until_parked();
    fixture.scroll(40, cx);
    assert_eq!(fixture.show(Some(term), cx), shown);
    // Another case is another search: no match on either page.
    let sensitive = Some((term.to_owned(), true));
    fixture.cache.update_in(cx, |cache, window, cx| {
        show_next(
            cache,
            &fixture.navigation,
            &fixture.note,
            sensitive,
            window,
            cx,
        );
        assert!(cache.next.is_none());
        assert_ne!(cache.content.as_ref().unwrap().text, shown);
    });

    // Closing Find releases the page, at the place that was being read.
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    cx.run_until_parked();
    fixture.scroll(40, cx);
    assert_eq!(fixture.show(Some(term), cx), fixture.shown.text);
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.shown.text);
    assert_eq!(top(&text, cx), (47, px(5.)));
    text.read_with(cx, |state, _| assert_eq!(state.search_status(), (0, 0)));

    // At the top there is no place to lose: the search finds the new match.
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    cx.run_until_parked();
    let text = fixture.show(Some(term), cx);
    assert_ne!(text, fixture.shown.text);
    text.read_with(cx, |state, _| assert_eq!(state.search_status(), (0, 7)));
}

/// Find searches each table cell on its own, so text that only two cells make
/// together is no match, although the rendered text has it.
#[gpui::test]
fn text_across_table_cells_does_not_hold_the_next_page(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let with_table = |above: usize| {
        let table = "| One | Two |\n| --- | --- |\n| Alpha | Beta |".to_owned();
        let generated = (0..above).map(|block| {
            let origin = Origin::Generated {
                section: Section::Changed,
                part: Part::Block(block),
            };
            (origin, format!("Generated text {block} of this topic."))
        });
        let written = (0..PARTS).map(|part| {
            let text = format!("Paragraph {part} of this topic, long enough to fill the page.");
            (authored(part), text)
        });
        let table = std::iter::once((authored(PARTS), table));
        page_of(generated.chain(table).chain(written))
    };
    let term = "Alpha Beta";
    let fixture = Fixture::new(with_table(0), with_table(7), cx);
    let shown = fixture.shown.text.clone();
    cx.run_until_parked();
    shown.update(cx, |state, cx| {
        state.set_search_query("Beta", cx);
        assert_eq!(state.search_status(), (0, 1), "control: a cell is searched");
        state.set_search_query(term, cx);
        assert_eq!(state.search_status(), (0, 0));
        assert!(state.rendered_text().as_str().contains(term), "control");
    });
    fixture.scroll(40, cx);
    let text = fixture.show(Some(term), cx);
    assert_ne!(text, shown);
    assert_eq!(top(&text, cx), (47, px(5.)));
    text.read_with(cx, |state, _| assert_eq!(state.search_status(), (0, 0)));
}

#[gpui::test]
fn a_page_that_waits_for_find_is_searched_once_and_asks_for_no_frame(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
    cx.run_until_parked();
    fixture.scroll(40, cx);
    let next = fixture.cache.read_with(cx, |cache, _| {
        cache.next.as_ref().unwrap().content.text.clone()
    });
    let count = || std::rc::Rc::new(std::cell::Cell::new(0));
    let (frames, searches) = (count(), count());
    let _watched = cx.update(|_, cx| {
        let (frames, searches) = (frames.clone(), searches.clone());
        (
            cx.observe(&fixture.cache, move |_, _| frames.set(frames.get() + 1)),
            // A view tells its observers about each search it makes.
            cx.observe(&next, move |_, _| searches.set(searches.get() + 1)),
        )
    });
    // The first search for each term is made, the same one again is not.
    for (term, made) in [("generated text", 1), ("text 3 of", 2)] {
        for _ in 0..3 {
            assert_eq!(fixture.show(Some(term), cx), fixture.shown.text);
            cx.run_until_parked();
            assert_eq!((frames.get(), searches.get()), (0, made), "{term}");
        }
    }
    assert_eq!(fixture.show(None, cx), next);
    next.read_with(cx, |state, _| assert_eq!(state.search_status(), (0, 0)));
}

/// Without a map, or with hits that do not add up, the match has no place on the
/// next page. Whether the reader is at it does not depend on that.
#[gpui::test]
fn a_match_unknown_on_the_next_page_still_releases_it(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let term = "of this topic";
    let (_, short_map) = page(0, 0..1);
    let maps = [
        (None, Some(page(7, 0..PARTS).1)),
        (Some(page(0, 0..PARTS).1), None),
        // Covers a part of the page: fewer hits than the view found.
        (Some(short_map), Some(page(7, 0..PARTS).1)),
    ];
    for (old, new) in maps {
        let fixture = Fixture::new(page(0, 0..PARTS), page(7, 0..PARTS), cx);
        let shown = &fixture.shown.text;
        shown.update(cx, |state, cx| {
            state.set_search_query(term, cx);
            state.step_search_match(40, cx);
        });
        cx.run_until_parked();
        fixture.cache.update(cx, |cache, cx| {
            let old = old.map(Arc::new);
            if let Some(old) = &old {
                let counted = hits(shown.read(cx), old, term, false);
                assert_eq!(counted.is_some(), new.is_none());
            }
            cache.content.as_mut().unwrap().map = old;
            cache.next.as_mut().unwrap().content.map = new.map(Arc::new);
        });
        fixture.scroll(90, cx);
        assert_eq!(&fixture.show(Some(term), cx), shown, "away from the match");
        fixture.scroll(40, cx);
        let text = fixture.show(Some(term), cx);
        assert_ne!(&text, shown, "at the match");
        text.read_with(cx, |state, _| {
            assert_eq!(state.search_status(), (40, PARTS + 7));
        });
    }
}

struct Page(Entity<TextViewState>);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(TextView::new(&self.0).scrollable(true))
    }
}

/// The note `0..PARTS` is on screen in place of a first page that is parsed.
fn first_page(cx: &mut VisualTestContext) -> Fixture {
    let (note, note_map) = page(0, 0..PARTS);
    let fixture = Fixture::new(page(0, 0..1), page(7, 0..PARTS), cx);
    fixture
        .note
        .update(cx, |state, cx| state.set_text(&note, cx));
    fixture.cache.update(cx, |cache, _| {
        cache.content = None;
        let next = cache.next.as_mut().unwrap();
        next.content.note = Some(Arc::new(note_map));
    });
    cx.run_until_parked();
    fixture
}

#[gpui::test]
fn the_first_page_waits_for_find_and_keeps_the_place_when_it_closes(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let term = "of this topic";
    let fixture = first_page(cx);
    fixture.note.update(cx, |state, cx| {
        state.set_search_query(term, cx);
        state.step_search_match(3, cx);
        assert!(state.scroll_to_prepared_position(at(90), cx));
    });
    let text = fixture.show(Some(term), cx);
    assert_eq!(text, fixture.note, "scrolled away from the match");
    assert_eq!(top(&text, cx), (90, px(5.)));
    // Closing Find clears the search of the view on screen.
    fixture
        .note
        .update(cx, |state, cx| state.set_search_query("", cx));
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.note);
    assert_eq!(top(&text, cx), (97, px(5.)));
    text.read_with(cx, |state, _| assert_eq!(state.search_status(), (0, 0)));
    // Layout is where a search scrolls to its match; there is none to go to.
    cx.update(|window, cx| {
        let text = text.clone();
        window.replace_root(cx, |_, _| Page(text));
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(text.read_with(cx, |state, _| state.bounds().size.height > px(0.)));
    assert_eq!(top(&text, cx).0, 97);
}

#[gpui::test]
fn the_first_page_takes_over_the_place_and_the_search_of_the_note(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let term = "of this topic";
    let fixture = first_page(cx);
    fixture.note.update(cx, |state, cx| {
        state.set_search_query(term, cx);
        state.step_search_match(3, cx);
        assert!(state.scroll_to_prepared_position(at(3), cx));
    });
    let text = fixture.show(Some(term), cx);
    assert_ne!(text, fixture.note);
    assert_eq!(top(&text, cx), (10, px(5.)));
    text.read_with(cx, |state, _| {
        assert_eq!(state.search_status(), (10, PARTS + 7));
    });
}

#[gpui::test]
fn the_first_page_waits_for_a_selection_in_the_note(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let fixture = first_page(cx);
    let note = &fixture.note;
    note.update(cx, |state, cx| {
        assert!(state.scroll_to_prepared_position(at(40), cx));
        state.select_all(cx);
    });
    assert_eq!(&fixture.show(None, cx), note);
    note.read_with(cx, |state, _| assert!(!state.selected_text().is_empty()));
    note.update(cx, |state, cx| state.clear_selection(cx));
    let text = fixture.show(None, cx);
    assert_ne!(&text, note);
    assert_eq!(top(&text, cx), (47, px(5.)));
}

/// A page with a generated section above a note with two sections of one name.
fn page_with_two_logs(cx: &mut App) -> (Content, Vec<HeadingEntry>) {
    let note = "## Log\n\nOne.\n\n## Log\n\nTwo.\n\n## Plan\n\nThree.\n";
    let above = "## Today\n\nGenerated.\n\n";
    let blocks = |shift: usize| -> Vec<_> {
        let mut at = 0;
        let mut found = Vec::new();
        for text in note.trim_end().split("\n\n") {
            let source = at..at + text.len();
            let range = source.start + shift..source.end + shift;
            found.push((range, Origin::Authored { source }));
            at += text.len() + 2;
        }
        found
    };
    let markdown = format!("{above}{note}");
    let generated = |part| Origin::Generated {
        section: Section::Today,
        part,
    };
    let mut origins = vec![
        (0..8, generated(Part::Heading)),
        (10..20, generated(Part::Block(0))),
    ];
    origins.extend(blocks(above.len()));
    let mut page = new_content(cx);
    page.map = Some(Arc::new(PageMap::new(&markdown, origins)));
    page.note = Some(Arc::new(PageMap::new(note, blocks(0))));
    page.headings = crate::markdown_style::note_outline(&markdown).into();
    (page, crate::markdown_style::note_outline(note))
}

#[gpui::test]
fn a_heading_whose_name_is_not_unique_lands_on_itself(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (page, source) = cx.update(page_with_two_logs);
    // The headings, and the text under them, of both sections named Log.
    for item in 0..6 {
        let top = page.landing(&source, at(item).into()).unwrap();
        // The first item of a note is its top.
        let expected = if item == 0 { 0 } else { item + 2 };
        assert_eq!((top.item_ix, top.offset_in_item), (expected, px(5.)));
    }
}

#[gpui::test]
fn a_query_view_still_says_why_it_cannot_land(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let (mut view, source) = cx.update(page_with_two_logs);
    (view.map, view.note) = (None, None);
    let land = |item| -> Result<(usize, gpui::Pixels), &'static str> {
        let top = view.landing(&source, at(item).into())?;
        Ok((top.item_ix, top.offset_in_item))
    };
    assert_eq!(land(4), Ok((6, px(5.))), "control: a unique heading");
    assert_eq!(
        land(2),
        Err("This heading has no unique match in the query view.")
    );
    assert_eq!(
        land(3),
        Err("This source position has no heading in the query view.")
    );
}

/// The saved form of item `item_ix` of a page with 7 generated blocks.
fn saved(item_ix: usize, cx: &mut VisualTestContext) -> Position {
    let page = cx.update(|_, cx| {
        let mut page = content(page(7, 0..PARTS), cx);
        page.note = Some(Arc::new(self::page(0, 0..PARTS).1));
        page
    });
    cx.run_until_parked();
    page.text.update(cx, |state, cx| {
        assert!(state.scroll_to_prepared_position(at(item_ix), cx));
    });
    let navigation = Navigation::default();
    *navigation.active.borrow_mut() = Some(page.clone());
    let place = cx.update(|_, cx| navigation.place(&page.text, cx));
    // What is drawn in place of the page does not change where it is.
    navigation.begin_frame();
    assert!(navigation.active.borrow().is_none());
    assert_eq!(cx.update(|_, cx| navigation.place(&page.text, cx)), place);
    place
}

#[gpui::test]
fn a_saved_place_is_on_the_page_and_in_the_note(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    // An authored block is saved as its block of the note.
    let authored = saved(47, cx);
    assert_eq!(authored, at(40).into());
    // A generated one is saved by its origin, with the text after it.
    let generated = saved(3, cx);
    assert_eq!((generated.item, generated.offset), (0, 0.));
    assert_eq!(generated.generated.unwrap().offset, 5.);
    let mut later = cx.update(|_, cx| content(page(9, 0..PARTS), cx));
    later.note = Some(Arc::new(page(0, 0..PARTS).1));
    let land = |place| {
        let top = later.landing(&[], place).unwrap();
        (top.item_ix, top.offset_in_item)
    };
    assert_eq!(land(authored), (49, px(5.)));
    assert_eq!(land(generated), (3, px(5.)));
}

#[gpui::test]
fn a_page_is_drawn_again_where_it_was(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let mut navigation = Navigation::default();
    let mut shown = cx.update(|_, cx| content(page(7, 0..PARTS), cx));
    *navigation.active.borrow_mut() = Some(shown.clone());
    navigation.begin_frame();
    assert!(navigation.cache().content.is_none(), "a view is made again");
    shown.home_links = Some(Arc::from([]));
    *navigation.active.borrow_mut() = Some(shown.clone());
    navigation.replace_document(true);
    assert!(navigation.active.borrow().is_none());
    assert_eq!(navigation.cache().content.unwrap().text, shown.text);
    navigation.replace_document(false);
    assert!(navigation.cache().content.is_none(), "another document");
}

/// Restore `place` while the first page, made without the index, is shown.
fn restored(early: usize, place: Position, cx: &mut VisualTestContext) -> Fixture {
    let fixture = Fixture::new(page(0, 0..early), page(7, 0..PARTS), cx);
    cx.run_until_parked();
    let shown = &fixture.shown.text;
    let note = Some(Arc::new(page(0, 0..PARTS).1));
    fixture.cache.update(cx, |cache, _| {
        let next = &mut cache.next.as_mut().unwrap().content;
        (next.note, next.indexed) = (note, true);
    });
    cx.update(|window, cx| {
        let text = shown.clone();
        window.replace_root(cx, |_, _| Page(text));
        shown.update(cx, |state, cx| {
            assert!(state.scroll_to_prepared_position(place.list(), cx));
        });
        fixture.navigation.landed(place, shown, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    fixture
}

fn place(fixture: &Fixture, cx: &mut VisualTestContext) -> Position {
    let page = fixture
        .cache
        .read_with(cx, |cache, _| cache.content.clone());
    *fixture.navigation.active.borrow_mut() = page;
    cx.update(|_, cx| fixture.navigation.place(&fixture.note, cx))
}

#[gpui::test]
fn a_restored_place_waits_for_the_index(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    // On a generated block that only the ready page has.
    let generated = saved(3, cx);
    let fixture = restored(PARTS, generated, cx);
    assert_eq!(place(&fixture, cx), generated, "a quit now loses nothing");
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.shown.text);
    assert_eq!(top(&text, cx), (3, px(5.)));
    // It is done then: scrolling counts again.
    text.update(cx, |state, cx| {
        assert!(state.scroll_to_prepared_position(at(47), cx));
    });
    assert_eq!(place(&fixture, cx), at(40).into());
}

#[gpui::test]
fn a_restored_place_survives_an_early_page_that_is_too_short(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let authored = Position::from(at(2));
    let fixture = restored(3, authored, cx);
    let shown = fixture.shown.text.clone();
    assert_eq!(top(&shown, cx).0, 0, "control: the layout pulled it back");
    assert_eq!(place(&fixture, cx), authored);
    let text = fixture.show(None, cx);
    assert_ne!(text, shown);
    assert_eq!(top(&text, cx), (9, px(5.)));
}

#[gpui::test]
fn scrolling_gives_up_a_restored_place(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let cx = cx.add_empty_window();
    let generated = saved(3, cx);
    let fixture = restored(PARTS, generated, cx);
    fixture.scroll(90, cx);
    let text = fixture.show(None, cx);
    assert_ne!(text, fixture.shown.text);
    assert_eq!(top(&text, cx), (97, px(5.)));
}

#[test]
fn a_ready_page_is_not_replaced_by_an_early_one() {
    let request = |source: &str, epoch, indexed| crate::reader_view_query_eval::Request {
        epoch,
        source: source.into(),
        tasks: None,
        home_day: None,
        note: None,
        indexed,
    };
    let mut cache = Cache::default();
    assert!(cache.begin(&request("a", 0, false)));
    assert!(!cache.begin(&request("a", 0, false)));
    assert!(cache.begin(&request("a", 1, true)));
    // The index is taken away while the vault is scanned again.
    assert!(!cache.begin(&request("a", 1, false)));
    assert!(cache.begin(&request("a", 2, true)));
    assert!(cache.begin(&request("b", 2, false)), "another text");
}
