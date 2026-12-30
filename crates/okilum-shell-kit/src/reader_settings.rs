//! Pure Settings window widgets, navigation sections, and layout helpers below
//! the okilum app crate (epic #3241). Nothing here knows `Reader`.
use crate::{brand, reader_ui_state, settings_row::setting_row, ui_zoom, vault_name};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    switch::Switch,
    v_flex, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
};
use std::path::{Path, PathBuf};

/// Settings → Editor (#1611): the paste-size threshold, stepped through
/// presets; "Never" turns the question off.
pub const PASTE_ASK_STEPS: [u32; 9] = [10, 25, 50, 100, 250, 500, 1000, 2000, 0];

pub fn paste_size_label(mb: u32) -> String {
    match mb {
        0 => "Never ask".into(),
        mb if mb >= 1000 && mb % 1000 == 0 => format!("{} GB", mb / 1000),
        mb => format!("{mb} MB"),
    }
}

pub fn paste_size_stepper(cx: &App) -> impl IntoElement {
    let current = reader_ui_state::paste_ask_above_mb(cx);
    let index = PASTE_ASK_STEPS
        .iter()
        .position(|step| *step == current)
        .unwrap_or(3);
    let previous = index.checked_sub(1).map(|i| PASTE_ASK_STEPS[i]);
    let next = PASTE_ASK_STEPS.get(index + 1).copied();
    h_flex()
        .gap_1()
        .items_center()
        .debug_selector(|| "settings-paste-ask".into())
        .child(
            Button::new("settings-paste-ask-smaller")
                .ghost()
                .label("−")
                .disabled(previous.is_none())
                .on_click(move |_, _, cx| {
                    if let Some(value) = previous {
                        reader_ui_state::set_paste_ask_above_mb(value, cx);
                    }
                }),
        )
        .child(
            div()
                .min_w(px(84.))
                .text_center()
                .child(paste_size_label(current)),
        )
        .child(
            Button::new("settings-paste-ask-larger")
                .ghost()
                .label("+")
                .disabled(next.is_none())
                .on_click(move |_, _, cx| {
                    if let Some(value) = next {
                        reader_ui_state::set_paste_ask_above_mb(value, cx);
                    }
                }),
        )
}

pub fn image_quality_stepper(cx: &App) -> impl IntoElement {
    let options = reader_ui_state::image_import_options(cx);
    h_flex()
        .gap_1()
        .items_center()
        .debug_selector(|| "settings-image-quality".into())
        .child(
            Button::new("settings-image-quality-less")
                .ghost()
                .icon(IconName::Minus)
                .tooltip("Lower image quality")
                .disabled(!options.enabled || options.quality <= 1)
                .on_click(move |_, _, cx| {
                    let mut current = reader_ui_state::image_import_options(cx);
                    current.quality = current.quality.saturating_sub(5).max(1);
                    reader_ui_state::set_image_import_options(current, cx);
                }),
        )
        .child(
            div()
                .min_w(px(60.))
                .text_center()
                .child(format!("{}%", options.quality)),
        )
        .child(
            Button::new("settings-image-quality-more")
                .ghost()
                .icon(IconName::Plus)
                .tooltip("Higher image quality")
                .disabled(!options.enabled || options.quality >= 100)
                .on_click(move |_, _, cx| {
                    let mut current = reader_ui_state::image_import_options(cx);
                    current.quality = (current.quality + 5).min(100);
                    reader_ui_state::set_image_import_options(current, cx);
                }),
        )
}

pub fn draft_archive_controls(cx: &App) -> impl IntoElement {
    let days = reader_ui_state::draft_archive_days(cx);
    h_flex()
        .gap_2()
        .when_some(days, |controls, days| {
            controls
                .child(
                    Button::new("draft-archive-fewer-days")
                        .small()
                        .label("−")
                        .tooltip("Archive sooner")
                        .disabled(days <= 1)
                        .on_click(move |_, _, cx| {
                            reader_ui_state::set_draft_archive_days(Some(days - 1), cx);
                        }),
                )
                .child(if days == 1 {
                    String::from("1 day")
                } else {
                    format!("{days} days")
                })
                .child(
                    Button::new("draft-archive-more-days")
                        .small()
                        .label("+")
                        .tooltip("Archive later")
                        .disabled(days >= reader_ui_state::MAX_DRAFT_ARCHIVE_DAYS)
                        .on_click(move |_, _, cx| {
                            reader_ui_state::set_draft_archive_days(Some(days + 1), cx);
                        }),
                )
        })
        .child(
            Button::new("draft-archive-toggle")
                .small()
                .label(if days.is_some() { "Never" } else { "Enable" })
                .on_click(move |_, _, cx| {
                    reader_ui_state::set_draft_archive_days(
                        days.is_none()
                            .then_some(reader_ui_state::DEFAULT_DRAFT_ARCHIVE_DAYS),
                        cx,
                    );
                }),
        )
        .when(days.is_none(), |controls| controls.child("Never"))
}

pub fn image_import_settings(cx: &App) -> impl IntoElement {
    let options = reader_ui_state::image_import_options(cx);
    v_flex()
        .gap_4()
        .child(setting_row(
            "Convert images to WebP",
            "Compress pasted and imported images for all vaults. Animations, vectors and unsupported formats keep their original format.",
            Switch::new("settings-image-webp")
                .accessibility_label("Convert images to WebP")
                .checked(options.enabled)
                .on_click(|value, _, cx| {
                    let mut current = reader_ui_state::image_import_options(cx);
                    current.enabled = *value;
                    reader_ui_state::set_image_import_options(current, cx);
                }),
            cx,
        ))
        .child(setting_row(
            "Image quality",
            "Higher quality keeps more detail and uses more space.",
            image_quality_stepper(cx),
            cx,
        ))
        .child(setting_row(
            "Keep original images",
            "Save a separate original beside each converted image. Files imported from outside the vault are always left untouched.",
            Switch::new("settings-image-original")
                .accessibility_label("Keep original images")
                .checked(options.keep_original)
                .disabled(!options.enabled)
                .on_click(|value, _, cx| {
                    let mut current = reader_ui_state::image_import_options(cx);
                    current.keep_original = *value;
                    reader_ui_state::set_image_import_options(current, cx);
                }),
            cx,
        ))
}

/// #774: «None» and the presets as swatches; the current one is ringed.
/// A custom colour (#1399) adds its own swatch, drawn as it is shown.
pub fn vault_color_swatches(root: &Path, cx: &App) -> impl IntoElement {
    let p = brand::palette(cx);
    let current = reader_ui_state::vault_color(root, cx);
    let swatch = |color: Option<brand::VaultColor>, selected: bool| {
        let root = root.to_owned();
        let label: SharedString = match color {
            Some(color @ brand::VaultColor::Custom(_)) => {
                format!("{} {}", color.label(), color.key().to_uppercase()).into()
            }
            color => color.map_or("None", brand::VaultColor::label).into(),
        };
        let id = vault_color_swatch_id(color);
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .flex_none()
            .size(px(22.))
            .p(px(2.))
            .rounded_full()
            .border_2()
            .border_color(if selected {
                p.focus
            } else {
                gpui::transparent_black()
            })
            .cursor_pointer()
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
            })
            .child(div().size_full().rounded_full().map(|dot| match color {
                Some(color) => dot.bg(color.color(cx)),
                None => dot.border_1().border_color(p.text_muted),
            }))
            .on_click(move |_, _, cx| reader_ui_state::set_vault_color(&root, color, cx))
    };
    h_flex().gap_1().children(
        vault_color_swatch_choices(current)
            .into_iter()
            .map(|(color, selected)| swatch(color, selected)),
    )
}

/// Every swatch in order with whether it is the current colour: «None»,
/// the presets, then the custom colour when one is set.
pub fn vault_color_swatch_choices(
    current: Option<brand::VaultColor>,
) -> Vec<(Option<brand::VaultColor>, bool)> {
    let custom = current.filter(|color| matches!(color, brand::VaultColor::Custom(_)));
    std::iter::once(None)
        .chain(brand::VaultColor::ALL.map(Some))
        .chain(custom.map(Some))
        .map(|color| (color, color == current))
        .collect()
}

/// `settings-vault-color-<key>`; every custom colour shares one id.
pub fn vault_color_swatch_id(color: Option<brand::VaultColor>) -> String {
    match color {
        None => "settings-vault-color-none".into(),
        Some(brand::VaultColor::Custom(_)) => "settings-vault-color-custom".into(),
        Some(color) => format!("settings-vault-color-{}", color.key()),
    }
}

/// #1399: help under «Custom colour», and the same line when the typed
/// text is not a colour, so the row never changes height.
pub const CUSTOM_COLOR_HELP: &str =
    "Any colour as #RRGGBB. It may be shown lighter or darker to stay visible.";
pub const CUSTOM_COLOR_INVALID: &str = "Not a colour. Type # and six hex digits, like #3A7BD5.";

pub fn compact_vault_path(root: &Path) -> String {
    // The plain form, so a verbatim `\\?\C:\…` root still sits under the home folder (#1391).
    let root = &okilum_core::vault::plain_path(root);
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let display = home
        .as_ref()
        .and_then(|home| root.strip_prefix(home).ok())
        .map(|relative| format!("~/{}", relative.to_string_lossy()))
        .unwrap_or_else(|| root.to_string_lossy().into_owned());
    if display.starts_with("~/") && display.chars().count() <= 36 {
        return display;
    }
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    format!(
        "{}…/{name}",
        if display.starts_with("~/") { "~/" } else { "" }
    )
}

/// Settings → Inbox (#1356): what it is, and that there is nothing to set up.
pub fn log_sources_heading(root: Option<&Path>, cx: &App) -> String {
    match root {
        Some(root) => format!("Log sources · {}", vault_name::shown(root, cx)),
        None => "Log sources".into(),
    }
}

pub const INBOX_HELP: &str =
    "Inbox brings in notes you send from your phone or other apps. Connecting to it will come later.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Appearance,
    /// File tree, toolbar and Recent (#3107).
    Sidebar,
    /// Reading and editing notes.
    Editor,
    /// Pasting, dropping, images and uploads (#1611, #1073).
    Files,
    /// Third-party spellcheck service and its Read/Edit switches (#3926).
    Spelling,
    /// The open vault (#2572).
    Vaults,
    /// The other known vaults and how they open.
    AllVaults,
    /// Daily notes and reminders of the open vault.
    Daily,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    Sync,
    /// Agent write permissions (#3963) and the T3 connection (#1507).
    Agents,
    /// Log source links: for logs of software you build (#1355).
    Logs,
    Keyboard,
    /// Optional modules.
    Features,
    /// Version, channel and update mode.
    About,
}

/// The named groups of the Settings list, in order (#3107).
pub const GROUPS: &[(&str, &[Section])] = &[
    ("Look", &[Section::Appearance, Section::Sidebar]),
    (
        "Notes",
        &[Section::Editor, Section::Files, Section::Spelling],
    ),
    (
        "Vaults",
        &[Section::Vaults, Section::AllVaults, Section::Daily],
    ),
    (
        "Connections",
        &[
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Section::Sync,
            Section::Agents,
            Section::Logs,
        ],
    ),
    (
        "Okilum",
        &[Section::Keyboard, Section::Features, Section::About],
    ),
];

impl Section {
    pub fn all() -> impl Iterator<Item = Self> {
        GROUPS
            .iter()
            .flat_map(|(_, sections)| sections.iter().copied())
    }

    pub fn group(self) -> &'static str {
        GROUPS
            .iter()
            .find(|(_, sections)| sections.contains(&self))
            .map_or("", |(group, _)| group)
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Sidebar => "sidebar",
            Self::Editor => "editor",
            Self::Files => "files",
            Self::Spelling => "spelling",
            Self::Vaults => "vaults",
            Self::AllVaults => "all-vaults",
            Self::Daily => "daily",
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Sync => "sync",
            Self::Agents => "agents",
            Self::Logs => "logs",
            Self::Keyboard => "keyboard",
            Self::Features => "features",
            Self::About => "about",
        }
    }

    pub fn remembered(cx: &App) -> Self {
        let Some(key) = reader_ui_state::settings_section(cx) else {
            return Self::About;
        };
        // Pages that moved into another one (#3107).
        match key {
            "reader" => Self::Editor,
            "t3" => Self::Agents,
            "inbox" => Self::Features,
            "updates" => Self::About,
            key => Self::all()
                .find(|section| section.key() == key)
                .unwrap_or(Self::About),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Appearance => Icon::new(IconName::Palette),
            Self::Sidebar => Icon::new(IconName::PanelLeft),
            Self::Editor => Icon::new(IconName::BookOpen),
            Self::Files => Icon::new(IconName::FileText),
            Self::Spelling => Icon::default().path("icons/spell-check.svg"),
            Self::Vaults => Icon::default().path(brand::READER_VAULT_ICON),
            Self::AllVaults => Icon::new(IconName::Folder),
            Self::Daily => Icon::new(IconName::Calendar),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Sync => Icon::new(IconName::RotateCw),
            Self::Agents => Icon::new(IconName::Bot),
            Self::Logs => Icon::new(IconName::SquareTerminal),
            Self::Keyboard => Icon::new(IconName::Settings2),
            Self::Features => Icon::new(IconName::Settings),
            Self::About => Icon::new(IconName::Info),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Sidebar => "Sidebar and toolbar",
            Self::Editor => "Reading and editing",
            Self::Files => "Files and images",
            Self::Spelling => "Spelling",
            Self::Vaults => "This vault",
            Self::AllVaults => "All vaults",
            Self::Daily => "Daily notes",
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Sync => "Sync",
            Self::Agents => "Agents and T3",
            Self::Logs => "Logs",
            Self::Keyboard => "Shortcuts",
            Self::Features => "Modules",
            Self::About => "Updates and About",
        }
    }
}

pub fn navigation_label_width(section: Section, window: &Window) -> Pixels {
    let text = section.label();
    window
        .text_system()
        .shape_line(
            text.into(),
            rems(0.875).to_pixels(window.rem_size()),
            &[TextRun {
                len: text.len(),
                font: gpui::font(brand::SANS_FONT),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        )
        .width()
}

/// Keep a complete, single-line label on every platform (#2798). Reserve both
/// sidebar paddings (p_3), both normal Button paddings (px_2p5), the icon and
/// gap_2; two pixels cover button borders and fractional font rounding. The
/// column grows for the actual shaped font instead of clipping to 176px.
pub fn navigation_width(window: &Window) -> Pixels {
    let widest = Section::all()
        .map(|section| navigation_label_width(section, window).as_f32())
        .fold(0., f32::max);
    px((widest + window.rem_size().as_f32() * 4.25 + 2.)
        .ceil()
        .max(176.))
}

/// Settings → Appearance → UI zoom step (#3228).
pub fn ui_zoom_step_setting(cx: &App) -> impl IntoElement {
    setting_row(
        "UI zoom step",
        "How much Cmd/Ctrl+Shift+wheel and Cmd/Ctrl+Shift+plus or minus change the size of the whole interface at a time.",
        h_flex()
            .gap_1()
            .children(ui_zoom::STEPS.into_iter().map(|step| {
                let id = SharedString::from(format!("settings-ui-zoom-step-{step}"));
                let selector = id.clone();
                Button::new(id)
                    .debug_selector(move || selector.to_string())
                    .label(format!("{step}%"))
                    .selected(reader_ui_state::ui_zoom_step(cx) == step)
                    .on_click(move |_, _, cx| reader_ui_state::set_ui_zoom_step(step, cx))
            })),
        cx,
    )
}

/// Settings → Editor → Open notes in (#2817).
pub fn note_open_mode_setting(cx: &App) -> impl IntoElement {
    use reader_ui_state::NoteOpenMode;
    setting_row(
        "Open notes in",
        "Read shows the formatted note. Edit opens it in the editor, in Live Preview or Source as you last used. Files keep their own mode, a note that can\u{2019}t be edited opens in Read, and choosing Read or Edit in a window still applies to that window.",
        h_flex().gap_1().children(
            [
                ("settings-note-open-read", "Read", NoteOpenMode::Read),
                ("settings-note-open-edit", "Edit", NoteOpenMode::Edit),
            ]
            .into_iter()
            .map(|(id, label, mode)| {
                Button::new(id)
                    .debug_selector(move || id.into())
                    .label(label)
                    .selected(reader_ui_state::note_open_mode(cx) == mode)
                    .on_click(move |_, _, cx| reader_ui_state::set_note_open_mode(mode, cx))
            }),
        ),
        cx,
    )
}
