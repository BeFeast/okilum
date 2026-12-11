//! A transient, target-bound preview. Hover never changes reading history or focus.
use super::*;
use gpui_base::ElementExt as _;
use okilum_core::document_links::{self, prepared::LinkStatus};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub path: String,
    pub heading: Option<String>,
}

#[derive(Default)]
pub(super) struct HoverPreview {
    generation: u64,
    leave_generation: u64,
    source: Option<String>,
    target: Option<Target>,
    anchor: Point<Pixels>,
    over_source: bool,
    over_preview: bool,
    loading: bool,
    missing: bool,
    visible: bool,
    content: Option<Entity<TextViewState>>,
    states: prepared_links::States,
    message: Option<String>,
    _subscription: Option<Subscription>,
    bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Open beside a side panel whose left edge is this x, never over it
    /// (#1101).
    beside: Option<Pixels>,
    /// The last wheel scroll over a panel list; kept across `clear_hover`
    /// so previews stay quiet until the pointer rests after scrolling.
    scrolled_at: Option<std::time::Instant>,
}

impl HoverPreview {
    pub(super) fn contains(&self, position: Point<Pixels>) -> bool {
        self.visible && self.bounds.get().contains(&position)
    }
    pub(super) fn is_active(&self) -> bool {
        self.source.is_some()
    }
}

/// How long scrolling must have stopped before a panel preview may open.
const QUIET_AFTER_SCROLL: Duration = Duration::from_millis(300);

fn command(modifiers: gpui::Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

pub(super) fn resolved_target(
    url: &str,
    states: &prepared_links::States,
    current: &str,
) -> Option<Target> {
    let state = states.get(url)?;
    if state.status != LinkStatus::Resolved {
        return None;
    }
    let url = state.action_url.as_deref().unwrap_or(url);
    let (path, heading) = split_open_url(url.strip_prefix(WIKI_SCHEME)?);
    let path = if path.is_empty() {
        current.to_owned()
    } else {
        path
    };
    path.to_lowercase()
        .ends_with(".md")
        .then_some(Target { path, heading })
}

#[cfg(any(unix, windows))]
pub(super) fn missing_note_target(
    url: &str,
    states: &prepared_links::States,
    identities: &[document_links::prepared::LinkIdentity],
) -> Option<String> {
    if states.get(url)?.status != LinkStatus::MissingDocument {
        return None;
    }
    let identity = identities
        .iter()
        .find(|link| link.url == url && link.wiki)?;
    missing_path(&identity.from, &identity.target)
}

/// Links that get the Create note card, with exactly the eligibility of the
/// Create note hover action. Every frame renders the document, so the set is
/// computed once per link preparation (#1290: rebuilding it per frame cost
/// O(links²), 3 ms a frame at 1,500 missing links).
///
/// A preparation's `states` belong to one identities snapshot: replacing the
/// identities first invalidates the states (`accept_prepared_document`), so a
/// `states` Arc is the key. The entry keeps its Arc alive, so its address
/// cannot be reused by a later preparation; the identities' address and length
/// are checked as well.
#[cfg(any(unix, windows))]
pub(super) fn missing_cards(
    states: &prepared_links::States,
    identities: &[document_links::prepared::LinkIdentity],
) -> Arc<std::collections::BTreeSet<String>> {
    type Entry = (
        prepared_links::States,
        (usize, usize),
        Arc<std::collections::BTreeSet<String>>,
    );
    // A few entries: several Reader windows render in turn.
    const KEPT: usize = 8;
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let shape = (identities.as_ptr() as usize, identities.len());
    let hit = CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(cached, cached_shape, _)| Arc::ptr_eq(cached, states) && *cached_shape == shape)
            .map(|(_, _, cards)| cards.clone())
    });
    if let Some(cards) = hit {
        return cards;
    }
    let mut first_wiki = std::collections::HashMap::new();
    for identity in identities.iter().filter(|identity| identity.wiki) {
        first_wiki.entry(identity.url.as_str()).or_insert(identity);
    }
    let cards: Arc<std::collections::BTreeSet<String>> = Arc::new(
        identities
            .iter()
            .filter(|identity| {
                states
                    .get(&identity.url)
                    .is_some_and(|state| state.status == LinkStatus::MissingDocument)
                    && first_wiki
                        .get(identity.url.as_str())
                        .is_some_and(|wiki| missing_path(&wiki.from, &wiki.target).is_some())
            })
            .map(|identity| identity.url.clone())
            .collect(),
    );
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() == KEPT {
            cache.remove(0);
        }
        cache.push((states.clone(), shape, cards.clone()));
    });
    cards
}

pub(super) fn link_presentation(
    url: &str,
    states: &prepared_links::States,
    missing_cards: &std::collections::BTreeSet<String>,
) -> gpui_component::text::LinkPresentation {
    // In-document footnote links are neither notes nor unknown links (#651).
    if url.starts_with(okilum_core::obsidian::FOOTNOTE_SCHEME) {
        return gpui_component::text::LinkPresentation::default();
    }
    let mut presentation = prepared_links::presentation(url, states);
    if resolved_target(url, states, "").is_some()
        || missing_cards.contains(url)
        || okilum_shell_text::reader_link_card::wants_card(url, states)
    {
        presentation.tooltip = None;
    }
    presentation
}

impl Reader {
    #[cfg(any(unix, windows))]
    pub(super) fn missing_note_path(&self, url: &str) -> Option<String> {
        missing_note_target(url, &self.pane.prepared_links, &self.pane.link_identities)
    }

    pub(super) fn clear_hover(&mut self, cx: &mut Context<Self>) {
        let generation = self.pane.hover_preview.generation.wrapping_add(1);
        self.pane.hover_preview = HoverPreview {
            generation,
            scrolled_at: self.pane.hover_preview.scrolled_at,
            ..Default::default()
        };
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
            self.hover_link_card(url, false, position, window, cx);
            return;
        }
        if self.quick_open.open || self.pane.editing.is_some() || self.file_menu.is_some() {
            return;
        }
        if let Some(target) =
            resolved_target(url, &self.pane.prepared_links, &self.pane.current_rel)
        {
            self.hover_note(url.to_owned(), target, position, window, cx);
        }
        #[cfg(any(unix, windows))]
        if let Some(path) = self.missing_note_path(url) {
            self.hover_note(
                url.to_owned(),
                Target {
                    path,
                    heading: None,
                },
                position,
                window,
                cx,
            );
            self.pane.hover_preview.missing = true;
            return;
        }
        self.hover_link_card(url, active, position, window, cx);
    }

    fn hover_link_card(
        &mut self,
        url: &str,
        active: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let states = &*self.pane.prepared_links;
        if !okilum_shell_text::reader_link_card::wants_card(url, states) {
            if !active {
                self.pane.link_card.track(url, position, false);
            }
            return;
        }
        if !active {
            self.pane.link_card.track(url, position, false);
            cx.notify();
            return;
        }
        if self.pane.link_card.url.as_deref() == Some(url) && self.pane.link_card.over {
            self.pane.link_card.position = position;
            return;
        }
        self.pane.link_card.generation = self.pane.link_card.generation.wrapping_add(1);
        let generation = self.pane.link_card.generation;
        self.pane.link_card.track(url, position, true);
        self.pane.link_card.visible = false;
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(okilum_shell_text::reader_link_card::SHOW_DELAY)
                .await;
            let _ = this.update_in_own_window(cx, |this, _, cx| {
                if this.pane.link_card.generation == generation && this.pane.link_card.over {
                    this.pane.link_card.visible = true;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_link_card(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        self.pane.link_card.overlay(&self.pane.prepared_links, window, cx)
    }

    pub(super) fn hover_note(
        &mut self,
        source: String,
        target: Target,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hover_note_at(source, target, position, None, window, cx);
    }

    /// A wheel scroll over a side-panel list closes the preview and keeps new
    /// ones away until scrolling stops (#1101). The list still scrolls.
    pub(super) fn panel_scrolled(&mut self, cx: &mut Context<Self>) {
        self.pane.hover_preview.scrolled_at = Some(cx.background_executor().now());
        if self.pane.hover_preview.is_active() {
            self.clear_hover(cx);
        }
    }

    fn hover_note_at(
        &mut self,
        source: String,
        target: Target,
        position: Point<Pixels>,
        beside: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !target.path.to_lowercase().ends_with(".md") {
            return;
        }
        let immediate = command(window.modifiers());
        if self.pane.hover_preview.source.as_ref() == Some(&source)
            && self.pane.hover_preview.target.as_ref() == Some(&target)
        {
            self.pane.hover_preview.over_source = true;
            if immediate && !self.pane.hover_preview.loading && !self.pane.hover_preview.visible {
                self.schedule_hover(Duration::ZERO, window, cx);
            }
            return;
        }
        self.clear_hover(cx);
        self.pane.hover_preview.source = Some(source);
        self.pane.hover_preview.target = Some(target);
        self.pane.hover_preview.anchor = position;
        self.pane.hover_preview.beside = beside;
        self.pane.hover_preview.over_source = true;
        let delay = if immediate {
            Duration::ZERO
        } else {
            Duration::from_millis(350)
        };
        // After a panel scroll the pointer must rest QUIET_AFTER_SCROLL once
        // scrolling has stopped; any further scroll cancels this wait.
        let quiet = beside
            .and(self.pane.hover_preview.scrolled_at)
            .map(|at| {
                let elapsed = cx.background_executor().now().saturating_duration_since(at);
                QUIET_AFTER_SCROLL.saturating_sub(elapsed) + QUIET_AFTER_SCROLL
            })
            .unwrap_or_default();
        self.schedule_hover(delay.max(quiet), window, cx);
    }

    pub(super) fn hover_modifiers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if command(window.modifiers())
            && self.pane.hover_preview.over_source
            && !self.pane.hover_preview.visible
            && !self.pane.hover_preview.loading
        {
            self.schedule_hover(Duration::ZERO, window, cx);
        }
    }

    pub(super) fn leave_hover(&mut self, source: &str, cx: &mut Context<Self>) {
        if self.pane.hover_preview.source.as_deref() != Some(source) {
            return;
        }
        self.pane.hover_preview.over_source = false;
        self.defer_hover_close(cx);
    }

    fn defer_hover_close(&mut self, cx: &mut Context<Self>) {
        self.pane.hover_preview.leave_generation =
            self.pane.hover_preview.leave_generation.wrapping_add(1);
        let leave = self.pane.hover_preview.leave_generation;
        let generation = self.pane.hover_preview.generation;
        let pane = self.pane.id();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(220))
                .await;
            let _ = this.update(cx, |this, cx| {
                let h = &this.pane.hover_preview;
                if this.is_active_pane(pane)
                    && h.generation == generation
                    && h.leave_generation == leave
                    && !h.over_source
                    && !h.over_preview
                {
                    this.clear_hover(cx);
                }
            });
        })
        .detach();
    }

    fn schedule_hover(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        self.pane.hover_preview.generation = self.pane.hover_preview.generation.wrapping_add(1);
        let generation = self.pane.hover_preview.generation;
        let Some(target) = self.pane.hover_preview.target.clone() else {
            return;
        };
        let vault = self.vault.clone();
        let root = self.vault_root.clone();
        let ticket = self.pane.navigation_ticket();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let proceed = this
                .update_in_own_window(cx, |this, _, cx| {
                    if !this.pane.owns(ticket)
                        || this.pane.hover_preview.generation != generation
                        || !this.pane.hover_preview.over_source
                    {
                        return false;
                    }
                    this.pane.hover_preview.visible = true;
                    if this.pane.hover_preview.missing {
                        this.pane.hover_preview.message =
                            Some("This note does not exist yet.".into());
                        cx.notify();
                        return false;
                    }
                    this.pane.hover_preview.loading = true;
                    cx.notify();
                    true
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
                if this.pane.hover_preview.generation != generation
                    || !this.pane.holds_navigation(ticket)
                    || this.vault_root != root
                {
                    return;
                }
                this.pane.hover_preview.loading = false;
                match loaded {
                    Err(error) => {
                        this.pane.hover_preview.message =
                            Some(format!("Preview unavailable: {error}"))
                    }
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
                        this.pane.hover_preview._subscription =
                            Some(cx.observe(&state, |_, _, cx| cx.notify()));
                        this.pane.hover_preview.states = states;
                        this.pane.hover_preview.content = Some(state);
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
                            || this.pane.hover_preview.generation != generation
                        {
                            return true;
                        }
                        let Some(state) = this.pane.hover_preview.content.clone() else {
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
                            this.pane.hover_preview.content = None;
                            this.pane.hover_preview.message =
                                Some("The preview could not render the requested heading.".into());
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
        if !h.visible {
            return None;
        }
        let target = h.target.clone()?;
        let palette = brand::palette(cx);
        let size = window.viewport_size();
        let width = px(520.).min((size.width - px(24.)).max(px(120.)));
        let height =
            px(if h.missing { 112. } else { 420. }).min((size.height - px(64.)).max(px(120.)));
        let entity = cx.entity().downgrade();
        let title = self
            .vault
            .notes
            .iter()
            .find(|n| n.path == target.path)
            .map(|n| n.title.clone())
            .unwrap_or_else(|| target.path.clone());
        let body = if let Some(state) = &h.content {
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
                h.states.clone(),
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
                    h.message
                        .clone()
                        .unwrap_or_else(|| "Loading preview…".into()),
                )
                .into_any_element()
        };
        let bounds = h.bounds.clone();
        Some(
            anchored()
                .position(match h.beside {
                    // Left of the panel, level with the hovered title.
                    Some(left) if left - width - px(12.) >= px(12.) => {
                        point(left - width - px(12.), h.anchor.y - px(18.))
                    }
                    // No room beside it: above the hovered row, so neither
                    // the row nor the rows below it are covered.
                    Some(_) => point(h.anchor.x - width, h.anchor.y - height - px(12.)),
                    None => h.anchor + point(px(12.), px(18.)),
                })
                .snap_to_window_with_margin(px(12.))
                .child(
                    v_flex()
                        .id("note-hover-preview")
                        .debug_selector(|| "note-hover-preview".into())
                        .occlude()
                        .on_prepaint(gpui_base::GlobalState::record_native_overlay)
                        .relative()
                        .child(
                            canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| {})
                                .absolute()
                                .inset_0(),
                        )
                        .w(width)
                        .h(height)
                        .rounded_lg()
                        .overflow_hidden()
                        .bg(palette.surface)
                        .text_color(palette.text)
                        .border_1()
                        .border_color(palette.border)
                        .shadow_lg()
                        .on_hover(cx.listener(|this, active, _, cx| {
                            this.pane.hover_preview.over_preview = *active;
                            if !active {
                                this.defer_hover_close(cx);
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .id("note-hover-header")
                                .debug_selector(|| "note-hover-header".into())
                                .flex_none()
                                .min_h(px(44.))
                                .text_sm()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    div()
                                        .debug_selector(|| "note-hover-title".into())
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(title),
                                )
                                .when(h.missing, |row| {
                                    #[cfg(any(unix, windows))]
                                    let row = {
                                        let source = h.source.clone().unwrap_or_default();
                                        row.child(
                                            Button::new("create-hover-note")
                                                .debug_selector(|| "create-hover-note".into())
                                                .label("Create note")
                                                .small()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.create_missing_note(
                                                            &source, window, cx,
                                                        );
                                                    },
                                                )),
                                        )
                                    };
                                    row
                                })
                                .when(!h.missing, |row| {
                                    row.child(
                                        Button::new("open-hover-note")
                                            .debug_selector(|| "open-hover-note".into())
                                            .label("↗")
                                            .ghost()
                                            .small()
                                            .tooltip("Open note")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.clear_hover(cx);
                                                if this.quick_open.open {
                                                    this.close_quick_open(window, cx);
                                                }
                                                this.open_note_at(
                                                    &target.path,
                                                    None,
                                                    target.heading.as_deref(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                }),
                        )
                        .child(body),
                )
                .into_any_element(),
        )
    }
}

#[cfg(any(unix, windows))]
fn missing_path(from: &str, target: &str) -> Option<String> {
    let note = target.split(['#', '^']).next()?.trim();
    if note.is_empty() || note.contains(':') {
        return None;
    }
    let folder = if note.contains('/') {
        Path::new("")
    } else {
        Path::new(from).parent()?
    };
    if Path::new(note)
        .extension()
        .is_some_and(|e| !e.eq_ignore_ascii_case("md"))
    {
        return None;
    }
    okilum_core::note_files::typed_path(folder, note, false)
        .ok()?
        .to_str()
        .map(str::to_owned)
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
                    .target
                    .as_ref()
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
                    this.pane.hover_preview.message =
                        Some("This link cannot be resolved unambiguously.".into());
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    /// #1290: the Create note cards are the links `missing_note_target`
    /// accepts, computed once per preparation instead of once per frame.
    #[cfg(any(unix, windows))]
    #[test]
    fn missing_cards_match_the_hover_action_and_are_kept_per_preparation() {
        use document_links::prepared::{LinkIdentity, LinkState};
        let identity = |url: &str, target: &str, wiki: bool| LinkIdentity {
            from: "Work/Start.md".into(),
            target: target.into(),
            wiki,
            url: url.into(),
        };
        let identities = vec![
            identity("wiki:Gone", "Gone", true),
            identity("wiki:Gone", "Gone", true),
            identity("wiki:Gone#Intro", "Gone#Intro", true),
            // Markdown links never offer to create a note.
            identity("md:Absent.md", "Absent.md", false),
            identity("wiki:Here", "Here", true),
            // Not a note path: no card.
            identity("wiki:pic", "pic.png", true),
            identity("wiki:Other/New", "Other/New", true),
        ];
        let state = |status| LinkState {
            status,
            reason: String::new(),
            action_url: None,
            target_revision: None,
            file_bytes: None,
        };
        let states: prepared_links::States = Arc::new(
            [
                ("wiki:Gone", LinkStatus::MissingDocument),
                ("wiki:Gone#Intro", LinkStatus::MissingDocument),
                ("md:Absent.md", LinkStatus::MissingDocument),
                ("wiki:Here", LinkStatus::Resolved),
                ("wiki:pic", LinkStatus::MissingDocument),
                ("wiki:Other/New", LinkStatus::MissingDocument),
            ]
            .into_iter()
            .map(|(url, status)| (url.to_owned(), state(status)))
            .collect(),
        );
        let expected: std::collections::BTreeSet<String> = identities
            .iter()
            .filter(|i| missing_note_target(&i.url, &states, &identities).is_some())
            .map(|i| i.url.clone())
            .collect();
        let cards = missing_cards(&states, &identities);
        assert_eq!(*cards, expected);
        assert_eq!(
            cards.iter().map(String::as_str).collect::<Vec<_>>(),
            ["wiki:Gone", "wiki:Gone#Intro", "wiki:Other/New"],
            "positive control: the set is not empty"
        );
        // The next frame of the same preparation reuses the set.
        assert!(Arc::ptr_eq(&cards, &missing_cards(&states, &identities)));
        // A new preparation (a new Arc, even with equal content) recomputes.
        let renewed: prepared_links::States = Arc::new((*states).clone());
        let again = missing_cards(&renewed, &identities);
        assert!(!Arc::ptr_eq(&cards, &again));
        assert_eq!(*again, expected);
        // An empty preparation (invalidated links) has no cards.
        assert!(missing_cards(&Arc::default(), &identities).is_empty());
    }

    #[test]
    fn only_resolved_internal_notes_preview() {
        let mut states = std::collections::BTreeMap::new();
        for (url, status) in [
            ("okilum://open/A.md#Heading", LinkStatus::Resolved),
            ("https://example.com", LinkStatus::External),
            ("okilum://open/Bad.md", LinkStatus::Ambiguous),
            ("okilum://open/Missing.md", LinkStatus::MissingDocument),
            ("okilum://attachment/a.html", LinkStatus::Resolved),
        ] {
            states.insert(
                url.into(),
                document_links::prepared::LinkState {
                    status,
                    reason: String::new(),
                    action_url: None,
                    target_revision: None,
                    file_bytes: None,
                },
            );
        }
        let states = Arc::new(states);
        let resolved = format!("{WIKI_SCHEME}A.md#Heading");
        assert_eq!(
            resolved_target(&resolved, &states, "Start.md"),
            Some(Target {
                path: "A.md".into(),
                heading: Some("Heading".into())
            })
        );
        for url in [
            "https://example.com",
            "okilum://open/Bad.md",
            "okilum://open/Missing.md",
            "okilum://attachment/a.html",
            "okilum://open/Unknown.md",
        ] {
            assert!(resolved_target(url, &states, "Start.md").is_none());
        }
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn missing_paths_follow_authored_target_without_alias_or_escape() {
        assert_eq!(
            missing_path("Work/Start.md", "Новая 🧠^block"),
            Some("Work/Новая 🧠.md".into())
        );
        assert_eq!(
            missing_path("Work/Start.md", "Новая 🧠#Intro"),
            Some("Work/Новая 🧠.md".into())
        );
        assert_eq!(
            missing_path("Work/Start.md", "Other/Note"),
            Some("Other/Note.md".into())
        );
        for invalid in [
            "",
            "#Heading",
            "../Outside",
            "/Outside",
            "a//b",
            "https://host",
            "image.png",
            "a/../b",
        ] {
            assert_eq!(missing_path("Work/Start.md", invalid), None, "{invalid}");
        }
    }

    #[gpui::test]
    #[cfg(any(unix, windows))]
    fn missing_hover_creates_inline_with_default_template_and_resolves_without_watcher(
        cx: &mut gpui::TestAppContext,
    ) {
        // Exercise keyboard routing with a stable sidebar, not its opening animation.
        cx.update(|cx| cx.set_reduce_motion(true));
        let (reader, visual, root) = fixture(cx);
        let root = root.canonicalize().unwrap();
        std::fs::create_dir_all(root.join("@Schema/Templates")).unwrap();
        std::fs::write(
            root.join("@Schema/Templates/Note.md"),
            "# {{title}}\nDefault body",
        )
        .unwrap();
        std::fs::create_dir(root.join("Life")).unwrap();
        let source = "[[Новая 🧠|Alias]]\n";
        std::fs::write(root.join("Life/Start.md"), source).unwrap();
        let state = tempfile::tempdir().unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.session_directory = Some(state.path().to_owned());
            r.tree
                .entry_created("Life/Start.md", okilum_core::vault::EntryKind::Markdown);
            Arc::make_mut(&mut r.vault).register_created_note("Life/Start.md");
            r.prepare_document("Life/Start.md", None, None, window, cx);
        });
        visual.run_until_parked();
        let url = reader.read_with(visual, |r, _| r.pane.link_identities[0].url.clone());
        reader.read_with(visual, |r, _| {
            assert_eq!(
                r.pane.prepared_links[&url].status,
                LinkStatus::MissingDocument
            );
            let plain = prepared_links::presentation(&url, &r.pane.prepared_links);
            assert!(
                plain.tooltip.is_some(),
                "tooltip positive control without a card"
            );
            assert!(
                missing_note_target(&url, &r.pane.prepared_links, &r.pane.link_identities)
                    .is_some()
            );
            let cards = std::collections::BTreeSet::from([url.clone()]);
            let card = link_presentation(&url, &r.pane.prepared_links, &cards);
            assert!(
                card.tooltip.is_none(),
                "Create note card owns the explanation"
            );
            assert!(card.inert && card.style.underline.is_some());
            assert!(
                link_presentation(&url, &r.pane.prepared_links, &Default::default())
                    .tooltip
                    .is_some()
            );
            assert!(
                link_presentation("https://example.org", &r.pane.prepared_links, &cards)
                    .tooltip
                    .is_none(),
                "external links use the custom hover card"
            );
        });
        let origin = reader.read_with(visual, |r, cx| {
            crate::reader_scroll_geometry_tests::paragraph_origin(r, cx, 0)
        });
        visual.simulate_mouse_move(origin + point(px(25.), px(10.)), None, Modifiers::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(350));
        visual.run_until_parked();
        let button = visual
            .debug_bounds("create-hover-note")
            .expect("missing hover offers create");
        let card = visual.debug_bounds("note-hover-preview").unwrap();
        let title = visual.debug_bounds("note-hover-title").unwrap();
        let message = visual.debug_bounds("note-hover-message").unwrap();
        assert!(title.top() > card.top() && title.bottom() < card.bottom());
        assert!(message.top() >= title.bottom() && message.bottom() <= card.bottom());
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let creation = r.creation.as_ref().expect("inline creation");
            assert_eq!(creation.input.read(cx).value().as_ref(), "Новая 🧠.md");
            assert_eq!(creation.folder, "Life");
            let rows = r.sidebar_items();
            let folder = rows
                .iter()
                .position(|row| matches!(row, SideItem::Tree(r) if r.path == "Life"))
                .unwrap();
            assert!(matches!(&rows[folder + 1], SideItem::Create(_, 1, ..)));
            assert_eq!(creation.selected_template.as_deref(), Some("Note.md"));
        });
        assert!(!visual.did_prompt_for_new_path());
        assert!(
            visual.debug_bounds("inline-create-row").is_some(),
            "inline row visible"
        );
        reader.update_in(visual, |r, window, cx| {
            assert!(
                r.creation
                    .as_ref()
                    .unwrap()
                    .input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window),
                "inline input focused"
            );
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(
                root.join("Life/Новая 🧠.md").exists(),
                "creation exists={}, current={}, error={:?}, notice={:?}",
                r.creation.is_some(),
                r.pane.current_rel,
                r.creation.as_ref().and_then(|c| c.error.as_ref()),
                r.link_notice
            );
        });
        assert_eq!(
            std::fs::read_to_string(root.join("Life/Новая 🧠.md")).unwrap(),
            "# Новая 🧠\nDefault body"
        );
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(r.pane.current_rel, "Life/Новая 🧠.md");
            // Resolver has the created identity even before watcher delivery.
            assert!(matches!(
                r.vault.resolve_from("Новая 🧠", "Life/Start.md"),
                okilum_core::vault::Resolution::Resolved { .. }
            ));
            r.open_note("Life/Start.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(r
                .pane
                .prepared_links
                .values()
                .any(|s| s.status == LinkStatus::Resolved));
            assert!(r.missing_note_path(&url).is_none());
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    #[cfg(any(unix, windows))]
    fn missing_create_cancel_collision_and_nonmissing_exclusions(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (reader, visual, root) = fixture(cx);
        let state = tempfile::tempdir().unwrap();
        std::fs::write(root.join("Start.md"), "[[Missing]]\n").unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.session_directory = Some(state.path().to_owned());
            r.prepare_document("Start.md", None, None, window, cx);
        });
        visual.run_until_parked();
        let url = reader.read_with(visual, |r, _| r.pane.link_identities[0].url.clone());
        reader.update_in(visual, |r, window, cx| {
            r.create_missing_note(&url, window, cx)
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        reader.read_with(visual, |r, _| assert!(r.creation.is_none()));
        assert!(!root.join("Missing.md").exists());
        reader.update_in(visual, |r, window, cx| {
            r.create_missing_note(&url, window, cx)
        });
        visual.run_until_parked();
        // Another writer wins after the preview, before Enter.
        std::fs::write(root.join("Missing.md"), "External writer").unwrap();
        visual.simulate_keystrokes("enter");
        reader.read_with(visual, |r, _| {
            assert!(r.creation.as_ref().unwrap().error.is_some());
            assert!(!r
                .sidebar_items()
                .iter()
                .any(|row| matches!(row, SideItem::CreateError(..))));
        });
        visual.update(|window, cx| {
            use gpui_component::WindowExt;
            assert!(
                !window.notifications(cx).is_empty(),
                "collision is visible in the overlay"
            );
        });
        assert_eq!(
            std::fs::read_to_string(root.join("Missing.md")).unwrap(),
            "External writer"
        );
        reader.update_in(visual, |r, _, _| {
            for status in [
                LinkStatus::Resolved,
                LinkStatus::Ambiguous,
                LinkStatus::MissingHeading,
            ] {
                Arc::make_mut(&mut r.pane.prepared_links)
                    .get_mut(&url)
                    .unwrap()
                    .status = status;
                assert!(r.missing_note_path(&url).is_none());
            }
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fixture(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<Reader>, &mut gpui::VisualTestContext, PathBuf) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let root = std::env::temp_dir().join(format!("okilum-hover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(
            root.join("Start.md"),
            "# Start\n\n[[sub/Target#Landing|Preview target]]\n\n[External](https://example.com)\n",
        )
        .unwrap();
        std::fs::write(root.join("sub/Target.md"), format!("# Target\n\n{}\n\n## Landing\n\n> [!note]\n> Nested **body**\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\n[[Start]]\n", "Paragraph.\n\n".repeat(40))).unwrap();
        let mut reader = None;
        let vault = root.clone();
        let (_, visual) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some("Start.md".into()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(v.clone());
            Root::new(v, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        (reader.unwrap(), visual, root)
    }

    #[gpui::test]
    fn linked_from_previews_only_from_the_title_beside_the_panel_and_scrolling_wins(
        cx: &mut gpui::TestAppContext,
    ) {
        let (reader, visual, root) = fixture(cx);
        reader.update_in(visual, |v, window, cx| {
            let width = f32::from(v.body_bounds.size.width);
            if !v.panels.visible(reader_layout::Panel::Backlinks, width) {
                v.panel_settings = None;
                v.toggle_panel(reader_layout::Panel::Backlinks, window, cx);
            }
        });
        visual.run_until_parked();
        let visible = |visual: &mut gpui::VisualTestContext| {
            reader.read_with(visual, |v, _| v.pane.hover_preview.visible)
        };
        let settle = |visual: &mut gpui::VisualTestContext, ms: u64| {
            visual.executor().advance_clock(Duration::from_millis(ms));
            visual.run_until_parked();
        };
        let place = visual
            .debug_bounds("backlink-place-0-0")
            .expect("positive control: Start.md has a place in sub/Target.md");
        let title = visual.debug_bounds("backlink-title-0").unwrap();
        let list = visual.debug_bounds("backlinks-list").unwrap();
        let away = point(px(300.), px(300.));

        // The context line never previews.
        visual.simulate_mouse_move(place.center(), None, gpui::Modifiers::default());
        settle(visual, 1000);
        assert!(!visible(visual), "a place line opened a preview");

        // The title does, after the usual delay, beside the panel.
        visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
        settle(visual, 200);
        assert!(!visible(visual), "not before the link-hover delay");
        settle(visual, 400);
        assert!(visible(visual), "title previews");
        let preview = visual.debug_bounds("note-hover-preview").unwrap();
        assert!(
            preview.right() <= list.left(),
            "preview {preview:?} covers the list {list:?}"
        );

        // A scroll over the list closes it; resting again right away does
        // not reopen it until scrolling has been quiet.
        reader.update_in(visual, |v, _, cx| v.panel_scrolled(cx));
        visual.run_until_parked();
        assert!(!visible(visual), "scroll closes the preview");
        visual.simulate_mouse_move(away, None, gpui::Modifiers::default());
        visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
        settle(visual, 400);
        assert!(!visible(visual), "no preview straight after a scroll");
        settle(visual, 400);
        assert!(
            visible(visual),
            "the title previews again once scrolling stopped"
        );

        // Drive the scroll clock separately from the hover timer. A later
        // wheel event cancels the first pending preview, even past its deadline.
        reader.update_in(visual, |v, _, cx| v.panel_scrolled(cx));
        settle(visual, 100);
        visual.simulate_mouse_move(away, None, gpui::Modifiers::default());
        visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
        settle(visual, 200);
        assert!(!visible(visual), "the first quiet-period wait is pending");
        reader.update_in(visual, |v, _, cx| v.panel_scrolled(cx));
        visual.run_until_parked();
        visual.simulate_mouse_move(away, None, gpui::Modifiers::default());
        visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
        settle(visual, 400);
        assert!(
            !visible(visual),
            "a stale hover deadline cannot win over another scroll"
        );
        settle(visual, 200);
        assert!(
            visible(visual),
            "the replacement timer opens after the new quiet period"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn delayed_preview_lands_without_navigating_and_closes(cx: &mut gpui::TestAppContext) {
        let (reader, visual, root) = fixture(cx);
        let original = reader.read_with(visual, |v, _| {
            (v.pane.current_rel.clone(), v.pane.navigation.history.len())
        });
        reader.update_in(visual, |v, window, cx| {
            let url = v
                .pane
                .link_identities
                .iter()
                .find(|link| {
                    resolved_target(&link.url, &v.pane.prepared_links, &v.pane.current_rel)
                        .is_some()
                })
                .expect("resolved internal positive control")
                .url
                .clone();
            assert!(
                resolved_target(&url, &v.pane.prepared_links, &v.pane.current_rel).is_some(),
                "url={url}, states={:?}",
                v.pane.prepared_links
            );
            v.hover_link(&url, true, point(px(650.), px(250.)), window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |v, _| assert!(!v.pane.hover_preview.visible));
        visual.executor().advance_clock(Duration::from_millis(350));
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(60));
        visual.run_until_parked();
        reader.read_with(visual, |v, cx| {
            assert!(v.pane.hover_preview.visible);
            assert!(
                v.pane.hover_preview.message.is_none(),
                "{:?}",
                v.pane.hover_preview.message
            );
            let text = v
                .pane
                .hover_preview
                .content
                .as_ref()
                .expect("rendered positive control")
                .read(cx);
            assert!(
                text.list_state().logical_scroll_top().item_ix > 20,
                "heading landing"
            );
            assert_eq!(
                (v.pane.current_rel.clone(), v.pane.navigation.history.len()),
                original
            );
        });
        assert!(visual.debug_bounds("note-hover-preview").is_some());
        reader.update_in(visual, |v, _, cx| {
            let key = v.pane.hover_preview.source.clone().unwrap();
            v.leave_hover(&key, cx);
            v.pane.hover_preview.over_preview = true;
        });
        visual.executor().advance_clock(Duration::from_millis(250));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert!(v.pane.hover_preview.visible, "moving into preview keeps it")
        });
        reader.update_in(visual, |v, window, cx| v.dismiss(window, cx));
        visual.run_until_parked();
        assert!(visual.debug_bounds("note-hover-preview").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn stale_delay_and_missing_heading_never_show_wrong_note(cx: &mut gpui::TestAppContext) {
        let (reader, visual, root) = fixture(cx);
        reader.update_in(visual, |v, window, cx| {
            v.hover_note(
                "old".into(),
                Target {
                    path: "Start.md".into(),
                    heading: None,
                },
                point(px(600.), px(200.)),
                window,
                cx,
            );
            v.hover_note(
                "new".into(),
                Target {
                    path: "sub/Target.md".into(),
                    heading: Some("Missing".into()),
                },
                point(px(600.), px(200.)),
                window,
                cx,
            );
        });
        visual.executor().advance_clock(Duration::from_millis(400));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            assert_eq!(v.pane.hover_preview.source.as_deref(), Some("new"));
            assert!(v.pane.hover_preview.content.is_none());
            assert!(v.pane.hover_preview.message.is_some());
        });
        reader.update_in(visual, |v, _, cx| {
            v.clear_hover(cx);
        });
        visual.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }
    /// #773: a delayed preview started for one pane never opens, loads or
    /// lands in another. The pane identity is checked before any mutation.
    #[gpui::test]
    fn pane773_delayed_preview_for_another_pane_changes_nothing(cx: &mut gpui::TestAppContext) {
        for reopen in [false, true] {
            let (reader, visual, root) = fixture(cx);
            reader.update_in(visual, |v, window, cx| {
                v.hover_note(
                    "link".into(),
                    Target {
                        path: "sub/Target.md".into(),
                        heading: Some("Landing".into()),
                    },
                    point(px(600.), px(200.)),
                    window,
                    cx,
                );
                if reopen {
                    v.pane.reopen_as_new_pane();
                }
            });
            visual.executor().advance_clock(Duration::from_millis(400));
            visual.run_until_parked();
            reader.read_with(visual, |v, _| {
                let h = &v.pane.hover_preview;
                if reopen {
                    assert!(!h.visible && !h.loading, "nothing opened in the other pane");
                    assert!(h.content.is_none() && h.message.is_none());
                } else {
                    assert!(h.visible, "positive control: the same pane shows it");
                    assert!(h.content.is_some());
                }
            });
            reader.update_in(visual, |v, _, cx| v.clear_hover(cx));
            visual.run_until_parked();
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[gpui::test]
    fn inline_hover_uses_exact_geometry_and_reports_leave(cx: &mut gpui::TestAppContext) {
        struct Harness {
            text: Entity<TextViewState>,
            calls: Arc<std::sync::Mutex<Vec<bool>>>,
        }
        impl Render for Harness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let calls = self.calls.clone();
                div()
                    .size_full()
                    .child(TextView::new(&self.text).w_full().on_link_hover(
                        move |url, active, _, _, _| {
                            assert_eq!(url.as_ref(), "okilum://open/Target.md");
                            calls.lock().unwrap().push(active);
                        },
                    ))
            }
        }
        cx.update(crate::test_init);
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = calls.clone();
        let (_, visual) = cx.add_window_view(|_, cx| Harness {
            text: cx.new(|cx| TextViewState::markdown("[Preview](okilum://open/Target.md)", cx)),
            calls,
        });
        visual.run_until_parked();
        visual.simulate_mouse_move(point(px(12.), px(12.)), None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert!(
            observed.lock().unwrap().contains(&true),
            "internal link positive control"
        );
        visual.simulate_mouse_move(point(px(500.), px(12.)), None, gpui::Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            observed.lock().unwrap().last(),
            Some(&false),
            "blank line area is not a link"
        );
    }
}
