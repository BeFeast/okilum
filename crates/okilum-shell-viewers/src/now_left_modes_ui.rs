//! Now / Tree segmented control in the workbench (epic #3241).
use crate::{reader_segmented, reader_viewer_chrome};
use gpui::*;
use gpui_component::Icon;
use okilum_shell_kit::brand;
use std::rc::Rc;

pub fn left_mode_segmented(
    showing_now_feed: bool,
    toggle_hint: impl Into<SharedString>,
    on_now: Rc<dyn Fn(&mut Window, &mut App)>,
    on_tree: Rc<dyn Fn(&mut Window, &mut App)>,
    cx: &App,
) -> AnyElement {
    let hint = toggle_hint.into();
    let views = [
        (
            "left-mode-now",
            brand::READER_CLOCK_ICON,
            "Now",
            on_now,
            true,
        ),
        ("left-mode-tree", "icons/list.svg", "Tree", on_tree, false),
    ]
    .map(|(id, icon_path, label, on_click, is_now)| {
        let mut action = reader_viewer_chrome::ViewerAction::new(
            id,
            Icon::default().path(icon_path),
            label,
            on_click,
        );
        action.tooltip = hint.clone();
        reader_viewer_chrome::ViewerView {
            action,
            active: is_now == showing_now_feed,
        }
    });
    reader_segmented::render(&views, reader_segmented::Form::Full, cx)
}
