//! Declarative query views presented through the Reader's Markdown typography,
//! with explicit revision-bound task actions and T3 navigation controls.
use super::*;
use okilum_core::document_links::HeadingEntry;
use okilum_shell_text::reader_view_query_eval::{
    carry_position, evaluate, Cache, Evaluated, Next, Request,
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
                cache.fallback = false;
            }
            cache.next = None;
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
                            publish(cache, headings, evaluated, reader, reader_handle, cx);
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

    if cache.read(cx).next.is_some() {
        let find = reader.pane.find_open.then(|| {
            (
                reader.pane.find_input.read(cx).value().trim().to_owned(),
                reader_ui_state::find_case_sensitive(cx),
            )
        });
        let note = (reader.pane.content.clone(), reader.pane.outline.clone());
        cache.update(cx, |cache, cx| show_next(cache, &note, find, window, cx));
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

fn selecting(text: &Entity<TextViewState>, cx: &App) -> bool {
    // Not `is_selecting`: a plain click sets it and nothing resets it.
    !text.read(cx).selected_text().is_empty()
}

/// Accept an evaluated page. A view replaces its text in place. A home page is
/// prepared apart, so that what is on screen can be scrolled, searched and
/// selected until [`show_next`] replaces it.
fn publish(
    cache: &mut Cache,
    headings: Vec<HeadingEntry>,
    evaluated: Evaluated,
    reader: &Reader,
    reader_handle: WeakEntity<Reader>,
    cx: &mut Context<Cache>,
) {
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
    content.headings = headings;
    content.heading_labels = labels;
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
    content.home_links = Some(links);
    content.markdown = home.markdown.as_str().into();
    content.text.update(cx, |state, cx| {
        configured.prepare_state(state, cx);
        state.set_text_with_source(&home.markdown, Some(home.original_body.into()), cx);
    });
    if unchanged {
        cache.content = Some(content);
        cache.next = None;
    } else {
        prepare_next(cache, content, cx);
    }
}

fn new_content(cx: &mut App) -> Content {
    Content {
        text: cx.new(|cx| {
            TextViewState::markdown("", cx)
                .scrollable(true)
                .selectable(true)
                .retain_selection_on_layout(true)
        }),
        markdown: Arc::from(""),
        headings: Arc::default(),
        heading_labels: Arc::default(),
        actions: Arc::new(actions::Blocks::new()),
        tree_expansion: actions::Expansion::default(),
        home_links: None,
    }
}

fn prepare_next(cache: &mut Cache, content: Content, cx: &mut Context<Cache>) {
    let parsed = cx.observe(&content.text, |_, _, cx| cx.notify());
    cache.next = Some(Next {
        content,
        parsed,
        waiting: None,
    });
    cx.notify();
}

/// Replace the shown page by its parsed next version, unless text in it is
/// selected or Find is open: a new search starts from the first match and
/// scrolls to it. The place being read and the focus move over in the same
/// step, so no scroll, jump or selection can fall in between. The first page
/// replaces `note`, with its outline, and takes over its place and search.
fn show_next(
    cache: &mut Cache,
    (note, outline): &(Entity<TextViewState>, Vec<HeadingEntry>),
    find: Option<(String, bool)>,
    window: &mut Window,
    cx: &mut Context<Cache>,
) {
    let ready = cache
        .next
        .as_ref()
        .is_some_and(|next| next.content.text.read(cx).preparation_status().is_some());
    if !ready || (find.is_some() && cache.content.is_some()) {
        return;
    }
    let shown = cache
        .content
        .as_ref()
        .map_or_else(|| note.clone(), |content| content.text.clone());
    if selecting(&shown, cx) {
        // A selection goes while the window paints, after this check, and
        // nothing asks for another frame then.
        if let Some(next) = cache.next.as_mut().filter(|next| next.waiting.is_none()) {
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
        return;
    }
    let Some(Next { content, .. }) = cache.next.take() else {
        return;
    };
    if let Some(shown) = &cache.content {
        let list = shown.text.read(cx).list_state();
        let (place, blocks) = (list.logical_scroll_top(), list.item_count());
        let focused = shown.text.read(cx).focus_handle().is_focused(window);
        content.text.update(cx, |state, cx| {
            // The first call gives the list its number of blocks.
            state.scroll_to_prepared_position(ListOffset::default(), cx);
            let count = state.list_state().item_count();
            let place =
                carry_position((&shown.headings, blocks), (&content.headings, count), place);
            state.scroll_to_prepared_position(place, cx);
        });
        if focused {
            let focus = content.text.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
    } else {
        let place = note.read(cx).list_state().logical_scroll_top();
        let place = content.landing(outline, place).unwrap_or_default();
        let (current, _) = note.read(cx).search_status();
        content.text.update(cx, |state, cx| {
            state.scroll_to_prepared_position(place, cx);
            if let Some((term, sensitive)) = find {
                state.set_search_case_sensitive(sensitive, cx);
                state.set_search_query(term, cx);
                state.step_search_match(current as isize, cx);
            }
        });
    }
    cache.content = Some(content);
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

    fn page(lead: &str) -> String {
        let body: String = (0..200)
            .map(|part| format!("## Part {part}\n\nParagraph {part} of this topic.\n\n"))
            .collect();
        format!("# Topic\n\n{lead}{body}")
    }

    fn content(markdown: &str, cx: &mut App) -> Content {
        let mut content = new_content(cx);
        content.headings = note_outline(markdown).into();
        content
            .text
            .update(cx, |state, cx| state.set_text(markdown, cx));
        content
    }

    fn block(markdown: &str, name: &str) -> usize {
        let outline = note_outline(markdown);
        let heading = outline.iter().find(|heading| heading.text == name);
        heading.unwrap().target.block
    }

    #[gpui::test]
    fn the_next_page_waits_for_its_parse_and_the_selection_and_keeps_the_last_place(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let early = page("");
        let ready = page("## Changed\n\nOne\n\nTwo\n\n");
        let cx = cx.add_empty_window();
        let cache = cx.new(|_| Cache::default());
        let shown = cx.update(|_, cx| content(&early, cx));
        cx.run_until_parked();
        let note = cx.update(|_, cx| content(&early, cx)).text;
        let note = (note, note_outline(&early));
        cx.run_until_parked();
        let show = |cx: &mut gpui::VisualTestContext| {
            cache.update_in(cx, |cache, window, cx| {
                show_next(cache, &note, None, window, cx)
            });
        };
        let current = |cx: &mut gpui::VisualTestContext| {
            cache.read_with(cx, |cache, _| cache.content.clone().unwrap().text)
        };
        let jump = |cx: &mut gpui::VisualTestContext, name: &str| {
            let place = ListOffset {
                item_ix: block(&early, name) + 1,
                offset_in_item: px(5.),
            };
            shown.text.update(cx, |state, cx| {
                assert!(state.scroll_to_prepared_position(place, cx));
            });
        };
        cache.update(cx, |cache, _| cache.content = Some(shown.clone()));
        jump(cx, "Part 90");

        // The parse of the next page is still running: the old one stays, and
        // a jump and a selection made meanwhile count.
        cache.update(cx, |cache, cx| {
            let next = content(&ready, cx);
            assert!(next.text.read(cx).preparation_status().is_none());
            prepare_next(cache, next, cx);
        });
        show(cx);
        assert_eq!(current(cx), shown.text);
        jump(cx, "Part 40");
        shown.text.update(cx, |state, cx| state.select_all(cx));
        cx.run_until_parked();
        show(cx);
        assert_eq!(current(cx), shown.text, "held while text is selected");
        shown.text.read_with(cx, |state, _| {
            assert!(!state.selected_text().is_empty(), "the selection survives");
        });

        // Nothing but the waiting page asks for a frame once it is cleared.
        let frames = std::rc::Rc::new(std::cell::Cell::new(0));
        let asked = cx.update(|_, cx| {
            let frames = frames.clone();
            cx.observe(&cache, move |_, _| frames.set(frames.get() + 1))
        });
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert_eq!(frames.get(), 0, "no frames while text stays selected");
        shown.text.update(cx, |state, cx| state.clear_selection(cx));
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
        assert_eq!(frames.get(), 1);
        drop(asked);
        cache.update_in(cx, |cache, window, cx| {
            show_next(cache, &note, Some(("Part".into(), false)), window, cx)
        });
        assert_eq!(current(cx), shown.text, "held while Find is open");
        show(cx);
        let text = current(cx);
        assert_ne!(text, shown.text);
        text.read_with(cx, |state, _| {
            let top = state.list_state().logical_scroll_top();
            assert_eq!(top.item_ix, block(&ready, "Part 40") + 1);
            assert_eq!(top.offset_in_item, px(5.));
        });
        assert!(cache.read_with(cx, |cache, _| cache.next.is_none()));

        // The first page appears with Find open and searches for its term.
        let first = cx.new(|_| Cache::default());
        first.update(cx, |cache, cx| {
            let next = content(&early, cx);
            prepare_next(cache, next, cx);
        });
        cx.run_until_parked();
        let term = "of this topic";
        note.0.update(cx, |state, cx| {
            state.set_search_query(term, cx);
            state.step_search_match(3, cx);
            state.select_all(cx);
        });
        let take_over = |cx: &mut gpui::VisualTestContext| {
            first.update_in(cx, |cache, window, cx| {
                show_next(cache, &note, Some((term.into(), false)), window, cx)
            });
        };
        take_over(cx);
        assert!(
            first.read_with(cx, |cache, _| cache.content.is_none()),
            "the note stays while text in it is selected"
        );
        note.0.update(cx, |state, cx| state.clear_selection(cx));
        take_over(cx);
        cx.run_until_parked();
        first.read_with(cx, |cache, cx| {
            let text = &cache.content.as_ref().unwrap().text;
            assert_eq!(text.read(cx).search_status(), (3, 200));
        });
    }
}
