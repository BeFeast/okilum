//! Quick Open Agent-files scope chip (epic #3241).
use crate::prelude::*;

pub fn agent_files_chip(
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new("quick-open-agent-files")
        .debug_selector(|| "quick-open-agent-files".into())
        .xsmall()
        .ghost()
        .selected(active)
        .label("Agent files")
        .accessibility_label(if active {
            "Agent files: shown only"
        } else {
            "Agent files: hidden"
        })
        .tooltip(if active {
            "Back to all files"
        } else {
            "Show only agent files"
        })
        .on_click(on_click)
        .into_any_element()
}
