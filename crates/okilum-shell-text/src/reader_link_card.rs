//! Custom-drawn Reader link hover cards (#3806). Painting uses prepared link
//! state and cached favicons without disk or network I/O.
use crate::{prelude::*, prepared_links::external_tooltip};
use gpui_base::{ElementExt as _, POPUP_PRIORITY};
use okilum_core::document_links::{self, prepared::LinkState};
use okilum_shell_kit::{brand, lucide, recent_hover};
use std::collections::BTreeMap;

mod favicon;

const SHOW_DELAY: Duration = Duration::from_millis(150);
const LEAVE_DELAY: Duration = Duration::from_millis(300);
const CARD_MAX_WIDTH: f32 = 340.;
const MARGIN: f32 = 8.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub kind_chip: SharedString,
    pub title: SharedString,
    pub location: Option<SharedString>,
    pub detail: Option<SharedString>,
    pub action: Option<&'static str>,
    copy: String,
    copy_label: &'static str,
    icon: SharedString,
}

#[derive(Default)]
pub struct Hover {
    url: Option<String>,
    position: Point<Pixels>,
    over_link: bool,
    over_card: bool,
    visible: bool,
    copied: bool,
    timer: Option<Task<()>>,
}

impl Hover {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_active(&self) -> bool {
        self.url.is_some()
    }

    pub fn track<T: 'static>(
        &mut self,
        url: &str,
        position: Point<Pixels>,
        active: bool,
        cx: &mut Context<T>,
        card: fn(&mut T) -> &mut Self,
    ) {
        if !active {
            if self.url.as_deref() == Some(url) && self.over_link {
                self.over_link = false;
                self.leave(cx, card);
            }
            return;
        }
        if self.url.as_deref() != Some(url) {
            *self = Self {
                url: Some(url.to_owned()),
                position,
                over_link: true,
                ..Default::default()
            };
            self.schedule(true, SHOW_DELAY, cx, card);
            cx.notify();
        } else {
            self.over_link = true;
            if self.visible {
                self.timer = None;
            } else {
                self.position = position;
            }
        }
    }

    fn leave<T: 'static>(&mut self, cx: &mut Context<T>, card: fn(&mut T) -> &mut Self) {
        if self.over_link || self.over_card {
            return;
        }
        if self.visible {
            self.schedule(false, LEAVE_DELAY, cx, card);
        } else {
            self.clear();
        }
    }

    fn schedule<T: 'static>(
        &mut self,
        visible: bool,
        delay: Duration,
        cx: &mut Context<T>,
        card: fn(&mut T) -> &mut Self,
    ) {
        self.timer = Some(cx.spawn(async move |owner, cx| {
            cx.background_executor().timer(delay).await;
            let _ = owner.update(cx, |owner, cx| {
                let hover = card(owner);
                hover.visible = visible;
                if !visible {
                    hover.url = None;
                } else if let Some(url) = hover.url.as_deref() {
                    favicon::request(url, cx);
                }
                cx.notify();
            });
        }));
    }

    pub fn overlay<T: 'static>(
        &self,
        states: &BTreeMap<String, LinkState>,
        vault_root: &Path,
        window: &Window,
        cx: &Context<T>,
        card: fn(&mut T) -> &mut Self,
        open: fn(&WeakEntity<T>, &str, &mut Window, &mut App),
    ) -> Option<AnyElement> {
        let url = self.url.as_ref().filter(|_| self.visible)?.clone();
        let model = model(&url, states, vault_root)?;
        let pointer = self.position;
        let line = window.text_style().line_height_in_pixels(window.rem_size());
        let copied = self.copied;
        let owner = cx.entity().downgrade();
        let hover = cx.listener(move |owner, active: &bool, _, cx| {
            let hover = card(owner);
            hover.over_card = *active;
            if *active {
                hover.timer = None;
            } else {
                hover.leave(cx, card);
            }
        });
        let copy = cx.listener(move |owner, _: &ClickEvent, _, cx| {
            card(owner).copied = true;
            cx.notify();
        });
        Some(
            canvas(
                move |_, window, cx| {
                    paint(
                        &model,
                        pointer,
                        line,
                        copied,
                        hover,
                        copy,
                        move |window, cx| {
                            let _ = owner.update(cx, |owner, cx| {
                                card(owner).clear();
                                cx.notify();
                            });
                            open(&owner, &url, window, cx);
                        },
                        window,
                        cx,
                    )
                },
                |_, _, _, _| {},
            )
            .absolute()
            .into_any_element(),
        )
    }
}

pub fn wants_card(url: &str, states: &BTreeMap<String, LinkState>) -> bool {
    if external_tooltip(url).is_some() {
        return true;
    }
    let Some(state) = states.get(url) else {
        return false;
    };
    state.action_url.as_deref().is_some_and(|action| {
        action.starts_with("okilum://attachment/")
            || action.starts_with("okilum://missing-file/")
            || action.starts_with("okilum://outside-file/")
    })
}

fn model(url: &str, states: &BTreeMap<String, LinkState>, vault_root: &Path) -> Option<Model> {
    if let Some(tooltip) = external_tooltip(url) {
        let (host, address) = tooltip.split_once('\n').unwrap_or((&tooltip, ""));
        return Some(Model {
            kind_chip: "WEB".into(),
            title: host.into(),
            location: None,
            detail: (!address.is_empty()).then(|| address.into()),
            action: Some("Open link"),
            copy: url.to_owned(),
            copy_label: "Copy URL",
            icon: lucide::asset_path("globe").into(),
        });
    }
    let fallback = LinkState::unknown();
    let state = states.get(url).unwrap_or(&fallback);
    let action_url = state.action_url.as_deref()?;
    if let Some(path) = action_url.strip_prefix("okilum://missing-file/") {
        let path = document_links::decode(path);
        let path = PathBuf::from(path);
        let root = okilum_core::vault::plain_path(vault_root);
        let display = path.strip_prefix(root).unwrap_or(&path);
        let name = display.file_name().unwrap_or(display.as_os_str());
        return Some(Model {
            kind_chip: "FILE".into(),
            title: "File not found".into(),
            location: display.parent().and_then(path_location),
            detail: Some(name.to_string_lossy().into_owned().into()),
            action: None,
            copy: path.to_string_lossy().into_owned(),
            copy_label: "Copy path",
            icon: lucide::asset_path("file-x").into(),
        });
    }
    let rel = action_url
        .strip_prefix("okilum://attachment/")
        .or_else(|| action_url.strip_prefix("okilum://outside-file/"))
        .map(document_links::decode)?;
    let path = Path::new(&rel);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&rel)
        .to_owned();
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_uppercase);
    let chip = extension.unwrap_or_else(|| "FILE".into());
    let action = if action_url.starts_with("okilum://outside-file/") {
        "File options"
    } else {
        "Preview file"
    };
    Some(Model {
        kind_chip: chip.into(),
        title: name.into(),
        location: parent_location(&rel),
        detail: state.file_bytes.map(size_label),
        action: Some(action),
        icon: icon_for_extension(path.extension().and_then(|e| e.to_str())),
        copy: rel,
        copy_label: "Copy path",
    })
}

fn parent_location(path: &str) -> Option<SharedString> {
    Path::new(path).parent().and_then(path_location)
}

fn path_location(path: &Path) -> Option<SharedString> {
    (!path.as_os_str().is_empty()).then(|| okilum_core::vault::note_path(path).into())
}

fn size_label(bytes: u64) -> SharedString {
    let label = match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} KB", b as f64 / 1e3),
        1 => "1 byte".into(),
        b => format!("{b} bytes"),
    };
    label.into()
}

fn icon_for_extension(ext: Option<&str>) -> SharedString {
    let name = match ext.map(str::to_ascii_lowercase).as_deref() {
        Some("wav" | "mp3" | "m4a" | "flac" | "ogg" | "aac") => "file-audio",
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg") => "file-image",
        Some("pdf") => "file-type",
        Some("mp4" | "mov" | "webm" | "mkv") => "file-video",
        Some("zip" | "gz" | "tar" | "7z") => "file-archive",
        _ => "file",
    };
    lucide::asset_path(name).into()
}

#[allow(clippy::too_many_arguments)]
fn paint(
    model: &Model,
    pointer: Point<Pixels>,
    line: Pixels,
    copied: bool,
    hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
    copy: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    open: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let margin = window.client_inset().unwrap_or_default() + px(MARGIN);
    let viewport = window.viewport_size();
    let width = px(CARD_MAX_WIDTH).min(viewport.width - margin * 2.);
    let padding = px(10.);
    let icon_size = px(36.);
    let caption_size = px(12.);
    let border = px(1.);
    let text_width = width - padding * 3. - icon_size - border * 2.;
    if text_width <= px(0.) {
        return;
    }

    let palette = brand::palette(cx);
    let theme = cx.theme();
    let chip_bg = brand::reader_palette(cx)
        .code_language
        .and_then(|b| b.background)
        .unwrap_or(palette.surface_raised);
    let caption = |value: SharedString| {
        div()
            .truncate()
            .text_size(caption_size)
            .line_height(px(16.))
            .text_color(theme.muted_foreground)
            .child(value)
    };
    let icon = if let Some(image) = favicon::cached(&model.copy, cx) {
        img(image)
            .size(px(20.))
            .object_fit(ObjectFit::Contain)
            .into_any_element()
    } else {
        Icon::default()
            .path(model.icon.clone())
            .with_size(px(20.))
            .text_color(theme.foreground)
            .into_any_element()
    };
    let copy_value = model.copy.clone();
    let button = |id, label| Button::new(id).xsmall().ghost().label(label);
    let card = v_flex()
        .id("reader-link-hover-card")
        .debug_selector(|| "reader-link-hover-card".into())
        .occlude()
        .on_prepaint(gpui_base::GlobalState::record_native_overlay)
        .on_hover(hover)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .w(width)
        .p(padding)
        .gap_1()
        .rounded(px(8.))
        .border(border)
        .border_color(palette.border)
        .bg(palette.surface)
        .shadow_md()
        .child(
            h_flex()
                .items_start()
                .gap(padding)
                .child(
                    h_flex()
                        .flex_none()
                        .justify_center()
                        .items_center()
                        .size(icon_size)
                        .rounded(px(6.))
                        .bg(chip_bg)
                        .child(icon),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(15.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text)
                                .child(model.title.clone()),
                        )
                        .child(caption(model.kind_chip.clone()).font_weight(FontWeight::MEDIUM))
                        .children(model.location.clone().map(caption))
                        .children(model.detail.as_ref().map(|detail| {
                            caption(
                                recent_hover::middle_ellipsis(
                                    detail,
                                    text_width,
                                    caption_size,
                                    window,
                                )
                                .into(),
                            )
                        })),
                ),
        )
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .children(model.action.map(|label| {
                    button("reader-link-open", label).on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        open(window, cx);
                    })
                }))
                .child(
                    button(
                        "reader-link-copy",
                        if copied { "Copied" } else { model.copy_label },
                    )
                    .on_click(move |event, window, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_value.clone()));
                        copy(event, window, cx);
                    }),
                ),
        );
    let mut element = card.into_any_element();
    let measured = element.layout_as_root(
        size(AvailableSpace::Definite(width), AvailableSpace::MaxContent),
        window,
        cx,
    );
    let anchor = Bounds::new(pointer - point(px(0.), line / 2.), size(px(1.), line * 2.));
    let at = recent_hover::place_cursor_card(pointer, anchor, measured, viewport, margin);
    window.defer_draw(element, at, POPUP_PRIORITY + 1, None);
}

#[cfg(test)]
mod tests {
    use super::{model, wants_card};
    use okilum_core::document_links::prepared::{LinkState, LinkStatus};
    use std::{collections::BTreeMap, path::Path};

    #[test]
    fn model_for_attachment_includes_size_and_action() {
        let url = "okilum://attachment/assets/chime.wav";
        let states = BTreeMap::from([(
            url.into(),
            LinkState {
                status: LinkStatus::Resolved,
                reason: "Preview file".into(),
                action_url: Some(url.into()),
                target_revision: None,
                file_bytes: Some(1250),
            },
        )]);
        let card = model(url, &states, Path::new("vault")).unwrap();
        assert_eq!(card.title.as_ref(), "chime.wav");
        assert_eq!(card.location.as_deref(), Some("assets"));
        assert_eq!(card.detail.as_deref(), Some("1.2 KB"));
        assert_eq!(card.action, Some("Preview file"));
        assert_eq!(card.copy, "assets/chime.wav");
        assert_eq!(card.kind_chip.as_ref(), "WAV");
    }

    #[test]
    fn wants_card_covers_external_missing_and_attachment() {
        let external = "https://example.invalid/x";
        assert!(wants_card(external, &BTreeMap::new()));
        let missing = LinkState {
            status: LinkStatus::MissingFile,
            reason: "File not found".into(),
            action_url: Some("okilum://missing-file/YXNzZXRzL21pc3Npbmcud2F2".into()),
            target_revision: None,
            file_bytes: None,
        };
        let url = "u";
        assert!(wants_card(url, &BTreeMap::from([(url.into(), missing)])));
    }
}
