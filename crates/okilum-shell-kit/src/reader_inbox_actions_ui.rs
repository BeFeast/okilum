//! Inbox note chrome actions below the app crate (epic #3241).
use crate::reader_sidebar;
use gpui::*;
use std::rc::Rc;

#[allow(clippy::type_complexity)]
pub fn inbox_document_actions(
    actions: Vec<AnyElement>,
    on_confirm: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
) -> AnyElement {
    reader_sidebar::inbox::actions(actions, move |event, window, cx| {
        on_confirm(event, window, cx)
    })
    .into_any_element()
}
