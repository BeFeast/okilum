//! A transient, target-bound preview. Hover never changes reading history or focus.
use super::*;
use okilum_core::document_links;
use okilum_shell_kit::reader_hover::{
    allows_hover, preview_target, CloseToken, Enter, PreviewState, Show, CLOSE_DELAY,
};
use okilum_shell_text::reader_hover::command;
pub(super) use okilum_shell_text::reader_hover::{link_presentation, resolved_target, Target};
#[cfg(any(unix, windows))]
pub(super) use okilum_shell_text::reader_hover::{missing_cards, missing_note_target};
use okilum_shell_text::reader_hover_preview_ui as hover_ui;

#[derive(Default)]
pub(super) struct HoverPreview {
    state: PreviewState,
    view: PreviewView,
}

#[derive(Default)]
struct PreviewView {
    anchor: Point<Pixels>,
    content: Option<Entity<TextViewState>>,
    states: prepared_links::States,
    _subscription: Option<Subscription>,
    bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
}

impl HoverPreview {
    pub(super) fn contains(&self, position: Point<Pixels>) -> bool {
        self.state.visible() && self.view.bounds.get().contains(&position)
    }
    pub(super) fn is_active(&self) -> bool {
        self.state.source().is_some()
    }
}

impl Reader {
    #[cfg(any(unix, windows))]
    pub(super) fn missing_note_path(&self, url: &str) -> Option<String> {
        missing_note_target(url, &self.pane.prepared_links, &self.pane.link_identities)
    }

    pub(super) fn clear_hover(&mut self, cx: &mut Context<Self>) {
        self.pane.hover_preview.state.clear();
        self.clear_hover_view(cx);
    }

    fn clear_hover_view(&mut self, cx: &mut Context<Self>) {
        self.pane.hover_preview.view = PreviewView::default();
        self.pane.link_card.clear();
        cx.notify();
    }

    pub(super) fn track_pointer_link(&mut self, url: &SharedString, active: bool) {
        if active {
            self.pointer_link =
                Some((url.to_string(), self.pane.navigation.preparation_generation));
        } else if self
            .pointer_link
            .as_ref()
            .is_some_and(|(link, _)| link.as_str() == url.as_ref())
        {
            self.pointer_link = None;
        }
    }

    pub(super) fn hover_link(
        &mut self,
        url: &str,
        active: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !active {
            self.leave_hover(url, cx);
            self.track_link_card(url, false, position, cx);
            return;
        }
        if !allows_hover(
            self.quick_open.open,
            self.pane.editing.is_some(),
            self.file_menu.is_some(),
        ) {
            return;
        }
        if let Some((target, missing)) = preview_target(
            url,
            &self.pane.prepared_links,
            &self.pane.current_rel,
            #[cfg(any(unix, windows))]
            &self.pane.link_identities,
        ) {
            self.hover_note(url.to_owned(), target, missing, position, window, cx);
            if missing {
                return;
            }
        }
        self.track_link_card(url, active, position, cx);
    }

    fn track_link_card(
        &mut self,
        url: &str,
        active: bool,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if !active
            || okilum_shell_text::reader_link_card::wants_card(url, &self.pane.prepared_links)
        {
            self.pane
                .link_card
                .track(url, position, active, cx, |reader| {
                    &mut reader.pane.link_card
                });
        }
    }

    pub(super) fn render_link_card(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        // A menu opened from the link owns this spot (#4296).
        if self.file_menu.is_some() {
            return None;
        }
        self.pane.link_card.overlay(
            &self.pane.prepared_links,
            &self.vault_root,
            window,
            cx,
            |reader| &mut reader.pane.link_card,
            reader_link_navigation::handle_link,
        )
    }

    fn hover_note(
        &mut self,
        source: String,
        target: Target,
        missing: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.pane.hover_preview.state.enter(
            source,
            target,
            missing,
            command(window.modifiers()),
        ) {
            Enter::Unchanged => {}
            Enter::Expedite => self.schedule_hover(Duration::ZERO, window, cx),
            Enter::Replace(delay) => {
                self.clear_hover_view(cx);
                self.pane.hover_preview.view.anchor = position;
                self.schedule_hover(delay, window, cx);
            }
        }
    }

    pub(super) fn hover_modifiers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .pane
            .hover_preview
            .state
            .should_expedite(command(window.modifiers()))
        {
            self.schedule_hover(Duration::ZERO, window, cx);
        }
    }

    pub(super) fn leave_hover(&mut self, source: &str, cx: &mut Context<Self>) {
        if let Some(token) = self.pane.hover_preview.state.leave_source(source) {
            self.defer_hover_close(token, cx);
        }
    }

    fn defer_hover_close(&mut self, token: CloseToken, cx: &mut Context<Self>) {
        let pane = self.pane.id();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLOSE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.is_active_pane(pane) && this.pane.hover_preview.state.should_close(&token) {
                    this.clear_hover(cx);
                }
            });
        })
        .detach();
    }

    fn schedule_hover(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let Some((generation, target)) = self.pane.hover_preview.state.schedule() else {
            return;
        };
        let vault = self.vault.clone();
        let root = self.vault_root.clone();
        let ticket = self.pane.navigation_ticket();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let proceed = this
                .update_in_own_window(cx, |this, _, cx| {
                    if !this.pane.owns(ticket) {
                        return false;
                    }
                    let Some(show) = this.pane.hover_preview.state.show(generation) else {
                        return false;
                    };
                    cx.notify();
                    matches!(show, Show::Load)
                })
                .unwrap_or(false);
            if !proceed {
                return;
            }
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let document = okilum_core::render::reader_document(&vault, &target.path)?;
                    let heading = target
                        .heading
                        .as_deref()
                        .map(|h| document_links::heading(&document.rendered, h).map(|h| h.block))
                        .transpose()
                        .map_err(anyhow::Error::msg)?;
                    let mut preparation = document_links::prepared::LinkPreparation::new(
                        &vault,
                        &target.path,
                        |path| {
                            let raw = okilum_shell_text::prepared_links::read_heading_source(
                                &vault, path,
                            )
                            .map_err(|e| e.to_string())?;
                            let rendered =
                                okilum_core::render::reader_heading_source(&vault, path, &raw);
                            use sha2::{Digest, Sha256};
                            Ok(document_links::prepared::TargetSnapshot {
                                revision: format!("sha256:{:x}", Sha256::digest(raw.as_bytes())),
                                headings: document_links::HeadingInventory::new(&rendered),
                                supports_setext: true,
                                managed: None,
                            })
                        },
                    );
                    let states = Arc::new(preparation.identities(&document.links));
                    Ok::<_, anyhow::Error>((document, states, heading))
                })
                .await;
            let _ = this.update_in_own_window(cx, |this, _, cx| {
                if !this.pane.hover_preview.state.is_current(generation)
                    || !this.pane.holds_navigation(ticket)
                    || this.vault_root != root
                {
                    return;
                }
                this.pane.hover_preview.state.finish_loading();
                match loaded {
                    Err(error) => this
                        .pane
                        .hover_preview
                        .state
                        .set_message(format!("Preview unavailable: {error}")),
                    Ok((document, states, heading)) => {
                        let configured = preview_plugins(
                            TextView::markdown("hover-config", ""),
                            cx.entity().downgrade(),
                            states.clone(),
                        );
                        let state = cx.new(|cx| {
                            let mut state = TextViewState::markdown("", cx)
                                .scrollable(true)
                                .selectable(true);
                            configured.prepare_state(&mut state, cx);
                            state.set_text_with_source(
                                &document.rendered,
                                Some(document.original_body.into()),
                                cx,
                            );
                            state
                        });
                        this.pane.hover_preview.view._subscription =
                            Some(cx.observe(&state, |_, _, cx| cx.notify()));
                        this.pane.hover_preview.view.states = states;
                        this.pane.hover_preview.view.content = Some(state);
                        if let Some(block) = heading {
                            this.land_hover(block, generation, ticket, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn land_hover(
        &self,
        block: usize,
        generation: u64,
        ticket: reader_pane::Ticket,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            for attempt in 0..100 {
                cx.background_executor()
                    .timer(Duration::from_millis(30))
                    .await;
                let done = this
                    .update(cx, |this, cx| {
                        if !this.pane.owns(ticket)
                            || !this.pane.hover_preview.state.is_current(generation)
                        {
                            return true;
                        }
                        let Some(state) = this.pane.hover_preview.view.content.clone() else {
                            return true;
                        };
                        if state
                            .read(cx)
                            .preparation_status()
                            .is_some_and(|r| r.is_ok())
                            && state.read(cx).list_state().item_count() > block
                        {
                            state.update(cx, |s, cx| {
                                s.list_state().scroll_to(ListOffset {
                                    item_ix: block,
                                    offset_in_item: px(0.),
                                });
                                cx.notify();
                            });
                            return true;
                        }
                        if attempt == 99
                            || state
                                .read(cx)
                                .preparation_status()
                                .is_some_and(|r| r.is_err())
                        {
                            this.pane.hover_preview.view.content = None;
                            this.pane.hover_preview.state.set_message(
                                "The preview could not render the requested heading.".into(),
                            );
                            cx.notify();
                            return true;
                        }
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn render_hover_preview(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let h = &self.pane.hover_preview;
        let target = h.state.render_target(self.file_menu.is_some())?.clone();
        let size = window.viewport_size();
        let width = px(520.).min((size.width - px(24.)).max(px(120.)));
        let height = px(if h.state.missing() { 112. } else { 420. })
            .min((size.height - px(64.)).max(px(120.)));
        let entity = cx.entity().downgrade();
        let title = self
            .vault
            .notes
            .iter()
            .find(|n| n.path == target.path)
            .map(|n| n.title.clone())
            .unwrap_or_else(|| target.path.clone());
        let body = if let Some(state) = &h.view.content {
            preview_plugins(
                TextView::new(state)
                    .style(reader_fonts::text_style(cx))
                    .font_family(reader_fonts::note(cx))
                    .scrollable(true)
                    .selectable(true)
                    .text_size(px(BODY_FONT_SIZE))
                    .p_3()
                    .w_full()
                    .flex_1()
                    .min_h_0(),
                entity,
                h.view.states.clone(),
            )
            .into_any_element()
        } else {
            div()
                .id("note-hover-message")
                .debug_selector(|| "note-hover-message".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .text_sm()
                .child(
                    h.state
                        .message()
                        .map(str::to_owned)
                        .unwrap_or_else(|| "Loading preview…".into()),
                )
                .into_any_element()
        };
        #[cfg(any(unix, windows))]
        let create = h.state.missing().then(|| {
            let source = h.state.source().unwrap_or_default().to_owned();
            Button::new("create-hover-note")
                .debug_selector(|| "create-hover-note".into())
                .label("Create note")
                .small()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.create_missing_note(&source, window, cx);
                }))
                .into_any_element()
        });
        #[cfg(not(any(unix, windows)))]
        let create = None;
        let on_open: Option<hover_ui::Click> = (!h.state.missing()).then(|| {
            Rc::new(cx.listener(move |this, _, window, cx| {
                this.clear_hover(cx);
                if this.quick_open.open {
                    this.close_quick_open(window, cx);
                }
                this.open_note_at(&target.path, None, target.heading.as_deref(), window, cx);
            })) as hover_ui::Click
        });
        Some(hover_ui::render_hover_preview(
            hover_ui::HoverPreviewProps {
                anchor: h.view.anchor,
                width,
                height,
                bounds: h.view.bounds.clone(),
                title,
                missing: h.state.missing(),
                create,
                on_open,
                on_hover: Rc::new(cx.listener(|this, active: &bool, _, cx| {
                    if let Some(token) = this.pane.hover_preview.state.hover_preview(*active) {
                        this.defer_hover_close(token, cx);
                    }
                })),
                body,
            },
            cx,
        ))
    }
}

fn preview_plugins(
    view: TextView,
    entity: WeakEntity<Reader>,
    states: prepared_links::States,
) -> TextView {
    let presented = states.clone();
    markdown_plugins(
        view,
        Arc::new(move |url, _, window, cx| {
            let _ = entity.update(cx, |this, cx| {
                let current = this
                    .pane
                    .hover_preview
                    .state
                    .target()
                    .map(|t| t.path.as_str())
                    .unwrap_or("");
                if let Some(target) = resolved_target(url, &states, current) {
                    this.clear_hover(cx);
                    if this.quick_open.open {
                        this.close_quick_open(window, cx);
                    }
                    this.open_note_at(&target.path, None, target.heading.as_deref(), window, cx);
                } else if prepared_links::external_tooltip(url).is_some() {
                    cx.open_url(url);
                } else {
                    this.pane
                        .hover_preview
                        .state
                        .set_message("This link cannot be resolved unambiguously.".into());
                    cx.notify();
                }
            });
        }),
        Arc::new(|url| {
            if let Some(path) = url::Url::parse(url)
                .ok()
                .and_then(|u| u.to_file_path().ok())
            {
                Some(MarkdownImage::Source(reader_files::image_source(path)))
            } else if url.starts_with("https://")
                || url.starts_with("http://")
                || url.starts_with("data:")
            {
                Some(MarkdownImage::Source(crate::note_upload::image_source(url)))
            } else {
                None
            }
        }),
        SelectionFormat::Plain,
    )
    .link_presentation(move |url| prepared_links::presentation(url, &presented))
}

#[cfg(all(feature = "reader-test-support", not(test)))]
mod fixture;
