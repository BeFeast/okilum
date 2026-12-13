//! Declarative query views presented through the Reader's Markdown typography,
//! with explicit revision-bound task actions and T3 navigation controls.
use super::*;
use okilum_core::document_links::HeadingEntry;
use okilum_core::records::area_home;
use okilum_core::tasks::Index as TasksIndex;
use okilum_core::view;
use std::collections::BTreeMap;

mod actions;
mod board;
mod cards;
mod graph;
use okilum_shell_text::reader_view_query_index as index;
mod markdown;
mod set;
mod timeline;
mod tree;

pub(super) use index::Index;
pub(super) use index::{load as load_index, update as update_index};

#[derive(Default)]
pub(super) struct Navigation {
    pub active: std::cell::RefCell<Option<Content>>,
    pub pending: std::cell::Cell<bool>,
}

#[derive(Clone)]
pub(super) struct Content {
    pub text: Entity<TextViewState>,
    headings: Arc<[HeadingEntry]>,
    heading_labels: Arc<BTreeMap<String, String>>,
    actions: Arc<actions::Blocks>,
    tree_expansion: tree::Expansion,
    home_links: Option<Arc<[okilum_core::document_links::prepared::LinkIdentity]>>,
}

impl Content {
    pub(super) fn heading_label<'a>(&'a self, source: &'a str) -> &'a str {
        self.heading_labels
            .get(source)
            .map_or(source, String::as_str)
    }

    /// Source offsets still belong to the canonical note. Resolve its heading
    /// against the generated document before scrolling the visible list.
    pub(super) fn landing(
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

impl Reader {
    /// The read-only AI digest document generated from the gardener's index.
    pub(super) fn is_generated_ai_digest(&self) -> bool {
        self.pane.built_in_document
            && self.pane.file_preview.is_none()
            && self.pane.current_rel == okilum_core::ai_digest::VIEW_PATH
    }

    pub(super) fn publish_view_query(&mut self, index: Index, cx: &mut Context<Self>) {
        let retired = self.view_query_index.replace(index);
        self.view_query_generation = self.view_query_generation.wrapping_add(1);
        cx.background_executor()
            .spawn(async move { drop(retired) })
            .detach();
    }

    pub(super) fn visible_markdown(&self) -> Entity<TextViewState> {
        self.pane
            .query_navigation
            .active
            .borrow()
            .as_ref()
            .map(|content| content.text.clone())
            .unwrap_or_else(|| self.pane.content.clone())
    }
}

#[derive(Clone)]
struct Request {
    epoch: u64,
    source: Arc<str>,
    tasks: Option<Arc<TasksIndex>>,
    home_day: Option<time::Date>,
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
struct Cache {
    request: Option<Request>,
    fallback: bool,
    content: Option<Content>,
    task: Option<Task<()>>,
}

struct Evaluated {
    markdown: String,
    labels: BTreeMap<String, String>,
    blocks: actions::Blocks,
    home: Option<area_home::Presentation>,
}

fn evaluate(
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
            blocks: actions::Blocks::new(),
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
                markdown: markdown::unavailable(error),
                labels: BTreeMap::new(),
                blocks: actions::Blocks::new(),
                home: None,
            })
        }
    };
    let mut run = view::RunContext::new(projection, vault, chrono::Local::now().fixed_offset())
        .with_vault_snapshots();
    run.generation = request.epoch;
    run.searcher = searcher;
    let result = view::run(&doc, &run);
    let (markdown, blocks) = markdown::render(&result, projection, vault, request.tasks.as_ref());
    Ok(Evaluated {
        markdown,
        labels: result.heading_labels,
        blocks,
        home: None,
    })
}

pub(super) fn render(
    reader: &Reader,
    source: Arc<str>,
    home: bool,
    window: &mut Window,
    cx: &mut Context<Reader>,
) -> Option<AnyElement> {
    let path = reader.selected_file();
    if reader.single_file || (!home && !reader.vault.folders().view_source(path)) {
        return None;
    }
    let cache = window.use_keyed_state(
        SharedString::from(format!(
            "query-view:{:?}:{}",
            reader.pane.id(),
            reader.vault_root.join(path).display()
        )),
        cx,
        |_, _| Cache::default(),
    );
    let request = Request {
        epoch: reader.view_query_generation,
        source,
        tasks: reader.tasks_index.clone(),
        home_day: home.then(|| {
            reader
                .view_query_index
                .as_ref()
                .and_then(|index| index.home_projection().ok())
                .map_or_else(reader_tasks::today, |projection| {
                    projection.schema().today_now()
                })
        }),
    };
    let Some(index) = &reader.view_query_index else {
        return Some(loading(reader, cx));
    };
    if cache.read(cx).request.as_ref() != Some(&request) {
        let index = index.clone();
        let vault = reader.vault.clone();
        let searcher = reader.searcher.clone();
        let lease = reader.cache_lease.clone();
        let path = path.to_owned();
        let input_path = path.clone();
        let pane = reader.pane.id();
        cache.update(cx, |cache, _| {
            if cache
                .request
                .as_ref()
                .is_none_or(|previous| previous.source != request.source)
            {
                cache.content = None;
                cache.fallback = false;
            }
            cache.request = Some(request.clone());
        });
        let input = request.clone();
        let worker = cx.background_executor().spawn(async move {
            let _lease = lease;
            evaluate(&input_path, &input, &index, &vault, searcher.as_deref()).map(|evaluated| {
                let markdown = evaluated
                    .home
                    .as_ref()
                    .map_or(evaluated.markdown.as_str(), |home| &home.markdown);
                (note_outline(markdown), evaluated)
            })
        });
        let target = cache.downgrade();
        let task = cx.spawn_in(window, async move |reader, cx| {
            let output = worker.await;
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                let visible = reader.pane.id() == pane && reader.selected_file() == path;
                let reader_handle = cx.weak_entity();
                let _ = target.update(cx, |cache, cx| {
                    if cache.request.as_ref() != Some(&request) {
                        return;
                    }
                    match output {
                        Ok((headings, evaluated)) => {
                            cache.fallback = false;
                            let content = cache.content.get_or_insert_with(|| Content {
                                text: cx.new(|cx| {
                                    TextViewState::markdown("", cx)
                                        .scrollable(true)
                                        .selectable(true)
                                        .retain_selection_on_layout(true)
                                }),
                                headings: Arc::default(),
                                heading_labels: Arc::default(),
                                actions: Arc::new(actions::Blocks::new()),
                                tree_expansion: tree::Expansion::default(),
                                home_links: None,
                            });
                            content.headings = headings.into();
                            content.heading_labels = Arc::new(evaluated.labels);
                            content.actions = Arc::new(evaluated.blocks);
                            if let Some(home) = evaluated.home {
                                let links: Arc<[_]> = home.identities.into();
                                let configured = reader_plugins(
                                    reader.vault_root.clone(),
                                    TextView::new(&content.text),
                                    reader_handle,
                                    reader.sel_format,
                                    reader.pane.link_presentations.clone(),
                                    &links,
                                    false,
                                );
                                content.text.update(cx, |state, cx| {
                                    configured.prepare_state(state, cx);
                                    state.set_text_with_source(
                                        &home.markdown,
                                        Some(home.original_body.into()),
                                        cx,
                                    );
                                });
                                content.home_links = Some(links);
                            } else {
                                content.text.update(cx, |state, cx| {
                                    state.set_text(&evaluated.markdown, cx)
                                });
                            }
                        }
                        Err(reason) => {
                            if !cache.fallback && visible {
                                reader_toast::transient(
                                    format!("{reason} Showing Markdown."),
                                    window,
                                    cx,
                                );
                            }
                            cache.fallback = true;
                            cache.content = None;
                        }
                    }
                });
                cx.notify();
            });
        });
        cache.update(cx, |cache, _| cache.task = Some(task));
    }

    let cached = cache.read(cx);
    if cached.fallback {
        return None;
    }
    let Some(content) = cached.content.clone() else {
        return Some(loading(reader, cx));
    };
    if reader
        .pane
        .content
        .read(cx)
        .focus_handle()
        .is_focused(window)
    {
        let focus = content.text.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
    }
    *reader.pane.query_navigation.active.borrow_mut() = Some(content.clone());
    let mut style = reader_text_zoom::document_style(cx);
    style.heading_base_font_size = px(reader_ui_state::font_size(cx));
    style.top_padding = px(44.);
    style.bottom_padding = reader_toast::bottom_space(window, cx);
    let states = reader.pane.link_presentations.clone();
    let view = TextView::new(&content.text)
        .style(style)
        .font_family(reader_fonts::note(cx))
        .text_size(px(reader_ui_state::font_size(cx)))
        .scrollable(true)
        .selectable(true)
        .selection_format(reader.sel_format)
        .link_presentation(move |url| {
            if actions::Blocks::is_open_url(url) {
                gpui_component::text::LinkPresentation::default()
            } else {
                prepared_links::presentation(url, &states)
            }
        })
        .on_link_click({
            let root = reader.vault_root.clone();
            let reader = cx.weak_entity();
            move |url, event, window, cx| open_view_link(&reader, &root, url, event, window, cx)
        })
        .pl(reader_window_view::note_gutter(window))
        .pr(px(READER_SIDE_PADDING))
        .w_full()
        .h_full()
        .max_w(px(reader_ui_state::note_column_width(cx)));
    let hover = window.use_keyed_state(
        ("linked-row-hover", content.text.entity_id()),
        cx,
        |_, cx| okilum_shell_kit::recent_hover::LinkedRow::new(cx),
    );
    let vault = vault_name::shown(&reader.vault_root, cx);
    let card = okilum_shell_kit::recent_hover::LinkedRow::render(
        &hover,
        vault.into(),
        reader_recent::gallery::hover_preview,
        cx,
    );
    let home = content.home_links.is_some();
    let view = if let Some(links) = &content.home_links {
        reader_plugins(
            reader.vault_root.clone(),
            view,
            cx.weak_entity(),
            reader.sel_format,
            reader.pane.link_presentations.clone(),
            links,
            false,
        )
    } else {
        actions::install(view, cx.weak_entity())
    };
    let reader = cx.weak_entity();
    let view = view.on_link_hover(move |url, active, position, window, cx| {
        let _ = reader.update(cx, |reader, cx| {
            let path = if home {
                reader.track_pointer_link(url, active);
                reader_hover::resolved_target(
                    url,
                    &reader.pane.prepared_links,
                    &reader.pane.current_rel,
                )
                .map(|target| target.path)
                .or_else(|| {
                    let (path, _) = split_open_url(url.strip_prefix(WIKI_SCHEME)?);
                    (!path.is_empty() && path != reader.pane.current_rel).then_some(path)
                })
            } else {
                content
                    .actions
                    .open_target(url)
                    .map(|target| target.path.clone())
            };
            if home && path.is_none() {
                reader.hover_link(url, active, position, window, cx);
            }
            let entry = path.filter(|_| active).map(|path| {
                let label = reader.note_label(&path);
                reader.list_preview_entry(&path, label)
            });
            hover.update(cx, |hover, cx| {
                hover.track(
                    url.clone(),
                    entry,
                    &reader.vault_root,
                    reader_recent::hover_load,
                    window,
                    cx,
                );
            });
        });
    });
    Some(
        h_flex()
            .debug_selector(|| "native-query-view".into())
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .justify_center()
            .child(view)
            .children(card)
            .into_any_element(),
    )
}

/// Rows drawn as plain Markdown link to `okilum-view-open:`; open them like
/// action rows. Prose links follow the normal Reader link rules.
fn open_view_link(
    reader: &WeakEntity<Reader>,
    root: &Path,
    url: &str,
    event: &ClickEvent,
    window: &mut Window,
    cx: &mut App,
) {
    if actions::Blocks::is_open_url(url) {
        let _ = reader.update(cx, |this, cx| {
            if this.vault_root.as_path() != root {
                return;
            }
            let target = this
                .pane
                .query_navigation
                .active
                .borrow()
                .as_ref()
                .and_then(|content| content.actions.open_target(url).cloned());
            if let Some(target) = target {
                target.open(this, window, cx);
            }
        });
        return;
    }
    if matches!(event, ClickEvent::Mouse(e) if e.up.button == MouseButton::Right) {
        let _ = reader.update(cx, |this, cx| {
            if this.vault_root.as_path() == root {
                this.file_link_menu(url, event.position(), window, cx);
            }
        });
    } else {
        let destination = reader_pane::Destination::of_click(event.modifiers());
        reader_link_navigation::handle_link_to(reader, url, destination, window, cx);
    }
}

fn loading(reader: &Reader, cx: &App) -> AnyElement {
    reader.pane.query_navigation.pending.set(true);
    div()
        .px_6()
        .pt_4()
        .text_color(cx.theme().muted_foreground)
        .child("Loading view…")
        .into_any_element()
}
