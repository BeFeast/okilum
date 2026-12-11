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

enum CardSide {
    /// Vault-menu rows: the card sits just past the row's right edge.
    BeyondRightEdge,
    /// Recent gallery compact rows: keep the card inside the dialog by growing it leftward.
    WithinRowRight,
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
        .occlude()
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
    };
    let layer = deferred(
        anchored()
            .snap_to_window_with_margin(Edges::all(px(8.)))
            .child(card),
    )
    .with_priority(gpui_base::POPUP_PRIORITY + 1);
    match side {
        CardSide::BeyondRightEdge => div().absolute().top_0().left(relative(1.)).child(layer),
        CardSide::WithinRowRight => div().absolute().top_0().right_0().child(layer),
    }
}

#[cfg(test)]
mod tests;
