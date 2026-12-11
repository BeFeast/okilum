//! `Recent in <vault>` rows of the vault menu and their hover card (#3763).
//!
//! A row truncates its title to fit the menu (#3758); hovering any row shows
//! a card beside the menu with the full title, its folder and age, and a
//! native preview of the note. The card is drawn in its own deferred layer
//! like a submenu, so the menu's scroll area never clips it, and it lives in
//! the row's render tree, so it goes away with the hover or the menu. The
//! preview body comes from the caller, which reads it off the UI thread;
//! painting never touches the disk.
use crate::{prelude::*, quick_open::NavEntry};
use gpui_component::{menu::PopupMenuItem, IconName, ThemeStyled as _};
use std::hash::{DefaultHasher, Hash, Hasher};

pub const CARD_WIDTH: f32 = 340.;
/// Size of the preview body inside the card's bordered frame, in pixels.
pub const BODY_SIZE: (u32, u32) = (314, 132);
const LOADING: &str = "Loading preview…";

/// The preview body the caller has for one row.
pub enum Preview {
    Loading,
    /// Unreadable, outside the vault, or a type without a preview: the card
    /// shows the reason and only what the row already shows.
    Unavailable(SharedString),
    Ready(AnyElement),
}

/// Renders the body for a vault-relative path; called only while its card shows.
pub type Body = Rc<dyn Fn(&str, &mut Window, &mut App) -> Preview>;

/// The Recent row under the pointer, one per open menu.
#[derive(Default)]
pub struct Hovered(Option<String>);

impl Hovered {
    pub fn path(&self) -> Option<&str> {
        self.0.as_deref()
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}

/// The folder (or the vault, at its root) and when the note was opened.
pub fn meta(path: &str, vault: &str, age: Option<&str>) -> String {
    let folder = path.rsplit_once('/').map_or(vault, |(folder, _)| folder);
    match age {
        Some(age @ ("now" | "yesterday")) => format!("{folder} · opened {age}"),
        Some(age) => format!("{folder} · opened {age} ago"),
        None => folder.to_owned(),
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

enum CardSide {
    /// Vault-menu rows: the card sits just past the row's right edge.
    BeyondRightEdge,
    /// Recent gallery compact rows: keep the card inside the dialog by growing it leftward.
    WithinRowRight,
    FileRow,
    FileRowLeft,
    At(Point<Pixels>),
}

/// The hover card beside a row; same drawing as vault-menu Recent (#3763, #3794).
pub fn hover_card(
    entry: &NavEntry,
    vault: &str,
    body: &Body,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    card(entry, vault, body, CardSide::BeyondRightEdge, window, cx)
}

pub fn hover_card_within_row(
    entry: &NavEntry,
    vault: &str,
    body: &Body,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    card(entry, vault, body, CardSide::WithinRowRight, window, cx)
}

/// Hover tracking shared by menu rows and the Recent gallery compact list.
pub fn hover_pointer(
    hovered: Entity<Hovered>,
    path: String,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    move |over, window, cx| {
        hovered.update(cx, |hovered, cx| {
            if *over {
                hovered.0 = Some(path.clone());
            } else if hovered.0.as_deref() == Some(path.as_str()) {
                hovered.0 = None;
            }
            cx.notify();
        });
        window.refresh();
    }
}

/// One Recent row. The caller adds the click that opens the note.
pub fn item(
    entry: NavEntry,
    vault: SharedString,
    hovered: Entity<Hovered>,
    body: Body,
) -> PopupMenuItem {
    PopupMenuItem::element(move |window, cx| {
        let path = entry.path.clone();
        let shown = hovered.read(cx).path() == Some(path.as_str());
        let card =
            shown.then(|| card(&entry, &vault, &body, CardSide::BeyondRightEdge, window, cx));
        let hovered = hovered.clone();
        h_flex()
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
                let muted = cx.theme().muted_foreground;
                let label = div().max_w(px(146.)).truncate().text_xs();
                label.text_color(muted).child(location.clone())
            }))
            .on_hover(hover_pointer(hovered, path))
            .children(card)
    })
    .icon(IconName::FileText)
}

fn card(
    entry: &NavEntry,
    vault: &str,
    body: &Body,
    side: CardSide,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let placeholder = |text: SharedString, selector: &'static str| {
        let note = div().debug_selector(|| selector.into()).p_2().text_xs();
        note.text_color(muted).child(text).into_any_element()
    };
    let preview = match body(&entry.path, window, cx) {
        Preview::Ready(element) => element,
        Preview::Loading => placeholder(LOADING.into(), "recent-hover-loading"),
        Preview::Unavailable(reason) => placeholder(reason, "recent-hover-unavailable"),
    };
    let frame = v_flex()
        .id("recent-hover-card")
        .debug_selector(|| "recent-hover-card".into())
        .when(
            !matches!(
                side,
                CardSide::FileRow | CardSide::FileRowLeft | CardSide::At(_)
            ),
            |frame| frame.occlude(),
        )
        .w(px(CARD_WIDTH))
        .p_3()
        .gap_1()
        .whitespace_normal()
        .popover_style(cx)
        .child(
            div()
                .debug_selector(|| "recent-hover-title".into())
                .font_weight(FontWeight::SEMIBOLD)
                .child(entry.label.clone()),
        )
        .child(div().text_xs().text_color(muted).child(meta(
            &entry.path,
            vault,
            entry.age.as_deref(),
        )))
        .child(
            div()
                .debug_selector(|| "recent-hover-preview".into())
                .mt_1()
                .w(px(BODY_SIZE.0 as f32 + 2.))
                .h(px(BODY_SIZE.1 as f32 + 2.))
                .overflow_hidden()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(preview),
        );
    let card = match side {
        CardSide::BeyondRightEdge => frame.ml(px(16.)),
        CardSide::WithinRowRight => frame.mr(px(16.)),
        CardSide::FileRow | CardSide::At(_) => frame.ml(px(8.)),
        CardSide::FileRowLeft => frame.mr(px(8.)),
    };
    let anchor = anchored()
        .anchor(if matches!(side, CardSide::FileRowLeft) {
            Anchor::TopRight
        } else {
            Anchor::TopLeft
        })
        .snap_to_window_with_margin(Edges::all(px(8.)))
        .child(card);
    let layer = deferred(match side {
        CardSide::At(point) => anchor.position(point),
        _ => anchor,
    })
    .with_priority(gpui_base::POPUP_PRIORITY + 1);
    match side {
        CardSide::BeyondRightEdge | CardSide::FileRow => {
            div().absolute().top_0().left(relative(1.)).child(layer)
        }
        CardSide::WithinRowRight => div().absolute().top_0().right_0().child(layer),
        CardSide::FileRowLeft | CardSide::At(_) => div().absolute().top_0().left_0().child(layer),
    }
}

/// A list row's preview is loaded only after the pointer rests on the row.
#[derive(IntoElement)]
pub struct FileRow<T: Send + Sync + 'static> {
    row: Stateful<Div>,
    entry: NavEntry,
    root: PathBuf,
    vault: SharedString,
    id: SharedString,
    side: CardSide,
    load: Load<T>,
    preview: Draw<T>,
    escape: Option<EscapePreview<T>>,
}

type Load<T> = fn(&Path, &str) -> Result<T, SharedString>;
type Draw<T> = fn(&T, u64, &mut App) -> AnyElement;

struct FileHover<T> {
    task: Option<Task<()>>,
    result: Option<Result<Arc<T>, SharedString>>,
}

/// Lets the owning view dismiss its active result preview before handling Escape.
pub struct EscapePreview<T>(Rc<std::cell::RefCell<Option<WeakEntity<FileHover<T>>>>>);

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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear(window);
        let delay = cx.background_executor().timer(Duration::from_millis(150));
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
        Some(Ok(value)) => Preview::Ready(draw(&value, key, cx)),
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
            self.state.update(cx, |state, cx| {
                state.start(root.into(), entry.path.clone(), load, window, cx)
            });
            self.target = Some((
                source,
                entry,
                window.mouse_position() + point(px(8.), px(14.)),
            ));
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
        vault: &str,
        draw: Draw<T>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let (state, (_, entry, at)) = {
            let hover = hover.read(cx);
            (hover.state.clone(), hover.target.clone()?)
        };
        state.read(cx).result.as_ref()?;
        Some(
            card(
                &entry,
                vault,
                &body(state, draw),
                CardSide::At(at),
                window,
                cx,
            )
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
        let vault = root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
            .into();
        Self {
            row,
            entry,
            root: root.into(),
            vault,
            id,
            side: CardSide::FileRow,
            load,
            preview,
            escape: None,
        }
    }
    pub fn escape_dismissible(mut self, handle: &EscapePreview<T>) -> Self {
        self.escape = Some(EscapePreview(handle.0.clone()));
        self
    }

    pub fn beside_left(mut self) -> Self {
        self.side = CardSide::FileRowLeft;
        self
    }

    pub fn segment(mut self, segment: usize) -> Self {
        self.id = format!("{}:{segment}", self.id).into();
        self
    }
}

impl<T: Send + Sync + 'static> RenderOnce for FileRow<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            row,
            mut entry,
            root,
            vault,
            id,
            side,
            load,
            preview,
            escape,
        } = self;
        let (root, path) = if let Some((root, relative)) = entry.external_vault_target() {
            (root.to_owned(), relative.to_owned())
        } else {
            (root, entry.path.clone())
        };
        if entry.folder {
            return row;
        }
        let vault = if entry.unsaved {
            "Unsaved draft".into()
        } else if entry.vault_root.is_some() {
            root.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
                .into()
        } else {
            vault
        };
        entry.path = path.clone();
        let state = window.use_keyed_state(id, cx, |_, _| FileHover::default());
        let scroll = state.clone();
        let click = state.clone();
        let card = state.read(cx).result.is_some().then(|| {
            card(
                &entry,
                &vault,
                &body(state.clone(), preview),
                side,
                window,
                cx,
            )
        });
        row.on_hover(move |over, window, cx| {
            if *over {
                if let Some(handle) = &escape {
                    handle.0.replace(Some(state.downgrade()));
                }
            }
            state.update(cx, |state, cx| {
                if *over {
                    state.start(root.clone(), path.clone(), load, window, cx);
                } else {
                    state.clear(window);
                }
            });
        })
        .on_scroll_wheel(move |_, window, cx| {
            scroll.update(cx, |state, _| state.clear(window));
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            click.update(cx, |state, _| state.clear(window));
        })
        .children(card)
    }
}

#[cfg(test)]
mod tests;
