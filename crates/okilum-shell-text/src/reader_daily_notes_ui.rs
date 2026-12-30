//! Daily notes dialogs and Settings → Vault controls (#3182, epic #3241).
use crate::prelude::*;
use crate::reader_daily_notes::{
    effective_settings, effective_summary, now, setup_preview, template_label, Origin, Prefs,
    Templates, FORMATS,
};
use gpui_component::{
    dialog::Dialog,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    WindowExt as _,
};
use okilum_core::daily_notes::Settings as DailySettings;
use okilum_shell_kit::wrapped_label::wrapped_label;
use okilum_shell_kit::{settings_row::setting_row, vault_name};

pub const NO_TEMPLATE: &str = "None: just the date as title";
pub const NO_ENTRY_TEMPLATE: &str = "None: a ## HH:MM heading";

/// A template chosen in a dropdown (`None`: no template).
pub type PickTemplate = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;
/// «Other file in this vault…»: the native picker.
pub type OtherTemplate = Rc<dyn Fn(&mut Window, &mut App)>;

/// A template dropdown: None, the templates folder's notes, another file.
pub fn template_menu(
    menu: PopupMenu,
    none_label: &'static str,
    current: &str,
    candidates: &[String],
    pick: PickTemplate,
    other: OtherTemplate,
) -> PopupMenu {
    let current = current.trim();
    let none = pick.clone();
    let mut menu = menu.item(
        PopupMenuItem::new(none_label)
            .checked(current.is_empty())
            .on_click(move |_, window, cx| none(None, window, cx)),
    );
    if !candidates.is_empty() {
        menu = menu.separator();
    }
    for candidate in candidates {
        let pick = pick.clone();
        let chosen = candidate.clone();
        menu = menu.item(
            PopupMenuItem::new(template_label(candidate))
                .checked(current == candidate)
                .on_click(move |_, window, cx| pick(Some(chosen.clone()), window, cx)),
        );
    }
    menu.separator().item(
        PopupMenuItem::new("Other file in this vault…")
            .on_click(move |_, window, cx| other(window, cx)),
    )
}

pub type DailyWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type DailyAppAction = Rc<dyn Fn(&mut App)>;
pub type DailyFormatAction = Rc<dyn Fn(&str, &mut App)>;

/// A waiting draft of today's note: Restore it, or start fresh and keep it
/// in recovery. Built from values only; it never reads the Reader.
pub fn draft_dialog(
    dialog: Dialog,
    rel: &str,
    preview: &str,
    on_start_fresh: DailyWindowAction,
    on_restore: DailyWindowAction,
    cx: &mut App,
) -> Dialog {
    let muted = brand::palette(cx).text_muted;
    let border = brand::palette(cx).border;
    dialog
        .title("Today's note has an unsaved draft")
        .width(px(460.))
        .child(
            v_flex()
                .gap_3()
                .debug_selector(|| "daily-draft".into())
                .child(div().text_sm().child(format!(
                    "{rel} is not in the vault, but its unsaved edits are kept. Restore them as today's note, or start fresh from the template; the draft then stays in File → Recover notes…"
                )))
                .child(
                    div()
                        .debug_selector(|| "daily-draft-preview".into())
                        .p_2()
                        .border_1()
                        .border_color(border)
                        .rounded_md()
                        .text_sm()
                        .text_color(muted)
                        .whitespace_normal()
                        .child(wrapped_label("daily-draft-text", preview.to_owned())),
                ),
        )
        .footer(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("daily-draft-cancel")
                        .debug_selector(|| "daily-draft-cancel".into())
                        .ghost()
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("daily-draft-fresh")
                        .debug_selector(|| "daily-draft-fresh".into())
                        .outline()
                        .label("Start fresh from template")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            on_start_fresh(window, cx);
                        }),
                )
                .child(
                    Button::new("daily-draft-restore")
                        .debug_selector(|| "daily-draft-restore".into())
                        .primary()
                        .label("Restore draft")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            on_restore(window, cx);
                        }),
                ),
        )
}

pub struct SetupDialogProps {
    pub root: PathBuf,
    pub vault_name: Option<String>,
    pub folder: Entity<InputState>,
    pub template: Option<String>,
    pub candidates: Vec<String>,
    pub error: Option<String>,
    pub on_choose_folder: DailyWindowAction,
    pub on_pick_template: PickTemplate,
    pub on_other_template: OtherTemplate,
    pub on_confirm: DailyWindowAction,
    pub on_cancel: DailyAppAction,
}

/// The first-press dialog: folder and template, prefilled; Create or Cancel.
pub fn setup_dialog(dialog: Dialog, props: SetupDialogProps, cx: &mut App) -> Dialog {
    let muted = brand::palette(cx).text_muted;
    let danger = brand::palette(cx).danger;
    let typed = props.folder.read(cx).value().to_string();
    let vault_label = vault_name::stored(&props.root, cx)
        .or(props.vault_name)
        .unwrap_or_else(|| vault_name::folder_name(&props.root));
    let preview = setup_preview(&vault_label, &typed, now());
    let template = props.template.unwrap_or_default();
    let candidates = props.candidates;
    let error = props.error;
    let choose_folder = props.on_choose_folder;
    let pick = props.on_pick_template;
    let other = props.on_other_template;
    let (create_ok, create_btn) = (props.on_confirm.clone(), props.on_confirm);
    let (cancel_close, cancel_btn) = (props.on_cancel.clone(), props.on_cancel);
    let row = |label: &'static str, control: AnyElement| {
        h_flex()
            .gap_3()
            .items_center()
            .child(div().w(px(80.)).flex_none().text_sm().child(label))
            .child(div().flex_1().min_w_0().child(control))
    };
    dialog
        .title("Set up daily notes")
        .width(px(460.))
        .child(
            v_flex()
                .gap_3()
                .debug_selector(|| "daily-setup".into())
                .child(div().text_sm().child(
                    "Today's note goes into a folder of its own, created from a template. \
                     You can change both later in Settings → Daily notes.",
                ))
                .child(row(
                    "Folder",
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "daily-setup-folder".into())
                                .child(Input::new(&props.folder).small()),
                        )
                        .child(
                            Button::new("daily-setup-folder-choose")
                                .debug_selector(|| "daily-setup-folder-choose".into())
                                .outline()
                                .small()
                                .icon(IconName::FolderOpen)
                                .accessibility_label("Choose daily notes folder")
                                .tooltip("Choose folder in this vault")
                                .on_click(move |_, window, cx| choose_folder(window, cx)),
                        )
                        .into_any_element(),
                ))
                .child(row(
                    "Template",
                    Button::new("daily-setup-template")
                        .debug_selector(|| "daily-setup-template".into())
                        .outline()
                        .small()
                        .label(template_label(&template))
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _, _| {
                            template_menu(
                                menu,
                                NO_TEMPLATE,
                                &template,
                                &candidates,
                                pick.clone(),
                                other.clone(),
                            )
                        })
                        .into_any_element(),
                ))
                .child(
                    div()
                        .debug_selector(|| "daily-setup-preview".into())
                        .text_sm()
                        .text_color(muted)
                        .child(preview),
                )
                .children(error.map(|error| {
                    div()
                        .debug_selector(|| "daily-setup-error".into())
                        .text_sm()
                        .text_color(danger)
                        .child(error)
                })),
        )
        // Enter in the folder field creates, as the button does.
        .on_ok(move |_, window, cx| {
            create_ok(window, cx);
            false
        })
        .on_close(move |_, _, cx| {
            cancel_close(cx);
        })
        .footer(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("daily-setup-cancel")
                        .debug_selector(|| "daily-setup-cancel".into())
                        .ghost()
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            cancel_btn(cx);
                            window.close_dialog(cx);
                        }),
                )
                .child(
                    Button::new("daily-setup-create")
                        .debug_selector(|| "daily-setup-create".into())
                        .primary()
                        .label("Create today's note")
                        .on_click(move |_, window, cx| create_btn(window, cx)),
                ),
        )
}

pub struct DailyControlsProps {
    pub storage: bool,
    pub prefs: Option<Prefs>,
    pub error: Option<String>,
    pub templates: Templates,
    pub on_choose_folder: DailyAppAction,
    pub on_set_format: DailyFormatAction,
    pub on_pick_template: PickTemplate,
    pub on_other_template: OtherTemplate,
    pub on_pick_entry: PickTemplate,
    pub on_other_entry: OtherTemplate,
}

/// Settings → Vault rows for daily notes.
pub fn controls(props: DailyControlsProps, cx: &App) -> AnyElement {
    let storage = props.storage;
    let today = now();
    let summary = props
        .prefs
        .as_ref()
        .map(|prefs| effective_summary(prefs, &props.templates, today));
    let settings = props
        .prefs
        .as_ref()
        .map(|prefs| effective_settings(prefs, &props.templates))
        .unwrap_or_default();
    let from_obsidian = props
        .prefs
        .as_ref()
        .is_some_and(|prefs| prefs.origin == Origin::Obsidian);
    let from_layout = props
        .prefs
        .as_ref()
        .is_some_and(|prefs| prefs.origin == Origin::Layout);
    let folder = settings
        .folder()
        .map(str::to_owned)
        .unwrap_or_else(|error| format!("{error:#}"));
    let example = move |format: &str| {
        DailySettings {
            format: format.into(),
            ..Default::default()
        }
        .name(today)
        .unwrap_or_else(|_| format.to_owned())
    };
    let current = settings.format().to_owned();
    let mut formats: Vec<String> = FORMATS.iter().map(|f| (*f).to_owned()).collect();
    if !formats.contains(&current) {
        formats.push(current.clone());
    }
    let template = settings.template.clone();
    let candidates = props.templates.candidates.clone();
    let entry = settings.entry.clone();
    let entry_candidates = props.templates.candidates;
    let muted = brand::palette(cx).text_muted;
    let value = |text: String| {
        div()
            .max_w(px(160.))
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .text_sm()
            .text_color(muted)
            .child(text)
    };
    let on_choose_folder = props.on_choose_folder;
    let on_set_format = props.on_set_format;
    let pick = props.on_pick_template;
    let other = props.on_other_template;
    let pick_entry = props.on_pick_entry;
    let other_entry = props.on_other_entry;
    v_flex()
        .gap_2()
        .debug_selector(|| "settings-daily-notes".into())
        .child(setting_row(
            "Daily notes folder",
            if from_obsidian {
                "Where Today's note goes. Taken from Obsidian's Daily notes settings."
            } else if from_layout {
                "Where Today's note goes. Taken from the vault layout."
            } else {
                "Where Today's note goes; created on first use."
            },
            h_flex()
                .gap_2()
                .child(value(folder.clone()).debug_selector(|| "settings-daily-folder".into()))
                .child(
                    Button::new("settings-daily-folder-change")
                        .debug_selector(|| "settings-daily-folder-change".into())
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .accessibility_label("Change daily notes folder")
                        .tooltip(format!("Change daily notes folder ({folder})"))
                        .disabled(!storage)
                        .on_click(move |_, _, cx| on_choose_folder(cx)),
                ),
            cx,
        ))
        .child(setting_row(
            "Daily note name",
            "A / makes a folder, such as one per year and month.",
            Button::new("settings-daily-format")
                .debug_selector(|| "settings-daily-format".into())
                .outline()
                .small()
                .label(example(&current))
                .dropdown_caret(true)
                .disabled(!storage)
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    for format in formats.clone() {
                        let on_set_format = on_set_format.clone();
                        let label = format!("{format}  →  {}", example(&format));
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(format == current)
                                .on_click(move |_, _, cx| on_set_format(&format, cx)),
                        );
                    }
                    menu
                }),
            cx,
        ))
        .child(setting_row(
            "Daily note template",
            "From the templates folder; {{date}}, {{date:FORMAT}}, {{time}} and {{title}} are filled in.",
            Button::new("settings-daily-template")
                .debug_selector(|| "settings-daily-template".into())
                .outline()
                .small()
                .label(template_label(&template))
                .dropdown_caret(true)
                .disabled(!storage)
                .dropdown_menu(move |menu, _, _| {
                    template_menu(menu, NO_TEMPLATE, &template, &candidates, pick.clone(), other.clone())
                }),
            cx,
        ))
        .child(setting_row(
            "Later entries",
            "Each later press the same day adds this at the end of the note, with the cursor under it.",
            Button::new("settings-daily-entry")
                .debug_selector(|| "settings-daily-entry".into())
                .outline()
                .small()
                .label(if entry.trim().is_empty() {
                    "## HH:MM".to_owned()
                } else {
                    template_label(&entry)
                })
                .dropdown_caret(true)
                .disabled(!storage)
                .dropdown_menu(move |menu, _, _| {
                    template_menu(
                        menu,
                        NO_ENTRY_TEMPLATE,
                        &entry,
                        &entry_candidates,
                        pick_entry.clone(),
                        other_entry.clone(),
                    )
                }),
            cx,
        ))
        .children(summary.map(|summary| {
            div()
                .debug_selector(|| "settings-daily-effective".into())
                .text_sm()
                .text_color(muted)
                .child(summary)
        }))
        .children(props.error.map(|error| {
            div()
                .text_sm()
                .text_color(brand::palette(cx).danger)
                .child(error)
        }))
        .into_any_element()
}
