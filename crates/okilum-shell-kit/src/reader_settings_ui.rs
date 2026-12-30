//! Settings window section views and controls below the okilum app crate
//! (epic #3241). Nothing here knows `Reader` or the `Settings` entity; callers
//! pass state values and callbacks.
#![allow(clippy::type_complexity)]
use crate::wrapped_label::wrapped_label;
use crate::{
    brand, reader_features, reader_reading_controls,
    reader_settings::{
        compact_vault_path, draft_archive_controls, image_import_settings, log_sources_heading,
        navigation_width, note_open_mode_setting, paste_size_stepper, ui_zoom_step_setting,
        vault_color_swatches, Section, CUSTOM_COLOR_HELP, CUSTOM_COLOR_INVALID, GROUPS, INBOX_HELP,
    },
    reader_sidebar, reader_ui_state, reading_density,
    settings_row::setting_row,
    vault_name,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::{Button, ButtonGroup, ButtonVariants as _},
    color_picker::{ColorPicker, ColorPickerState},
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    ThemeMode,
};
use okilum_core::log::source_link;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub fn log_editor_controls(editor_command: Option<Entity<InputState>>, cx: &App) -> AnyElement {
    let current = reader_ui_state::log_editor(cx);
    let label = |editor: &source_link::Editor| match editor {
        source_link::Editor::VsCode => "VS Code",
        source_link::Editor::Cursor => "Cursor",
        source_link::Editor::Zed => "Zed",
        source_link::Editor::JetBrains => "CLion / JetBrains",
        source_link::Editor::Custom(_) => "Custom command",
    };
    let custom = match &current {
        source_link::Editor::Custom(command) => Some(command.clone()),
        _ => None,
    };
    let choices = [
        source_link::Editor::VsCode,
        source_link::Editor::Cursor,
        source_link::Editor::Zed,
        source_link::Editor::JetBrains,
        source_link::Editor::Custom(
            editor_command
                .as_ref()
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default(),
        ),
    ];
    let selected = label(&current);
    v_flex()
        .gap_2()
        .child(setting_row(
            "Open log source links in",
            "A click on file:line in a log, such as a stack frame, opens it here.",
            Button::new("settings-log-editor")
                .debug_selector(|| "settings-log-editor".into())
                .outline()
                .small()
                .label(selected)
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    for choice in choices.clone() {
                        let checked = label(&choice) == selected;
                        menu = menu.item(
                            PopupMenuItem::new(label(&choice))
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    reader_ui_state::set_log_editor(&choice, cx);
                                    cx.refresh_windows();
                                }),
                        );
                    }
                    menu
                }),
            cx,
        ))
        .when_some(custom.and(editor_command), |controls, input| {
            controls.child(setting_row(
                "Editor command",
                "Run without a shell; {file}, {line} and {col} are filled in.",
                div()
                    .w(px(260.))
                    .debug_selector(|| "settings-log-editor-command".into())
                    .child(Input::new(&input).small()),
                cx,
            ))
        })
        .into_any_element()
}

/// #2202: the library picker and precise hex input edit one draft. Only
/// Apply/Enter changes the saved accent; Cancel restores the saved value.
pub fn custom_vault_color_row(
    saved: Option<brand::VaultColor>,
    invalid: bool,
    picker: Option<&Entity<ColorPickerState>>,
    input: Option<Entity<InputState>>,
    on_apply: Rc<dyn Fn(&mut App)>,
    on_cancel: Rc<dyn Fn(&mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    v_flex()
        .w_full()
        .gap_2()
        .py_2()
        .child("Custom colour")
        .child(
            div()
                .debug_selector(|| "settings-vault-color-custom-help".into())
                .text_sm()
                .text_color(if invalid { p.danger } else { p.text_muted })
                .child(if invalid {
                    CUSTOM_COLOR_INVALID
                } else {
                    CUSTOM_COLOR_HELP
                }),
        )
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("settings-vault-color-current")
                        .debug_selector(|| "settings-vault-color-current".into())
                        .size_5()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border)
                        .bg(saved.map(|color| color.color(cx)).unwrap_or(p.accent))
                        .tooltip(|window, cx| {
                            gpui_component::tooltip::Tooltip::new("Current accent")
                                .build(window, cx)
                        }),
                )
                .children(picker.map(|picker| {
                    div()
                        .debug_selector(|| "settings-vault-color-picker".into())
                        .child(
                            ColorPicker::new(picker)
                                .label("Choose colour")
                                .accessibility_label("Choose custom accent colour")
                                .small(),
                        )
                }))
                .children(input.map(|input| {
                    div()
                        .w(px(110.))
                        .debug_selector(|| "settings-vault-color-input".into())
                        .child(Input::new(&input).small())
                }))
                .child(
                    Button::new("settings-vault-color-apply")
                        .debug_selector(|| "settings-vault-color-apply".into())
                        .outline()
                        .small()
                        .label("Apply")
                        .on_click(move |_, _, cx| on_apply(cx)),
                )
                .child(
                    Button::new("settings-vault-color-cancel")
                        .debug_selector(|| "settings-vault-color-cancel".into())
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(move |_, window, cx| on_cancel(window, cx)),
                ),
        )
        .into_any_element()
}

/// Build paths of this vault's logs that open in a local checkout (#1165).
pub fn source_map_controls(
    root: &Path,
    input: Option<&Entity<InputState>>,
    on_add: Rc<dyn Fn(&mut App)>,
    cx: &App,
) -> AnyElement {
    let maps = reader_ui_state::source_maps(root, cx);
    let muted = brand::palette(cx).text_muted;
    let rows = maps.iter().enumerate().map(|(position, map)| {
        let root = root.to_owned();
        h_flex()
            .debug_selector(move || format!("settings-source-map-{position}"))
            .gap_2()
            .text_sm()
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(map.from.clone()),
            )
            .child(div().text_color(muted).child("→"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(map.to.to_string_lossy().into_owned()),
            )
            .child(
                Button::new(("settings-source-map-remove", position))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .accessibility_label("Remove mapping")
                    .tooltip("Remove mapping")
                    .on_click(move |_, _, cx| {
                        let mut maps = reader_ui_state::source_maps(&root, cx);
                        if position < maps.len() {
                            maps.remove(position);
                        }
                        reader_ui_state::set_source_maps(&root, maps, cx);
                    }),
            )
    });
    v_flex()
        .gap_2()
        .child(setting_row(
            "Log source paths",
            "Stack frames from a build made elsewhere open in your local checkout.",
            h_flex()
                .gap_2()
                .children(input.map(|input| {
                    div()
                        .w(px(200.))
                        .debug_selector(|| "settings-source-map-from".into())
                        .child(Input::new(input).small())
                }))
                .child(
                    Button::new("settings-source-map-add")
                        .debug_selector(|| "settings-source-map-add".into())
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .accessibility_label("Choose local folder")
                        .tooltip("Choose the local folder for this build path")
                        .on_click(move |_, _, cx| on_add(cx)),
                ),
            cx,
        ))
        .children(rows)
        .into_any_element()
}

/// Settings → Editor (#1073): optional upload of pasted and dropped
/// files, and the provider token kept in the OS credential store.
pub fn upload_settings(
    saved: Option<bool>,
    upload_token: Option<&Entity<InputState>>,
    upload_token_error: Option<String>,
    on_save: Rc<dyn Fn(&mut Window, &mut App)>,
    on_remove: Rc<dyn Fn(&mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    let status = match saved {
        Some(true) => {
            "A token is saved in the system credential store. Okilum also uses it to show uploaded images."
        }
        Some(false) => "No token saved. Uploads and uploaded images need one.",
        None => "Checking the system credential store…",
    };
    let danger = brand::palette(cx).danger;
    v_flex()
        .gap_2()
        .debug_selector(|| "settings-upload".into())
        .child(setting_row(
            "Upload pasted and dropped files to pomoi.co",
            "Images and files are saved in the vault first, then uploaded as private links that never expire, and the note links the uploaded copy. The local file stays. Other apps need a pomoi.co sign-in to open these links.",
            div()
                .debug_selector(|| "settings-upload-pasted-control".into())
                .child(
                    Switch::new("settings-upload-pasted")
                        .accessibility_label("Upload pasted and dropped files to pomoi.co")
                        .checked(reader_ui_state::upload_pasted_files(cx))
                        .on_click(|value, _, cx| {
                            reader_ui_state::set_upload_pasted_files(*value, cx)
                        }),
                ),
            cx,
        ))
        .child(setting_row(
            "pomoi.co token",
            status,
            h_flex()
                .gap_1()
                .items_center()
                .children(upload_token.map(|input| div().w(px(220.)).child(Input::new(input).small())))
                .child(
                    Button::new("settings-upload-token-save")
                        .debug_selector(|| "settings-upload-token-save".into())
                        .small()
                        .label("Save")
                        .on_click(move |_, window, cx| on_save(window, cx)),
                )
                .when(saved == Some(true), |row| {
                    let on_remove = on_remove.clone();
                    row.child(
                        Button::new("settings-upload-token-remove")
                            .debug_selector(|| "settings-upload-token-remove".into())
                            .small()
                            .ghost()
                            .label("Remove")
                            .on_click(move |_, window, cx| on_remove(window, cx)),
                    )
                }),
            cx,
        ))
        .children(upload_token_error.map(|error| div().text_sm().text_color(danger).child(error)))
        .into_any_element()
}

pub fn features_section(
    content: Div,
    on_set_feature: Rc<dyn Fn(reader_features::Feature, bool, &mut App)>,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    content
        .child("Keep the editor fast. Enable optional modules when you need them.")
        .children(reader_features::Feature::ALL.map(|feature| {
            let on_set_feature = on_set_feature.clone();
            setting_row(
                feature.label(),
                feature.description(),
                div()
                    .debug_selector(move || format!("settings-feature-{}", feature.key()))
                    .child(
                        Switch::new(SharedString::from(format!("feature-{}", feature.key())))
                            .accessibility_label(feature.label())
                            .checked(reader_features::enabled(feature, cx))
                            .disabled(
                                !feature.available()
                                    || (reader_features::error(cx).is_some()
                                        && !reader_features::enabled(feature, cx)),
                            )
                            .on_click(move |value, _, cx| on_set_feature(feature, *value, cx)),
                    ),
                cx,
            )
        }))
        // Now is a per-vault sidebar choice, not a module (#3513).
        .child(
            div()
                .debug_selector(|| "settings-features-now".into())
                .child(setting_row("Now", reader_features::NOW_GUIDANCE, div(), cx)),
        )
        .child(setting_row(
            "Inbox",
            INBOX_HELP,
            div().text_color(p.text_muted).child("Not connected"),
            cx,
        ))
        .children(reader_features::error(cx).map(|error| div().text_color(p.danger).child(error)))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn appearance_section(
    content: Div,
    current: Option<ThemeMode>,
    vault: Option<PathBuf>,
    theme_picker: AnyElement,
    font_picker: AnyElement,
    on_set_appearance: Rc<dyn Fn(Option<ThemeMode>, Option<&Path>, &mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    content
        .child(setting_row(
            "Mode",
            "Light, dark, or automatic.",
            ButtonGroup::new("settings-theme").flex_none().children(
                [
                    (
                        "settings-system",
                        "System",
                        Icon::default().path("icons/monitor.svg"),
                        None,
                    ),
                    (
                        "settings-light",
                        "Light",
                        Icon::new(IconName::Sun),
                        Some(ThemeMode::Light),
                    ),
                    (
                        "settings-dark",
                        "Dark",
                        Icon::new(IconName::Moon),
                        Some(ThemeMode::Dark),
                    ),
                ]
                .map(|(id, label, icon, mode)| {
                    let vault = vault.clone();
                    let on_set = on_set_appearance.clone();
                    let selected = current == mode;
                    Button::new(id)
                        .ghost()
                        .debug_selector(move || id.into())
                        .label(label)
                        .icon(icon)
                        .selected(selected)
                        .when(selected, |button| button.primary())
                        .on_click(move |_, window, cx| on_set(mode, vault.as_deref(), window, cx))
                }),
            ),
            cx,
        ))
        .child(reader_reading_controls::render(window, cx))
        .child(ui_zoom_step_setting(cx))
        .child(v_flex().gap_2().child("Color theme").child(theme_picker))
        .child(font_picker)
        .into_any_element()
}

pub fn editor_section(content: Div, cx: &App) -> AnyElement {
    content
        .child(note_open_mode_setting(cx))
        .child(setting_row(
            "Reading density",
            "Line and paragraph spacing in Markdown notes.",
            reading_density::control(cx),
            cx,
        ))
        .child(setting_row(
            "Line numbers in Edit",
            "Number the lines of the file beside a note in Edit, in Live Preview and Source. Code and text files always show line numbers.",
            div()
                .debug_selector(|| "settings-note-line-numbers-control".into())
                .child(
                    Switch::new("settings-note-line-numbers")
                        .accessibility_label("Line numbers in Edit")
                        .checked(reader_ui_state::note_line_numbers(cx))
                        .on_click(|value, _, cx| {
                            reader_ui_state::set_note_line_numbers(*value, cx)
                        }),
                ),
            cx,
        ))
        .child(setting_row(
            "Archive closed scratch drafts",
            "Move empty or inactive scratch drafts to Archived drafts in Recent. Restore them at any time.",
            draft_archive_controls(cx),
            cx,
        ))
        .child(setting_row(
            "Close brackets and quotes",
            "Typing ( [ { \" ' or « adds the closing one; typing it again steps over it.",
            div()
                .debug_selector(|| "settings-auto-pair-brackets-control".into())
                .child(
                    Switch::new("settings-auto-pair-brackets")
                        .accessibility_label("Close brackets and quotes")
                        .checked(reader_ui_state::auto_pair(cx).0)
                        .on_click(|value, _, cx| {
                            let (_, markdown) = reader_ui_state::auto_pair(cx);
                            reader_ui_state::set_auto_pair(*value, markdown, cx)
                        }),
                ),
            cx,
        ))
        .child(setting_row(
            "Close Markdown marks",
            "Typing * _ or ` adds the closing one. Typing any of them, or ~ and =, around a selection wraps it either way.",
            div()
                .debug_selector(|| "settings-auto-pair-markdown-control".into())
                .child(
                    Switch::new("settings-auto-pair-markdown")
                        .accessibility_label("Close Markdown marks")
                        .checked(reader_ui_state::auto_pair(cx).1)
                        .on_click(|value, _, cx| {
                            let (brackets, _) = reader_ui_state::auto_pair(cx);
                            reader_ui_state::set_auto_pair(brackets, *value, cx)
                        }),
                ),
            cx,
        ))
        .child(setting_row(
            "Close code fences",
            "Typing three backticks or tildes at a line start adds the matching closing fence.",
            div()
                .debug_selector(|| "settings-close-code-fences-control".into())
                .child(
                    Switch::new("settings-close-code-fences")
                        .accessibility_label("Close code fences")
                        .checked(reader_ui_state::close_code_fences(cx))
                        .on_click(|value, _, cx| {
                            reader_ui_state::set_close_code_fences(*value, cx)
                        }),
                ),
            cx,
        ))
        .into_any_element()
}

/// The open vault's hidden-files switch, shown with the rest of the sidebar.
pub struct HiddenFiles {
    pub vault: String,
    pub shown: bool,
    pub on_toggle: Rc<dyn Fn(&mut App)>,
}

/// File tree, toolbar and Recent (#3107).
pub fn sidebar_section(content: Div, hidden: Option<HiddenFiles>, cx: &App) -> AnyElement {
    content
        .child(setting_row(
            "File tree labels",
            "Show file names as on disk, or note titles. Sorting follows the chosen label.",
            h_flex().gap_1().children(
                [
                    ("settings-tree-file-name", "File name", false),
                    ("settings-tree-note-title", "Title", true),
                ]
                .into_iter()
                .map(|(id, label, titles)| {
                    Button::new(id)
                        .debug_selector(move || id.into())
                        .label(label)
                        .selected(reader_ui_state::tree_note_titles(cx) == titles)
                        .on_click(move |_, _, cx| {
                            reader_ui_state::set_tree_note_titles(titles, cx)
                        })
                }),
            ),
            cx,
        ))
        .child(setting_row(
            "Show the open note in the file tree",
            "Opening a note expands its folders and selects it in the sidebar. When off, Reveal in sidebar does this on request.",
            div()
                .debug_selector(|| "settings-tree-auto-reveal-control".into())
                .child(
                    Switch::new("settings-tree-auto-reveal")
                        .accessibility_label("Show the open note in the file tree")
                        .checked(reader_ui_state::tree_auto_reveal(cx))
                        .on_click(|value, _, cx| {
                            reader_ui_state::set_tree_auto_reveal(*value, cx)
                        }),
                ),
            cx,
        ))
        .children(hidden.map(|hidden| {
            let on_toggle = hidden.on_toggle;
            setting_row(
                "Show hidden files",
                format!("In this vault: {}.", hidden.vault),
                div()
                    .debug_selector(|| "settings-hidden-files".into())
                    .child(
                        Switch::new("settings-hidden-files-switch")
                            .accessibility_label("Show hidden files")
                            .checked(hidden.shown)
                            .on_click(move |_, _, cx| on_toggle(cx)),
                    ),
                cx,
            )
        }))
        .child(setting_row(
            "Show labels on toolbar buttons",
            "Show names beside icons when there is room.",
            div()
                .debug_selector(|| "settings-toolbar-labels-control".into())
                .child(
                    Switch::new("settings-toolbar-labels")
                        .accessibility_label("Show labels on toolbar buttons")
                        .checked(reader_ui_state::toolbar_labels(cx))
                        .on_click(|value, _, cx| reader_ui_state::set_toolbar_labels(*value, cx)),
                ),
            cx,
        ))
        .child(setting_row(
            "Show previews in Recent",
            "Display scaled-down note previews in the Recent switcher. When off, Recent shows a compact list.",
            div()
                .debug_selector(|| "settings-recent-previews-control".into())
                .child(
                    Switch::new("settings-recent-previews")
                        .accessibility_label("Show previews in Recent")
                        .checked(reader_ui_state::recent_previews(cx))
                        .on_click(|value, _, cx| {
                            reader_ui_state::set_recent_previews(*value, cx)
                        }),
                ),
            cx,
        ))
        .into_any_element()
}

/// How another vault opens, above the list of known vaults.
pub fn open_vault_setting(cx: &App) -> AnyElement {
    v_flex()
        .child(setting_row(
            "Open another vault",
            "Choose where another vault opens. New Window always creates a window.",
            h_flex().gap_1().children(
                [
                    ("current", "In this window"),
                    ("new", "In a new window"),
                    ("ask", "Ask every time"),
                ]
                .into_iter()
                .map(|(value, label)| {
                    Button::new(SharedString::from(format!("vault-open-{value}")))
                        .label(label)
                        .selected(reader_ui_state::vault_open(cx) == value)
                        .on_click(move |_, _, cx| reader_ui_state::set_vault_open(value, cx))
                }),
            ),
            cx,
        ))
        .into_any_element()
}

pub fn files_section(content: Div, upload: AnyElement, cx: &App) -> AnyElement {
    content
        .child(image_import_settings(cx))
        .child(setting_row(
            "Ask before copying files larger than",
            "Pasting or dropping a file larger than this asks whether to copy it into the vault or link to the original.",
            paste_size_stepper(cx),
            cx,
        ))
        .child(upload)
        .into_any_element()
}

pub struct CurrentVaultCardProps {
    pub root: PathBuf,
    pub now_enabled: bool,
    pub is_default: bool,
    pub current_actions: Option<AnyElement>,
    pub stignore_row: Option<AnyElement>,
    pub custom_color: AnyElement,
    pub templates: AnyElement,
    pub attachments: Option<AnyElement>,
    pub on_rename: Rc<dyn Fn(PathBuf, &mut Window, &mut App)>,
    pub on_reveal: Rc<dyn Fn(&Path, &mut Window, &mut App)>,
    pub on_toggle_now: Rc<dyn Fn(bool, &mut Window, &mut App)>,
}

pub fn current_vault_card(props: CurrentVaultCardProps, cx: &App) -> AnyElement {
    let p = brand::palette(cx);
    let root = props.root;
    let name = vault_name::shown(&root, cx);
    let rename_root = root.clone();
    let full_path = okilum_core::vault::display_path(&root);
    let short_path = compact_vault_path(&root);
    let color_root = root.clone();
    let now_enabled = props.now_enabled;
    let on_rename = props.on_rename;
    let on_reveal = props.on_reveal;
    let on_toggle_now = props.on_toggle_now;
    v_flex()
        .debug_selector(|| "settings-current-vault".into())
        .gap_4()
        .p_3()
        .border_1()
        .border_color(p.accent)
        .rounded(px(6.))
        .child(
            h_flex()
                .gap_3()
                .children(reader_ui_state::vault_color(&color_root, cx).map(|color| {
                    div()
                        .size_2()
                        .flex_none()
                        .rounded_full()
                        .bg(color.color(cx))
                }))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .child(div().font_weight(FontWeight::MEDIUM).child(name))
                                .child(
                                    div()
                                        .debug_selector(|| "settings-vault-current-badge".into())
                                        .text_xs()
                                        .px_1()
                                        .rounded(px(3.))
                                        .bg(p.selected)
                                        .text_color(p.accent)
                                        .child("Current"),
                                )
                                .when(props.is_default, |row| {
                                    row.child(
                                        div()
                                            .debug_selector(|| {
                                                "settings-vault-default-badge".into()
                                            })
                                            .text_xs()
                                            .px_1()
                                            .rounded(px(3.))
                                            .bg(p.sidebar)
                                            .text_color(p.text_muted)
                                            .child("Default"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id("settings-vault-path")
                                .text_sm()
                                .text_color(p.text_muted)
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(short_path)
                                .tooltip(move |window, cx| {
                                    let path = full_path.clone();
                                    let width = (f32::from(window.viewport_size().width) - 64.)
                                        .clamp(160., 360.);
                                    gpui_component::tooltip::Tooltip::element(move |_, _| {
                                        div()
                                            .w(px(width))
                                            .whitespace_normal()
                                            .child(wrapped_label("vault-full-path", path.clone()))
                                    })
                                    .build(window, cx)
                                }),
                        ),
                )
                .child(
                    Button::new("settings-rename-vault")
                        .ghost()
                        .label("Rename…")
                        .on_click(move |_, window, cx| on_rename(rename_root.clone(), window, cx)),
                )
                .child(
                    Button::new("settings-reveal-vault")
                        .ghost()
                        .icon(IconName::ExternalLink)
                        .accessibility_label("Reveal vault")
                        .tooltip(if cfg!(target_os = "macos") {
                            "Reveal in Finder"
                        } else if cfg!(target_os = "windows") {
                            "Reveal in Explorer"
                        } else {
                            "Reveal in File Manager"
                        })
                        .on_click(move |_, window, cx| on_reveal(&root, window, cx)),
                ),
        )
        .children(props.current_actions)
        .child(setting_row(
            reader_sidebar::LeftMode::Now.label(),
            "Show the Now feed in the main pane.",
            div()
                .debug_selector(|| "settings-now-sidebar".into())
                .child(
                    Switch::new("settings-now-sidebar-switch")
                        .accessibility_label(reader_sidebar::LeftMode::Now.label())
                        .checked(now_enabled)
                        .on_click(move |_, window, cx| on_toggle_now(!now_enabled, window, cx)),
                ),
            cx,
        ))
        .children(props.stignore_row)
        .child(setting_row(
            "Vault colour",
            "A dot by the name and a line along the top.",
            vault_color_swatches(&color_root, cx),
            cx,
        ))
        .child(props.custom_color)
        .when(
            reader_ui_state::vault_color(&color_root, cx).is_some(),
            |content| {
                let root = color_root.clone();
                let tinted = reader_ui_state::title_tint(&root, cx).is_some();
                content.child(setting_row(
                    "Tint title bar",
                    "Colour the window's title bar for this vault.",
                    div().debug_selector(|| "settings-title-tint".into()).child(
                        Switch::new("settings-title-tint-switch")
                            .accessibility_label("Tint title bar")
                            .checked(tinted)
                            .on_click(move |_, _, cx| {
                                reader_ui_state::set_title_tint(&root, !tinted, cx)
                            }),
                    ),
                    cx,
                ))
            },
        )
        .child(props.templates)
        .children(props.attachments)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub fn logs_section(
    content: Div,
    log_editor: AnyElement,
    root: Option<PathBuf>,
    source_map: Option<AnyElement>,
    on_enable_logs: Rc<dyn Fn(&mut App)>,
    on_delete_regex: Rc<dyn Fn(&str, &mut App)>,
    on_https_sources: Rc<dyn Fn(&mut App)>,
    on_kibana_sources: Rc<dyn Fn(&mut App)>,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    let feature = reader_features::Feature::Logs;
    let remote = v_flex()
        .gap_3()
        .border_t_1()
        .border_color(p.border_subtle)
        .pt_4();
    let content = content
        .child(
            div().text_sm().text_color(p.text_muted).child(
                "For log files of software you build: where file:line links open.",
            ),
        )
        .child(log_editor)
        .child(div().text_sm().child("Saved regex definitions. Create and apply them from the Regex button in a log file. One saved regex applies automatically to Plain text files; with several, choose one."))
        .children(
            reader_ui_state::log_regex_definitions(cx)
                .into_iter()
                .map(|definition| {
                    let name = definition.name.clone();
                    let on_delete = on_delete_regex.clone();
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(definition.name))
                        .child(
                            Button::new(SharedString::from(format!("delete-regex-{name}")))
                                .small()
                                .label("Delete")
                                .on_click(move |_, _, cx| on_delete(&name, cx)),
                        )
                }),
        );
    if !reader_features::enabled(feature, cx) {
        let error = reader_features::error(cx);
        return content
            .child(
                remote
                    .items_start()
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child("Remote log sources are part of the Logs module"),
                    )
                    .child(
                        Button::new("settings-turn-on-logs")
                            .label("Turn on Logs")
                            .disabled(error.is_some())
                            .on_click(move |_, _, cx| on_enable_logs(cx)),
                    )
                    .children(error.map(|error| div().text_color(p.danger).child(error))),
            )
            .into_any_element();
    }
    let has_root = root.is_some();
    content
        .child(
            remote
                .debug_selector(|| "settings-log-sources".into())
                .child(
                    h_flex()
                        .gap_2()
                        .children(
                            root.as_ref()
                                .and_then(|root| reader_ui_state::vault_color(root, cx))
                                .map(|color| {
                                    div().size_2().flex_none().rounded_full().bg(color.color(cx))
                                }),
                        )
                        .child(
                            div()
                                .debug_selector(|| "settings-log-sources-heading".into())
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(log_sources_heading(root.as_deref(), cx)),
                        ),
                )
                .child(
                    div().text_sm().text_color(p.text_muted).child(
                        "Stored with this vault. Switch vault to edit another vault's sources.",
                    ),
                )
                .when(!has_root, |block| {
                    block.child("Open a vault to edit its log sources.")
                })
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("settings-https-log-sources")
                                .debug_selector(|| "settings-https-log-sources".into())
                                .label("HTTPS log files…")
                                .disabled(!has_root)
                                .on_click(move |_, _, cx| on_https_sources(cx)),
                        )
                        .child(
                            Button::new("settings-kibana-sources")
                                .debug_selector(|| "settings-kibana-sources".into())
                                .label("Kibana sources…")
                                .disabled(!has_root)
                                .on_click(move |_, _, cx| on_kibana_sources(cx)),
                        ),
                )
                .child(div().text_sm().child("Import Discover URLs for the current vault. API keys stay in OS credential storage; loaded events stay in memory."))
                .children(source_map),
        )
        .into_any_element()
}

pub fn navigation_sidebar(
    current: Section,
    search: Option<&Entity<InputState>>,
    window: &Window,
    on_select: Rc<dyn Fn(Section, &mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    let muted = brand::palette(cx).text_muted;
    v_flex()
        .w(navigation_width(window))
        .h_full()
        .flex_none()
        .children(search.map(|search| {
            div()
                .key_context("SettingsSearch")
                .debug_selector(|| "settings-search".into())
                .flex_none()
                .px_3()
                .pt_2()
                .child(
                    Input::new(search)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small().text_color(muted)),
                )
        }))
        .child(
            v_flex()
                .id("settings-navigation")
                .debug_selector(|| "settings-navigation".into())
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_3()
                .pb_2()
                .children(GROUPS.iter().map(|(group, sections)| {
                    v_flex()
                        .flex_none()
                        .child(
                            div()
                                .debug_selector(move || format!("settings-group-{group}"))
                                .px_2p5()
                                .pt_2()
                                .pb_0p5()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(*group),
                        )
                        .children(sections.iter().map(|section| {
                            navigation_button(*section, current == *section, on_select.clone())
                        }))
                })),
        )
        .into_any_element()
}

fn navigation_button(
    section: Section,
    selected: bool,
    on_select: Rc<dyn Fn(Section, &mut Window, &mut App)>,
) -> impl IntoElement {
    div()
        .debug_selector(move || format!("settings-section-{}", section.label()))
        .child(
            Button::new(section.label())
                .w_full()
                .h(px(26.))
                .ghost()
                .accessibility_label(section.label())
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().flex_none().child(section.icon().size_4()))
                        .child(
                            div()
                                .debug_selector(move || format!("settings-label-{}", section.key()))
                                .flex_none()
                                .font_family(brand::SANS_FONT)
                                .font_weight(FontWeight::NORMAL)
                                .text_sm()
                                .whitespace_nowrap()
                                .child(section.label()),
                        ),
                )
                .selected(selected)
                .on_click(move |_, window, cx| on_select(section, window, cx)),
        )
}

pub struct TemplateControlsProps {
    pub template_folder: String,
    pub template_pending: bool,
    pub template_missing: bool,
    pub template_error: Option<String>,
    pub has_storage: bool,
    pub on_choose_folder: Rc<dyn Fn(&mut App)>,
}

#[cfg(any(unix, windows))]
pub fn template_controls(props: TemplateControlsProps, cx: &App) -> AnyElement {
    let TemplateControlsProps {
        template_folder,
        template_pending,
        template_missing,
        template_error,
        has_storage,
        on_choose_folder,
    } = props;
    let folder = if template_pending {
        "Loading…".to_owned()
    } else {
        template_folder
    };
    v_flex()
        .gap_2()
        .child(setting_row(
            "Templates folder",
            if template_missing && !template_pending {
                "Templates for new notes. This folder is not in the vault yet."
            } else {
                "Templates for new notes."
            },
            h_flex()
                .gap_2()
                .child(
                    div()
                        .max_w(px(160.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_sm()
                        .text_color(brand::palette(cx).text_muted)
                        .child(folder.clone()),
                )
                .child(
                    Button::new("settings-template-folder")
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .accessibility_label("Change templates folder")
                        .tooltip(format!("Change templates folder ({folder})"))
                        .disabled(template_pending || !has_storage)
                        .on_click(move |_, _, cx| on_choose_folder(cx)),
                ),
            cx,
        ))
        .children(template_error.map(|error| {
            div()
                .text_sm()
                .text_color(brand::palette(cx).danger)
                .child(error)
        }))
        .into_any_element()
}

#[cfg(not(any(unix, windows)))]
pub fn template_controls(props: TemplateControlsProps, cx: &App) -> AnyElement {
    let _ = (props, cx);
    div().into_any_element()
}

pub struct SettingsContentPaneProps {
    pub section_key: &'static str,
    pub navigation: AnyElement,
    pub body: AnyElement,
    pub scroll: ScrollHandle,
    pub on_key_down: Rc<dyn Fn(&KeyDownEvent, &mut Window, &mut App)>,
}

pub fn settings_content_pane(props: SettingsContentPaneProps) -> AnyElement {
    let SettingsContentPaneProps {
        section_key,
        navigation,
        body,
        scroll,
        on_key_down,
    } = props;
    h_flex()
        .capture_key_down(move |event, window, cx| on_key_down(event, window, cx))
        .flex_1()
        .min_h_0()
        .w_full()
        .items_start()
        .child(navigation)
        .child(
            div()
                .id("settings-content")
                .track_scroll(&scroll)
                .debug_selector(|| "settings-content".into())
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .when(section_key == "sync", |this| this.overflow_hidden())
                .when(section_key != "sync", |this| this.overflow_y_scroll())
                .p_6()
                .child(body),
        )
        .into_any_element()
}
