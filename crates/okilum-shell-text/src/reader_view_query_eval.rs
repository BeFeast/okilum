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
        if position.item_ix == 0 {
            return Ok(position);
        }
        let Some(heading) = source.iter().find(|h| h.target.block == position.item_ix) else {
            return Err("This source position has no heading in the query view.");
        };
        let label = self.heading_label(&heading.text);
        let mut matches = self
            .headings
            .iter()
            .filter(|entry| entry.text == label && entry.level == heading.level);
        let first = matches.next();
        match (first, matches.next()) {
            (Some(target), None) => Ok(ListOffset {
                item_ix: target.target.block,
                ..position
            }),
            _ => Err("This heading has no unique match in the query view."),
        }
    }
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
    pub task: Option<Task<()>>,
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
    index: &Index,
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
            index.home_projection(),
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
