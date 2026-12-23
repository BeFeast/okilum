//! Declarative query views presented through the Reader's Markdown typography,
//! with explicit revision-bound task actions and T3 navigation controls.
use super::*;
use okilum_core::document_links::HeadingEntry;
use okilum_shell_text::reader_view_query_eval::{
    carry_position, evaluate, Cache, Evaluated, Request,
};
pub(super) use okilum_shell_text::reader_view_query_eval::{Content, Navigation};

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
    // An area or topic page shows its written sections before the index is
    // ready, so nothing but its list changes later.
    if reader.view_query_index.is_none() && !home {
        return Some(loading(reader, cx));
    }
    if cache.read(cx).request.as_ref() != Some(&request) {
        let index = reader.view_query_index.clone();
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
                cache.held = None;
                cache.fallback = false;
            }
            cache.request = Some(request.clone());
        });
        let input = request.clone();
        let worker = cx.background_executor().spawn(async move {
            let _lease = lease;
            evaluate(
                &input_path,
                &input,
                index.as_ref(),
                &vault,
                searcher.as_deref(),
            )
            .map(|evaluated| {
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
                            // A page someone is selecting text in is replaced
                            // when the selection is gone.
                            let selecting = home
                                && cache
                                    .content
                                    .as_ref()
                                    .is_some_and(|content| selecting(content, cx));
                            if selecting {
                                cache.held = Some((headings, evaluated));
                            } else {
                                cache.held = None;
                                publish(cache, headings, evaluated, reader, reader_handle, cx);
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
                            cache.held = None;
                        }
                    }
                });
                cx.notify();
            });
        });
        cache.update(cx, |cache, _| cache.task = Some(task));
    }

    if cache.read(cx).held.is_some()
        && !cache
            .read(cx)
            .content
            .as_ref()
            .is_some_and(|content| selecting(content, cx))
    {
        let reader_handle = cx.weak_entity();
        cache.update(cx, |cache, cx| {
            if let Some((headings, evaluated)) = cache.held.take() {
                publish(cache, headings, evaluated, reader, reader_handle, cx);
            }
        });
    }
    let cached = cache.read(cx);
    if cached.fallback {
        return None;
    }
    let Some(content) = cached.content.clone() else {
        if home {
            // The note itself is ready: show it for the moment its page takes,
            // and let a landing wait for the page.
            reader.pane.query_navigation.pending.set(true);
            return None;
        }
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
        .inline_code_style(reader_text_zoom::inline_code_style(cx))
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

fn selecting(content: &Content, cx: &App) -> bool {
    let text = content.text.read(cx);
    text.is_selecting() || !text.selected_text().is_empty()
}

/// Show an evaluated page, keeping the place that is being read.
fn publish(
    cache: &mut Cache,
    headings: Vec<HeadingEntry>,
    evaluated: Evaluated,
    reader: &Reader,
    reader_handle: WeakEntity<Reader>,
    cx: &mut Context<Cache>,
) {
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
        tree_expansion: actions::Expansion::default(),
        home_links: None,
    });
    let place = content.text.read(cx).list_state().logical_scroll_top();
    let previous = std::mem::replace(&mut content.headings, headings.into());
    content.heading_labels = Arc::new(evaluated.labels);
    content.actions = Arc::new(evaluated.blocks);
    let Some(home) = evaluated.home else {
        content
            .text
            .update(cx, |state, cx| state.set_text(&evaluated.markdown, cx));
        return;
    };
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
        state.set_text_with_source(&home.markdown, Some(home.original_body.into()), cx);
    });
    content.home_links = Some(links);
    if !previous.is_empty() && reader.pane.navigation.pending_landing.is_none() {
        let headings = content.headings.clone();
        keep_place(content.text.downgrade(), previous, headings, place, cx);
    }
}

/// Replacing the text scrolls its list to the top once the new blocks are laid
/// out. Put the reading place back as soon as they are prepared; until then
/// the old page is shown and can still be scrolled.
fn keep_place(
    text: WeakEntity<TextViewState>,
    old: Arc<[HeadingEntry]>,
    new: Arc<[HeadingEntry]>,
    mut place: ListOffset,
    cx: &mut Context<Cache>,
) {
    let restore = move |state: &mut TextViewState, place, cx: &mut Context<TextViewState>| {
        state.scroll_to_prepared_position(carry_position(&old, &new, place), cx)
    };
    if text
        .update(cx, |state, cx| restore(state, place, cx))
        .unwrap_or(true)
    {
        return;
    }
    cx.spawn(async move |_, cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(8))
            .await;
        let done = text
            .update(cx, |state, cx| match state.preparation_status() {
                None => {
                    place = state.list_state().logical_scroll_top();
                    false
                }
                Some(Ok(())) => restore(state, place, cx),
                Some(Err(_)) => true,
            })
            .unwrap_or(true);
        if done {
            break;
        }
    })
    .detach();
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn a_newer_page_keeps_the_reading_place_and_waits_for_a_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let page = |lead: &str| {
            let body: String = (0..200)
                .map(|part| format!("## Part {part}\n\nParagraph {part} of this topic.\n\n"))
                .collect();
            format!("# Topic\n\n{lead}{body}")
        };
        let early = page("");
        let ready = page("## Changed\n\nOne\n\nTwo\n\n");
        let cache = cx.new(|_| Cache::default());
        let text = cx.new(|cx| TextViewState::markdown("", cx));
        text.update(cx, |state, cx| state.set_text(&early, cx));
        cx.run_until_parked();
        let block = |markdown: &str, name: &str| {
            let outline = note_outline(markdown);
            let heading = outline.iter().find(|heading| heading.text == name);
            heading.unwrap().target.block
        };
        let place = ListOffset {
            item_ix: block(&early, "Part 90") + 1,
            offset_in_item: px(5.),
        };
        text.update(cx, |state, cx| {
            assert!(state.scroll_to_prepared_position(place, cx));
            state.set_text(&ready, cx);
            assert!(state.preparation_status().is_none(), "parsed off-thread");
        });
        cache.update(cx, |_, cx| {
            let (old, new) = (note_outline(&early).into(), note_outline(&ready).into());
            keep_place(text.downgrade(), old, new, place, cx);
        });
        for _ in 0..20 {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(8));
        }
        text.read_with(cx, |state, _| {
            let top = state.list_state().logical_scroll_top();
            assert_eq!(top.item_ix, block(&ready, "Part 90") + 1);
            assert_ne!(top.item_ix, place.item_ix, "the lead moved the blocks");
            assert_eq!(top.offset_in_item, px(5.));
        });

        let content = Content {
            text: text.clone(),
            headings: Arc::default(),
            heading_labels: Arc::default(),
            actions: Arc::new(actions::Blocks::new()),
            tree_expansion: actions::Expansion::default(),
            home_links: None,
        };
        cx.update(|cx| assert!(!selecting(&content, cx)));
        text.update(cx, |state, cx| state.select_all(cx));
        cx.update(|cx| assert!(selecting(&content, cx)));
    }
}
