//! Typed-view dashboard outline and toolbar UI extracted from `reader_typed_view.rs` (epic #3241).
use gpui::{
    div, AnyElement, App, Entity, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonGroup, ButtonVariants as _},
    h_flex, v_flex, Selectable as _, Sizable as _,
};
use okilum_core::typed_view::layout;
use std::rc::Rc;

use crate::reader_typed_view::{
    section_target, Cached, FILTER_ALL, FILTER_OPEN, FILTER_OVERDUE, FILTER_UPCOMING,
};

#[derive(Default)]
pub struct Navigation {
    pub active: std::cell::Cell<bool>,
    pub scroll: ScrollHandle,
    pub sections: std::cell::RefCell<Vec<(usize, String)>>,
}

impl Navigation {
    pub fn land_on_heading(&self, heading_text: &str) -> Result<(), &'static str> {
        let index = section_target(&self.sections.borrow(), heading_text)
            .ok_or("This heading has no unique Tasks section. Open Source to inspect it.")?;
        self.scroll.scroll_to_top_of_item(index);
        Ok(())
    }

    pub fn scroll_to_line(&self, line: usize) {
        if let Some(index) = self
            .sections
            .borrow()
            .iter()
            .position(|(candidate, _)| *candidate == line)
        {
            self.scroll.scroll_to_top_of_item(index + 1);
        }
    }
}

pub type SelectOutlineFn = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type FocusFn = Rc<dyn Fn(&mut Window, &mut App)>;
pub type NotifyFn = Rc<dyn Fn(&mut App)>;

pub fn render_outline(navigation: &Navigation, on_select: SelectOutlineFn) -> Option<AnyElement> {
    if !navigation.active.get() {
        return None;
    }
    let sections = navigation.sections.borrow().clone();
    Some(
        v_flex()
            .children(sections.into_iter().map(|(line, title)| {
                let on_select = on_select.clone();
                div()
                    .id(("dashboard-outline", line))
                    .debug_selector(move || format!("dashboard-outline-{line}"))
                    .px_4()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .child(title)
                    .on_click(move |_, window, cx| on_select(line, window, cx))
            }))
            .into_any_element(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_dashboard_shell(
    focus_handle: &FocusHandle,
    scroll: &ScrollHandle,
    cache: Entity<Cached>,
    filter: usize,
    grouping: layout::Grouping,
    on_focus: FocusFn,
    on_notify: NotifyFn,
    sections: Vec<(usize, AnyElement)>,
) -> AnyElement {
    let filters = ButtonGroup::new("dashboard-filter").children(
        [
            (FILTER_ALL, "All"),
            (FILTER_OPEN, "Open"),
            (FILTER_OVERDUE, "Overdue"),
            (FILTER_UPCOMING, "Upcoming"),
        ]
        .map(|(value, label)| {
            let cache = cache.clone();
            let on_notify = on_notify.clone();
            Button::new(("dashboard-filter", value))
                .small()
                .ghost()
                .label(label)
                .selected(filter == value)
                .debug_selector(move || format!("dashboard-filter-{value}"))
                .on_click(move |_, _, cx| {
                    cache.update(cx, |s, _| s.filter = value);
                    on_notify(cx);
                })
        }),
    );
    let groups = ButtonGroup::new("dashboard-grouping").children(
        [
            (layout::Grouping::Query, "Query"),
            (layout::Grouping::Note, "Note"),
            (layout::Grouping::None, "None"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (value, label))| {
            let cache = cache.clone();
            let on_notify = on_notify.clone();
            Button::new(("dashboard-group", i))
                .small()
                .ghost()
                .label(label)
                .tooltip(format!("Group by {}", label.to_lowercase()))
                .selected(grouping == value)
                .on_click(move |_, _, cx| {
                    cache.update(cx, |s, _| s.grouping = Some(value));
                    on_notify(cx);
                })
        }),
    );
    div()
        .id("native-tasks-dashboard")
        .debug_selector(|| "native-tasks-dashboard".into())
        .size_full()
        .relative()
        .track_focus(focus_handle)
        .on_mouse_down(MouseButton::Left, move |_, window, cx| on_focus(window, cx))
        .track_scroll(scroll)
        .overflow_y_scroll()
        .px_6()
        .pt_4()
        .pb_8()
        .flex()
        .flex_col()
        .gap_6()
        .child(h_flex().gap_3().flex_wrap().child(filters).child(groups))
        .children(sections.into_iter().map(|(line, element)| {
            div()
                .id(("dashboard-section", line))
                .flex_none()
                .child(element)
        }))
        .into_any_element()
}
