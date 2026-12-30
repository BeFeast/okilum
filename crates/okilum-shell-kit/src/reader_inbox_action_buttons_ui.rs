//! Inbox note action buttons below the app crate (epic #3241).
use crate::prelude::*;

pub fn move_inbox_button(
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new("move-inbox-note")
        .ghost()
        .small()
        .label("Move to…")
        .on_click(on_click)
        .into_any_element()
}

pub fn ask_inbox_ai_button(
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new("ask-inbox-ai")
        .ghost()
        .small()
        .label("Ask AI")
        .on_click(on_click)
        .into_any_element()
}
