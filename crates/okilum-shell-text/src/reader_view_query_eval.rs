//! Declarative view-query state, navigation landing, and background evaluation
//! extracted from `reader_view_query/mod.rs` (epic #3241).
use gpui::{Entity, ListOffset, Task};
use gpui_component::text::TextViewState;
use okilum_core::document_links::HeadingEntry;
use okilum_core::records::area_home;
use okilum_core::search::Searcher;
use okilum_core::tasks::Index as TasksIndex;
use okilum_core::vault::Vault;
use okilum_core::view;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::reader_view_query_index::Index;
use crate::reader_view_query_markdown::unavailable;
use crate::reader_view_query_ui::{render_document, Blocks, Expansion};

#[derive(Default)]
pub struct Navigation {
    pub active: std::cell::RefCell<Option<Content>>,
    pub pending: std::cell::Cell<bool>,
}

#[derive(Clone)]
pub struct Content {
    pub text: Entity<TextViewState>,
    /// The generated Markdown of a home page.
    pub markdown: Arc<str>,
    pub headings: Arc<[HeadingEntry]>,
    pub heading_labels: Arc<BTreeMap<String, String>>,
    pub actions: Arc<Blocks>,
    pub tree_expansion: Expansion,
    pub home_links: Option<Arc<[okilum_core::document_links::prepared::LinkIdentity]>>,
}

impl Content {
    pub fn heading_label<'a>(&'a self, source: &'a str) -> &'a str {
        self.heading_labels
            .get(source)
            .map_or(source, String::as_str)
    }

    /// Source offsets still belong to the canonical note. Resolve its heading
    /// against the generated document before scrolling the visible list.
    pub fn landing(
        &self,
        source: &[HeadingEntry],
        position: ListOffset,
    ) -> Result<ListOffset, &'static str> {
        let home = self.home_links.is_some();
        landing(source, &self.headings, position, home, |text| {
            self.heading_label(text)
        })
    }
}

/// Where a reading place of a page is in its newer version. Each page is its
/// headings and its number of blocks. A place keeps its distance from the
/// heading above it. Under the title, where generated sections are inserted
/// before the authored text, it keeps the distance from the next heading.
pub fn carry_position(
    old: (&[HeadingEntry], usize),
    new: (&[HeadingEntry], usize),
    position: ListOffset,
) -> ListOffset {
    let find = |heading: &HeadingEntry| {
        let same =
            |entry: &&HeadingEntry| entry.text == heading.text && entry.level == heading.level;
        // Counted from the end: a generated section goes above an authored
        // one of the same name.
        let nth = old
            .0
            .iter()
            .rev()
            .filter(same)
            .position(|entry| entry.target.block == heading.target.block)?;
        Some(new.0.iter().rev().filter(same).nth(nth)?.target.block)
    };
    let above = old
        .0
        .iter()
        .filter(|heading| heading.target.block <= position.item_ix)
        .max_by_key(|heading| heading.target.block);
    let below = old
        .0
        .iter()
        .filter(|heading| heading.target.block > position.item_ix)
        .min_by_key(|heading| heading.target.block);
    // The start and the end of a page count as headings that are in both.
    let start = above.map_or(Some((0, 0)), |heading| {
        Some((heading.target.block, find(heading)?))
    });
    let end = below.map_or(Some((old.1, new.1)), |heading| {
        Some((heading.target.block, find(heading)?))
    });
    let under_title = above.is_none_or(|heading| heading.level == 1);
    let item_ix = match (start, end) {
        (Some((from, to)), _) if position.item_ix == from || !under_title => {
            to + position.item_ix - from
        }
        (_, Some((next, moved))) => moved.saturating_sub(next.saturating_sub(position.item_ix)),
        (Some((from, to)), None) => to + position.item_ix - from,
        (None, None) => position.item_ix,
    };
    ListOffset {
        item_ix,
        ..position
    }
}

fn landing<'a>(
    source: &'a [HeadingEntry],
    generated: &[HeadingEntry],
    position: ListOffset,
    home: bool,
    label: impl Fn(&'a str) -> &'a str,
) -> Result<ListOffset, &'static str> {
    if position.item_ix == 0 {
        return Ok(position);
    }
    let block = |heading: &'a HeadingEntry| {
        let text = label(&heading.text);
        let mut matches = generated
            .iter()
            .filter(|entry| entry.text == text && entry.level == heading.level);
        match (matches.next(), matches.next()) {
            (Some(target), None) => Some(target.target.block),
            _ => None,
        }
    };
    if let Some(heading) = source.iter().find(|h| h.target.block == position.item_ix) {
        return block(heading)
            .map(|item_ix| ListOffset {
                item_ix,
                ..position
            })
            .ok_or("This heading has no unique match in the query view.");
    }
    if !home {
        return Err("This source position has no heading in the query view.");
    }
    // A saved reading place can be any block of a home note, and its page has
    // no such block: open its section instead of reporting it.
    let section = source
        .iter()
        .filter(|heading| heading.target.block < position.item_ix)
        .max_by_key(|heading| heading.target.block)
        .and_then(block);
    Ok(ListOffset {
        item_ix: section.unwrap_or_default(),
        offset_in_item: gpui::px(0.),
    })
}

#[derive(Clone)]
pub struct Request {
    pub epoch: u64,
    pub source: Arc<str>,
    pub tasks: Option<Arc<TasksIndex>>,
    pub home_day: Option<time::Date>,
}

impl PartialEq for Request {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.source == other.source
            && self.home_day == other.home_day
            && match (&self.tasks, &other.tasks) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for Request {}

#[derive(Default)]
pub struct Cache {
    pub request: Option<Request>,
    pub fallback: bool,
    pub content: Option<Content>,
    /// The next version of a home page, prepared apart from the shown one.
    pub next: Option<Next>,
    pub task: Option<Task<()>>,
}

/// A page that replaces the shown one in a single step once it is parsed.
pub struct Next {
    pub content: Content,
    pub parsed: gpui::Subscription,
    /// Runs while the page waits for a selection in the shown one to go.
    pub waiting: Option<Task<()>>,
}

pub struct Evaluated {
    pub markdown: String,
    pub labels: BTreeMap<String, String>,
    pub blocks: Blocks,
    pub home: Option<area_home::Presentation>,
}

pub fn evaluate(
    path: &str,
    request: &Request,
    index: Option<&Index>,
    vault: &Vault,
    searcher: Option<&Searcher>,
) -> Result<Evaluated, String> {
    if let Some(scope) = vault
        .folders()
        .layout()
        .and_then(|layout| area_home::Scope::for_path(layout, path))
    {
        let mut home = area_home::document(
            vault,
            path,
            &scope,
            &request.source,
            index.map(|index| index.home_projection()),
        );
        return Ok(Evaluated {
            markdown: String::new(),
            labels: std::mem::take(&mut home.heading_labels),
            blocks: Blocks::new(),
            home: Some(home),
        });
    }
    let doc = view::parse(path, &request.source).map_err(|findings| {
        findings
            .into_iter()
            .map(|f| f.message)
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    let Some(index) = index else {
        return Err("The view index is not ready.".into());
    };
    let projection = match &index.projection {
        Ok(projection) => projection,
        Err(error) => {
            return Ok(Evaluated {
                markdown: unavailable(error),
                labels: BTreeMap::new(),
                blocks: Blocks::new(),
                home: None,
            })
        }
    };
    let mut run = view::RunContext::new(projection, vault, chrono::Local::now().fixed_offset())
        .with_vault_snapshots();
    run.generation = request.epoch;
    run.searcher = searcher;
    let result = view::run(&doc, &run);
    let (markdown, blocks) = render_document(&result, projection, vault, request.tasks.as_ref());
    Ok(Evaluated {
        markdown,
        labels: result.heading_labels,
        blocks,
        home: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;
    use okilum_core::document_links::HeadingTarget;

    fn heading(text: &str, block: usize) -> HeadingEntry {
        HeadingEntry {
            text: text.into(),
            level: 2,
            target: HeadingTarget {
                block,
                offset: 0,
                setext: false,
            },
            supported_container: true,
        }
    }

    #[test]
    fn a_reading_place_follows_its_section_into_a_newer_page() {
        let old = [
            heading("Waiting", 1),
            heading("Plan", 3),
            heading("Plan", 8),
        ];
        let new = [
            heading("Waiting", 1),
            heading("Today", 3),
            heading("Plan", 5),
            heading("Plan", 10),
        ];
        let carry = |item_ix| {
            let position = ListOffset {
                item_ix,
                offset_in_item: px(7.),
            };
            let carried = carry_position((&old, 12), (&new, 14), position);
            assert_eq!(carried.offset_in_item, px(7.));
            carried.item_ix
        };
        assert_eq!(carry(0), 0);
        assert_eq!(carry(2), 2);
        assert_eq!(carry(6), 8);
        assert_eq!(carry(9), 11, "the second heading of the same name");
        let gone = ListOffset {
            item_ix: 6,
            offset_in_item: px(0.),
        };
        assert_eq!(carry_position((&old, 12), (&[], 12), gone).item_ix, 6);

        // Sections generated under the title move the text that follows it.
        let mut topic = heading("Topic", 0);
        topic.level = 1;
        let title = [topic.clone(), heading("Plan", 6)];
        let filled = [
            topic,
            heading("Waiting", 1),
            heading("Today", 3),
            heading("Plan", 10),
        ];
        let intro = |item_ix, old: &[HeadingEntry], new: &[HeadingEntry]| {
            let place = ListOffset {
                item_ix,
                offset_in_item: px(0.),
            };
            carry_position((old, 9), (new, 13), place).item_ix
        };
        assert_eq!(intro(0, &title, &filled), 0, "the title itself");
        assert_eq!(intro(4, &title, &filled), 8);
        assert_eq!(intro(7, &title, &filled), 11);
        // An authored section named like the one generated above it.
        let authored = [title[0].clone(), heading("Today", 6)];
        let both = [title[0].clone(), heading("Today", 1), heading("Today", 10)];
        assert_eq!(intro(4, &authored, &both), 8);
        assert_eq!(intro(7, &authored, &both), 11);
        // The same without any authored heading below the title.
        assert_eq!(intro(4, &title[..1], &filled[..3]), 8);
    }

    #[test]
    fn a_saved_place_between_headings_opens_its_section() {
        let source = [heading("Ждёт", 2), heading("Plan", 5), heading("Gone", 9)];
        let generated = [heading("Waiting", 1), heading("Plan", 7)];
        let land = |item_ix| {
            let position = ListOffset {
                item_ix,
                offset_in_item: px(12.),
            };
            landing(&source, &generated, position, true, |text| match text {
                "Ждёт" => "Waiting",
                text => text,
            })
            .map(|place| (place.item_ix, place.offset_in_item))
        };
        assert_eq!(land(5), Ok((7, px(12.))), "a heading keeps its offset");
        assert_eq!(land(4), Ok((1, px(0.))));
        assert_eq!(land(8), Ok((7, px(0.))));
        assert_eq!(land(1), Ok((0, px(0.))), "above every heading");
        assert_eq!(land(11), Ok((0, px(0.))), "in a section that is not shown");
        assert!(land(9).is_err(), "a link to a missing heading is reported");
        let between = ListOffset {
            item_ix: 4,
            offset_in_item: px(0.),
        };
        let view = landing(&source, &generated, between, false, |text| text);
        assert!(view.is_err(), "an ordinary view still reports it");
    }
}
