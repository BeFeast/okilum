//! Show an area or topic page and replace it by its next version (#4192).
//!
//! A next version is prepared in a text view of its own, so that the page on
//! screen can be scrolled, searched and selected until [`show_next`] swaps the
//! two in one step. Places move by the origin of each block, never by heading
//! text.
use crate::reader_view_query_eval::{Cache, Content, Evaluated, Navigation, Next};
use crate::reader_view_query_ui::{Blocks, Expansion};
use gpui::{px, App, AppContext as _, Context, Entity, ListOffset, Window};
use gpui_component::text::TextViewState;
use okilum_core::document_links::{prepared::LinkIdentity, HeadingEntry};
use okilum_core::records::origin::PageMap;
use std::sync::Arc;
use std::time::Duration;

fn new_content(cx: &mut App) -> Content {
    Content {
        text: cx.new(|cx| {
            TextViewState::markdown("", cx)
                .scrollable(true)
                .selectable(true)
                .retain_selection_on_layout(true)
        }),
        markdown: Arc::from(""),
        map: None,
        note: None,
        headings: Arc::default(),
        heading_labels: Arc::default(),
        actions: Arc::new(Blocks::new()),
        tree_expansion: Expansion::default(),
        home_links: None,
        indexed: false,
    }
}

/// Accept an evaluated page. A view replaces its text in place; a home page
/// waits for [`show_next`]. `configure` installs the Reader's Markdown plugins.
pub fn publish(
    cache: &mut Cache,
    headings: Vec<HeadingEntry>,
    evaluated: Evaluated,
    configure: impl FnOnce(&Entity<TextViewState>, &[LinkIdentity], &mut App),
    cx: &mut Context<Cache>,
) {
    cache.fallback = false;
    let headings = headings.into();
    let labels = Arc::new(evaluated.labels);
    let Some(home) = evaluated.home else {
        let content = cache.content.get_or_insert_with(|| new_content(cx));
        content.headings = headings;
        content.heading_labels = labels;
        content.actions = Arc::new(evaluated.blocks);
        content
            .text
            .update(cx, |state, cx| state.set_text(&evaluated.markdown, cx));
        return;
    };
    let shown = cache
        .content
        .as_ref()
        .filter(|content| *content.markdown == *home.markdown);
    let unchanged = shown.is_some();
    let mut content = shown.cloned().unwrap_or_else(|| new_content(cx));
    let links: Arc<[LinkIdentity]> = home.identities.into();
    configure(&content.text, &links, cx);
    content.headings = headings;
    content.heading_labels = labels;
    content.home_links = Some(links);
    content.indexed = cache.request.as_ref().is_some_and(|made| made.indexed);
    content.map = evaluated.map.map(Arc::new);
    content.note = evaluated.note.map(Arc::new);
    content.markdown = home.markdown.as_str().into();
    content.text.update(cx, |state, cx| {
        state.set_text_with_source(&home.markdown, Some(home.original_body.into()), cx);
    });
    if unchanged {
        cache.content = Some(content);
        cache.next = None;
    } else {
        prepare_next(cache, content, cx);
    }
}

fn prepare_next(cache: &mut Cache, content: Content, cx: &mut Context<Cache>) {
    let parsed = cx.observe(&content.text, |_, _, cx| cx.notify());
    cache.next = Some(Next {
        content,
        parsed: Some(parsed),
        waiting: None,
    });
    cx.notify();
}

fn selecting(text: &Entity<TextViewState>, cx: &App) -> bool {
    // Not `is_selecting`: a plain click sets it and nothing resets it.
    !text.read(cx).selected_text().is_empty()
}

/// Where `place` is on the next version of a page. A place that is unknown
/// there keeps its position in the list; it does not go to the top.
fn carry(old: Option<&PageMap>, new: Option<&PageMap>, place: ListOffset) -> ListOffset {
    if place.item_ix == 0 && place.offset_in_item == px(0.) {
        return place;
    }
    old.zip(new)
        .and_then(|(old, new)| old.carry(new, place.item_ix, place.offset_in_item))
        .map_or(place, |(item_ix, offset_in_item)| ListOffset {
            item_ix,
            offset_in_item,
        })
}

/// The search matches in each block, if they add up to what the view found.
fn hits(text: &TextViewState, map: &PageMap, term: &str, sensitive: bool) -> Option<Vec<usize>> {
    let term = regex::RegexBuilder::new(&regex::escape(term))
        .case_insensitive(!sensitive)
        .build()
        .ok()?;
    let rendered = text.rendered_text();
    let hits: Vec<_> = map
        .block_ranges()
        .map(|range| {
            let range = rendered.range_for_source(range);
            let text = range.and_then(|range| rendered.as_str().get(range));
            text.map_or(0, |text| term.find_iter(text).count())
        })
        .collect();
    (hits.iter().sum::<usize>() == text.search_status().1).then_some(hits)
}

/// Replace the shown page by its next version once that is parsed. The place
/// being read, the search and the focus move over in the same step, so that no
/// scroll, jump or selection falls in between. The first page replaces `note`,
/// the note as written. `find` is the open search, if it has a term.
///
/// The swap, the first one too, waits while text is selected, and while a search
/// is open whose current match is not at the top: a search always scrolls to its
/// match. For the same reason it waits if only the next page has a match, unless
/// the page is at its top.
///
/// A place in `navigation` that was asked for before the index was ready wins
/// over the one on screen, as long as nobody scrolled.
pub fn show_next(
    cache: &mut Cache,
    navigation: &Navigation,
    note: &Entity<TextViewState>,
    find: Option<(String, bool)>,
    window: &mut Window,
    cx: &mut Context<Cache>,
) {
    let Some(next) = &cache.next else {
        return;
    };
    if next.content.text.read(cx).preparation_status().is_none() {
        return;
    }
    let content = next.content.clone();
    let (shown, old_map) = match &cache.content {
        Some(shown) => (shown.text.clone(), shown.map.clone()),
        None => (note.clone(), content.note.clone()),
    };
    if selecting(&shown, cx) {
        wait_for_selection(cache, shown, cx);
        return;
    }
    let (old_map, new_map) = (old_map.as_deref(), content.map.as_deref());
    let place = shown.read(cx).list_state().logical_scroll_top();
    let mut current = 0;
    if let Some((term, sensitive)) = &find {
        // Ask the shown view itself: the match may be unknown on the next page.
        let block = shown.read(cx).search_match_block();
        if block.is_some_and(|block| block != place.item_ix) {
            return;
        }
        // Only the next page itself knows what Find finds there: its rendered text
        // joins table cells that are searched one by one. It is parsed, so nobody
        // has to hear from it any more, and a search there asks for no frame. It
        // keeps its result: the same search again is no work.
        if let Some(next) = &mut cache.next {
            next.parsed = None;
        }
        content.text.update(cx, |state, cx| {
            state.set_search_case_sensitive(*sensitive, cx);
            state.set_search_query(term.clone(), cx);
        });
        let at_top = place.item_ix == 0 && place.offset_in_item == px(0.);
        if block.is_none() && !at_top && content.text.read(cx).search_status().1 > 0 {
            return;
        }
        let (ordinal, _) = shown.read(cx).search_status();
        let carried = old_map.zip(new_map).and_then(|(old, new)| {
            let old_hits = hits(shown.read(cx), old, term, *sensitive)?;
            let new_hits = hits(content.text.read(cx), new, term, *sensitive)?;
            old.carry_match(new, &old_hits, &new_hits, ordinal)
        });
        current = carried.map_or(ordinal, |(_, number)| number);
    } else {
        // Find was closed while the page waited.
        content
            .text
            .update(cx, |state, cx| state.set_search_query("", cx));
    }
    let focused = shown.read(cx).focus_handle().is_focused(window);
    let wish = navigation.wished(cache.content.as_ref(), &shown, cx);
    let place = wish
        .and_then(|wish| content.landing(&[], wish).ok())
        .unwrap_or_else(|| carry(old_map, new_map, place));
    content.text.update(cx, |state, cx| {
        state.scroll_to_prepared_position(place, cx);
        if current > 0 {
            state.step_search_match(current as isize, cx);
        }
    });
    if let Some(wish) = wish {
        navigation.landed(wish, &content.text, cx);
    }
    if focused {
        let focus = content.text.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
    }
    cache.next = None;
    cache.content = Some(content);
}

/// A selection goes while the window paints, after [`show_next`] looked, and
/// nothing asks for another frame then.
fn wait_for_selection(cache: &mut Cache, shown: Entity<TextViewState>, cx: &mut Context<Cache>) {
    let Some(next) = cache.next.as_mut().filter(|next| next.waiting.is_none()) else {
        return;
    };
    next.waiting = Some(cx.spawn(async move |cache, cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
        let waiting = cache.update(cx, |cache, cx| {
            let selected = selecting(&shown, cx);
            if !selected {
                // A selection made before that frame waits again.
                if let Some(next) = &mut cache.next {
                    next.waiting = None;
                }
                cx.notify();
            }
            selected
        });
        if !waiting.unwrap_or(false) {
            break;
        }
    }));
}

#[cfg(test)]
#[path = "reader_view_query_refresh_tests.rs"]
mod tests;
