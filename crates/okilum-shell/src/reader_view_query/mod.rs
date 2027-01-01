//! Declarative query views presented through the Reader's Markdown typography,
//! with explicit revision-bound task actions and T3 navigation controls.
use super::*;
use okilum_shell_text::reader_view_query_eval::{evaluate, Request};
pub(super) use okilum_shell_text::reader_view_query_eval::{Content, Navigation};
use okilum_shell_text::reader_view_query_refresh::{publish, show_next};

mod actions;
mod graph;
use okilum_shell_text::reader_view_query_index as index;
mod set;

pub(super) use index::Index;
pub(super) use index::{load as load_index, update as update_index};

impl Reader {
    /// The read-only AI digest document generated from the gardener's index.
    pub(super) fn is_generated_ai_digest(&self) -> bool {
        self.pane.built_in_document
            && self.pane.file_preview.is_none()
            && self.pane.current_rel == okilum_core::ai_digest::VIEW_PATH
    }

    pub(super) fn publish_view_query(&mut self, index: Index, cx: &mut Context<Self>) {
        self.publish_areas(index.areas.as_ref(), cx);
        let retired = self.view_query_index.replace(index);
        self.view_query_generation = self.view_query_generation.wrapping_add(1);
        cx.background_executor()
            .spawn(async move { drop(retired) })
            .detach();
    }

    /// Preparing the same note again leaves its area or topic page in place.
    pub(super) fn home_page_stays(&self, source: Option<&Arc<str>>) -> bool {
        let active = self.pane.query_navigation.active.borrow();
        self.pane.navigation.landing.position().is_none()
            && self.pane.note_canonical_source.as_ref() == source
            && active
                .as_ref()
                .is_some_and(|page| page.home_links.is_some())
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

/// Follows each scroll gesture, to know which note it began on. Must be the
/// first child of the window: a scroll area takes the events it scrolls by, and
/// what is drawn after it does not see them.
pub(super) fn watch_scrolling(cx: &mut Context<Reader>) -> impl IntoElement {
    let reader = cx.weak_entity();
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                if !phase.capture() {
                    return;
                }
                let _ = reader.update(cx, |reader, cx| {
                    let now = cx.background_executor().now();
                    let left_over = reader.pane.navigation.scrolling.left_over(event, now);
                    if left_over && reader.pane.query_navigation.note_shown() {
                        reader
                            .pane
                            .query_navigation
                            .excuse(&reader.pane.content, cx);
                    } else {
                        let available = f32::from(reader.body_bounds.size.width);
                        let widths = reader
                            .workspace_panels()
                            .widths(&reader.panel_widths, available);
                        let backdrop_open = reader_layout::overlay(available)
                            && (widths.notes > 0. || widths.backlinks > 0.);
                        if okilum_shell_text::reader_view_query_eval::should_cancel_pending_landing(
                            left_over,
                            reader.pane.query_navigation.note_shown(),
                            reader.pane.navigation.landing.position().is_some(),
                            backdrop_open,
                            reader.pane.document_bounds.get(),
                            event.position,
                        ) {
                            reader.cancel_pending_landing();
                        }
                    }
                });
            });
        },
    )
    .absolute()
}

/// What a pane shows for a note that may have a page made with the index.
pub(super) enum Page {
    Ready(Content),
    /// A query view before its results.
    Loading,
    /// The note as written, for good or until its area or topic page is ready.
    Note,
}

/// Evaluates the page of the note in `surface`, which either pane may show. Its
/// content, and with it the reading place, lives while a pane asks for it.
#[inline(never)]
pub(super) fn page(
    reader: &Reader,
    surface: &reader_pane::Surface,
    source: Arc<str>,
    home: bool,
    window: &mut Window,
    cx: &mut Context<Reader>,
) -> Page {
    let path = surface.current_rel.as_str();
    if reader.single_file || (!home && !reader.vault.folders().view_source(path)) {
        return Page::Note;
    }
    let cache = window.use_keyed_state(
        SharedString::from(format!(
            "query-view:{:?}:{}",
            surface.id(),
            reader.vault_root.join(path).display()
        )),
        cx,
        |_, _| surface.query_navigation.cache(),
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
        note: surface.link_rendered_source.clone().filter(|_| home),
        indexed: reader.view_query_index.is_some(),
    };
    // A home page shows the sections of its note before the index is ready.
    if !request.indexed && !home {
        return Page::Loading;
    }
    if cache.update(cx, |cache, _| cache.begin(&request)) {
        let index = reader.view_query_index.clone();
        let vault = reader.vault.clone();
        let searcher = reader.searcher.clone();
        let lease = reader.cache_lease.clone();
        let path = path.to_owned();
        let input_path = path.clone();
        let pane = surface.id();
        let input = request.clone();
        let worker = cx.background_executor().spawn(async move {
            let _lease = lease;
            let searcher = searcher.as_deref();
            evaluate(&input_path, &input, index.as_ref(), &vault, searcher).map(|evaluated| {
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
                let Some(surface) = reader.surfaces().find(|surface| surface.id() == pane) else {
                    return;
                };
                let _ = target.update(cx, |cache, cx| {
                    if cache.request.as_ref() != Some(&request) {
                        return;
                    }
                    match output {
                        Ok((headings, evaluated)) => {
                            let configure =
                                |text: &Entity<TextViewState>, links: &[_], cx: &mut App| {
                                    let view = reader_plugins(
                                        reader.vault_root.clone(),
                                        TextView::new(text),
                                        reader_handle,
                                        reader.sel_format,
                                        surface.link_presentations.clone(),
                                        links,
                                        false,
                                    );
                                    text.update(cx, |state, cx| view.prepare_state(state, cx));
                                };
                            publish(cache, headings, evaluated, configure, cx);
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
                            cache.next = None;
                        }
                    }
                });
                cx.notify();
            });
        });
        cache.update(cx, |cache, _| cache.task = Some(task));
    }

    let navigation = &surface.query_navigation;
    if cache.read(cx).next.is_some() {
        let term = surface.find_input.read(cx).value().trim().to_owned();
        let find = (surface.find_open && !term.is_empty())
            .then(|| (term, reader_ui_state::find_case_sensitive(cx)));
        cache.update(cx, |cache, cx| {
            show_next(cache, navigation, &surface.content, find, window, cx)
        });
    }
    let cached = cache.read(cx);
    if cached.fallback {
        navigation.hidden.take();
        return Page::Note;
    }
    let Some(content) = cached.content.clone() else {
        if home {
            // The note stands in for the moment; a landing waits for the page.
            navigation.stands_in(&surface.content, cx);
            return Page::Note;
        }
        return Page::Loading;
    };
    *navigation.active.borrow_mut() = Some(content.clone());
    Page::Ready(content)
}

/// The document of a page, with the plugins that decide how it is parsed.
#[inline(never)]
pub(super) fn page_view(
    reader: &Reader,
    surface: &reader_pane::Surface,
    content: &Content,
    window: &mut Window,
    cx: &mut Context<Reader>,
) -> TextView {
    let states = surface.link_presentations.clone();
    let view = reader
        .document_view(&content.text, Some(content), window, cx)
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
        .h_full()
        .max_w(px(reader_ui_state::note_column_width(cx)));
    if let Some(links) = &content.home_links {
        reader_plugins(
            reader.vault_root.clone(),
            view,
            cx.weak_entity(),
            reader.sel_format,
            surface.link_presentations.clone(),
            links,
            false,
        )
    } else {
        actions::install(view, cx.weak_entity())
    }
}

pub(super) fn render(
    reader: &Reader,
    source: Arc<str>,
    home: bool,
    window: &mut Window,
    cx: &mut Context<Reader>,
) -> Option<AnyElement> {
    let content = match page(reader, &reader.pane, source, home, window, cx) {
        Page::Ready(content) => content,
        Page::Loading => return Some(loading(&reader.pane, cx)),
        Page::Note => return None,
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
    let view = page_view(reader, &reader.pane, &content, window, cx).selectable(true);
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
                actions::open_target(&target, this, window, cx);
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

pub(super) fn loading(surface: &reader_pane::Surface, cx: &App) -> AnyElement {
    surface.query_navigation.pending.set(true);
    div()
        .px_6()
        .pt_4()
        .text_color(cx.theme().muted_foreground)
        .child("Loading view…")
        .into_any_element()
}
