//! File-editor code-operation chrome controls (language picker, Format split
//! button, JSON warning badge, bottom status line, conflict menu, and repair
//! preview sheet) below the okilum app crate (epic #3241). Nothing here knows
//! `Reader`.
#![allow(clippy::type_complexity)]
use crate::reader_code_operations::picker_languages;
use crate::reader_file_outline::JsonSnapshot;
use crate::reader_icon_button;
use crate::reader_status_line::{StatusLine, Tone};
use crate::reader_viewer_chrome::ViewerAction;
use gpui::{Action as _, *};
use gpui_component::{
    button::{Button, ButtonVariants as _, DropdownButton},
    h_flex,
    input::{Editor, EditorState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex, Disableable as _, Icon, IconName, Sizable as _,
};
use okilum_shell_kit::actions::{FormatCode, RepairCode, ValidateCode};
use okilum_shell_kit::brand;
use okilum_shell_kit::code_operation_status::{location, status_text, Action};
use okilum_shell_text::reader_shortcuts;
use std::rc::Rc;
use std::sync::Arc;

pub type SelectLanguageCallback = Rc<dyn Fn(&'static str, &mut App)>;
pub type CodeOperationCallback = Rc<dyn Fn(Action, &mut Window, &mut App)>;
pub type PopupRecordCallback = Rc<dyn Fn(WeakEntity<PopupMenu>, Vec<(String, bool)>)>;

pub fn language_menu(
    menu: PopupMenu,
    current_language: Option<String>,
    on_select: SelectLanguageCallback,
) -> PopupMenu {
    let Some(current_language) = current_language else {
        return menu;
    };
    picker_languages().into_iter().fold(menu, |menu, name| {
        let on_select = on_select.clone();
        menu.item(
            PopupMenuItem::new(okilum_core::code_language::display_name(name))
                .checked(current_language == name)
                .on_click(move |_, _, cx| on_select(name, cx)),
        )
    })
}

pub fn language_control(
    language: &str,
    disabled: bool,
    build_menu: Rc<dyn Fn(PopupMenu, &App) -> PopupMenu>,
) -> AnyElement {
    Button::new("file-language")
        .w_full()
        .small()
        .outline()
        .h(px(28.))
        .label(okilum_core::code_language::display_name(language).to_owned())
        .dropdown_caret(true)
        .disabled(disabled)
        .debug_selector(|| "file-language".into())
        .tooltip("Language used by Format, Validate and Repair")
        .dropdown_menu(move |m, _, cx| build_menu(m, cx))
        .into_any_element()
}

pub struct FormatControlProps {
    pub reason: Option<String>,
    pub get_reason: Rc<dyn Fn(&App) -> Option<String>>,
    pub get_fallback_language: Rc<dyn Fn(&App) -> Option<String>>,
    pub build_language_menu: Rc<dyn Fn(PopupMenu, &App) -> PopupMenu>,
    pub on_operation: CodeOperationCallback,
    pub on_popup_built: Option<PopupRecordCallback>,
}

pub fn format_control(props: FormatControlProps, cx: &App) -> AnyElement {
    let primary = props.on_operation.clone();
    let reason = props.reason;
    let tooltip = reason.clone().map(SharedString::from).unwrap_or_else(|| {
        reader_shortcuts::hint(
            "Format code: rewrites the text, Undo restores it",
            &FormatCode,
            cx,
        )
    });
    let get_reason = props.get_reason;
    let get_fallback_language = props.get_fallback_language;
    let build_language_menu = props.build_language_menu;
    let on_operation = props.on_operation;
    let on_popup_built = props.on_popup_built;
    let split = DropdownButton::new("file-format-split")
        .small()
        .primary()
        .w(px(104.))
        .h(px(28.))
        .button(
            Button::new("file-format")
                .label("Format")
                .icon(Icon::default().path("icons/indent.svg").size(px(14.)))
                .text_size(px(12.))
                .px_2()
                .w(px(76.))
                .h(px(28.))
                .tooltip(tooltip)
                .disabled(reason.is_some())
                .debug_selector(|| "file-format".into())
                .on_click(move |_, w, cx| primary(Action::Format, w, cx)),
        )
        .dropdown_menu(move |mut menu, window, cx| {
            let mut recorded = Vec::new();
            let reason = get_reason(cx);
            for (name, action, command) in [
                ("Format code", Action::Format, FormatCode.boxed_clone()),
                (
                    "Validate code",
                    Action::Validate,
                    ValidateCode.boxed_clone(),
                ),
                ("Repair code…", Action::Repair, RepairCode.boxed_clone()),
            ] {
                let on_operation = on_operation.clone();
                let label = reason
                    .as_ref()
                    .map_or_else(|| name.to_owned(), |reason| format!("{name} — {reason}"));
                let item = PopupMenuItem::new(label)
                    .disabled(reason.is_some())
                    .action(command)
                    .on_click(move |_, w, cx| on_operation(action, w, cx));
                if on_popup_built.is_some() {
                    if let PopupMenuItem::Item {
                        label, disabled, ..
                    } = &item
                    {
                        recorded.push((label.to_string(), *disabled));
                    }
                }
                menu = menu.item(item);
            }
            if let Some(language) = get_fallback_language(cx) {
                let build_language_menu = build_language_menu.clone();
                menu = menu.separator().submenu(
                    format!("Language: {language}"),
                    window,
                    cx,
                    move |m, _, cx| build_language_menu(m, cx),
                );
                if on_popup_built.is_some() {
                    recorded.push((format!("Language: {language}"), false));
                }
            }
            if let Some(record) = &on_popup_built {
                record(cx.entity().downgrade(), recorded);
            }
            menu
        });
    div()
        .debug_selector(|| "file-format-split".into())
        .flex_none()
        .w(px(104.))
        .h(px(28.))
        .child(split)
        .into_any_element()
}

pub fn badge(
    current: Option<&Arc<JsonSnapshot>>,
    on_go_to_error: Rc<dyn Fn(&mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    let Some(snapshot) = current else {
        return div().size_full().into_any_element();
    };
    let Some(error) = &snapshot.diagnostic else {
        return div().size_full().into_any_element();
    };
    reader_icon_button(
        "file-json-warning",
        IconName::TriangleAlert,
        format!(
            "Not valid JSON. Line {}, column {}. Click to go there",
            error.line, error.column
        ),
        cx,
    )
    .text_color(brand::palette(cx).warning)
    .bg(brand::reader_palette(cx).warning_tint)
    .debug_selector(|| "file-json-warning".into())
    .on_click(move |_, w, cx| on_go_to_error(w, cx))
    .into_any_element()
}

#[derive(Clone, Copy)]
pub enum ConflictAction {
    SaveAgain,
    ReloadFromDisk,
    KeepMyVersion,
    KeepBothVersions,
    CompareVersions,
    CopyDraft,
}

pub fn conflict_menu(
    conflict: bool,
    on_action: Rc<dyn Fn(ConflictAction, &mut Window, &mut App)>,
) -> AnyElement {
    Button::new("file-conflict-actions")
        .small()
        .label("Resolve…")
        .debug_selector(|| "file-conflict-actions".into())
        .dropdown_menu(move |mut menu, _, _| {
            for (label, action, conflict_only) in [
                ("Save again", ConflictAction::SaveAgain, false),
                ("Reload from disk", ConflictAction::ReloadFromDisk, true),
                ("Keep my version", ConflictAction::KeepMyVersion, true),
                ("Keep both versions", ConflictAction::KeepBothVersions, true),
                ("Compare versions", ConflictAction::CompareVersions, true),
                ("Copy draft", ConflictAction::CopyDraft, false),
            ] {
                if !conflict && conflict_only {
                    continue;
                }
                let on_action = on_action.clone();
                menu = menu.item(
                    PopupMenuItem::new(label).on_click(move |_, w, cx| on_action(action, w, cx)),
                );
            }
            menu
        })
        .into_any_element()
}

pub struct BottomStatusProps<'a> {
    pub language: &'a str,
    pub text_len: usize,
    pub conflict_detected: bool,
    pub save_failed: bool,
    pub disabled_reason: Option<String>,
    pub busy: bool,
    pub busy_text: Option<&'static str>,
    pub notice: Option<&'a str>,
    pub last_action: Option<Action>,
    pub current_status: Option<&'a str>,
    pub any_status_has_location: bool,
    pub json: bool,
    pub snapshot: Option<&'a Arc<JsonSnapshot>>,
    pub on_park: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_conflict: Rc<dyn Fn(ConflictAction, &mut Window, &mut App)>,
    pub on_cancel: Rc<dyn Fn(&mut App)>,
    pub on_operation: CodeOperationCallback,
    pub on_go_to_error: Rc<dyn Fn(&mut Window, &mut App)>,
}

pub fn build_bottom_status(
    props: BottomStatusProps<'_>,
    cx: &App,
) -> (StatusLine, Option<AnyElement>) {
    let mut status = StatusLine::default();
    let mut trailing = None;
    if props.conflict_detected || props.save_failed {
        status.text = props.disabled_reason.unwrap_or_default().into();
        status.tone = Tone::Warning;
        let on_park = props.on_park;
        let mut park = ViewerAction::new(
            "source-park",
            Icon::new(IconName::ArrowRight),
            "Close, keeping draft",
            Rc::new(move |w, cx| on_park(w, cx)),
        );
        park.labelled = true;
        status.actions.push(park);
        trailing = Some(conflict_menu(props.conflict_detected, props.on_conflict));
    } else if props.busy {
        status.text = props.busy_text.unwrap_or("Working…").into();
        let on_cancel = props.on_cancel;
        let mut cancel = ViewerAction::new(
            "file-operation-cancel",
            Icon::new(IconName::Close),
            "Cancel",
            Rc::new(move |_, cx| on_cancel(cx)),
        );
        cancel.labelled = true;
        status.actions.push(cancel);
    } else if let Some(notice) = props.notice {
        status.text = status_text(notice, props.language, props.last_action, props.text_len).into();
    } else if let Some(result) = props.current_status.filter(|result| {
        !result.starts_with("Valid strict JSON") && !result.starts_with("Invalid JSON")
    }) {
        status.text = status_text(result, props.language, None, props.text_len).into();
    } else if props.json {
        match props.snapshot.map(|s| &s.verdict) {
            Some(Ok(Ok(()))) => {
                status.label = "Valid JSON.".into();
                status.icon = Some(Icon::new(IconName::Check));
            }
            Some(Ok(Err(_))) => {
                let error = props.snapshot.unwrap().diagnostic.as_ref().unwrap();
                status.label = "Not valid JSON.".into();
                status.text = format!(
                    "Line {}, column {}: {}",
                    error.line, error.column, error.message
                )
                .into();
                status.tone = Tone::Warning;
            }
            Some(Err(reason)) => status.text = reason.clone().into(),
            None => status.text = "Checking JSON…".into(),
        }
    } else {
        let current = props
            .current_status
            .unwrap_or("Validation not checked for this revision");
        status.text = status_text(current, props.language, None, props.text_len).into();
        if current == "Validation not checked for this revision" {
            let on_operation = props.on_operation.clone();
            let mut validate = ViewerAction::new(
                "file-status-validate",
                Icon::new(IconName::Check),
                "Validate",
                Rc::new(move |w, cx| on_operation(Action::Validate, w, cx)),
            )
            .with_action(ValidateCode, cx);
            validate.labelled = true;
            status.actions.push(validate);
        }
    }
    if !props.conflict_detected && !props.save_failed && !props.busy {
        let has_error =
            props.snapshot.is_some_and(|s| s.diagnostic.is_some()) || props.any_status_has_location;
        if has_error {
            let on_go_to_error = props.on_go_to_error;
            let mut go = ViewerAction::new(
                "file-go-to-error",
                Icon::new(IconName::ArrowRight),
                "Go to error",
                Rc::new(move |w, cx| on_go_to_error(w, cx)),
            );
            go.labelled = true;
            status.actions.insert(0, go);
            if props.json {
                let on_operation = props.on_operation;
                let mut repair = ViewerAction::new(
                    "file-status-repair",
                    Icon::default().path("icons/wrench.svg"),
                    "Repair…",
                    Rc::new(move |w, cx| on_operation(Action::Repair, w, cx)),
                )
                .with_action(RepairCode, cx);
                repair.labelled = true;
                status.actions.push(repair);
            }
        }
    }
    (status, trailing)
}

pub fn repair_sheet(
    explanation: String,
    before: &Entity<EditorState>,
    after: &Entity<EditorState>,
    on_cancel: Rc<dyn Fn(&mut Window, &mut App)>,
    on_apply: Rc<dyn Fn(&mut Window, &mut App)>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let header = h_flex()
        .gap_2()
        .min_w_0()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Repair preview"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(brand::palette(cx).text_muted)
                .child(explanation),
        )
        .child(
            Button::new("file-repair-cancel")
                .small()
                .label("Cancel")
                .debug_selector(|| "file-repair-cancel".into())
                .on_click(move |_, w, cx| on_cancel(w, cx)),
        )
        .child(
            Button::new("file-repair-apply")
                .small()
                .primary()
                .label("Apply repair")
                .debug_selector(|| "file-repair-apply".into())
                .on_click(move |_, w, cx| on_apply(w, cx)),
        )
        .into_any_element();
    let pane = |name: &'static str, input: &Entity<EditorState>| {
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .text_color(brand::palette(cx).text_muted)
                    .child(name),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(input).readonly(true).size_full()),
            )
            .into_any_element()
    };
    let columns = h_flex()
        .flex_1()
        .min_h_0()
        .gap_3()
        .child(pane("Original (unchanged)", before))
        .child(pane("Proposed repair", after))
        .into_any_element();
    v_flex()
        .debug_selector(|| "file-repair-sheet".into())
        // No press may reach the editor beneath (#4236); the wheel does.
        .block_mouse_except_scroll()
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(28.))
        .h((window.viewport_size().height * 0.4)
            .min(px(320.))
            .max(px(120.)))
        .p_3()
        .gap_2()
        .border_t_1()
        .border_color(brand::palette(cx).border)
        .bg(brand::palette(cx).surface)
        .child(header)
        .child(columns)
        .into_any_element()
}

pub fn status_has_location(status: &str) -> bool {
    location(status).is_some()
}
