//! Vault tree header action buttons below the app crate (epic #3241).
use crate::reader_chrome::reader_icon_button;
use gpui::*;
use gpui_component::{h_flex, Icon, Selectable as _};
use std::rc::Rc;

pub struct TreeHeaderAction {
    pub id: &'static str,
    pub icon: Icon,
    pub tooltip: SharedString,
    pub selected: bool,
    #[allow(clippy::type_complexity)]
    pub on_click: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>,
}

pub fn tree_header_actions(
    actions: impl IntoIterator<Item = TreeHeaderAction>,
    cx: &App,
) -> AnyElement {
    let mut row = h_flex().flex_none().gap_0p5();
    for action in actions {
        let TreeHeaderAction {
            id,
            icon,
            tooltip,
            selected,
            on_click,
        } = action;
        row = row.child(
            reader_icon_button(id, icon, tooltip, cx)
                .selected(selected)
                .debug_selector(move || id.into())
                .on_click(move |event, window, cx| on_click(event, window, cx)),
        );
    }
    row.into_any_element()
}
