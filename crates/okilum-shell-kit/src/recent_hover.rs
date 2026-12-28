//! Cursor-anchored preview shared by note and file lists. The caller supplies
//! prepared content; neither placement nor painting reads from disk.
use crate::wrapped_label::wrapped_label;
use crate::{prelude::*, quick_open::NavEntry};
use gpui::DismissEvent;
use gpui_base::ElementExt as _;
use gpui_component::{
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    IconName, ThemeStyled as _,
};
use std::hash::{DefaultHasher, Hash, Hasher};
use unicode_segmentation::UnicodeSegmentation as _;

const CARD_WIDTH: f32 = 340.;
const MARGIN: f32 = 8.;
const GAP: f32 = 10.;
const PADDING: f32 = 12.;
const CAPTION_SIZE: f32 = 11.;
const SHOW_DELAY: Duration = Duration::from_millis(150);
const PANEL_SHOW_DELAY: Duration = Duration::from_millis(350);
const PANEL_SCROLL_QUIET: Duration = Duration::from_millis(300);
/// Size of the preview body inside the card's bordered frame, in pixels.
pub const BODY_SIZE: (u32, u32) = (314, 132);
const LOADING: &str = "Loading preview…";

/// The preview body the caller has for one row.
pub enum Preview {
    Loading,
    /// Unreadable, outside the vault, or a type without a preview: the card
    /// shows the reason and only what the row already shows.
    Unavailable(SharedString),
    Ready(AnyElement, Option<SharedString>),
}

/// Renders the body for a vault-relative path; called only while its card shows.
pub type Body = Rc<dyn Fn(&str, &mut Window, &mut App) -> Preview>;

/// The Recent row under the pointer, one per open menu.
#[derive(Default)]
pub struct Hovered {
    path: Option<String>,
    delay: Option<Task<()>>,
    ready: bool,
}

impl Hovered {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Vault, optional nested folder, and the time of the last open.
pub fn meta(path: &str, vault: &str, age: Option<&str>) -> String {
    let location = path.rsplit_once('/').map_or_else(
        || vault.to_owned(),
        |(folder, _)| format!("{vault} · {folder}"),
    );
    match age {
        Some(age @ ("now" | "yesterday")) => format!("{location} · opened {age}"),
        Some(age) => format!("{location} · opened {age} ago"),
        None => location,
    }
}

pub fn file_entry(path: &str, label: String, history: &[(String, u64)]) -> NavEntry {
    let age = history
        .iter()
        .find(|(recent, at)| recent == path && *at > 0)
        .map(|(_, at)| reader_sidebar::age_label(*at, reader_sidebar::now()));
    NavEntry {
        path: path.into(),
        label,
        age,
        ..Default::default()
    }
}

/// The URL captured from the note's frontmatter during background preparation.
pub fn source_url(frontmatter: &str) -> Option<SharedString> {
    use okilum_core::properties::{parse, PropertyValue};
    let properties = parse(frontmatter).ok()?;
    ["source", "source_url", "url"].iter().find_map(|key| {
        properties
            .iter()
            .find_map(|property| match &property.value {
                PropertyValue::Url(value) if property.key == *key => {
                    let url = url::Url::parse(value).ok()?;
                    matches!(url.scheme(), "http" | "https").then(|| url.to_string().into())
                }
                _ => None,
            })
    })
}

/// A gallery/menu row whose bounded preview is already being prepared in a batch.
pub fn cached_row(
    row: Stateful<Div>,
    entry: NavEntry,
    vault: SharedString,
    hovered: Entity<Hovered>,
    body: Body,
    cx: &App,
) -> Stateful<Div> {
    let path = entry.path.clone();
    let state = hovered.read(cx);
    let shown = state.ready && state.path.as_ref() == Some(&path);
    let scroll = hovered.clone();
    let click = hovered.clone();
    row.on_hover(move |over, window, cx| {
        hovered.update(cx, |hovered, cx| {
            if *over {
                let timer = cx.background_executor().timer(SHOW_DELAY);
                hovered.path = Some(path.clone());
                hovered.ready = false;
                hovered.delay = Some(cx.spawn_in(window, async move |state, cx| {
                    timer.await;
                    let _ = state.update_in(cx, |state, window, _| {
                        state.ready = true;
                        window.refresh();
                    });
                }));
            } else if hovered.path.as_ref() == Some(&path) {
                hovered.clear();
            }
            window.refresh();
        });
    })
    .on_scroll(move |_, window, cx| {
        scroll.update(cx, |hovered, _| hovered.clear());
        window.refresh();
    })
    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
        click.update(cx, |hovered, _| hovered.clear());
        window.refresh();
    })
    .when(shown, |row| attach(row, entry, vault, body, None))
}

/// One vault-menu Recent row. The caller adds the click that opens the note.
pub fn item(
    entry: NavEntry,
    vault: SharedString,
    hovered: Entity<Hovered>,
    body: Body,
) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let path = &entry.path;
        let row = h_flex()
            .id(SharedString::from(format!("recent-row-{path}")))
            .debug_selector(|| format!("recent-row-{}", entry.path))
            .flex_1()
            .min_w_0()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(entry.label.clone()),
            )
            .children(entry.location.as_ref().map(|location| {
                div()
                    .max_w(px(146.))
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(location.clone())
            }));
        cached_row(
            row,
            entry.clone(),
            vault.clone(),
            hovered.clone(),
            body.clone(),
            cx,
        )
    })
    .icon(IconName::FileText)
}

fn attach(
    row: Stateful<Div>,
    entry: NavEntry,
    vault: SharedString,
    body: Body,
    panel_left: Option<Pixels>,
) -> Stateful<Div> {
    row.on_mouse_move(|_, window, _| window.refresh())
        .on_prepaint(move |bounds, window, cx| {
            if bounds
                .intersect(&window.content_mask().bounds)
                .contains(&window.mouse_position())
            {
                card(&entry, &vault, &body, bounds, panel_left, window, cx);
            }
        })
}

/// Place a cursor-anchored card beside the pointer and flip at viewport edges.
/// Shared by note lists (#3800) and Reader link cards (#3806).
pub fn place_cursor_card(
    pointer: Point<Pixels>,
    anchor: Bounds<Pixels>,
    card: Size<Pixels>,
    viewport: Size<Pixels>,
    margin: Pixels,
) -> Point<Pixels> {
    origin(pointer, anchor, card, viewport, margin)
}

/// Place the card below the row, or above when it would pass the bottom edge.
/// Using both row edges lets the pointer move anywhere within the row without
/// either obscuring it or making vertical placement jitter.
fn origin(
    pointer: Point<Pixels>,
    row: Bounds<Pixels>,
    card: Size<Pixels>,
    viewport: Size<Pixels>,
    margin: Pixels,
) -> Point<Pixels> {
    let right = pointer.x + px(GAP);
    let left = pointer.x - px(GAP) - card.width;
    let x = if right + card.width <= viewport.width - margin {
        right
    } else {
        left
    };
    let below = row.bottom() + px(GAP);
    let y = if below + card.height <= viewport.height - margin {
        below
    } else {
        row.top() - px(GAP) - card.height
    };
    point(
        x.clamp(margin, (viewport.width - margin - card.width).max(margin))
            .round(),
        y.round(),
    )
}

fn card(
    entry: &NavEntry,
    vault: &str,
    body: &Body,
    row: Bounds<Pixels>,
    panel_left: Option<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let viewport = window.viewport_size();
    let margin = window.client_inset().unwrap_or_default() + px(MARGIN);
    let width = px(CARD_WIDTH).min(viewport.width - margin * 2.);
    let beside = panel_left
        .map(|left| left - width - px(GAP))
        .filter(|left| *left >= margin);
    let above = row.top() - margin;
    let above_panel_row = panel_left.is_some() && beside.is_none();
    let height = if above_panel_row {
        above
    } else {
        (viewport.height - margin - row.bottom()).max(above)
    } - px(GAP);
    if width <= px(PADDING * 2.) || height < px(64.) {
        return;
    }
    let (preview, url) = match body(&entry.path, window, cx) {
        Preview::Ready(element, url) => (element, url),
        Preview::Loading => (
            placeholder(entry, LOADING.into(), "recent-hover-loading", cx),
            None,
        ),
        Preview::Unavailable(reason) => (
            placeholder(entry, reason, "recent-hover-unavailable", cx),
            None,
        ),
    };
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let url =
        url.map(|url| middle_ellipsis(&url, width - px(PADDING * 2.), px(CAPTION_SIZE), window));
    let mut frame = v_flex()
        .id("recent-hover-card")
        .debug_selector(|| "recent-hover-card".into())
        .w(width)
        .max_h(height)
        .overflow_hidden()
        .p(px(PADDING))
        .gap_2()
        .whitespace_normal()
        .popover_style(cx)
        .child(
            div()
                .debug_selector(|| "recent-hover-preview".into())
                .w_full()
                .h(px(BODY_SIZE.1 as f32 + 2.).min((height - px(76.)).max(px(0.))))
                .overflow_hidden()
                .rounded(theme.radius)
                .bg(theme.muted)
                .border_1()
                .border_color(theme.border)
                .child(preview),
        )
        .child(
            v_flex()
                .w_full()
                .gap_0p5()
                .child(
                    div()
                        .debug_selector(|| "recent-hover-title".into())
                        .w_full()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(wrapped_label("recent-title", entry.label.clone())),
                )
                .child(
                    div()
                        .w_full()
                        .text_xs()
                        .truncate()
                        .text_color(muted)
                        .child(meta(
                            entry
                                .external_vault_target()
                                .map_or(entry.path.as_str(), |(_, relative)| relative),
                            vault,
                            entry.age.as_deref(),
                        )),
                )
                .children(url.map(|url| {
                    div()
                        .w_full()
                        .text_size(px(CAPTION_SIZE))
                        .whitespace_nowrap()
                        .text_color(muted)
                        .child(url)
                })),
        )
        .into_any_element();
    let measured = frame.layout_as_root(
        size(AvailableSpace::Definite(width), AvailableSpace::MaxContent),
        window,
        cx,
    );
    let mut at = origin(window.mouse_position(), row, measured, viewport, margin);
    if let Some(left) = beside {
        at.x = left;
    } else if above_panel_row {
        at.y = (row.top() - px(GAP) - measured.height).max(margin);
    }
    window.defer_draw(frame, at, gpui_base::POPUP_PRIORITY + 1, None);
}

fn placeholder(
    entry: &NavEntry,
    reason: SharedString,
    selector: &'static str,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let kind = Path::new(&entry.path)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty() && ext.len() <= 12)
        .map_or_else(|| "FILE".to_owned(), str::to_uppercase);
    v_flex()
        .debug_selector(|| selector.into())
        .size_full()
        .justify_center()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(
            div()
                .px_2()
                .py_0p5()
                .rounded(theme.radius)
                .bg(theme.popover)
                .border_1()
                .border_color(theme.border)
                .font_weight(FontWeight::SEMIBOLD)
                .child(kind),
        )
        .child(div().max_w_full().px_2().truncate().child(reason))
        .into_any_element()
}

pub fn middle_ellipsis(url: &str, width: Pixels, font_size: Pixels, window: &Window) -> String {
    let style = window.text_style();
    let measure = |text: &str| {
        window
            .text_system()
            .shape_line(
                text.to_owned().into(),
                font_size,
                &[style.to_run(text.len())],
                None,
            )
            .width()
    };
    if measure(url) <= width {
        return url.to_owned();
    }
    let mut boundaries: Vec<_> = url.grapheme_indices(true).map(|(at, _)| at).collect();
    let count = boundaries.len();
    boundaries.push(url.len());
    let shorten = |keep: usize| {
        let left = boundaries[keep.div_ceil(2)];
        let right = boundaries[count - keep / 2];
        format!("{}…{}", &url[..left], &url[right..])
    };
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if measure(&shorten(middle)) <= width {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    shorten(low)
}

/// A list row's preview is loaded only after the pointer rests on the row.
#[derive(IntoElement)]
pub struct FileRow<T: Send + Sync + 'static> {
    row: Stateful<Div>,
    entry: NavEntry,
    root: PathBuf,
    vault_name: fn(&Path, &App) -> String,
    id: SharedString,
    load: Load<T>,
    preview: Option<Draw<T>>,
    context_menu: Option<FileRowMenu>,
    escape: Option<EscapePreview<T>>,
    panel: Option<(PanelHover, Pixels)>,
}

type Load<T> = fn(&Path, &str) -> Result<T, SharedString>;
type Draw<T> = fn(&T, u64, &mut App) -> Preview;
pub type FileRowMenu = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

struct FileHover<T> {
    task: Option<Task<()>>,
    result: Option<Result<Arc<T>, SharedString>>,
    open_menu: Option<WeakEntity<PopupMenu>>,
}

/// Lets the owning view dismiss its active result preview before handling Escape.
pub struct EscapePreview<T>(Rc<std::cell::RefCell<Option<WeakEntity<FileHover<T>>>>>);

/// Coordinates hover previews for a scrollable side panel.
#[derive(Clone, Default)]
pub struct PanelHover(Rc<std::cell::Cell<Option<std::time::Instant>>>);

impl PanelHover {
    pub fn scrolled<T: Send + Sync + 'static>(
        &self,
        active: &EscapePreview<T>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.set(Some(cx.background_executor().now()));
        active.dismiss(window, cx);
    }
}

impl<T> Default for EscapePreview<T> {
    fn default() -> Self {
        Self(Rc::default())
    }
}

impl<T: Send + Sync + 'static> EscapePreview<T> {
    pub fn dismiss(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(hover) = self.0.borrow_mut().take() else {
            return false;
        };
        hover
            .update(cx, |hover, _| {
                if hover.task.is_none() {
                    return false;
                }
                hover.clear(window);
                true
            })
            .unwrap_or(false)
    }
}

impl<T: Send + Sync + 'static> Default for FileHover<T> {
    fn default() -> Self {
        Self {
            task: None,
            result: None,
            open_menu: None,
        }
    }
}

impl<T: Send + Sync + 'static> FileHover<T> {
    fn clear(&mut self, window: &mut Window) {
        self.task = None;
        self.result = None;
        window.refresh();
    }

    fn start(
        &mut self,
        root: PathBuf,
        path: String,
        load: Load<T>,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear(window);
        let delay = cx.background_executor().timer(delay);
        self.task = Some(cx.spawn_in(window, async move |state, cx| {
            delay.await;
            let result = cx
                .background_executor()
                .spawn(async move { load(&root, &path) })
                .await;
            let _ = state.update_in(cx, |state, window, _| {
                state.result = Some(result.map(Arc::new));
                window.refresh();
            });
        }));
    }
}

fn body<T: Send + Sync + 'static>(state: Entity<FileHover<T>>, draw: Draw<T>) -> Body {
    let mut hasher = DefaultHasher::new();
    state.entity_id().hash(&mut hasher);
    let key = hasher.finish();
    Rc::new(move |_, _, cx| match state.read(cx).result.clone() {
        None => Preview::Loading,
        Some(Err(reason)) => Preview::Unavailable(reason),
        Some(Ok(value)) => draw(&value, key, cx),
    })
}

/// Hover state for a generated note row drawn as a link inside rich text.
pub struct LinkedRow<T: Send + Sync + 'static> {
    state: Entity<FileHover<T>>,
    target: Option<(SharedString, NavEntry, Point<Pixels>)>,
}

impl<T: Send + Sync + 'static> LinkedRow<T> {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            state: cx.new(|_| FileHover::default()),
            target: None,
        }
    }

    pub fn track(
        &mut self,
        source: SharedString,
        entry: Option<NavEntry>,
        root: &Path,
        load: Load<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = entry {
            if let Some((_, _, position)) = self
                .target
                .as_mut()
                .filter(|(url, old, _)| *url == source && old.path == entry.path)
            {
                *position = window.mouse_position();
                window.refresh();
                return;
            }
            self.state.update(cx, |state, cx| {
                state.start(
                    root.into(),
                    entry.path.clone(),
                    load,
                    SHOW_DELAY,
                    window,
                    cx,
                )
            });
            self.target = Some((source, entry, window.mouse_position()));
        } else if self
            .target
            .as_ref()
            .is_some_and(|(old, _, _)| *old == source)
        {
            self.state.update(cx, |state, _| state.clear(window));
            self.target = None;
        }
    }

    pub fn render(
        hover: &Entity<Self>,
        vault: SharedString,
        draw: Draw<T>,
        cx: &App,
    ) -> Option<AnyElement> {
        let (state, (_, entry, at)) = {
            let hover = hover.read(cx);
            (hover.state.clone(), hover.target.clone()?)
        };
        state.read(cx).result.as_ref()?;
        let body = body(state, draw);
        Some(
            canvas(
                move |_, window, cx| {
                    // The rich-text event supplies a point rather than row bounds.
                    let line = window.text_style().line_height_in_pixels(window.rem_size());
                    let row = Bounds::new(at - point(px(0.), line), size(px(0.), line * 2.));
                    card(&entry, &vault, &body, row, None, window, cx);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .into_any_element(),
        )
    }
}

impl<T: Send + Sync + 'static> FileRow<T> {
    #[track_caller]
    pub fn new(
        row: Stateful<Div>,
        entry: NavEntry,
        root: &Path,
        vault_name: fn(&Path, &App) -> String,
        load: Load<T>,
        preview: Draw<T>,
    ) -> Self {
        let id = format!(
            "file-hover:{}:{}:{}",
            std::panic::Location::caller(),
            root.display(),
            entry.path
        )
        .into();
        Self {
            row,
            entry,
            root: root.into(),
            vault_name,
            id,
            load,
            preview: Some(preview),
            context_menu: None,
            escape: None,
            panel: None,
        }
    }
    pub fn beside_panel(mut self, left: Pixels, hover: &PanelHover) -> Self {
        self.panel = Some((hover.clone(), left));
        self
    }
    pub fn escape_dismissible(mut self, handle: &EscapePreview<T>) -> Self {
        self.escape = Some(EscapePreview(handle.0.clone()));
        self
    }

    pub fn segment(mut self, segment: usize) -> Self {
        self.id = format!("{}:{segment}", self.id).into();
        self
    }

    pub fn with_context_menu(mut self, menu: FileRowMenu, preview_enabled: bool) -> Self {
        self.context_menu = Some(menu);
        self.preview = self.preview.filter(|_| preview_enabled);
        self
    }
}

impl<T: Send + Sync + 'static> RenderOnce for FileRow<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            row,
            mut entry,
            root,
            vault_name,
            id,
            load,
            preview,
            context_menu,
            escape,
            panel,
        } = self;
        let (root, path) = if let Some((root, relative)) = entry.external_vault_target() {
            (root.to_owned(), relative.to_owned())
        } else {
            (root, entry.path.clone())
        };
        if entry.folder {
            return row.into_any_element();
        }
        let state = window.use_keyed_state(id.clone(), cx, |_, _| FileHover::default());
        if preview.is_none() && state.read(cx).task.is_some() {
            state.update(cx, |state, _| state.clear(window));
        }
        let row = row.when_some(preview, |row, preview| {
            let vault = if entry.unsaved {
                "Unsaved draft".into()
            } else {
                vault_name(&root, cx).into()
            };
            entry.path = path.clone();
            let hover = state.clone();
            let scroll = state.clone();
            let click = state.clone();
            let panel_left = panel.as_ref().map(|(_, left)| *left);
            let display = state
                .read(cx)
                .result
                .is_some()
                .then(|| body(state.clone(), preview));
            row.on_hover(move |over, window, cx| {
                if !*over
                    || hover
                        .read(cx)
                        .open_menu
                        .as_ref()
                        .and_then(WeakEntity::upgrade)
                        .is_some()
                {
                    hover.update(cx, |state, _| state.clear(window));
                    return;
                }
                if let Some(handle) = &escape {
                    handle.0.replace(Some(hover.downgrade()));
                }
                hover.update(cx, |state, cx| {
                    let delay = panel.as_ref().map_or(SHOW_DELAY, |(panel, _)| {
                        let quiet = panel.0.get().map_or(Duration::ZERO, |at| {
                            let elapsed =
                                cx.background_executor().now().saturating_duration_since(at);
                            PANEL_SCROLL_QUIET.saturating_sub(elapsed) + PANEL_SCROLL_QUIET
                        });
                        PANEL_SHOW_DELAY.max(quiet)
                    });
                    state.start(root.clone(), path.clone(), load, delay, window, cx);
                });
            })
            .on_scroll(move |_, window, cx| {
                scroll.update(cx, |state, _| state.clear(window));
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                click.update(cx, |state, _| state.clear(window));
            })
            .when_some(display, |row, body| {
                attach(row, entry, vault, body, panel_left)
            })
        });
        let Some(build_menu) = context_menu else {
            return row.into_any_element();
        };
        div()
            .id(id)
            .w_full()
            .child(row)
            .context_menu(move |menu, window, cx| {
                let menu = build_menu(menu, window, cx);
                if !menu.is_empty() {
                    let popup = cx.entity().downgrade();
                    let menu_id = popup.entity_id();
                    state.update(cx, |state, _| {
                        state.open_menu = Some(popup);
                        state.clear(window);
                    });
                    let hover = state.downgrade();
                    cx.subscribe_self(move |_, _: &DismissEvent, cx| {
                        let _ = hover.update(cx, |state, _| {
                            if state.open_menu.as_ref().map(|menu| menu.entity_id())
                                == Some(menu_id)
                            {
                                state.open_menu = None;
                            }
                        });
                    })
                    .detach();
                }
                menu
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
