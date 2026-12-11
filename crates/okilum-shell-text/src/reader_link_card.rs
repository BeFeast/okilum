//! Custom-drawn Reader link hover cards (#3806). Metadata comes from prepared
//! link state only; painting never reads from disk.
use crate::{prelude::*, prepared_links::external_tooltip};
use gpui_base::POPUP_PRIORITY;
use gpui_component::Icon;
use okilum_core::document_links::{self, prepared::LinkState};
use okilum_shell_kit::{brand, lucide, recent_hover};
use std::{collections::BTreeMap, sync::Arc};

pub const SHOW_DELAY: std::time::Duration = std::time::Duration::from_millis(150);
const CARD_HEIGHT: f32 = 72.;
const CARD_MAX_WIDTH: f32 = 340.;
const MARGIN: f32 = 8.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub kind_chip: SharedString,
    pub title: SharedString,
    pub location: Option<SharedString>,
    pub detail: Option<SharedString>,
    pub action: SharedString,
    icon: SharedString,
}

#[derive(Default)]
pub struct Hover {
    pub url: Option<String>,
    pub position: Point<Pixels>,
    pub over: bool,
    pub visible: bool,
    pub generation: u64,
}

impl Hover {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_active(&self) -> bool {
        self.visible && self.url.is_some()
    }

    pub fn track(&mut self, url: &str, position: Point<Pixels>, active: bool) {
        if active {
            self.url = Some(url.to_owned());
            self.position = position;
            self.over = true;
        } else if self.url.as_deref() == Some(url) {
            self.clear();
        }
    }

    pub fn overlay(
        &self,
        states: &Arc<BTreeMap<String, LinkState>>,
        window: &Window,
        _cx: &App,
    ) -> Option<AnyElement> {
        if !self.visible {
            return None;
        }
        let url = self.url.as_ref()?;
        let model = model(url, states.as_ref())?;
        let pointer = self.position;
        let line = window.text_style().line_height_in_pixels(window.rem_size());
        Some(
            canvas(
                move |_, window, cx| paint(&model, pointer, line, window, cx),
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

pub fn model(url: &str, states: &BTreeMap<String, LinkState>) -> Option<Model> {
    if let Some(tooltip) = external_tooltip(url) {
        let (host, address) = tooltip.split_once('\n').unwrap_or((&tooltip, ""));
        return Some(Model {
            kind_chip: "WEB".into(),
            title: host.into(),
            location: None,
            detail: (!address.is_empty()).then(|| address.into()),
            action: "Click to open".into(),
            icon: lucide::asset_path("globe").into(),
        });
    }
    let fallback = LinkState::unknown();
    let state = states.get(url).unwrap_or(&fallback);
    let action_url = state.action_url.as_deref()?;
    if let Some(path) = action_url.strip_prefix("okilum://missing-file/") {
        let path = document_links::decode(path);
        let name = Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&path);
        return Some(Model {
            kind_chip: "FILE".into(),
            title: "File not found".into(),
            location: parent_location(&path),
            detail: Some(name.into()),
            action: SharedString::default(),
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
    let action = match state.reason.as_str() {
        "Open file" => "Click to open",
        _ => "Click to preview",
    };
    Some(Model {
        kind_chip: chip.into(),
        title: name.into(),
        location: parent_location(&rel),
        detail: state.file_bytes.map(size_label),
        action: action.into(),
        icon: icon_for_extension(path.extension().and_then(|e| e.to_str())),
    })
}

fn parent_location(path: &str) -> Option<SharedString> {
    Path::new(path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .and_then(|p| p.to_str())
        .map(SharedString::from)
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

fn paint(model: &Model, pointer: Point<Pixels>, line: Pixels, window: &mut Window, cx: &mut App) {
    let palette = brand::palette(cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let icon = Icon::default().path(model.icon.clone());
    let chip_bg = brand::reader_palette(cx)
        .code_language
        .and_then(|b| b.background)
        .unwrap_or(palette.surface_raised);
    let card = h_flex()
        .id("reader-link-hover-card")
        .debug_selector(|| "reader-link-hover-card".into())
        .items_center()
        .gap_2()
        .h(px(CARD_HEIGHT))
        .max_w(px(CARD_MAX_WIDTH))
        .px_2()
        .py_1()
        .rounded(px(8.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.surface)
        .shadow_md()
        .child(
            h_flex()
                .flex_none()
                .justify_center()
                .items_center()
                .size(px(48.))
                .rounded(px(6.))
                .bg(chip_bg)
                .child(icon.with_size(px(24.)).text_color(theme.foreground)),
        )
        .child(
            v_flex()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .debug_selector(|| "reader-link-hover-title".into())
                        .truncate()
                        .text_size(px(15.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child(model.title.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "reader-link-hover-kind".into())
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(model.kind_chip.clone()),
                )
                .children(model.location.as_ref().map(|path| {
                    div()
                        .debug_selector(|| "reader-link-hover-location".into())
                        .truncate()
                        .text_size(px(12.))
                        .text_color(muted)
                        .child(path.clone())
                }))
                .children(model.detail.as_ref().map(|detail| {
                    div()
                        .debug_selector(|| "reader-link-hover-detail".into())
                        .truncate()
                        .text_size(px(12.))
                        .text_color(muted)
                        .child(detail.clone())
                }))
                .when(!model.action.is_empty(), |column| {
                    column.child(
                        div()
                            .debug_selector(|| "reader-link-hover-action".into())
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(model.action.clone()),
                    )
                }),
        );
    let mut element = card.into_any_element();
    let margin = window.client_inset().unwrap_or(px(0.)) + px(MARGIN);
    let viewport = window.viewport_size();
    let width = px(CARD_MAX_WIDTH).min(viewport.width - margin * 2.);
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
    use super::*;
    use document_links::prepared::{LinkState, LinkStatus};

    #[test]
    fn model_for_attachment_includes_size_and_action() {
        let url = "http://a/x";
        let states = BTreeMap::from([(
            url.into(),
            LinkState {
                status: LinkStatus::Resolved,
                reason: "Preview file".into(),
                action_url: Some("okilum://attachment/assets/chime.wav".into()),
                target_revision: None,
                file_bytes: Some(1250),
            },
        )]);
        let card = model(url, &states).unwrap();
        assert_eq!(card.title.as_ref(), "chime.wav");
        assert_eq!(card.location.as_deref(), Some("assets"));
        assert_eq!(card.detail.as_deref(), Some("1.2 KB"));
        assert_eq!(card.action.as_ref(), "Click to preview");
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
