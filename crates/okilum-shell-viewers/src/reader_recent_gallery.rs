//! Bounded, selection-independent Recent previews. Inventory remains caller-owned.
use crate::prelude::*;
use okilum_shell_kit::draft_types::DISCARD_LABEL;
use okilum_shell_kit::quick_open::NavEntry;
use okilum_shell_text::reader_document::checked_path;

mod thumb_code;
mod thumb_markdown;
use okilum_shell_kit::reader_recent_selection as selection;
use okilum_shell_kit::recent_hover::{self, Body, Hovered, Preview as HoverPreview, BODY_SIZE};
use std::collections::HashMap;

const MAX_CARDS: usize = 40;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Held preview publication: root, relative path and its release and resume signals.
#[cfg(any(test, feature = "test-support"))]
type PreviewPublicationHold = (
    PathBuf,
    String,
    futures::channel::oneshot::Sender<()>,
    futures::channel::oneshot::Receiver<()>,
);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PREVIEW_PUBLICATION_HOLD: std::cell::RefCell<Option<PreviewPublicationHold>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
async fn hold_preview_publication(root: &Path, relative: &str) {
    let hold = PREVIEW_PUBLICATION_HOLD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|(r, p, _, _)| r == root && p == relative)
        {
            slot.take()
        } else {
            None
        }
    });
    if let Some((_, _, reached, release)) = hold {
        let _ = reached.send(());
        let _ = release.await;
    }
}

#[cfg(feature = "test-support")]
pub fn hold_next_preview_publication(
    root: PathBuf,
    relative: String,
    reached: futures::channel::oneshot::Sender<()>,
    release: futures::channel::oneshot::Receiver<()>,
) {
    PREVIEW_PUBLICATION_HOLD.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some((root, relative, reached, release));
    });
}

/// Never resolve a card by its display name, index, or a suffix match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFile {
    pub root: PathBuf,
    pub relative: String,
}
impl EventEmitter<OpenFile> for Gallery {}

pub struct DiscardDraft(pub PathBuf);
impl EventEmitter<DiscardDraft> for Gallery {}

fn draft_menu(row: Stateful<Div>, entry: &NavEntry, cx: &Context<Gallery>) -> AnyElement {
    if !entry.unsaved {
        return row.into_any_element();
    }
    let file = PathBuf::from(&entry.path);
    let gallery = cx.weak_entity();
    row.context_menu(move |menu, _, _| {
        let file = file.clone();
        let gallery = gallery.clone();
        menu.item(
            gpui_component::menu::PopupMenuItem::new(DISCARD_LABEL).on_click(move |_, _, cx| {
                let _ = gallery.update(cx, |_, cx| cx.emit(DiscardDraft(file.clone())));
            }),
        )
    })
    .into_any_element()
}

#[derive(Clone)]
pub enum Preview {
    Loading,
    Image(Arc<RenderImage>),
    Markdown(thumb_markdown::Prepared),
    Code(thumb_code::Prepared),
    Unavailable(String),
}

/// All cache data is derived and bounded to the current inventory. Keep the Gallery
/// entity while its overlay is hidden to reuse previews across openings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    canonical: PathBuf,
    size: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}
impl Revision {
    fn read(root: &Path, relative: &str) -> anyhow::Result<Self> {
        let canonical = checked_path(root, relative)?;
        let meta = std::fs::metadata(&canonical)?;
        anyhow::ensure!(meta.is_file(), "Not a regular file");
        Ok(Self {
            canonical,
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}
#[derive(Clone)]
struct Cached {
    revision: Revision,
    preview: Preview,
}

#[derive(PartialEq, Eq)]
enum PresentationKey {
    Markdown(thumb_markdown::Key),
    Code(thumb_code::Key),
}

struct Work {
    generation: u64,
    jobs: Vec<(String, (PathBuf, String), Option<Cached>)>,
}

pub fn columns(viewport: f32) -> usize {
    (((viewport.min(800.) - 32. + 12.) / 252.).floor() as usize).max(1)
}
pub fn arrow_delta(key: &str, columns: usize) -> Option<isize> {
    match key {
        "left" => Some(-1),
        "right" => Some(1),
        "up" => Some(-(columns.max(1) as isize)),
        "down" => Some(columns.max(1) as isize),
        _ => None,
    }
}

/// GPUI dispatches a bound Input action before low-level key capture. Capture
/// those actions on the overlay so the search caret cannot consume card arrows.
pub fn capture_arrow<A: gpui::Action>(
    gallery: Entity<Gallery>,
    key: &'static str,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        let columns = if reader_ui_state::recent_previews(cx) {
            columns(f32::from(window.viewport_size().width))
        } else {
            1
        };
        let delta = arrow_delta(key, columns).expect("registered gallery arrow");
        gallery.update(cx, |view, cx| {
            if !view.suspended {
                view.step(delta, cx);
            }
        });
        cx.stop_propagation();
    }
}

pub struct Gallery {
    root: PathBuf,
    entries: Vec<NavEntry>,
    previews: Vec<Preview>,
    cache: HashMap<String, Cached>,
    presentation_keys: HashMap<String, (PresentationKey, u64)>,
    layout_epoch: u64,
    query: String,
    selected: Option<String>,
    scroll: ScrollHandle,
    generation: u64,
    theme_revision: u64,
    previews_requested: bool,
    hovered: Entity<Hovered>,
    suspended: bool,
    requests: async_channel::Sender<Work>,
    pending: async_channel::Receiver<Work>,
    #[cfg(any(test, feature = "test-support"))]
    arrow_steps: usize,
    _task: Task<()>,
}
impl Gallery {
    /// Reuse the existing scoped Recent inventory, including its labels and ages.
    /// One worker decodes one card at a time; dropping the gallery cancels the queue.
    pub fn new(root: PathBuf, entries: Vec<NavEntry>, cx: &mut Context<Self>) -> Self {
        let (requests, pending) = async_channel::bounded(1);
        let task = Self::worker(root.clone(), pending.clone(), cx);
        let hovered = cx.new(|_| Hovered::default());
        let mut this = Self {
            root,
            selected: None,
            scroll: ScrollHandle::new(),
            previews: Vec::new(),
            entries: Vec::new(),
            cache: HashMap::new(),
            presentation_keys: HashMap::new(),
            layout_epoch: 0,
            query: String::new(),
            generation: 0,
            theme_revision: 0,
            previews_requested: false,
            hovered,
            suspended: false,
            requests,
            pending,
            #[cfg(any(test, feature = "test-support"))]
            arrow_steps: 0,
            _task: task,
        };
        this.refresh(entries, &[], cx);
        this
    }

    pub fn needs_preview_refresh(&self, cx: &App) -> bool {
        self.previews_requested != reader_ui_state::recent_previews(cx)
    }

    /// Call after watcher/inventory changes and whenever the overlay is reopened.
    /// Renames must map verified old-inventory paths to final new-inventory paths,
    /// never guessed from labels. Caller composes consecutive rename events.
    /// Absence of such evidence is deletion + addition, consistent with path identity.
    pub fn refresh(
        &mut self,
        entries: Vec<NavEntry>,
        renames: &[(String, String)],
        cx: &mut Context<Self>,
    ) {
        self.suspended = false;
        self.hovered.update(cx, |hovered, cx| {
            hovered.clear();
            cx.notify();
        });
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let old_visible: Vec<_> = self
            .visible()
            .into_iter()
            .map(|i| self.entries[i].path.clone())
            .collect();
        let mut seen = std::collections::HashSet::new();
        self.entries = entries
            .into_iter()
            .filter(|entry| !entry.folder && seen.insert(entry.path.clone()))
            .take(MAX_CARDS)
            .collect();
        let visible: Vec<_> = self
            .visible()
            .into_iter()
            .map(|i| self.entries[i].path.clone())
            .collect();
        self.selected =
            selection::reconcile(self.selected.as_deref(), &old_visible, &visible, renames);
        self.cache
            .retain(|path, _| self.entries.iter().any(|entry| &entry.path == path));
        self.presentation_keys
            .retain(|path, _| self.entries.iter().any(|entry| &entry.path == path));
        // No stale image is presented as current while background revision checks run.
        self.previews = self.entries.iter().map(|_| Preview::Loading).collect();
        while self.pending.try_recv().is_ok() {}
        self.previews_requested = reader_ui_state::recent_previews(cx);
        let jobs: Vec<_> = self
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.path.clone(),
                    locate(&self.root, entry),
                    self.cache.get(&entry.path).cloned(),
                )
            })
            .collect();
        // Bounded previews for preview cards and compact hover cards (#3794).
        // A single long-lived worker and a one-request mailbox coalesce refreshes.
        let _ = self.requests.try_send(Work { generation, jobs });
        cx.notify();
    }

    /// Explicit recovery uses the last accepted scoped inventory. Refresh verifies
    /// revisions off-thread before reusing any image, and invalidates older jobs.
    /// Coalesce with remaining loading cards so Retry cannot strand their queue.
    pub fn retry(&mut self, relative: &str, cx: &mut Context<Self>) {
        if self.suspended {
            return;
        }
        let Some(index) = self.entries.iter().position(|entry| entry.path == relative) else {
            return;
        };
        if !matches!(self.previews[index], Preview::Unavailable(_)) {
            return;
        }
        self.cache.remove(relative);
        self.presentation_keys.remove(relative);
        self.refresh(self.entries.clone(), &[], cx);
    }

    fn worker(
        _root: PathBuf,
        pending: async_channel::Receiver<Work>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Ok(Work { generation, jobs }) = pending.recv().await {
                for (relative, (source_root, source_relative), cached) in jobs {
                    if !this
                        .update(cx, |this, _| this.generation == generation)
                        .unwrap_or(false)
                    {
                        break;
                    }
                    let result = cx
                        .background_executor()
                        .spawn(async move { load_cached(&source_root, &source_relative, cached) })
                        .await;
                    #[cfg(any(test, feature = "test-support"))]
                    hold_preview_publication(&_root, &relative).await;
                    let applied = this.update(cx, |this, cx| {
                        if this.generation != generation {
                            return false;
                        }
                        let Some(index) =
                            this.entries.iter().position(|entry| entry.path == relative)
                        else {
                            return false;
                        };
                        match result {
                            Ok(cached) => {
                                this.previews[index] = cached.preview.clone();
                                this.cache.insert(relative, cached);
                            }
                            Err(error) => {
                                this.cache.remove(&relative);
                                this.previews[index] =
                                    Preview::Unavailable(format!("Preview unavailable: {error}"));
                            }
                        }
                        cx.notify();
                        true
                    });
                    if !matches!(applied, Ok(true)) {
                        break;
                    }
                }
            }
        })
    }

    /// Parent calls on theme/font configuration changes. Source caches survive;
    /// adapter layout keys incorporate the new theme revision and current fonts.
    pub fn appearance_changed(&mut self, cx: &mut Context<Self>) {
        self.theme_revision = self.theme_revision.wrapping_add(1);
        cx.notify();
    }

    /// Closing retains derived previews but stops queued/obsolete source work.
    pub fn suspend(&mut self, cx: &mut Context<Self>) {
        self.suspended = true;
        self.generation = self.generation.wrapping_add(1);
        while self.pending.try_recv().is_ok() {}
        cx.notify();
    }

    pub fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query;
        let visible = self.visible();
        if !visible
            .iter()
            .any(|&i| Some(&self.entries[i].path) == self.selected.as_ref())
        {
            self.selected = visible.first().map(|&i| self.entries[i].path.clone());
        }
        if let Some(index) = visible
            .iter()
            .position(|&i| Some(&self.entries[i].path) == self.selected.as_ref())
        {
            self.scroll.scroll_to_item(index);
        }
        cx.notify();
    }
    #[cfg_attr(not(test), allow(dead_code, reason = "exercised only by tests"))]
    pub fn selected_path(&self) -> Option<&str> {
        self.selected.as_deref()
    }
    fn visible(&self) -> Vec<usize> {
        let query = self.query.to_lowercase();
        let mut drafts = Vec::new();
        let mut files = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            if entry.path.to_lowercase().contains(&query)
                || entry.label.to_lowercase().contains(&query)
            {
                if entry.unsaved {
                    drafts.push(index);
                } else {
                    files.push(index);
                }
            }
        }
        drafts.extend(files);
        drafts
    }
    /// Caller maps arrows using the current viewport's number of card columns.
    pub fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.arrow_steps += 1;
        }
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let current = visible
            .iter()
            .position(|&i| Some(&self.entries[i].path) == self.selected.as_ref())
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(visible.len() as isize) as usize;
        self.selected = Some(self.entries[visible[next]].path.clone());
        self.scroll.scroll_to_item(next);
        cx.notify();
    }
    pub fn accept(&self, cx: &mut Context<Self>) {
        if let Some(relative) = self.selected.as_ref().filter(|path| {
            self.visible()
                .into_iter()
                .any(|i| &self.entries[i].path == *path)
        }) {
            cx.emit(OpenFile {
                root: self.root.clone(),
                relative: relative.clone(),
            });
        }
    }
}
#[cfg(feature = "test-support")]
impl Gallery {
    pub fn preview(&self, index: usize) -> &Preview {
        &self.previews[index]
    }

    pub fn presentation_epoch(&self, relative: &str) -> Option<u64> {
        self.presentation_keys
            .get(relative)
            .map(|(_, epoch)| *epoch)
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn visible_paths(&self) -> Vec<&str> {
        self.visible()
            .into_iter()
            .map(|index| self.entries[index].path.as_str())
            .collect()
    }

    pub fn arrow_steps(&self) -> usize {
        self.arrow_steps
    }

    pub fn suspended(&self) -> bool {
        self.suspended
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn cached_revision(&self, relative: &str) -> Option<&Revision> {
        self.cache.get(relative).map(|cached| &cached.revision)
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let max_height = (f32::from(window.viewport_size().height) - 224.).clamp(80., 640.);
        let palette = brand::palette(cx);
        let visible = self.visible();
        let show_previews = reader_ui_state::recent_previews(cx);
        let thumb_w = if show_previews { 224 } else { BODY_SIZE.0 };
        for &index in &visible {
            let key = match &self.previews[index] {
                Preview::Markdown(prepared) => Some(PresentationKey::Markdown(prepared.key(
                    thumb_w,
                    self.theme_revision,
                    cx,
                ))),
                Preview::Code(prepared) => Some(PresentationKey::Code(prepared.key(
                    thumb_w,
                    self.theme_revision,
                    cx,
                ))),
                _ => None,
            };
            if let Some(key) = key {
                let path = &self.entries[index].path;
                if !self
                    .presentation_keys
                    .get(path)
                    .is_some_and(|(old, _)| *old == key)
                {
                    self.layout_epoch = self.layout_epoch.wrapping_add(1);
                    self.presentation_keys
                        .insert(path.clone(), (key, self.layout_epoch));
                }
            }
        }
        let (drafts, files): (Vec<usize>, Vec<usize>) = visible
            .iter()
            .copied()
            .partition(|&index| self.entries[index].unsaved);
        let section_heading = |selector: &'static str, label: &'static str| {
            div()
                .debug_selector(move || selector.into())
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_muted)
                .child(label)
        };
        let body: AnyElement = if !show_previews {
            let gallery_root = self.root.clone();
            let hovered = self.hovered.clone();
            let gallery = cx.weak_entity();
            let hover_body: Body = Rc::new(move |path, _, cx| {
                let Some(gallery) = gallery.upgrade() else {
                    return HoverPreview::Loading;
                };
                let view = gallery.read(cx);
                let Some(index) = view.entries.iter().position(|entry| entry.path == path) else {
                    return HoverPreview::Loading;
                };
                let key = view
                    .presentation_keys
                    .get(path)
                    .map_or(index as u64, |(_, key)| *key);
                hover_preview(&view.previews[index].clone(), key, cx)
            });
            let render_row = |index: usize| {
                let entry = &self.entries[index];
                let relative = entry.path.clone();
                let folder = folder_line(entry, cx);
                let vault = entry
                    .vault_root
                    .as_ref()
                    .map(|root| crate::hooks::vault_name(root, cx))
                    .unwrap_or_else(|| crate::hooks::vault_name(&gallery_root, cx));
                let row = h_flex()
                    .id(("recent-gallery-row", index))
                    .debug_selector(move || format!("recent-gallery-row-{index}"))
                    .relative()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(self.selected.as_ref() == Some(&entry.path), |row| {
                        row.bg(palette.selected)
                    })
                    .hover(|row| row.bg(palette.selected))
                    .child(
                        okilum_shell_kit::file_glyph::for_path(&entry.path)
                            .small()
                            .text_color(palette.text_muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .truncate()
                            .child(entry.label.clone()),
                    )
                    .when(entry.unsaved, |row| {
                        row.child(
                            div()
                                .debug_selector(move || format!("recent-gallery-unsaved-{index}"))
                                .flex_none()
                                .px_1()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(palette.border)
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child("Draft"),
                        )
                    })
                    .child(
                        div()
                            .max_w(px(260.))
                            .text_xs()
                            .text_color(palette.text_muted)
                            .truncate()
                            .child(folder),
                    )
                    .when_some(entry.age.clone(), |row, age| {
                        row.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(palette.text_muted)
                                .child(age),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this
                            .visible()
                            .into_iter()
                            .any(|i| this.entries[i].path == relative)
                        {
                            this.selected = Some(relative.clone());
                            this.accept(cx);
                        }
                    }));
                let row = recent_hover::cached_row(
                    row,
                    entry.clone(),
                    vault.into(),
                    hovered.clone(),
                    hover_body.clone(),
                    cx,
                );
                draft_menu(row, entry, cx)
            };
            let mut list = v_flex()
                .id("recent-gallery-list")
                .debug_selector(|| "recent-gallery-list".into())
                .gap_1()
                .max_h(px(max_height))
                .overflow_y_scroll()
                .track_scroll(&self.scroll);
            if !drafts.is_empty() {
                list = list
                    .child(section_heading("recent-gallery-section-drafts", "Drafts"))
                    .children(drafts.iter().copied().map(render_row));
            }
            if !files.is_empty() {
                if !drafts.is_empty() {
                    list = list.child(
                        section_heading("recent-gallery-section-files", "Opened files").pt_2(),
                    );
                }
                list = list.children(files.iter().copied().map(render_row));
            }
            list.into_any_element()
        } else {
            let mut render_card = |index: usize| {
                let entry = &self.entries[index];
                let relative = entry.path.clone();
                let preview = match &self.previews[index] {
                    Preview::Loading => div().child("Loading preview…").into_any_element(),
                    Preview::Unavailable(reason) => {
                        let retry_path = relative.clone();
                        v_flex()
                            .gap_2()
                            .child(div().text_xs().child(reason.clone()))
                            .child(
                                Button::new(("recent-preview-retry", index))
                                    .small()
                                    .label("Retry preview")
                                    .debug_selector(move || format!("recent-preview-retry-{index}"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.retry(&retry_path, cx);
                                    })),
                            )
                            .into_any_element()
                    }
                    // Images have no presentation key; they never use it.
                    ready => {
                        let key = self
                            .presentation_keys
                            .get(&entry.path)
                            .map_or(0, |key| key.1);
                        thumbnail(ready, key, (224, 144), cx)
                    }
                };
                v_flex()
                    .id(("recent-gallery-card", index))
                    .debug_selector(move || format!("recent-gallery-card-{index}"))
                    .w(px(240.))
                    .p_2()
                    .gap_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(self.selected.as_ref() == Some(&entry.path), |card| {
                        card.bg(palette.selected)
                    })
                    .hover(|card| card.bg(palette.selected))
                    .child(div().debug_selector(move || format!("recent-gallery-preview-{index}"))
                        .w_full().h(px(144.)).overflow_hidden().child(preview))
                    .when(matches!(&self.previews[index], Preview::Markdown(prepared) if prepared.partial), |card| {
                        card.child(div().text_xs().text_color(palette.text_muted).child("Partial preview"))
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(okilum_shell_kit::file_glyph::for_path(&entry.path).small().text_color(palette.text_muted))
                            .child(div().flex_1().min_w_0().text_sm().truncate().child(entry.label.clone()))
                            .when(entry.unsaved, |row| {
                                row.child(
                                    div()
                                        .debug_selector(move || format!("recent-gallery-unsaved-{index}"))
                                        .flex_none()
                                        .px_1()
                                        .rounded(px(4.))
                                        .border_1()
                                        .border_color(palette.border)
                                        .text_xs()
                                        .text_color(palette.text_muted)
                                        .child("Draft"),
                                )
                            }),
                    )
                    .child(div().text_xs().truncate().child(folder_line(entry, cx)))
                    .when_some(entry.age.clone(), |card, age| {
                        card.child(div().text_xs().child(age))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this
                            .visible()
                            .into_iter()
                            .any(|i| this.entries[i].path == relative)
                        {
                            this.selected = Some(relative.clone());
                            this.accept(cx);
                        }
                    }))
                    .map(|card| draft_menu(card, entry, cx))
            };
            let mut grid = v_flex()
                .id("recent-gallery-grid")
                .gap_3()
                .max_h(px(max_height))
                .overflow_y_scroll()
                .track_scroll(&self.scroll);
            if !drafts.is_empty() {
                grid = grid
                    .child(section_heading("recent-gallery-section-drafts", "Drafts"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_3()
                            .children(drafts.iter().copied().map(&mut render_card)),
                    );
            }
            if !files.is_empty() {
                if !drafts.is_empty() {
                    grid = grid.child(section_heading(
                        "recent-gallery-section-files",
                        "Opened files",
                    ));
                }
                grid = grid.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .children(files.iter().copied().map(&mut render_card)),
                );
            }
            grid.into_any_element()
        };
        v_flex()
            .id("recent-gallery")
            .gap_3()
            .p_4()
            .bg(palette.surface)
            .text_color(palette.text)
            .when(self.entries.is_empty() || visible.is_empty(), |view| {
                view.child("No recent files match this search.")
            })
            .child(body)
    }
}

/// Check vault cards against their owning vault even when listed by absolute path.
/// The enclosing folder is the root for drafts and standalone files (#1528).
fn locate(root: &Path, entry: &NavEntry) -> (PathBuf, String) {
    let file = Path::new(&entry.path);
    if let Some(root) = &entry.vault_root {
        let relative = file.strip_prefix(root).unwrap_or(file);
        return (root.clone(), relative.to_string_lossy().into_owned());
    }
    match (file.is_absolute(), file.parent(), file.file_name()) {
        (true, Some(parent), Some(name)) => {
            (parent.to_path_buf(), name.to_string_lossy().into_owned())
        }
        _ => (root.to_path_buf(), entry.path.clone()),
    }
}

/// The card's folder line: the vault-relative path, or for an absolute path
/// its folder with the home folder shortened to «~».
fn folder_line(entry: &NavEntry, cx: &App) -> String {
    let file = Path::new(&entry.path);
    if entry.unsaved {
        return "Unsaved draft".into();
    }
    if !file.is_absolute() {
        return entry.path.clone();
    }
    if let Some(location) = &entry.location {
        return location.clone();
    }
    let parent = file.parent().unwrap_or(file);
    match crate::hooks::home_directory(cx)
        .and_then(|home| parent.strip_prefix(home).ok().map(Path::to_path_buf))
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => parent.display().to_string(),
    }
}

pub fn hover_preview(preview: &Preview, key: u64, cx: &mut App) -> HoverPreview {
    let source = match preview {
        Preview::Loading => return HoverPreview::Loading,
        Preview::Unavailable(reason) => return HoverPreview::Unavailable(reason.clone().into()),
        Preview::Code(_) => return HoverPreview::Unavailable("Text file".into()),
        Preview::Markdown(md) => md.source_url.clone(),
        Preview::Image(_) => None,
    };
    HoverPreview::Ready(thumbnail(preview, key, BODY_SIZE, cx), source)
}

/// Native thumbnail of a loaded preview; empty while loading or unavailable.
fn thumbnail(preview: &Preview, key: u64, size: (u32, u32), cx: &mut App) -> AnyElement {
    match preview {
        Preview::Image(image) => img(image.clone())
            .size_full()
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        Preview::Code(code) => {
            thumb_code::render(("recent-code-thumbnail", key), code, size.0, size.1, cx)
        }
        Preview::Markdown(md) => {
            thumb_markdown::render(("recent-markdown-thumbnail", key), md, size.0, size.1, cx)
        }
        Preview::Loading | Preview::Unavailable(_) => div().into_any_element(),
    }
}

/// One bounded read within `root`; outside-vault symlinks are refused (#3751).
pub fn load(root: &Path, relative: &str) -> anyhow::Result<Preview> {
    Ok(load_cached(root, relative, None)?.preview)
}

fn load_cached(root: &Path, relative: &str, cached: Option<Cached>) -> anyhow::Result<Cached> {
    let before = Revision::read(root, relative)?;
    if let Some(cached) = cached.filter(|cached| cached.revision == before) {
        anyhow::ensure!(
            before == Revision::read(root, relative)?,
            "File changed while checking preview"
        );
        return Ok(cached);
    }
    let path = &before.canonical;
    let extension = Path::new(relative)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let preview = if matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    ) {
        anyhow::ensure!(before.size <= MAX_BYTES, "Image exceeds preview size limit");
        let mut decoder = image::ImageReader::open(path)?.with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(64 * 1024 * 1024);
        decoder.limits(limits);
        use image::ImageDecoder as _;
        let mut decoder = decoder.into_decoder()?;
        let orientation = decoder.orientation()?;
        let mut decoded = image::DynamicImage::from_decoder(decoder)?;
        decoded.apply_orientation(orientation);
        let mut image = decoded.thumbnail(480, 288).into_rgba8();
        // GPUI RenderImage frames use BGRA, while the canonical image remains RGBA.
        for pixel in image.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Preview::Image(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
    } else if let Some(poster) = reader_media::preview_frame(root, relative) {
        Preview::Image(poster?)
    } else if extension == "md" {
        Preview::Markdown(thumb_markdown::load(root, relative)?)
    } else if reader_code_file::eligible(relative) || matches!(extension.as_str(), "txt" | "log") {
        Preview::Code(thumb_code::load(root, relative)?)
    } else {
        Preview::Unavailable("No preview for this file type".into())
    };
    anyhow::ensure!(
        before == Revision::read(root, relative)?,
        "File changed while loading preview"
    );
    Ok(Cached {
        revision: before,
        preview,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_kit::reader_recent_order::outside_row as external_entry;
    #[test]
    fn arrows_follow_actual_gallery_columns_without_capturing_text() {
        assert_eq!((columns(1600.), columns(600.), columns(300.)), (3, 2, 1));
        assert_eq!(arrow_delta("down", columns(600.)), Some(2));
        assert_eq!(arrow_delta("up", columns(300.)), Some(-1));
        assert_eq!(arrow_delta("left", 3), Some(-1));
        assert_eq!(arrow_delta("a", 3), None);
    }
    #[gpui::test]
    fn retry_recovers_replaced_unreadable_image_without_changing_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(crate::test_init);
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("broken.png");
        std::fs::write(&path, b"invalid image").unwrap();
        let entries = vec![NavEntry {
            vault_root: None,
            path: "broken.png".into(),
            label: "broken".into(),
            location: None,
            ..Default::default()
        }];
        let gallery = cx.new(|cx| Gallery::new(fixture.path().into(), entries, cx));
        cx.run_until_parked();
        gallery.read_with(cx, |view, _| {
            assert!(
                matches!(view.previews[0], Preview::Unavailable(_)),
                "positive control: real decoder rejected invalid bytes"
            );
            assert_eq!(view.selected_path(), Some("broken.png"));
        });
        let replacement = fixture.path().join("replacement.png");
        image::RgbaImage::from_pixel(20, 20, image::Rgba([7, 8, 9, 255]))
            .save(&replacement)
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        gallery.update(cx, |view, cx| view.retry("broken.png", cx));
        cx.run_until_parked();
        gallery.read_with(cx, |view, _| {
            let Preview::Image(image) = &view.previews[0] else {
                panic!("Retry must decode the replacement")
            };
            assert_eq!(&image.as_bytes(0).unwrap()[..4], &[9, 8, 7, 255]);
            assert_eq!(view.selected_path(), Some("broken.png"));
        });
        gallery.update(cx, |view, cx| {
            view.previews[0] = Preview::Unavailable("fixture failure after recovery".into());
            view.suspend(cx);
            let generation = view.generation;
            view.retry("broken.png", cx);
            assert_eq!(view.generation, generation, "closed galleries reject Retry");
        });
    }

    #[test]
    fn cache_reuses_image_and_invalidates_same_path_replacement() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("image.png");
        image::RgbaImage::from_pixel(20, 20, image::Rgba([1, 2, 3, 255]))
            .save(&path)
            .unwrap();
        let first = load_cached(fixture.path(), "image.png", None).unwrap();
        let second = load_cached(fixture.path(), "image.png", Some(first.clone())).unwrap();
        let (Preview::Image(a), Preview::Image(b)) = (&first.preview, &second.preview) else {
            panic!()
        };
        assert!(
            Arc::ptr_eq(a, b),
            "positive control: unchanged image reused its decoded frame"
        );
        assert_eq!(&a.as_bytes(0).unwrap()[..4], &[3, 2, 1, 255]);
        let replacement = fixture.path().join("replacement.png");
        image::RgbaImage::from_pixel(20, 20, image::Rgba([4, 5, 6, 255]))
            .save(&replacement)
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        let third = load_cached(fixture.path(), "image.png", Some(second)).unwrap();
        assert_ne!(first.revision, third.revision);
        let Preview::Image(c) = &third.preview else {
            panic!()
        };
        assert!(
            !Arc::ptr_eq(a, c),
            "replacement must not reuse the old bitmap"
        );
        std::fs::remove_file(path).unwrap();
        assert!(load_cached(fixture.path(), "image.png", Some(third)).is_err());
    }

    #[test]
    fn real_image_is_bounded_and_duplicate_names_keep_exact_identity() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join("nested")).unwrap();
        image::RgbaImage::new(960, 576)
            .save(fixture.path().join("image.png"))
            .unwrap();
        let Preview::Image(thumbnail) = load(fixture.path(), "image.png").unwrap() else {
            panic!("real image must produce a bitmap")
        };
        assert_eq!(thumbnail.size(0).width.0, 480);
        assert_eq!(thumbnail.size(0).height.0, 288);
        std::fs::write(fixture.path().join("note.txt"), "root text").unwrap();
        std::fs::write(fixture.path().join("nested/note.txt"), "nested text").unwrap();
        let root = load_cached(fixture.path(), "note.txt", None).unwrap();
        let nested = load_cached(fixture.path(), "nested/note.txt", None).unwrap();
        assert!(matches!(root.preview, Preview::Code(_)));
        assert!(matches!(nested.preview, Preview::Code(_)));
        assert_eq!(
            root.revision.canonical,
            fixture.path().join("note.txt").canonicalize().unwrap()
        );
        assert_eq!(
            nested.revision.canonical,
            fixture
                .path()
                .join("nested/note.txt")
                .canonicalize()
                .unwrap()
        );
        assert_ne!(root.revision, nested.revision);
        assert!(load(fixture.path(), "missing.md").is_err());
        assert!(load(fixture.path(), "../outside.md").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn cross_vault_preview_cannot_follow_an_outside_parent() {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(fixture.path().join("note.md"), "# Outside").unwrap();
        std::os::unix::fs::symlink(fixture.path(), vault.join("linked")).unwrap();
        let entry = external_entry(
            vault.join("linked/note.md").to_str().unwrap(),
            None,
            false,
            None,
            None,
            Some(vault),
        );
        let (root, relative) = locate(fixture.path(), &entry);
        assert!(matches!(
            load(fixture.path(), "note.md"),
            Ok(Preview::Markdown(_))
        ));
        assert!(
            matches!(load(&root, &relative), Err(error) if error.to_string() == okilum_core::note_symlink::OUTSIDE_UNAVAILABLE)
        );
    }
}
