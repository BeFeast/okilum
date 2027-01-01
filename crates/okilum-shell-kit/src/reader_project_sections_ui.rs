//! Shared content for the Projects, Inbox and Logs routes.
use crate::reader_projects_help;
use gpui::{div, prelude::*, px, AnyElement, App, ClickEvent, Div, SharedString, Stateful, Window};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex, v_flex, IconName,
};
use std::rc::Rc;

pub fn section_body() -> Stateful<Div> {
    v_flex()
        .id("app-section")
        .debug_selector(|| "app-section".into())
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .gap_3()
}

pub fn projects(picker: Option<AnyElement>, dashboard: Option<Button>) -> AnyElement {
    let body = section_body()
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .max_w(px(760.))
                .justify_between()
                .items_center()
                .child(div().text_lg().child("Projects"))
                .child(reader_projects_help::entry()),
        )
        .when_some(dashboard, |body, button| body.child(button));
    match picker {
        Some(picker) => body.child(div().flex_1().min_h_0().child(picker)),
        None => body.child("Loading projects…"),
    }
    .into_any_element()
}

pub fn dashboard_button(
    name: &str,
    tooltip: SharedString,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new("projects-vault-dashboard")
        .ghost()
        .icon(IconName::LayoutDashboard)
        .label(format!("{name} Dashboard"))
        .tooltip(tooltip)
        .debug_selector(|| "projects-vault-dashboard".into())
        .on_click(on_click)
}

pub fn inbox(rows: impl IntoIterator<Item = AnyElement>) -> AnyElement {
    section_body()
        .child(div().text_lg().child("Inbox"))
        .children(rows)
        .into_any_element()
}

#[derive(Clone, Copy)]
pub enum LogsAction {
    KibanaSources,
    KubernetesWorkspace,
    KubernetesLogs,
    SftpLogs,
    VirtualLogs,
}

pub fn logs(
    rows: impl IntoIterator<Item = AnyElement>,
    dispatch: impl Fn(&LogsAction, &mut Window, &mut App) + 'static,
) -> AnyElement {
    use LogsAction::*;
    let dispatch = Rc::new(dispatch);
    let sources = [
        (KibanaSources, "app-kibana-sources", "Kibana sources…"),
        (
            KubernetesWorkspace,
            "app-kubernetes-workspace",
            "Kubernetes workspace…",
        ),
        (KubernetesLogs, "app-kubernetes-logs", "Kubernetes logs…"),
        (SftpLogs, "app-sftp-logs", "SFTP logs…"),
        (VirtualLogs, "app-virtual-logs", "Virtual logs…"),
    ];
    section_body()
        .child(div().text_lg().child("Logs"))
        .children(sources.into_iter().map(|(action, id, label)| {
            let dispatch = Rc::clone(&dispatch);
            Button::new(id)
                .ghost()
                .label(label)
                .on_click(move |_, window, cx| dispatch(&action, window, cx))
        }))
        .children(rows)
        .into_any_element()
}

#[derive(Clone, Copy)]
pub enum FileList {
    Inbox,
    Logs,
}

pub fn file_row(
    list: FileList,
    index: usize,
    label: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (button, row) = match list {
        FileList::Inbox => ("inbox-note", "inbox-note-hover"),
        FileList::Logs => ("app-log-file", "app-log-file-hover"),
    };
    div().id((row, index)).child(
        Button::new((button, index))
            .ghost()
            .label(label)
            .on_click(on_click),
    )
}
