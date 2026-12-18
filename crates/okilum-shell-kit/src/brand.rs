//! Approved B1.2.0 identity with GUI V2 neutral interface aliases.
//!
//! Assets are embedded: no fontconfig/OS font install or network lookup is needed.
//! Call `load_fonts` once before creating windows and `apply_theme` after every
//! system-appearance sync. Both Reader and AI Brain then share the same typography.
use std::{borrow::Cow, sync::OnceLock};

use crate::projects_picker;
#[cfg(all(unix, feature = "brain"))]
use gpui::ElementId;
use gpui::{px, rgb, svg, App, AssetSource, Hsla, SharedString, Styled, Svg};
#[cfg(all(unix, feature = "brain"))]
use gpui_component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_component::{highlighter::HighlightTheme, Colorize as _, Theme};
use okilum_shell_editor::projection::TaskCheckAnimation;

pub const SANS_FONT: &str = "Noto Sans";
pub const MONO_FONT: &str = "Cascadia Code";
pub const CHROME_FONT_SIZE: f32 = 14.;
pub const READING_FONT_SIZE: f32 = 15.5;
/// Reader chrome (header, panels, tree) per docs/design/reader.md.
pub const READER_CHROME_FONT_SIZE: f32 = 13.;
pub const MONO_FONT_SIZE: f32 = 13.;
#[cfg(all(unix, feature = "brain"))]
pub const CONTROL_HEIGHT: f32 = 36.;
#[cfg(all(unix, feature = "brain"))]
pub const PRIMARY_HEIGHT: f32 = 38.;
pub const CONTROL_RADIUS: f32 = 8.;

const SYMBOL: &str = "brand/symbol-primary.svg";
const REVERSED_SYMBOL: &str = "brand/symbol-reversed.svg";
const ICON_LIGHT: &str = "brand/app-icon-light.svg";
const ICON_DARK: &str = "brand/app-icon-dark.svg";
// Lucide outline glyphs the toolkit set lacks (docs/design/reader.md §Icons).
const READER_LIST_ICON: &str = "icons/list.svg";
const READER_LINK_ICON: &str = "icons/link.svg";
pub const READER_FILTER_ICON: &str = "icons/list-filter.svg";
pub const READER_LOCK_ICON: &str = "icons/lock.svg";
pub const READER_DOWNLOAD_ICON: &str = "icons/download.svg";
pub const READER_OPEN_ICON: &str = "icons/arrow-up-right.svg";
pub const READER_PIN_ICON: &str = "icons/pin.svg";
pub const READER_VAULT_ICON: &str = "icons/vault.svg";
pub const READER_CLOCK_ICON: &str = "icons/clock.svg";
pub const READER_COLLAPSE_ICON: &str = "icons/chevrons-down-up.svg";
pub const READER_EXPAND_ICON: &str = "icons/chevrons-up-down.svg";
pub const READER_FOCUS_ICON: &str = "icons/locate-fixed.svg";
pub const SYSTEM_APPEARANCE_ICON: &str = "icons/monitor.svg";
/// Note width toggle: shown in full width (back to normal) and in normal width.
pub const NOTE_WIDTH_NORMAL_ICON: &str = "icons/fold-horizontal.svg";
pub const NOTE_WIDTH_FULL_ICON: &str = "icons/unfold-horizontal.svg";
pub const CODE_VIEW_TABLE_ICON: &str = "icons/view-table.svg";
pub const CODE_VIEW_TREE_ICON: &str = "icons/view-tree.svg";
const IMAGES: &[(&str, &[u8])] = &[
    (
        CODE_VIEW_TABLE_ICON,
        include_bytes!("../../okilum-shell/assets/icons/view-table.svg"),
    ),
    (
        CODE_VIEW_TREE_ICON,
        include_bytes!("../../okilum-shell/assets/icons/view-tree.svg"),
    ),
    (
        READER_FILTER_ICON,
        include_bytes!("../../okilum-shell/assets/icons/list-filter.svg"),
    ),
    (
        READER_LOCK_ICON,
        include_bytes!("../../okilum-shell/assets/icons/lock.svg"),
    ),
    (
        READER_DOWNLOAD_ICON,
        include_bytes!("../../okilum-shell/assets/icons/download.svg"),
    ),
    (
        "icons/providers/openai.svg",
        include_bytes!("../../okilum-shell/assets/icons/providers/openai.svg"),
    ),
    (
        "icons/providers/claude.svg",
        include_bytes!("../../okilum-shell/assets/icons/providers/claude.svg"),
    ),
    (
        "icons/providers/grok.svg",
        include_bytes!("../../okilum-shell/assets/icons/providers/grok.svg"),
    ),
    (
        "icons/providers/cursor.svg",
        include_bytes!("../../okilum-shell/assets/icons/providers/cursor.svg"),
    ),
    (
        "icons/providers/opencode.svg",
        include_bytes!("../../okilum-shell/assets/icons/providers/opencode.svg"),
    ),
    (
        "icons/providers/antigravity.svg",
        include_bytes!("../../okilum-shell/assets/icons/providers/antigravity.svg"),
    ),
    (
        "icons/providers/antigravity.png",
        include_bytes!("../../okilum-shell/assets/icons/providers/antigravity.png"),
    ),
    (
        "icons/square.svg",
        include_bytes!("../../okilum-shell/assets/icons/square.svg"),
    ),
    (
        NOTE_WIDTH_NORMAL_ICON,
        include_bytes!("../../okilum-shell/assets/icons/fold-horizontal.svg"),
    ),
    (
        NOTE_WIDTH_FULL_ICON,
        include_bytes!("../../okilum-shell/assets/icons/unfold-horizontal.svg"),
    ),
    (
        "icons/code-xml.svg",
        include_bytes!("../../okilum-shell/assets/icons/code-xml.svg"),
    ),
    (
        "icons/square-pen.svg",
        include_bytes!("../../okilum-shell/assets/icons/square-pen.svg"),
    ),
    (
        "icons/text-search.svg",
        include_bytes!("../../okilum-shell/assets/icons/text-search.svg"),
    ),
    (
        "icons/pencil.svg",
        include_bytes!("../../okilum-shell/assets/icons/pencil.svg"),
    ),
    (
        "icons/message-square.svg",
        include_bytes!("../../okilum-shell/assets/icons/message-square.svg"),
    ),
    (
        SYSTEM_APPEARANCE_ICON,
        include_bytes!("../../okilum-shell/assets/icons/monitor.svg"),
    ),
    (
        "icons/arrow-down-circle.svg",
        include_bytes!("../../okilum-shell/assets/icons/arrow-down-circle.svg"),
    ),
    (
        "icons/spell-check.svg",
        include_bytes!("../../okilum-shell/assets/icons/spell-check.svg"),
    ),
    (
        "icons/trash.svg",
        include_bytes!("../../okilum-shell/assets/icons/trash.svg"),
    ),
    (
        "icons/save.svg",
        include_bytes!("../../okilum-shell/assets/icons/save.svg"),
    ),
    (
        "icons/indent.svg",
        include_bytes!("../../okilum-shell/assets/icons/indent.svg"),
    ),
    (
        "icons/wrench.svg",
        include_bytes!("../../okilum-shell/assets/icons/wrench.svg"),
    ),
    (
        "icons/channel-stable.svg",
        include_bytes!("../../okilum-shell/assets/icons/channel-stable.svg"),
    ),
    (
        "icons/channel-beta.svg",
        include_bytes!("../../okilum-shell/assets/icons/channel-beta.svg"),
    ),
    (
        READER_OPEN_ICON,
        include_bytes!("../../okilum-shell/assets/icons/arrow-up-right.svg"),
    ),
    (
        READER_COLLAPSE_ICON,
        include_bytes!("../../okilum-shell/assets/icons/chevrons-down-up.svg"),
    ),
    (
        READER_EXPAND_ICON,
        include_bytes!("../../okilum-shell/assets/icons/chevrons-up-down.svg"),
    ),
    (
        READER_FOCUS_ICON,
        include_bytes!("../../okilum-shell/assets/icons/locate-fixed.svg"),
    ),
    (
        "icons/sliders.svg",
        include_bytes!("../../okilum-shell/assets/icons/sliders.svg"),
    ),
    (
        "icons/file-plus.svg",
        include_bytes!("../../okilum-shell/assets/icons/file-plus.svg"),
    ),
    (
        "icons/folder-plus.svg",
        include_bytes!("../../okilum-shell/assets/icons/folder-plus.svg"),
    ),
    (
        READER_PIN_ICON,
        include_bytes!("../../okilum-shell/assets/icons/pin.svg"),
    ),
    (
        READER_VAULT_ICON,
        include_bytes!("../../okilum-shell/assets/icons/vault.svg"),
    ),
    (
        READER_CLOCK_ICON,
        include_bytes!("../../okilum-shell/assets/icons/clock.svg"),
    ),
    (
        "icons/project-active.svg",
        include_bytes!("../../okilum-shell/assets/icons/project-active.svg"),
    ),
    (
        "icons/project-planned.svg",
        include_bytes!("../../okilum-shell/assets/icons/project-planned.svg"),
    ),
    // The projects switcher and list (#1519, #1520).
    (
        projects_picker::PROJECTS_ICON,
        include_bytes!("../../okilum-shell/assets/icons/projects.svg"),
    ),
    (
        projects_picker::CODE_ICON,
        include_bytes!("../../okilum-shell/assets/icons/project-code.svg"),
    ),
    (
        projects_picker::KNOWLEDGE_ICON,
        include_bytes!("../../okilum-shell/assets/icons/project-knowledge.svg"),
    ),
    (
        projects_picker::HYBRID_ICON,
        include_bytes!("../../okilum-shell/assets/icons/project-hybrid.svg"),
    ),
    (
        projects_picker::ACTIVITY_ICON,
        include_bytes!("../../okilum-shell/assets/icons/activity.svg"),
    ),
    (
        READER_LIST_ICON,
        include_bytes!("../../okilum-shell/assets/icons/list.svg"),
    ),
    (
        READER_LINK_ICON,
        include_bytes!("../../okilum-shell/assets/icons/link.svg"),
    ),
    (
        SYMBOL,
        include_bytes!("../../okilum-shell/assets/brand/symbol-primary.svg"),
    ),
    (
        REVERSED_SYMBOL,
        include_bytes!("../../okilum-shell/assets/brand/symbol-reversed.svg"),
    ),
    (
        ICON_LIGHT,
        include_bytes!("../../okilum-shell/assets/brand/app-icon-light.svg"),
    ),
    (
        ICON_DARK,
        include_bytes!("../../okilum-shell/assets/brand/app-icon-dark.svg"),
    ),
];

/// Keep the toolkit's functional icons while adding the approved Okilum mark.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = IMAGES.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        // The full Lucide set for project icons (#1627), unpacked on first use.
        if path.starts_with(crate::lucide::ASSET_PREFIX) {
            return Ok(crate::lucide::load(path).map(Cow::Owned));
        }
        if path.starts_with(crate::file_glyph::ASSET_PREFIX) {
            return Ok(crate::file_glyph::load(path).map(Cow::Owned));
        }
        gpui_kit_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut paths = gpui_kit_assets::Assets.list(path)?;
        paths.extend(
            IMAGES
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| (*name).into()),
        );
        Ok(paths)
    }
}

/// Register complete Latin+Cyrillic faces at native weights, without subset
/// family collisions. Errors propagate to startup rather than silently changing
/// the approved typography. Other scripts still use platform fallback. Noto
/// Sans ships its italic: no platform synthesizes one for an app font (#1009).
pub fn load_fonts(cx: &App) -> anyhow::Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-400.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-500.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-600.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-700.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-italic-400.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-italic-500.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-italic-600.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/noto-sans-italic-700.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/cascadia-code-400.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/cascadia-code-500.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/cascadia-code-600.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../okilum-shell/assets/brand/fonts/cascadia-code-700.ttf"
        )),
    ])
}

/// A user-selectable color theme (#349). Every theme is a pure token set: the
/// default `Okilum` is `interface-tokens.json` + `reader-tokens.json`, the others
/// are `assets/themes/<key>.json`. Light and dark stay a separate choice
/// (`AppearancePreference`); each theme defines both variants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeId {
    #[default]
    Okilum,
    Graphite,
    Paper,
    HighContrast,
    Nord,
    /// After Obsidianite for Obsidian (#3152), colours only.
    Obsidianite,
}

impl ThemeId {
    pub const ALL: [Self; 6] = [
        Self::Okilum,
        Self::Graphite,
        Self::Paper,
        Self::HighContrast,
        Self::Nord,
        Self::Obsidianite,
    ];

    /// Stable key for app config and token files.
    pub fn key(self) -> &'static str {
        match self {
            Self::Okilum => "okilum",
            Self::Graphite => "graphite",
            Self::Paper => "paper",
            Self::HighContrast => "high-contrast",
            Self::Nord => "nord",
            Self::Obsidianite => "obsidianite",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Okilum => "Okilum",
            Self::Graphite => "Graphite",
            Self::Paper => "Paper",
            Self::HighContrast => "High contrast",
            Self::Nord => "Nord",
            Self::Obsidianite => "Obsidianite",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.key() == key)
    }

    fn tokens(self) -> Option<&'static str> {
        match self {
            Self::Okilum => None,
            Self::Graphite => Some(include_str!(
                "../../okilum-shell/assets/themes/graphite.json"
            )),
            Self::Paper => Some(include_str!("../../okilum-shell/assets/themes/paper.json")),
            Self::HighContrast => Some(include_str!(
                "../../okilum-shell/assets/themes/high-contrast.json"
            )),
            Self::Nord => Some(include_str!("../../okilum-shell/assets/themes/nord.json")),
            Self::Obsidianite => Some(include_str!(
                "../../okilum-shell/assets/themes/obsidianite.json"
            )),
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|theme| *theme == self)
            .unwrap_or(0)
    }
}

/// The selected theme. One app-wide choice, never per vault or in notes.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThemeChoice(pub ThemeId);
impl gpui::Global for ThemeChoice {}

pub fn theme_id(cx: &App) -> ThemeId {
    cx.try_global::<ThemeChoice>()
        .map(|choice| choice.0)
        .unwrap_or_default()
}

/// Interface-owned surface/control aliases plus brand-owned status colors.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub canvas: Hsla,
    pub surface: Hsla,
    pub surface_raised: Hsla,
    pub sidebar: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub border: Hsla,
    pub border_subtle: Hsla,
    pub selected: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub focus: Hsla,
    pub link: Hsla,
    pub tile: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub info: Hsla,
    /// Text and icons on a filled status color.
    pub on_status: Hsla,
}

/// Reader-only roles from `reader-tokens.json` (docs/design/reader.md). Reader
/// components read colors from here or from `Palette`, never from literals.
#[derive(Clone, Copy, Debug)]
pub struct ReaderPalette {
    /// Quiet warning status-line surface; text uses the theme's AA/AAA text.
    pub warning_tint: Hsla,
    pub text_faint: Hsla,
    /// The theme's `heading` token (#3147), a hue apart from `link` so a
    /// heading never reads as clickable. Renderers draw `headings`, which
    /// fall back to it; tests check the token itself.
    #[cfg_attr(not(test), allow(dead_code))]
    pub heading: Hsla,
    /// H1..H6 (index 0 = H1): the optional `heading1`..`heading6` tokens,
    /// each falling back to `heading` (#3153).
    pub headings: [Hsla; 6],
    pub hover: Hsla,
    pub missing_link: Hsla,
    pub code_bg: Hsla,
    pub code_border: Hsla,
    pub callout_question: Hsla,
    pub callout_important: Hsla,
    /// `<mark>` background; translucent so it reads over any surface.
    pub highlight: Hsla,
    /// Literal Find match and current-match backgrounds from reader tokens.
    pub find_match: Hsla,
    pub find_current: Hsla,
    /// High-contrast non-text scrollbar roles, separate from text highlights.
    pub find_mark: Hsla,
    pub find_mark_current: Hsla,
    pub find_mark_track: Hsla,
    /// Dims the document under an overlay.
    pub scrim: Hsla,
    /// Theme decoration slots (#3154): heading rule, `hr`, blockquote, link
    /// marker, bold gradient. Empty for themes that fill none.
    pub decorations: gpui_base::text::TextDecorations,
    /// The `codeLanguage` decoration slot (#3486): the fenced code block's
    /// language label as a chip. `None` keeps the plain muted label.
    pub code_language: Option<CodeLanguageBadge>,
}

/// Paint for the existing code block language label (#3486, #3555).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CodeLanguageBadge {
    pub color: Hsla,
    /// The rounded chip behind the label; `None` draws no chip.
    pub background: Option<Hsla>,
}

/// Status roles may fall back to the brand tokens; every other role must be
/// named by the theme itself so no theme silently inherits a foreign surface.
const STATUS_KEYS: [&str; 4] = ["success", "warning", "danger", "info"];

/// `#rrggbb` or `#rrggbbaa`.
fn parse_color(hex: &str) -> Hsla {
    let hex = hex.trim_start_matches('#');
    let value = u32::from_str_radix(hex, 16).expect("validated color token");
    match hex.len() {
        6 => rgb(value).into(),
        8 => gpui::rgba(value).into(),
        _ => panic!("color token must be #rrggbb or #rrggbbaa: {hex}"),
    }
}

/// `#rrggbbaa` for APIs that take color strings (HTML attributes).
pub fn css_color(color: Hsla) -> String {
    let c = gpui::Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        byte(c.r),
        byte(c.g),
        byte(c.b),
        byte(c.a)
    )
}

type ThemeTokens = [(Palette, ReaderPalette); 2];

fn resolve(theme: ThemeId) -> ThemeTokens {
    let parse = |json: &str| -> serde_json::Value {
        serde_json::from_str(json).expect("validated token file")
    };
    let brand = parse(include_str!(
        "../../okilum-shell/assets/brand/brand-tokens.json"
    ));
    let (layers, own): (Vec<serde_json::Value>, &str) = match theme.tokens() {
        None => (
            vec![
                parse(include_str!(
                    "../../okilum-shell/assets/brand/interface-tokens.json"
                )),
                parse(include_str!(
                    "../../okilum-shell/assets/reader/reader-tokens.json"
                )),
            ],
            "themes",
        ),
        Some(json) => (vec![parse(json)], "modes"),
    };
    ["light", "dark"].map(|mode| {
        let color = |key: &str| -> Hsla {
            let value = layers
                .iter()
                .find_map(|layer| layer[own][mode].get(key))
                .or_else(|| {
                    STATUS_KEYS
                        .contains(&key)
                        .then(|| &brand["themes"][mode][key])
                })
                .unwrap_or_else(|| panic!("theme {} {mode} lacks {key}", theme.key()));
            parse_color(value.as_str().expect("validated color string"))
        };
        let decorations = layers
            .iter()
            .find_map(|layer| layer.get("decorations").and_then(|d| d.get(mode)));
        // Optional per-level heading tokens (#3153) fall back to `heading`.
        let heading_level = |level: usize| -> Hsla {
            layers
                .iter()
                .find_map(|layer| layer[own][mode].get(format!("heading{level}")))
                .map(|value| parse_color(value.as_str().expect("validated color string")))
                .unwrap_or_else(|| color("heading"))
        };
        (
            Palette {
                canvas: color("canvas"),
                surface: color("surface"),
                surface_raised: color("surfaceRaised"),
                sidebar: color("sidebar"),
                text: color("text"),
                text_muted: color("textMuted"),
                border: color("border"),
                border_subtle: color("borderSubtle"),
                selected: color("selected"),
                accent: color("accent"),
                on_accent: color("onAccent"),
                focus: color("focus"),
                link: color("link"),
                tile: color("tile"),
                success: color("success"),
                warning: color("warning"),
                danger: color("danger"),
                info: color("info"),
                on_status: color("onStatus"),
            },
            ReaderPalette {
                warning_tint: color("warningTint"),
                text_faint: color("textFaint"),
                heading: color("heading"),
                headings: std::array::from_fn(|ix| heading_level(ix + 1)),
                hover: color("hover"),
                missing_link: color("missingLink"),
                code_bg: color("codeBg"),
                code_border: color("codeBorder"),
                callout_question: color("calloutQuestion"),
                callout_important: color("calloutImportant"),
                highlight: color("highlight"),
                find_match: color("findMatch"),
                find_current: color("findCurrent"),
                find_mark: color("findMark"),
                find_mark_current: color("findMarkCurrent"),
                find_mark_track: color("findMarkTrack"),
                scrim: color("scrim"),
                decorations: parse_decorations(decorations),
                code_language: parse_code_language(decorations),
            },
        )
    })
}

/// The slot names a theme's `decorations.<mode>` may fill (#3154); the
/// theme test rejects any other.
#[cfg(test)]
const DECORATION_SLOTS: [&str; 11] = [
    "headingRule",
    "hr",
    "blockquote",
    "linkMarker",
    "bold",
    "italic",
    "listMarker",
    "formattingMark",
    "codeLanguage",
    "taskBox",
    "tag",
];

/// Theme decoration slots from a theme file's `decorations.<mode>` (#3154).
/// A missing slot stays empty, and the renderer then draws as it did before
/// slots existed. Lengths, heights and bottoms are shares (0..=1) of the box
/// or line; thicknesses are pixels; angles are CSS degrees.
fn parse_decorations(json: Option<&serde_json::Value>) -> gpui_base::text::TextDecorations {
    use gpui_base::text::{
        BlockquoteDecoration, BlockquoteLeadMark, Gradient, GradientBar, HorizontalRule,
        HrOrnament, LinkMarker, OrnamentGlyph, TagDecoration, TaskBox, TextDecorations,
    };
    let Some(json) = json else {
        return TextDecorations::default();
    };
    let color = |v: &serde_json::Value, key: &str| -> Option<Hsla> {
        v.get(key)
            .map(|c| parse_color(c.as_str().expect("validated decoration colour")))
    };
    let number = |v: &serde_json::Value, key: &str, default: f32| -> f32 {
        v.get(key).map_or(default, |n| {
            n.as_f64().expect("validated decoration number") as f32
        })
    };
    let gradient = |v: &serde_json::Value, angle: f32| -> Option<Gradient> {
        Some(Gradient::new(
            number(v, "angle", angle),
            color(v, "from")?,
            color(v, "to")?,
        ))
    };
    let bar = |v: &serde_json::Value, length: f32, thickness: f32| -> Option<GradientBar> {
        Some(GradientBar {
            gradient: gradient(v, 90.)?,
            length: number(v, "length", length),
            thickness: px(number(v, "thickness", thickness)),
        })
    };
    TextDecorations {
        heading_rule: json.get("headingRule").and_then(|v| bar(v, 1., 1.)),
        horizontal_rule: json.get("hr").and_then(|v| {
            Some(HorizontalRule {
                edge: color(v, "edge")?,
                middle: color(v, "middle")?,
                thickness: px(number(v, "thickness", 1.)),
                // #3252: a theme's `hr::after`, e.g. Obsidianite's rotated `§`.
                ornament: v.get("ornament").and_then(|o| {
                    Some(HrOrnament {
                        glyph: OrnamentGlyph::from_text(o.get("glyph")?.as_str()?)?,
                        color: color(o, "color")?,
                        rotate: number(o, "rotate", 0.),
                        size: px(number(o, "size", 16.)),
                        gap: px(number(o, "gap", 8.)),
                    })
                }),
            })
        }),
        blockquote: json.get("blockquote").map(|v| BlockquoteDecoration {
            background: v.get("background").and_then(|g| gradient(g, 135.)),
            border: color(v, "border"),
            top_bar: v.get("topBar").and_then(|b| bar(b, 0.6, 2.)),
            bottom_bar: v.get("bottomBar").and_then(|b| bar(b, 0.25, 2.)),
            // Legacy theme JSON uses "text": "!!" for the fixed ornament.
            lead_mark: v.get("leadMark").and_then(|m| {
                BlockquoteLeadMark::new(m.get("text")?.as_str()?, color(m, "color")?)
            }),
        }),
        link_marker: json.get("linkMarker").and_then(|v| {
            Some(LinkMarker {
                fill: gradient(v, 90.)?,
                height: number(v, "height", 0.2),
                bottom: number(v, "bottom", 0.94),
            })
        }),
        bold: json.get("bold").and_then(|v| gradient(v, 90.)),
        // #3151: a theme's `em` colour, e.g. Obsidianite's purple italics.
        italic: json.get("italic").and_then(|v| color(v, "color")),
        // #3482: list bullets and numbers, e.g. Obsidianite's accent.
        list_marker: json.get("listMarker").and_then(|v| color(v, "color")),
        formatting_mark: json.get("formattingMark").and_then(|v| color(v, "color")),
        task_box: json.get("taskBox").and_then(|v| {
            let size = number(v, "size", 0.);
            let radius = number(v, "radius", 0.);
            let border_width = number(v, "borderWidth", 0.);
            (size.is_finite() && size > 0. && radius >= 0. && border_width >= 0.).then_some(())?;
            Some(TaskBox {
                size: px(size),
                radius: px(radius.min(size / 2.)),
                border: color(v, "border")?,
                border_width: px(border_width.min(size / 2.)),
                checked_fill: color(v, "checkedFill")?,
                checked_text: color(v, "checkedText")?,
            })
        }),
        tag: json.get("tag").and_then(|v| {
            let radius = number(v, "radius", 0.);
            (radius.is_finite() && radius >= 0.).then_some(())?;
            Some(TagDecoration {
                color: color(v, "color")?,
                background: color(v, "background"),
                radius: px(radius),
                // Legacy theme files may set `italic`. Keep the Reader's
                // source font runs independent of the selected palette.
                italic: false,
            })
        }),
        // Filled from the Reader palette's `highlight`, not a theme slot.
        highlight: None,
    }
}

fn tokens(theme: ThemeId, dark: bool) -> (Palette, ReaderPalette) {
    static TOKENS: OnceLock<Vec<ThemeTokens>> = OnceLock::new();
    TOKENS.get_or_init(|| ThemeId::ALL.map(resolve).to_vec())[theme.index()][usize::from(dark)]
}

/// Both variants of a theme, for previews that must not depend on the live mode.
pub fn theme_palette(theme: ThemeId, dark: bool) -> Palette {
    tokens(theme, dark).0
}

/// The `codeLanguage` slot: `{color, background?}`. Legacy `uppercase`
/// fields are ignored so the palette never changes the shaped label.
fn parse_code_language(json: Option<&serde_json::Value>) -> Option<CodeLanguageBadge> {
    let slot = json?.get("codeLanguage")?;
    let slot_color = |key: &str| {
        slot.get(key)
            .map(|c| parse_color(c.as_str().expect("validated decoration colour")))
    };
    Some(CodeLanguageBadge {
        color: slot_color("color")?,
        background: slot_color("background"),
    })
}

pub fn reader_palette_for_theme(theme: &Theme) -> ReaderPalette {
    tokens(applied_theme(), theme.is_dark()).1
}

pub fn reader_palette(cx: &App) -> ReaderPalette {
    tokens(theme_id(cx), Theme::global(cx).is_dark()).1
}

/// For render callbacks that have no `App` (link presentation closures). Kept in
/// step with the live theme by `apply_theme`.
/// The app has one `App`, so one process-wide value is exact. Tests run one
/// `App` per thread in the same process: a process-wide value let one test's
/// `apply_theme` repaint another test's Reader text in its theme. Test builds
/// keep it per thread.
#[cfg(not(any(test, feature = "test-support")))]
mod applied {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static DARK: AtomicBool = AtomicBool::new(false);
    static THEME: AtomicUsize = AtomicUsize::new(0);
    pub(super) fn store(dark: bool, theme: usize) {
        DARK.store(dark, Ordering::Relaxed);
        THEME.store(theme, Ordering::Relaxed);
    }
    pub(super) fn load() -> (bool, usize) {
        (DARK.load(Ordering::Relaxed), THEME.load(Ordering::Relaxed))
    }
}
#[cfg(any(test, feature = "test-support"))]
mod applied {
    use std::cell::Cell;
    thread_local! {
        static APPLIED: Cell<(bool, usize)> = const { Cell::new((false, 0)) };
    }
    pub(super) fn store(dark: bool, theme: usize) {
        APPLIED.with(|applied| applied.set((dark, theme)));
    }
    pub(super) fn load() -> (bool, usize) {
        APPLIED.with(Cell::get)
    }
}

fn applied_theme() -> ThemeId {
    ThemeId::ALL
        .get(applied::load().1)
        .copied()
        .unwrap_or_default()
}

pub fn reader_palette_current() -> ReaderPalette {
    tokens(applied_theme(), applied::load().0).1
}

/// A theme's optional task checkbox animation (#3155): `motion.taskCheck`
/// in its token file, `{"durationMs": 1..=600, "bounce": 0..=0.5}`. Absent, the
/// box toggles with no motion. Live Preview runs it only on a click.
fn task_check_slot(theme: ThemeId) -> Option<TaskCheckAnimation> {
    let file: serde_json::Value =
        serde_json::from_str(theme.tokens()?).expect("validated token file");
    let slot = file.get("motion")?.get("taskCheck")?;
    let duration = slot["durationMs"]
        .as_u64()
        .filter(|ms| (1..=600).contains(ms))
        .unwrap_or_else(|| panic!("theme {} taskCheck.durationMs must be 1..=600", theme.key()));
    let bounce = slot["bounce"]
        .as_f64()
        .filter(|bounce| (0. ..=0.5).contains(bounce))
        .unwrap_or_else(|| panic!("theme {} taskCheck.bounce must be 0..=0.5", theme.key()));
    Some(TaskCheckAnimation::new(
        std::time::Duration::from_millis(duration),
        bounce as f32,
    ))
}

pub fn task_check_animation(theme: ThemeId) -> Option<TaskCheckAnimation> {
    static SLOTS: OnceLock<Vec<Option<TaskCheckAnimation>>> = OnceLock::new();
    SLOTS.get_or_init(|| ThemeId::ALL.map(task_check_slot).to_vec())[theme.index()]
}

pub fn palette(cx: &App) -> Palette {
    tokens(theme_id(cx), Theme::global(cx).is_dark()).0
}

/// The code syntax palette of a theme and mode (#3156). A theme may name an
/// optional `syntax` map per mode, keyed by tree-sitter capture name
/// (`comment`, `string`, `keyword`, `function`, `type`, …). Each entry sets
/// the colour of that capture and of its dotted children it does not name
/// itself (`string` also colours `string.escape`). Everything else, font
/// style and weight included, stays the toolkit's palette for the mode, so a
/// theme changes colours only and never adds a font run. A theme without
/// `syntax` gets the toolkit's own `Arc`, unchanged from before.
///
/// One `Arc` per theme and mode for the whole run: consumers compare by
/// pointer, so re-applying the same theme re-highlights nothing.
pub fn syntax_theme(theme: ThemeId, dark: bool) -> std::sync::Arc<HighlightTheme> {
    static THEMES: OnceLock<Vec<[std::sync::Arc<HighlightTheme>; 2]>> = OnceLock::new();
    THEMES.get_or_init(|| {
        ThemeId::ALL
            .map(|theme| [false, true].map(|dark| build_syntax_theme(theme, dark)))
            .to_vec()
    })[theme.index()][usize::from(dark)]
    .clone()
}

/// `string.special.symbol`, `string.special`, `string`: most specific first.
fn capture_and_parents(capture: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(capture), |name| {
        name.rsplit_once('.').map(|(parent, _)| parent)
    })
}

fn build_syntax_theme(theme: ThemeId, dark: bool) -> std::sync::Arc<HighlightTheme> {
    let base = if dark {
        HighlightTheme::default_dark()
    } else {
        HighlightTheme::default_light()
    };
    let Some(json) = theme.tokens() else {
        return base;
    };
    let mode = if dark { "dark" } else { "light" };
    let file: serde_json::Value = serde_json::from_str(json).expect("validated token file");
    let Some(own) = file["modes"][mode].get("syntax") else {
        return base;
    };
    let own = own
        .as_object()
        .unwrap_or_else(|| panic!("theme {} {mode} syntax must be an object", theme.key()));
    let mut value = serde_json::to_value(&*base).expect("highlight theme serializes");
    let syntax = value["style"]["syntax"]
        .as_object_mut()
        .expect("highlight theme has syntax colours");
    for (capture, color) in own {
        assert!(
            syntax.contains_key(capture),
            "theme {} {mode} syntax names unknown capture {capture}",
            theme.key()
        );
        let color = color.as_str().unwrap_or_else(|| {
            panic!(
                "theme {} {mode} syntax {capture} is not a colour",
                theme.key()
            )
        });
        parse_color(color);
    }
    for (capture, style) in syntax.iter_mut() {
        let Some(color) = capture_and_parents(capture).find_map(|name| own.get(name)) else {
            continue;
        };
        if style.is_null() {
            *style = serde_json::json!({});
        }
        style["color"] = color.clone();
    }
    value["name"] = format!("Okilum {} {mode}", theme.name()).into();
    std::sync::Arc::new(serde_json::from_value(value).expect("syntax theme deserializes"))
}

/// Per-vault accent (#774), like Chrome profile colours: a dot at the vault
/// name and a 2 px line along the window top. The theme stays app-wide.
/// Each preset has a light and a dark value, both at least 3:1 against
/// every theme's surfaces (WCAG 1.4.11, checked in tests). A custom colour
/// (#1399) keeps the RGB the user typed as the preference and is shown
/// through `display`, which adapts it per theme and mode to the same 3:1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultColor {
    Red,
    Orange,
    Amber,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
    /// The authored `#rrggbb`, as red, green and blue bytes.
    Custom([u8; 3]),
}

impl VaultColor {
    /// The presets, in swatch order. A custom colour is not a preset.
    pub const ALL: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Amber,
        Self::Green,
        Self::Teal,
        Self::Blue,
        Self::Purple,
        Self::Pink,
    ];

    /// Stable key for app preferences: the preset name, or a custom colour
    /// as canonical lowercase `#rrggbb`. Preset keys never start with `#`.
    pub fn key(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Amber => "amber",
            Self::Green => "green",
            Self::Teal => "teal",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Pink => "pink",
            Self::Custom([r, g, b]) => return Cow::Owned(format!("#{r:02x}{g:02x}{b:02x}")),
        })
    }

    /// A stored key: a preset name, or a custom `#rrggbb` in either case.
    /// Anything else (a preset from a newer build) is `None`.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|color| color.key() == key)
            .or_else(|| Self::from_hex(key))
    }

    /// Exactly `#` and six hex digits, case-insensitive. Shorthand, alpha,
    /// a missing `#`, signs or any other text is not a colour.
    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some(Self::Custom([byte(0)?, byte(2)?, byte(4)?]))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Amber => "Amber",
            Self::Green => "Green",
            Self::Teal => "Teal",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Pink => "Pink",
            Self::Custom(_) => "Custom",
        }
    }

    /// The colour as chosen: a preset's mode value, or the authored RGB.
    fn value(self, dark: bool) -> Hsla {
        let (light, dark_value) = match self {
            Self::Red => (0xdc2626, 0xf87171),
            Self::Orange => (0xc2410c, 0xfb923c),
            Self::Amber => (0xa16207, 0xfbbf24),
            Self::Green => (0x15803d, 0x4ade80),
            Self::Teal => (0x0f766e, 0x2dd4bf),
            Self::Blue => (0x2563eb, 0x60a5fa),
            Self::Purple => (0x9333ea, 0xc084fc),
            Self::Pink => (0xdb2777, 0xf472b6),
            Self::Custom([r, g, b]) => {
                let value = u32::from_be_bytes([0, r, g, b]);
                (value, value)
            }
        };
        rgb(if dark { dark_value } else { light }).into()
    }

    /// The colour drawn in `theme`: presets as they are; a custom colour
    /// with its lightness moved (hue and saturation kept) only as far as
    /// needed to reach 3:1 on the canvas, surface and sidebar — darker on a
    /// light theme, lighter on a dark one. The stored preference is not
    /// changed, so it shows as typed wherever it is already visible.
    pub fn display(self, theme: ThemeId, dark: bool) -> Hsla {
        let authored = self.value(dark);
        if !matches!(self, Self::Custom(_)) {
            return authored;
        }
        let p = tokens(theme, dark).0;
        let visible = |color: Hsla| {
            [p.canvas, p.surface, p.sidebar]
                .into_iter()
                .all(|bg| contrast_ratio(color, bg) >= MARK_MIN_CONTRAST)
        };
        // White on a dark theme and black on a light one always pass (tested),
        // so the walk ends at the first visible lightness or at that end.
        let end = if dark { 1. } else { 0. };
        let mut shown = authored;
        while shown.l != end && !visible(shown) {
            shown.l = if dark {
                (shown.l + LIGHTNESS_STEP).min(1.)
            } else {
                (shown.l - LIGHTNESS_STEP).max(0.)
            };
        }
        shown
    }

    pub fn color(self, cx: &App) -> Hsla {
        self.display(theme_id(cx), Theme::global(cx).is_dark())
    }

    /// The title bar tinted with this colour (#1050): the vault colour laid
    /// over `bar` at a low strength, halved in an inactive window so the
    /// focused one stands out. Strength is tested for AA text contrast.
    pub fn title_tint(self, bar: Hsla, dark: bool, active: bool) -> Hsla {
        self.title_tint_in(applied_theme(), bar, dark, active)
    }

    /// `title_tint` for an explicit theme, so tests need no global state.
    fn title_tint_in(self, theme: ThemeId, bar: Hsla, dark: bool, active: bool) -> Hsla {
        let (light, dark_strength) = TITLE_TINT_STRENGTH;
        let strength = if dark { dark_strength } else { light } * if active { 1. } else { 0.5 };
        bar.blend(self.display(theme, dark).opacity(strength))
    }
}

/// WCAG 1.4.11 non-text contrast for vault marks.
const MARK_MIN_CONTRAST: f32 = 3.0;
/// How far one adaptation step moves a custom colour's HSL lightness.
const LIGHTNESS_STEP: f32 = 0.005;

/// WCAG 2.x relative luminance of an opaque color.
fn relative_luminance(color: Hsla) -> f32 {
    let c = gpui::Rgba::from(color);
    let channel = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let (a, b) = (relative_luminance(a), relative_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Light / dark tint strength, chosen by Oleg from Linux frames (#1050).
const TITLE_TINT_STRENGTH: (f32, f32) = (0.12, 0.18);

/// Names the brand families on the theme. Called right after
/// `gpui_component::init` too, so the toolkit's deferred probes for its
/// platform-default UI and monospace fonts see an explicit choice and skip
/// their font lookups on the start-up path (#3797).
pub fn name_fonts(cx: &mut App) {
    let t = Theme::global_mut(cx);
    t.font_family = SANS_FONT.into();
    t.mono_font_family = MONO_FONT.into();
}

/// Reapply after `Theme::sync_system_appearance` or `Theme::change`, which resets
/// component colors. Code syntax colours come from the theme (#3156), else
/// the toolkit's palette for the mode.
pub fn apply_theme(cx: &mut App) {
    let p = palette(cx);
    let dark = Theme::global(cx).is_dark();
    applied::store(dark, theme_id(cx).index());
    // Paint-only: editors read it at the next click, nothing re-parses.
    match task_check_animation(theme_id(cx)) {
        Some(animation) => cx.set_global(animation),
        None if cx.has_global::<TaskCheckAnimation>() => {
            cx.remove_global::<TaskCheckAnimation>();
        }
        None => {}
    }
    let syntax = syntax_theme(theme_id(cx), dark);
    name_fonts(cx);
    let t = Theme::global_mut(cx);
    t.highlight_theme = syntax;
    t.font_size = px(CHROME_FONT_SIZE);
    t.mono_font_size = px(MONO_FONT_SIZE);
    t.radius = px(CONTROL_RADIUS);
    t.radius_lg = px(CONTROL_RADIUS);
    t.background = p.canvas;
    t.foreground = p.text;
    t.accent = p.selected;
    t.accent_foreground = p.text;
    t.border = p.border;
    // The toolkit names its input border token `input`. Keep idle fields
    // visible on the neutral surface; input_background derives its fill.
    t.input = p.border;
    t.caret = p.text;
    // Keep both the OFF track and its thumb visible on the reading surface.
    t.switch = p.text_muted;
    t.switch_thumb = p.canvas;
    t.muted = p.surface_raised;
    t.muted_foreground = p.text_muted;
    t.popover = p.surface;
    t.popover_foreground = p.text;
    t.primary = p.accent;
    t.primary_foreground = p.on_accent;
    t.primary_hover = p.accent.darken(0.04);
    t.primary_active = p.accent.darken(0.08);
    t.secondary = p.surface_raised;
    t.secondary_foreground = p.text;
    t.secondary_hover = p.selected;
    t.secondary_active = p.selected;
    t.button = p.surface_raised;
    t.button_foreground = p.text;
    t.button_hover = p.selected;
    t.button_active = p.selected;
    t.button_primary = t.primary;
    t.button_primary_foreground = t.primary_foreground;
    t.button_primary_hover = t.primary_hover;
    t.button_primary_active = t.primary_active;
    t.button_secondary = t.secondary;
    t.button_secondary_foreground = t.secondary_foreground;
    t.button_secondary_hover = t.secondary_hover;
    t.button_secondary_active = t.secondary_active;
    t.ring = p.focus;
    t.link = p.link;
    t.link_hover = p.link;
    t.link_active = p.link;
    t.selection = p.accent.opacity(0.22);
    t.sidebar = p.sidebar;
    t.sidebar_foreground = p.text;
    t.sidebar_border = p.border_subtle;
    t.sidebar_accent = p.selected;
    t.sidebar_accent_foreground = p.text;
    t.sidebar_primary = p.accent;
    t.sidebar_primary_foreground = p.on_accent;
    t.colors.list = p.surface;
    t.list_hover = p.surface_raised;
    t.list_active = p.selected;
    t.list_active_border = p.focus;
    t.list_even = p.surface;
    t.list_head = p.surface_raised;
    t.title_bar = p.surface;
    t.title_bar_border = p.border_subtle;
    t.status_bar = p.surface;
    t.status_bar_border = p.border_subtle;
    t.window_border = p.border;
    t.tab = p.surface;
    t.tab_bar = p.surface_raised;
    t.tab_bar_segmented = p.surface_raised;
    t.tab_foreground = p.text_muted;
    t.tab_active = p.surface;
    t.tab_active_foreground = p.text;
    t.table = p.surface;
    t.table_even = p.surface_raised;
    t.table_hover = p.selected;
    t.table_active = p.selected;
    t.table_active_border = p.focus;
    t.table_head = p.surface_raised;
    t.table_head_foreground = p.text;
    t.table_foot = p.surface_raised;
    t.table_foot_foreground = p.text;
    t.table_row_border = p.border_subtle;
    t.scrollbar_thumb = p.border;
    t.scrollbar_thumb_hover = p.text_muted;
    t.group_box = p.surface;
    t.group_box_foreground = p.text;
    t.accordion = p.surface;
    t.drag_border = p.focus;
    t.drop_target = p.selected;
    t.progress_bar = p.accent;
    t.success = p.success;
    t.warning = p.warning;
    t.danger = p.danger;
    t.info = p.info;
    let on_status = p.on_status;
    t.danger_foreground = on_status;
    t.danger_hover = p.danger.darken(0.04);
    t.danger_active = p.danger.darken(0.08);
    t.button_danger = p.danger;
    t.button_danger_foreground = on_status;
    t.button_danger_hover = t.danger_hover;
    t.button_danger_active = t.danger_active;
    t.success_foreground = on_status;
    t.success_hover = p.success.darken(0.04);
    t.success_active = p.success.darken(0.08);
    t.button_success = p.success;
    t.button_success_foreground = on_status;
    t.button_success_hover = t.success_hover;
    t.button_success_active = t.success_active;
    t.warning_foreground = on_status;
    t.warning_hover = p.warning.darken(0.04);
    t.warning_active = p.warning.darken(0.08);
    t.button_warning = p.warning;
    t.button_warning_foreground = on_status;
    t.button_warning_hover = t.warning_hover;
    t.button_warning_active = t.warning_active;
    t.info_foreground = on_status;
    t.info_hover = p.info.darken(0.04);
    t.info_active = p.info.darken(0.08);
    t.button_info = p.info;
    t.button_info_foreground = on_status;
    t.button_info_hover = t.info_hover;
    t.button_info_active = t.info_active;

    // Styled controls read ThemeTokens, not only ThemeColor. Rebuild both so
    // system appearance flips cannot retain a previous palette's backgrounds.
    t.tokens = (&t.colors).into();
    Theme::sync_base(cx);
}

/// Standard secondary control for existing call sites. `.primary()`/`.ghost()`
/// can still select toolkit variants; geometry and semantic interaction survive.
#[cfg(all(unix, feature = "brain"))]
pub fn control(id: impl Into<ElementId>, _cx: &App) -> Button {
    Button::new(id)
        .secondary()
        .rounded(px(CONTROL_RADIUS))
        .h(px(CONTROL_HEIGHT))
        .px(px(12.))
}

#[cfg(all(unix, feature = "brain"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Quiet,
    Danger,
}

/// Native Button retains toolkit focus/disabled/loading/click behavior. The
/// instance sets geometry only, so semantic state colors remain effective.
#[cfg(all(unix, feature = "brain"))]
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    cx: &App,
) -> Button {
    let p = palette(cx);
    let button = control(id, cx).label(label);
    let button = match kind {
        ButtonKind::Primary => button.primary(),
        ButtonKind::Secondary => button.secondary(),
        ButtonKind::Quiet => button.ghost(),
        // Separate destructive text action; never a competing filled primary.
        ButtonKind::Danger => button.custom(
            ButtonCustomVariant::new(cx)
                .foreground(p.danger)
                .hover(p.danger.opacity(0.10))
                .active(p.danger.opacity(0.18))
                .shadow(false),
        ),
    };
    button.h(px(if kind == ButtonKind::Primary {
        PRIMARY_HEIGHT
    } else {
        CONTROL_HEIGHT
    }))
}

/// The mark's single color comes from the brand tokens, not from the selected
/// theme: the identity stays the same under every theme.
fn brand_mark(dark: bool) -> Hsla {
    static MARK: OnceLock<[Hsla; 2]> = OnceLock::new();
    MARK.get_or_init(|| {
        let brand: serde_json::Value = serde_json::from_str(include_str!(
            "../../okilum-shell/assets/brand/brand-tokens.json"
        ))
        .expect("validated brand tokens");
        // Primary symbol in brand blue; reversed symbol in the dark text color.
        [("light", "accent"), ("dark", "text")].map(|(mode, key)| {
            parse_color(brand["themes"][mode][key].as_str().expect("brand color"))
        })
    })[usize::from(dark)]
}

/// Canonical B geometry, rendered as the approved single-color symbol. SVG masks
/// intentionally do not pretend to support a multicolor app-icon background.
pub fn logo(size_px: f32, cx: &App) -> Svg {
    let dark = Theme::global(cx).is_dark();
    svg()
        .path(if dark { REVERSED_SYMBOL } else { SYMBOL })
        .size(px(size_px))
        .text_color(brand_mark(dark))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use gpui_component::IconNamed;
    use gpui_component::ThemeMode;

    #[test]
    fn quote_lead_mark_accepts_legacy_exclamation_pair() {
        for (text, paints_ornament) in [("!!", true), (" !! ", true), ("«", false), ("", false)] {
            let decorations = serde_json::json!({
                "blockquote": {
                    "border": "#123456",
                    "leadMark": { "text": text, "color": "#0fb6d6" },
                },
            });
            let quote = parse_decorations(Some(&decorations)).blockquote.unwrap();
            assert_eq!(quote.border, Some(parse_color("#123456")));
            assert_eq!(
                quote.lead_mark.map(|mark| mark.color),
                paints_ornament.then(|| parse_color("#0fb6d6")),
                "{text:?}",
            );
        }
    }

    #[test]
    fn applied_theme_set_by_another_test_thread_does_not_repaint_this_one() {
        // GPUI runs each test on its own thread in one process. #3153's
        // Obsidianite test ran next to the code-fence test and repainted its
        // Reader code surface through `reader_palette_for_theme`.
        let other = std::thread::spawn(|| {
            applied::store(false, ThemeId::Obsidianite.index());
            applied_theme()
        })
        .join()
        .unwrap();
        assert_eq!(
            other,
            ThemeId::Obsidianite,
            "positive control: the other thread applied it"
        );
        assert_eq!(
            applied_theme(),
            ThemeId::Okilum,
            "this thread keeps its own applied theme"
        );
        assert_eq!(
            reader_palette_current().code_bg,
            tokens(ThemeId::Okilum, false).1.code_bg
        );
    }

    #[test]
    fn viewer_state_and_extract_glyphs_are_embedded_in_runtime_assets() {
        use resvg::{tiny_skia, usvg};
        for path in [READER_LOCK_ICON, READER_DOWNLOAD_ICON] {
            let bytes = Assets
                .load(path)
                .unwrap()
                .expect("viewer glyph is embedded");
            let tree = usvg::Tree::from_data(&bytes, &usvg::Options::default()).unwrap();
            let mut pixels = tiny_skia::Pixmap::new(24, 24).unwrap();
            resvg::render(
                &tree,
                tiny_skia::Transform::identity(),
                &mut pixels.as_mut(),
            );
            assert!(
                pixels.pixels().iter().any(|pixel| pixel.alpha() > 0),
                "{path} paints visible pixels"
            );
        }
    }

    /// OS/2 fsSelection from a TrueType file's table directory.
    fn fs_selection(font: &[u8]) -> u16 {
        let be16 = |at: usize| u16::from_be_bytes([font[at], font[at + 1]]);
        let be32 = |at: usize| {
            u32::from_be_bytes([font[at], font[at + 1], font[at + 2], font[at + 3]]) as usize
        };
        let tables = be16(4) as usize;
        let os2 = (0..tables)
            .map(|i| 12 + 16 * i)
            .find(|&record| &font[record..record + 4] == b"OS/2")
            .expect("OS/2 table");
        be16(be32(os2 + 8) + 62)
    }

    #[test]
    fn noto_sans_embeds_italic_faces_beside_upright_ones() {
        // #1009: *emphasis* needs a real italic face; nothing synthesizes one.
        let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-shell/assets/brand/fonts");
        for weight in [400, 500, 600, 700] {
            let italic =
                std::fs::read(fonts.join(format!("noto-sans-italic-{weight}.ttf"))).unwrap();
            let upright = std::fs::read(fonts.join(format!("noto-sans-{weight}.ttf"))).unwrap();
            assert_eq!(fs_selection(&italic) & 1, 1, "{weight} italic bit");
            assert_eq!(fs_selection(&upright) & 1, 0, "{weight} upright control");
        }
        // The registration list itself, not a mention elsewhere in the file.
        let source = include_str!("brand.rs");
        let start = source.find("pub fn load_fonts").unwrap();
        let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
        for weight in [400, 500, 600, 700] {
            assert!(
                body.contains(&format!("fonts/noto-sans-italic-{weight}.ttf\"")),
                "{weight} italic is registered in load_fonts"
            );
        }
    }

    #[test]
    fn every_local_functional_icon_is_embedded() {
        let directory =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../okilum-shell/assets/icons");
        let mut checked = 0;
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.path().extension().is_none_or(|ext| ext != "svg") {
                continue;
            }
            let path = format!("icons/{}", entry.file_name().to_string_lossy());
            let bytes = Assets
                .load(&path)
                .unwrap()
                .unwrap_or_else(|| panic!("Missing {path}"));
            assert!(matches!(bytes, Cow::Borrowed(_)), "{path} must be embedded");
            assert_eq!(
                bytes.as_ref(),
                std::fs::read(entry.path()).unwrap(),
                "{path}"
            );
            checked += 1;
        }
        assert!(
            checked >= 19,
            "positive control: functional icon directory was read"
        );
    }

    #[test]
    fn toolbar_tree_and_caption_icons_are_embedded_even_with_debug_assertions() {
        for path in [
            gpui_component::IconName::PanelLeft,
            gpui_component::IconName::PanelRight,
            gpui_component::IconName::ArrowLeft,
            gpui_component::IconName::ArrowRight,
            gpui_component::IconName::Search,
            gpui_component::IconName::Ellipsis,
            gpui_component::IconName::Folder,
            gpui_component::IconName::FolderOpen,
            gpui_component::IconName::FileText,
            gpui_component::IconName::File,
            gpui_component::IconName::ChevronRight,
            gpui_component::IconName::ChevronDown,
            gpui_component::IconName::WindowMinimize,
            gpui_component::IconName::WindowMaximize,
            gpui_component::IconName::WindowRestore,
            gpui_component::IconName::WindowClose,
        ]
        .map(|icon| icon.path())
        .into_iter()
        .chain([CODE_VIEW_TABLE_ICON.into(), CODE_VIEW_TREE_ICON.into()])
        {
            let data = Assets.load(&path).unwrap().expect("Embedded icon");
            assert!(
                matches!(data, Cow::Borrowed(_)),
                "{path} must not read a build-host file"
            );
            assert!(std::str::from_utf8(&data).unwrap().contains("<svg"));
        }
    }

    /// WCAG 2.x relative luminance of an opaque color.
    fn luminance(color: Hsla) -> f32 {
        let c = gpui::Rgba::from(color);
        let channel = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
    }

    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn code2810_scrollbar_mark_roles_have_contrast_in_every_theme() {
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let (palette, reader) = tokens(theme, dark);
                for mark in [reader.find_mark, reader.find_mark_current] {
                    assert!(
                        contrast_ratio(mark, reader.find_mark_track) >= 3.,
                        "{} dark={dark}: track",
                        theme.key()
                    );
                    assert!(
                        contrast_ratio(mark, palette.canvas) >= 3.,
                        "{} dark={dark}: canvas",
                        theme.key()
                    );
                }
                assert_ne!(reader.find_mark, reader.find_match);
                assert_ne!(reader.find_mark_current, reader.find_current);
            }
        }
    }

    #[test]
    fn contrast_helper_matches_the_wcag_reference_points() {
        let black: Hsla = rgb(0x000000).into();
        let white: Hsla = rgb(0xffffff).into();
        assert!((contrast(black, white) - 21.).abs() < 0.01);
        assert!((contrast(white, white) - 1.).abs() < 0.01);
        // #767676 on white is the canonical 4.54:1 AA boundary grey.
        let grey: Hsla = rgb(0x767676).into();
        assert!((contrast(grey, white) - 4.54).abs() < 0.01);
    }

    /// Custom colours that stress the theme adaptation (#1399): the
    /// extremes, near-extremes on both sides, a mid grey and the primaries.
    const CUSTOM_EXTREMES: [&str; 14] = [
        "#000000", "#ffffff", "#010101", "#fefefe", "#0a0a0a", "#f5f5f5", "#1a1a2e", "#fff8dc",
        "#808080", "#ff0000", "#00ff00", "#0000ff", "#ffff00", "#00ffff",
    ];

    fn custom(hex: &str) -> VaultColor {
        VaultColor::from_hex(hex).unwrap_or_else(|| panic!("{hex} is a colour"))
    }

    /// The extremes plus every colour on a 16-level-per-channel grid.
    fn custom_samples() -> Vec<VaultColor> {
        let levels = (0..16u8).map(|level| level * 17);
        let mut samples: Vec<_> = CUSTOM_EXTREMES.iter().map(|hex| custom(hex)).collect();
        for r in levels.clone() {
            for g in levels.clone() {
                for b in levels.clone() {
                    samples.push(VaultColor::Custom([r, g, b]));
                }
            }
        }
        samples
    }

    /// #1050: a tinted title bar keeps its text and icons readable.
    #[test]
    fn tinted_title_bars_keep_text_readable() {
        // At the default strength, every preset and every custom sample
        // (#1399) in every theme keeps title text at AA and muted icons at
        // 3:1, active and inactive.
        let mut failures = Vec::new();
        let colors: Vec<_> = VaultColor::ALL
            .into_iter()
            .chain(custom_samples())
            .collect();
        assert!(colors.len() > 4096, "positive control: the grid is checked");
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let (p, _) = tokens(theme, dark);
                for &color in &colors {
                    for active in [true, false] {
                        let bar = color.title_tint_in(theme, p.surface, dark, active);
                        for (what, fg, min) in [("text", p.text, 4.5), ("muted", p.text_muted, 3.0)]
                        {
                            let ratio = contrast(fg, bar);
                            if ratio < min {
                                failures.push(format!(
                                    "{} {} {} active={active} {what}: {ratio:.2}",
                                    theme.key(),
                                    if dark { "dark" } else { "light" },
                                    color.key()
                                ));
                            }
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
        // Presets ignore the theme argument: the public form is the same.
        let (p, _) = tokens(ThemeId::Nord, true);
        assert_eq!(
            VaultColor::Teal.title_tint(p.surface, true, true),
            VaultColor::Teal.title_tint_in(ThemeId::Nord, p.surface, true, true)
        );
        // Positive control: the tint changes the bar, and less when inactive.
        let (p, _) = tokens(ThemeId::default(), false);
        let active = VaultColor::Green.title_tint(p.surface, false, true);
        let inactive = VaultColor::Green.title_tint(p.surface, false, false);
        assert!(contrast(active, p.surface) > contrast(inactive, p.surface));
        assert!(contrast(inactive, p.surface) > 1.0);
        let custom_tint =
            custom("#000000").title_tint_in(ThemeId::default(), p.surface, false, true);
        assert!(
            contrast(custom_tint, p.surface) > 1.0,
            "a custom colour tints too"
        );
    }

    /// #774: every vault colour stays a visible UI mark (3:1) on every
    /// surface it can be drawn against, in every theme and both modes.
    #[test]
    fn vault_colors_are_visible_in_every_theme() {
        let mut failures = Vec::new();
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let (p, _) = tokens(theme, dark);
                for color in VaultColor::ALL {
                    // Presets are drawn exactly as authored in every theme.
                    assert_eq!(color.display(theme, dark), color.value(dark));
                    for (name, bg) in [
                        ("canvas", p.canvas),
                        ("surface", p.surface),
                        ("sidebar", p.sidebar),
                    ] {
                        let ratio = contrast(color.value(dark), bg);
                        if ratio < 3.0 {
                            failures.push(format!(
                                "{} {} {} on {name}: {ratio:.2}",
                                theme.key(),
                                if dark { "dark" } else { "light" },
                                color.key()
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
        // Keys round-trip; unknown keys from a newer build show nothing.
        for color in VaultColor::ALL {
            assert_eq!(VaultColor::from_key(&color.key()), Some(color));
            assert!(!color.key().starts_with('#'), "presets never look custom");
        }
        assert_eq!(VaultColor::from_key("future-colour"), None);
        // Stored preset keys keep their exact, case-sensitive meaning.
        assert_eq!(VaultColor::from_key("teal"), Some(VaultColor::Teal));
        assert_eq!(VaultColor::from_key("Teal"), None);
    }

    /// #1399: a custom colour is `#RRGGBB` in either case, stored as
    /// canonical lowercase; nothing partial or ambiguous is a colour.
    #[test]
    fn custom_vault_colors_parse_strictly_and_round_trip_canonically() {
        for typed in ["#3A7BD5", "#3a7bd5", "#3A7bD5"] {
            let color = VaultColor::from_hex(typed).expect(typed);
            assert_eq!(color, VaultColor::Custom([0x3a, 0x7b, 0xd5]));
            assert_eq!(color.key(), "#3a7bd5");
            assert_eq!(VaultColor::from_key(&color.key()), Some(color));
            assert_eq!(VaultColor::from_key(typed), Some(color));
            assert_eq!(color.label(), "Custom");
        }
        for (hex, rgb) in [("#000000", [0, 0, 0]), ("#FFFFFF", [255, 255, 255])] {
            let color = custom(hex);
            assert_eq!(color, VaultColor::Custom(rgb));
            assert_eq!(color.key(), hex.to_ascii_lowercase());
        }
        // Every grid colour survives key -> from_key unchanged.
        for color in custom_samples() {
            assert_eq!(VaultColor::from_key(&color.key()), Some(color));
            assert_eq!(color.key().len(), 7);
        }
        for rejected in [
            "",
            "#",
            "#3",
            "#3a7",
            "#3a7b",
            "#3a7bd",
            "#3a7bd55",
            "#3a7bd5ff",
            "3a7bd5",
            "##3a7bd5",
            "#3a7bdg",
            "#+3a7bd",
            "#-3a7bd",
            " #3a7bd5",
            "#3a7bd5 ",
            "#3a 7bd",
            "＃3a7bd5",
            "#３a7bd5",
            "red",
            "rgb(1,2,3)",
        ] {
            assert_eq!(VaultColor::from_hex(rejected), None, "{rejected:?}");
        }
        // Positive control: the same checker accepts its own canonical form.
        assert!(VaultColor::from_hex("#0f766e").is_some());
    }

    /// #1399: whatever RGB is typed, the mark drawn in every theme and mode
    /// is at least 3:1 on the canvas, surface and sidebar. Where the typed
    /// colour already is, it is drawn exactly as typed; otherwise only its
    /// lightness moves (darker on light themes, lighter on dark ones), and
    /// only as far as the first visible step.
    #[test]
    fn custom_vault_colors_are_adapted_to_stay_visible_in_every_theme() {
        let mut failures = Vec::new();
        let mut adapted = 0;
        let mut kept = 0;
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let (p, _) = tokens(theme, dark);
                let backgrounds = [p.canvas, p.surface, p.sidebar];
                let visible =
                    |color: Hsla| backgrounds.iter().all(|bg| contrast(color, *bg) >= 3.0);
                for color in custom_samples() {
                    let authored = color.value(dark);
                    let shown = color.display(theme, dark);
                    let mode = if dark { "dark" } else { "light" };
                    if !visible(shown) {
                        failures.push(format!(
                            "{} {mode} {} not visible",
                            theme.key(),
                            color.key()
                        ));
                    }
                    if visible(authored) {
                        assert_eq!(shown, authored, "{} {mode} {}", theme.key(), color.key());
                        kept += 1;
                        continue;
                    }
                    adapted += 1;
                    assert_eq!(
                        (shown.h, shown.s, shown.a),
                        (authored.h, authored.s, authored.a)
                    );
                    if dark {
                        assert!(shown.l > authored.l, "lighter on a dark theme");
                    } else {
                        assert!(shown.l < authored.l, "darker on a light theme");
                    }
                    // Minimal: one step back toward the typed colour fails.
                    let back = Hsla {
                        l: shown.l
                            + if dark {
                                -LIGHTNESS_STEP
                            } else {
                                LIGHTNESS_STEP
                            },
                        ..shown
                    };
                    assert!(
                        !visible(back),
                        "{} {mode} {} moved too far",
                        theme.key(),
                        color.key()
                    );
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
        // Positive controls: both paths are exercised, and an unadapted
        // white mark really fails on a light surface (so would be caught).
        assert!(
            adapted > 1000 && kept > 1000,
            "adapted {adapted}, kept {kept}"
        );
        let light = tokens(ThemeId::Okilum, false).0;
        assert!(contrast(custom("#ffffff").value(false), light.surface) < 3.0);
        assert!(
            contrast(
                custom("#ffffff").display(ThemeId::Okilum, false),
                light.surface
            ) >= 3.0
        );
        // Black is kept on light themes and lifted on dark ones; white the reverse.
        for theme in ThemeId::ALL {
            assert_eq!(
                custom("#000000").display(theme, false),
                rgb(0x000000).into()
            );
            assert_eq!(custom("#ffffff").display(theme, true), rgb(0xffffff).into());
            assert_ne!(custom("#000000").display(theme, true), rgb(0x000000).into());
            assert_ne!(
                custom("#ffffff").display(theme, false),
                rgb(0xffffff).into()
            );
        }
    }

    /// #349: every theme, in both variants, keeps reading text at WCAG AA
    /// (AAA for the high-contrast theme) on every surface it is drawn on.
    #[test]
    fn every_theme_meets_wcag_contrast_for_text_muted_and_links() {
        let mut failures = Vec::new();
        for theme in ThemeId::ALL {
            let reading = if theme == ThemeId::HighContrast {
                7.0
            } else {
                4.5
            };
            for dark in [false, true] {
                let (p, r) = tokens(theme, dark);
                let mut check = |what: &str, fg: Hsla, bg: Hsla, min: f32| {
                    let ratio = contrast(fg, bg);
                    if ratio < min {
                        failures.push(format!(
                            "{} {}: {what} {ratio:.2} < {min}",
                            theme.key(),
                            if dark { "dark" } else { "light" }
                        ));
                    }
                };
                for (name, bg) in [
                    ("surface", p.surface),
                    ("canvas", p.canvas),
                    ("sidebar", p.sidebar),
                ] {
                    check(&format!("text on {name}"), p.text, bg, reading);
                    check(&format!("text-muted on {name}"), p.text_muted, bg, reading);
                }
                for (name, bg) in [("surface", p.surface), ("canvas", p.canvas)] {
                    check(&format!("link on {name}"), p.link, bg, reading);
                    check(&format!("heading on {name}"), r.heading, bg, reading);
                    for (ix, heading) in r.headings.into_iter().enumerate() {
                        check(&format!("H{} on {name}", ix + 1), heading, bg, reading);
                    }
                    check(
                        &format!("missing-link on {name}"),
                        r.missing_link,
                        bg,
                        reading,
                    );
                }
                for (name, bg) in [
                    ("code-bg", r.code_bg),
                    ("surface-raised", p.surface_raised),
                    ("selected", p.selected),
                    ("hover", r.hover),
                ] {
                    check(&format!("text on {name}"), p.text, bg, reading);
                }
                check("on-accent on accent", p.on_accent, p.accent, 4.5);
                check("text on warning-tint", p.text, r.warning_tint, reading);
                // Counts and hints are supplementary; still never below 3:1.
                let faint = if theme == ThemeId::HighContrast {
                    4.5
                } else {
                    3.0
                };
                check("text-faint on surface", r.text_faint, p.surface, faint);
                for (name, status) in [
                    ("success", p.success),
                    ("warning", p.warning),
                    ("danger", p.danger),
                    ("info", p.info),
                ] {
                    check(&format!("{name} on surface"), status, p.surface, 4.5);
                    check(&format!("on-status on {name}"), p.on_status, status, 4.5);
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn issue3147_every_theme_colours_headings_apart_from_text_and_links() {
        // Hue on the colour wheel, in degrees, for colours with visible chroma.
        let hue_gap = |a: Hsla, b: Hsla| {
            let gap = (a.h - b.h).abs() * 360.;
            gap.min(360. - gap)
        };
        let mut failures = Vec::new();
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let (p, r) = tokens(theme, dark);
                let mode = if dark { "dark" } else { "light" };
                if r.heading == p.text || r.heading.s < 0.15 {
                    failures.push(format!("{} {mode}: heading is not coloured", theme.key()));
                }
                let gap = hue_gap(r.heading, p.link);
                if gap < 25. {
                    failures.push(format!(
                        "{} {mode}: heading hue {gap:.0}° from link",
                        theme.key()
                    ));
                }
                // #3153: every level differs from body text and never reads
                // as a link. A level may sit near the link hue only when it is
                // a quiet tint (under half the link's chroma), like
                // Obsidianite's H2-H6.
                for (ix, &level) in r.headings.iter().enumerate() {
                    let h = ix + 1;
                    if level == p.text {
                        failures.push(format!("{} {mode}: H{h} is body text", theme.key()));
                    }
                    if hue_gap(level, p.link) < 25. && chroma(level) >= chroma(p.link) / 2. {
                        failures.push(format!("{} {mode}: H{h} reads as a link", theme.key()));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// HSL chroma, 0..1.
    fn chroma(c: Hsla) -> f32 {
        (1. - (2. * c.l - 1.).abs()) * c.s
    }

    #[test]
    fn issue3153_heading_levels_fall_back_to_the_heading_token() {
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let r = tokens(theme, dark).1;
                let file: serde_json::Value = match theme.tokens() {
                    Some(json) => serde_json::from_str::<serde_json::Value>(json).unwrap()["modes"]
                        [if dark { "dark" } else { "light" }]
                    .clone(),
                    None => serde_json::Value::Null,
                };
                for (ix, &level) in r.headings.iter().enumerate() {
                    match file.get(format!("heading{}", ix + 1)) {
                        Some(value) => assert_eq!(level, parse_color(value.as_str().unwrap())),
                        None => assert_eq!(level, r.heading, "{} H{}", theme.key(), ix + 1),
                    }
                }
            }
        }
        // Themes without per-level tokens keep one heading colour.
        let r = tokens(ThemeId::Graphite, true).1;
        assert!(r.headings.iter().all(|&level| level == r.heading));
    }

    #[test]
    fn themes_are_distinct_token_sets_with_stable_keys() {
        for theme in ThemeId::ALL {
            assert_eq!(ThemeId::from_key(theme.key()), Some(theme));
            if let Some(json) = theme.tokens() {
                let file: serde_json::Value = serde_json::from_str(json).unwrap();
                assert_eq!(file["schema"], "okilum-theme/v1");
                assert_eq!(file["id"], theme.key());
            }
        }
        assert_eq!(ThemeId::from_key("solarized"), None);
        for (i, a) in ThemeId::ALL.into_iter().enumerate() {
            for b in ThemeId::ALL.into_iter().skip(i + 1) {
                for dark in [false, true] {
                    let (a, b) = (theme_palette(a, dark), theme_palette(b, dark));
                    assert!(
                        a.surface != b.surface || a.accent != b.accent,
                        "two themes render the same"
                    );
                }
            }
        }
    }

    /// Capture names the toolkit palette knows, with its style for each.
    fn toolkit_syntax(dark: bool) -> Vec<(String, Option<gpui::HighlightStyle>)> {
        let base = if dark {
            HighlightTheme::default_dark()
        } else {
            HighlightTheme::default_light()
        };
        let value = serde_json::to_value(&*base).unwrap();
        value["style"]["syntax"]
            .as_object()
            .unwrap()
            .keys()
            .map(|name| (name.clone(), base.style(name)))
            .collect()
    }

    fn own_syntax(
        theme: ThemeId,
        dark: bool,
    ) -> Option<serde_json::Map<String, serde_json::Value>> {
        let file: serde_json::Value = serde_json::from_str(theme.tokens()?).unwrap();
        let mode = if dark { "dark" } else { "light" };
        file["modes"][mode]["syntax"].as_object().cloned()
    }

    #[test]
    fn issue3156_code_syntax_palette_comes_from_the_theme() {
        let (obsidianite, theme_count) = (ThemeId::Obsidianite, ThemeId::ALL.len());
        let mut themed = 0;
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let syntax = syntax_theme(theme, dark);
                // One Arc per theme and mode: re-applying highlights nothing anew.
                assert!(std::sync::Arc::ptr_eq(&syntax, &syntax_theme(theme, dark)));
                let toolkit = if dark {
                    HighlightTheme::default_dark()
                } else {
                    HighlightTheme::default_light()
                };
                let Some(own) = own_syntax(theme, dark) else {
                    // Fallback: today's palette, the very same Arc.
                    assert!(
                        std::sync::Arc::ptr_eq(&syntax, &toolkit),
                        "{} keeps the toolkit palette",
                        theme.key()
                    );
                    continue;
                };
                themed += 1;
                assert!(!std::sync::Arc::ptr_eq(&syntax, &toolkit));
                for (capture, before) in toolkit_syntax(dark) {
                    let after = syntax.style(&capture);
                    // Colours only: font style and weight stay, so no new
                    // font run and no extra shaping (performance budget).
                    assert_eq!(
                        after.and_then(|s| s.font_weight),
                        before.and_then(|s| s.font_weight),
                        "{capture} weight"
                    );
                    assert_eq!(
                        after.and_then(|s| s.font_style),
                        before.and_then(|s| s.font_style),
                        "{capture} style"
                    );
                    let named = capture_and_parents(&capture).find_map(|name| own.get(name));
                    match named {
                        Some(hex) => assert_eq!(
                            after.and_then(|s| s.color),
                            Some(parse_color(hex.as_str().unwrap())),
                            "{} {capture}",
                            theme.key()
                        ),
                        None => assert_eq!(after, before, "{capture} keeps the toolkit style"),
                    }
                }
            }
        }
        assert!(
            themed >= 2 && themed < theme_count * 2,
            "some themes fall back"
        );

        // Obsidianite dark: Obsidianite's Prism Dracula colours.
        let dark = syntax_theme(obsidianite, true);
        let color = |name: &str| dark.style(name).and_then(|s| s.color);
        for (capture, hex) in [
            ("string", 0xf1fa8c),
            ("keyword", 0xff79c6),
            ("number", 0xbd93f9),
            ("function", 0x50fa7b),
            ("type", 0xffb86c),
            ("operator", 0x8be9fd),
        ] {
            assert_eq!(color(capture), Some(rgb(hex).into()), "{capture}");
        }
        // A named parent colours its children: the toolkit's own
        // `comment.doc` and `string.special` no longer show through.
        assert_eq!(color("comment.doc"), color("comment"));
        assert_eq!(color("string.special.symbol"), color("string"));
        assert_ne!(color("string.escape"), color("string"));
        // Captures the toolkit does not list fall back to their parent.
        assert_eq!(color("keyword.modifier"), color("keyword"));
        // Every capture the toolkit colours gets an Obsidianite colour.
        let own = own_syntax(obsidianite, true).unwrap();
        for (capture, before) in toolkit_syntax(true) {
            if before.and_then(|s| s.color).is_some() {
                assert!(
                    capture_and_parents(&capture).any(|name| own.contains_key(name)),
                    "toolkit colour leaks into Obsidianite: {capture}"
                );
            }
        }
    }

    #[test]
    fn issue3156_theme_syntax_colours_pass_aa_on_code_surfaces() {
        let mut failures = Vec::new();
        for theme in ThemeId::ALL {
            for dark in [false, true] {
                let Some(own) = own_syntax(theme, dark) else {
                    continue;
                };
                let (p, r) = tokens(theme, dark);
                let min = if theme == ThemeId::HighContrast {
                    7.
                } else {
                    4.5
                };
                for (capture, hex) in &own {
                    let fg = parse_color(hex.as_str().unwrap());
                    for (bg_name, bg) in [
                        ("code-bg", r.code_bg),
                        ("canvas", p.canvas),
                        ("surface-raised", p.surface_raised),
                    ] {
                        let ratio = contrast_ratio(fg, bg);
                        if ratio < min {
                            failures.push(format!(
                                "{} {}: {capture} on {bg_name} {ratio:.2}",
                                theme.key(),
                                if dark { "dark" } else { "light" }
                            ));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn legacy_tag_italic_preserves_source_font_style() {
        let decorations = serde_json::json!({
            "tag": {"color": "#0fb6d6", "radius": 4, "italic": true}
        });
        let tag = parse_decorations(Some(&decorations)).tag.expect("tag slot");
        assert!(!tag.italic);
        assert_eq!(tag.color, parse_color("#0fb6d6"));
        assert_eq!(tag.radius, px(4.));
    }

    #[test]
    fn issue3154_decoration_slots_parse_strictly_and_obsidianite_fills_all_eight() {
        let obsidianite = ThemeId::from_key("obsidianite").expect("built-in theme");
        for theme in ThemeId::ALL {
            let file: Option<serde_json::Value> = theme
                .tokens()
                .map(|json| serde_json::from_str(json).unwrap());
            let modes = file.as_ref().and_then(|file| file.get("decorations"));
            if let Some(modes) = modes {
                for (mode, slots) in modes.as_object().expect("decorations by mode") {
                    assert!(["light", "dark"].contains(&mode.as_str()), "mode {mode}");
                    for key in slots.as_object().expect("slots").keys() {
                        assert!(
                            DECORATION_SLOTS.contains(&key.as_str()),
                            "{} {mode}: unknown slot {key}",
                            theme.key()
                        );
                    }
                }
            }
            for dark in [false, true] {
                let d = tokens(theme, dark).1.decorations;
                let named = modes
                    .and_then(|m| m.get(if dark { "dark" } else { "light" }))
                    .map_or(0, |m| m.as_object().unwrap().len());
                let parsed = [
                    d.heading_rule.is_some(),
                    d.horizontal_rule.is_some(),
                    d.blockquote.is_some(),
                    d.link_marker.is_some(),
                    d.bold.is_some(),
                    d.italic.is_some(),
                    d.list_marker.is_some(),
                    d.formatting_mark.is_some(),
                    d.task_box.is_some(),
                    d.tag.is_some(),
                    tokens(theme, dark).1.code_language.is_some(),
                ]
                .into_iter()
                .filter(|filled| *filled)
                .count();
                assert_eq!(parsed, named, "{}: every named slot parses", theme.key());
                if theme != obsidianite {
                    // No slot: the renderer draws exactly as before.
                    assert!(d.is_empty(), "{} fills no slot", theme.key());
                    assert!(tokens(theme, dark).1.code_language.is_none());
                }
            }
        }
        for dark in [false, true] {
            let (p, r) = tokens(obsidianite, dark);
            let d = r.decorations;
            assert_eq!(
                (
                    d.heading_rule.is_some(),
                    d.horizontal_rule.is_some(),
                    d.blockquote.is_some(),
                    d.link_marker.is_some(),
                    d.bold.is_some(),
                    d.italic.is_some(),
                    d.list_marker.is_some(),
                    d.formatting_mark.is_some(),
                    d.task_box.is_some(),
                    d.tag.is_some(),
                ),
                (true, true, true, true, true, true, true, true, true, true),
                "Obsidianite fills all ten shared slots"
            );
            let tag = d.tag.expect("Obsidianite fills tag");
            assert_eq!(tag.radius, px(4.));
            assert!(tag.background.is_some());
            if dark {
                assert_eq!(tag.color, p.accent);
                assert_eq!(tag.background, Some(parse_color("#0ed2f726")));
            } else {
                assert_eq!(tag.background, Some(parse_color("#087a9126")));
            }
            assert_eq!(d.formatting_mark.unwrap(), p.accent.opacity(115. / 255.));
            let task = d.task_box.expect("Obsidianite fills taskBox");
            assert_eq!(task.size, px(20.));
            assert_eq!(task.radius, px(3.));
            assert_eq!(task.border_width, px(2.));
            assert_eq!(task.border, parse_color("#9e9e9e"));
            assert_eq!(task.checked_fill, p.accent);
            if dark {
                assert_eq!(task.checked_text, parse_color("#0ed2f780"));
            }
            // #3486: accent text and reading contrast on the chip.
            let badge = r.code_language.expect("Obsidianite fills codeLanguage");
            assert_eq!(badge.color, p.accent, "code language badge in the accent");
            let chip = badge.background.expect("code language chip");
            assert!(contrast(badge.color, chip) >= 4.5, "badge text on its chip");
            // #3483: blockquote lead mark is Obsidianite's `!!` in accent (3:1 non-text).
            let lead = d
                .blockquote
                .unwrap()
                .lead_mark
                .expect("Obsidianite fills blockquote.leadMark");
            assert_eq!(lead.color, p.accent, "blockquote lead mark in the accent");
            assert!(
                contrast(lead.color, p.canvas) >= 3.,
                "blockquote lead mark on canvas"
            );
            // #3482: list markers are its accent and stay visible (3:1 non-text).
            let marker_color = d.list_marker.unwrap();
            assert_eq!(marker_color, p.accent, "list markers in the accent");
            assert!(
                contrast(marker_color, p.canvas) >= 3.,
                "list marker on canvas"
            );
            // #3151: italic text keeps reading contrast.
            let italic = d.italic.unwrap();
            assert!(contrast(italic, p.canvas) >= 4.5, "italic on canvas");
            assert!(contrast(italic, p.surface) >= 4.5, "italic on surface");
            // Bold text stays readable letter by letter, ends and middle.
            let bold = d.bold.unwrap();
            for c in [bold.from, bold.to, bold.color_at(0.5)] {
                assert!(contrast(c, p.canvas) >= 4.5, "bold {c:?} on canvas");
                assert!(contrast(c, p.surface) >= 4.5, "bold {c:?} on surface");
            }
            let marker = d.link_marker.unwrap();
            assert!(
                marker.height > 0. && marker.height < 0.5,
                "lower part, not the full line"
            );
        }
        // The Obsidianite strong gradient, #87c2fd -> #dcb9fc.
        let bold = tokens(obsidianite, true).1.decorations.bold.unwrap();
        assert_eq!(
            (bold.from, bold.to),
            (rgb(0x87c2fd).into(), rgb(0xdcb9fc).into())
        );
    }

    #[test]
    fn issue3252_obsidianite_hr_carries_the_rotated_section_ornament() {
        use gpui_base::text::{HrOrnament, OrnamentGlyph};
        let obsidianite = ThemeId::from_key("obsidianite").expect("built-in theme");
        // Obsidianite `hr::after`: `§` in --text-sub-accent, rotate(60deg),
        // 0.5rem padding each side.
        for (dark, sub_accent) in [(false, 0xc2306f), (true, 0xf4569d)] {
            let rule = tokens(obsidianite, dark)
                .1
                .decorations
                .horizontal_rule
                .expect("Obsidianite fills hr");
            assert_eq!(
                rule.ornament,
                Some(HrOrnament {
                    glyph: OrnamentGlyph::Section,
                    color: rgb(sub_accent).into(),
                    rotate: 60.,
                    size: px(14.),
                    gap: px(8.),
                }),
                "dark {dark}"
            );
        }
        // Every other theme leaves `hr` (and so the ornament) out.
        for theme in ThemeId::ALL.into_iter().filter(|t| *t != obsidianite) {
            for dark in [false, true] {
                assert!(tokens(theme, dark).1.decorations.horizontal_rule.is_none());
            }
        }
        // An ornament key is optional; an unknown glyph draws no ornament
        // but keeps the rule.
        let rule = |ornament: serde_json::Value| {
            let mut hr = serde_json::json!({"edge": "#00000000", "middle": "#0fb6d6"});
            if !ornament.is_null() {
                hr["ornament"] = ornament;
            }
            parse_decorations(Some(&serde_json::json!({ "hr": hr })))
                .horizontal_rule
                .expect("rule parses")
        };
        assert_eq!(rule(serde_json::Value::Null).ornament, None);
        assert_eq!(
            rule(serde_json::json!({"glyph": "*", "color": "#f4569d"})).ornament,
            None
        );
        let defaults = rule(serde_json::json!({"glyph": "§", "color": "#f4569d"}))
            .ornament
            .expect("ornament parses");
        assert_eq!(
            (defaults.rotate, defaults.size, defaults.gap),
            (0., px(16.), px(8.))
        );
    }

    #[test]
    fn issue3152_obsidianite_dark_keeps_the_source_theme_colours() {
        // Obsidianite's `.theme-dark`: --background-primary, --text-normal,
        // --text-accent and --text-title-h1 (= accent), --background-secondary.
        let theme = ThemeId::from_key("obsidianite").expect("built-in theme");
        assert_eq!(theme.name(), "Obsidianite");
        let (dark, reader) = tokens(theme, true);
        assert_eq!(dark.canvas, rgb(0x100e17).into());
        assert_eq!(dark.surface, rgb(0x100e17).into());
        assert_eq!(dark.text, rgb(0xbebebe).into());
        assert_eq!(dark.accent, rgb(0x0fb6d6).into());
        assert_eq!(reader.heading, dark.accent);
        // #3153: H1 is the accent, H2-H6 Obsidianite's --text-title-h2..h5.
        assert_eq!(reader.headings[0], dark.accent);
        for level in &reader.headings[1..] {
            assert_eq!(*level, rgb(0xcbdbe5).into());
        }
        assert_eq!(dark.sidebar, rgb(0x191621).into());
        assert_eq!(css_color(reader.highlight), "#f4569d40");
        // The derived light variant keeps the accent and heading hues.
        let (light, light_reader) = tokens(theme, false);
        for (what, a, b) in [
            ("accent", light.accent, dark.accent),
            ("heading", light_reader.heading, reader.heading),
            ("H2", light_reader.headings[1], reader.headings[1]),
        ] {
            let gap = (a.h - b.h).abs() * 360.;
            assert!(gap.min(360. - gap) < 6., "{what} hue moved {gap:.1}°");
        }
        assert!(light.surface != dark.surface);
        let file: serde_json::Value = serde_json::from_str(theme.tokens().unwrap()).unwrap();
        assert!(
            file["basis"].as_str().unwrap().contains("MIT"),
            "Obsidianite is credited"
        );
    }

    #[gpui::test]
    fn issue3155_task_check_animation_follows_the_theme(cx: &mut gpui::TestAppContext) {
        // Obsidianite's checkbox: a 300 ms bounce with the check drawn in.
        let obsidianite = task_check_animation(ThemeId::Obsidianite).expect("slot filled");
        assert_eq!(
            obsidianite.duration(),
            std::time::Duration::from_millis(300)
        );
        assert!(obsidianite.bounce() > 0. && obsidianite.bounce() <= 0.5);
        for theme in ThemeId::ALL {
            if theme != ThemeId::Obsidianite {
                assert_eq!(
                    task_check_animation(theme),
                    None,
                    "{} has no slot",
                    theme.key()
                );
            }
        }
        cx.update(crate::test_init);
        cx.update(|cx| {
            for (theme, expected) in [
                (ThemeId::Obsidianite, Some(obsidianite)),
                (ThemeId::Graphite, None),
                (ThemeId::Obsidianite, Some(obsidianite)),
                (ThemeId::Okilum, None),
            ] {
                cx.set_global(ThemeChoice(theme));
                apply_theme(cx);
                assert_eq!(cx.try_global::<TaskCheckAnimation>().copied(), expected);
            }
        });
    }

    #[test]
    fn default_theme_keeps_the_approved_reader_tokens() {
        // Selecting nothing must look exactly like the R1 spec.
        let (light, reader) = tokens(ThemeId::Okilum, false);
        assert_eq!(light.surface, rgb(0xffffff).into());
        assert_eq!(light.text, rgb(0x24262b).into());
        assert_eq!(light.link, rgb(0x0969e8).into());
        assert_eq!(reader.missing_link, rgb(0x9a5b00).into());
        assert_eq!(reader.heading, rgb(0x5034a8).into());
        assert_eq!(
            theme_palette(ThemeId::Okilum, true).surface,
            rgb(0x202226).into()
        );
        assert_eq!(css_color(reader.highlight), "#ffd00066");
    }

    #[gpui::test]
    fn appearance_changes_keep_native_control_tokens_and_typography(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        cx.update(|cx| {
            for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                apply_theme(cx);
                let p = palette(cx);
                let t = Theme::global(cx);
                assert_eq!(t.font_family.as_ref(), SANS_FONT);
                assert_eq!(t.mono_font_family.as_ref(), MONO_FONT);
                // Buttons consume resolved backgrounds, so updating only the
                // legacy color fields would leave them in the stock theme.
                assert_eq!(t.tokens.button_primary.color, p.accent);
                assert_eq!(t.tokens.button_secondary.color, p.surface_raised);
                assert_eq!(t.tokens.sidebar.color, p.sidebar);
                assert_eq!(t.tokens.ring.color, p.focus);
                assert_eq!(t.switch, p.text_muted);
                assert_eq!(t.switch_thumb, p.canvas);
                assert_eq!(t.input, p.border);
                assert_ne!(t.input, p.surface);
                assert_eq!(t.button_primary_foreground, p.on_accent);
                assert_eq!(t.foreground, p.text);
            }
        });
    }
}
