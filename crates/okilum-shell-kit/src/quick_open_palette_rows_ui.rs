//! Quick Open palette list rows: section items, commands, and headers (epic #3241).
#![allow(clippy::type_complexity)]
use crate::quick_open::{
    render_all_projects_row, render_command_row, render_hint_line, render_project_row,
    render_section_header, Line, PaletteItem, PaletteSection,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::h_flex;
use std::rc::Rc;

/// Shared chrome for Pinned, Recent, Projects, and command rows.
pub fn palette_section_row_shell(
    ix: usize,
    selected: usize,
    selected_bg: Hsla,
    on_click: Rc<dyn Fn(&mut Window, &mut App)>,
) -> Stateful<Div> {
    h_flex()
        .id(("quick-open-item", ix))
        .debug_selector(move || format!("quick-open-item-{ix}"))
        .w_full()
        .min_w_0()
        .flex_none()
        .px_3()
        .py_1()
        .gap_2()
        .cursor_pointer()
        .hover(|row| row.bg(selected_bg))
        .when(ix == selected, |row| row.bg(selected_bg))
        .on_click(move |_, window, cx| on_click(window, cx))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn build_palette_children(
    lines: &[Line],
    items: &[(PaletteSection, PaletteItem)],
    muted: Hsla,
    active_project: Option<String>,
    window_mode_label: SharedString,
    open_in_terminal_label: &'static str,
    section_jump_hint: impl Fn(PaletteSection, &App) -> Option<String>,
    section_row: impl Fn(usize) -> Stateful<Div>,
    file_row: impl Fn(usize, usize) -> AnyElement,
    note_row: impl Fn(usize, &crate::quick_open::NavEntry) -> AnyElement,
    command_trailing: impl Fn(&PaletteItem) -> Option<AnyElement>,
    cx: &App,
) -> Vec<AnyElement> {
    lines
        .iter()
        .map(|line| match line {
            Line::Header(section) => {
                render_section_header(*section, section_jump_hint(*section, cx), muted)
            }
            Line::Hint(text) => render_hint_line(text.clone(), muted),
            Line::Item(ix) => match &items[*ix].1 {
                PaletteItem::File(row) => file_row(*ix, *row),
                PaletteItem::Note(entry) => note_row(*ix, entry),
                PaletteItem::Project(project) => {
                    let active = active_project.is_some() && active_project == project.key.t3_id;
                    render_project_row(section_row(*ix), project, active, muted, cx)
                }
                PaletteItem::CopyAsMarkdown | PaletteItem::CopyWithFormatting => {
                    let markdown = matches!(items[*ix].1, PaletteItem::CopyAsMarkdown);
                    render_command_row(
                        section_row(*ix),
                        Some(if markdown {
                            "palette-copy-markdown"
                        } else {
                            "palette-copy-formatted"
                        }),
                        if markdown {
                            "Copy as Markdown"
                        } else {
                            "Copy as Rich Text"
                        },
                        true,
                        command_trailing(&items[*ix].1),
                    )
                }
                PaletteItem::CopyAsJira => render_command_row(
                    section_row(*ix),
                    Some("palette-copy-jira"),
                    "Copy as Jira",
                    true,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::CopyForAgent => render_command_row(
                    section_row(*ix),
                    Some("palette-copy-agent"),
                    "Copy for agent",
                    true,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::CopyLinkToBlock => render_command_row(
                    section_row(*ix),
                    Some("palette-copy-block-link"),
                    "Copy link to block",
                    true,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::CheckNote => render_command_row(
                    section_row(*ix),
                    Some("palette-check-note"),
                    "Check note",
                    false,
                    None,
                ),
                PaletteItem::ShareNote => render_command_row(
                    section_row(*ix),
                    Some("palette-share-note"),
                    "Share note",
                    true,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::AgentQueueEdit => render_command_row(
                    section_row(*ix),
                    Some("palette-agent-queue-edit"),
                    "Agent: Queue edit…",
                    true,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::PasteFromJira => render_command_row(
                    section_row(*ix),
                    Some("palette-paste-jira"),
                    "Paste as Markdown from Jira",
                    true,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::SwitchWindowMode => render_command_row(
                    section_row(*ix),
                    None,
                    window_mode_label.clone(),
                    false,
                    None,
                ),
                PaletteItem::TerminalSettings => {
                    render_command_row(section_row(*ix), None, "Terminal settings…", false, None)
                }
                PaletteItem::ClearRecent => render_command_row(
                    section_row(*ix),
                    Some("palette-clear-recent"),
                    "Clear recent notes",
                    false,
                    None,
                ),
                PaletteItem::OpenTerminal => render_command_row(
                    section_row(*ix),
                    None,
                    "Open terminal",
                    false,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::OpenInTerminal => render_command_row(
                    section_row(*ix),
                    None,
                    open_in_terminal_label,
                    false,
                    command_trailing(&items[*ix].1),
                ),
                PaletteItem::AllProjects => render_all_projects_row(section_row(*ix), muted),
                PaletteItem::VaultDashboard => render_command_row(
                    section_row(*ix),
                    Some("palette-vault-dashboard"),
                    crate::quick_open::VAULT_DASHBOARD_LABEL,
                    false,
                    command_trailing(&items[*ix].1),
                ),
            },
        })
        .collect()
}
