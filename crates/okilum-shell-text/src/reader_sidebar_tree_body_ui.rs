//! Scrollable sidebar tree body below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_sidebar_actions::SideItem;
use gpui::UniformListScrollHandle;
use okilum_shell_kit::reader_sidebar::tree_chrome::TREE_ROW_HEIGHT;
use okilum_shell_kit::reader_tree::Ancestors;
use std::ops::Range;
use std::rc::Rc;

pub type TreeBodyMouseDown = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)>;
pub type TreeBodyKeyDown = Rc<dyn Fn(&KeyDownEvent, &mut Window, &mut App)>;
pub type TreeBodyWheelCapture = Rc<dyn Fn(&mut App)>;
pub type TreeBodyStickyScroll = Rc<dyn Fn(usize, Rc<Ancestors>, &mut App)>;

pub struct SidebarTreeBodyProps {
    pub row_count: usize,
    pub rows: Rc<Vec<SideItem>>,
    pub render_row: Rc<dyn Fn(SideItem, usize, &App) -> AnyElement>,
    pub tree_focus: FocusHandle,
    pub tree_scroll: UniformListScrollHandle,
    pub breadcrumbs: AnyElement,
    pub sticky_source: Rc<Ancestors>,
    pub on_mouse_down: TreeBodyMouseDown,
    pub on_key_down: TreeBodyKeyDown,
    pub on_wheel_capture: TreeBodyWheelCapture,
    pub on_sticky_scroll: TreeBodyStickyScroll,
}

pub fn render_sidebar_tree_body(props: SidebarTreeBodyProps, _cx: &App) -> AnyElement {
    let SidebarTreeBodyProps {
        row_count,
        rows,
        render_row,
        tree_focus,
        tree_scroll,
        breadcrumbs,
        sticky_source,
        on_mouse_down,
        on_key_down,
        on_wheel_capture,
        on_sticky_scroll,
    } = props;
    let render = render_row.clone();
    let list = uniform_list(
        SharedString::from("sidebar-body-Folders"),
        row_count,
        move |range: Range<usize>, _, cx| {
            range
                .map(|ix| render(rows[ix].clone(), ix, cx))
                .collect::<Vec<_>>()
        },
    );
    let last_first = std::cell::Cell::new(None);
    let observed_scroll = tree_scroll.clone();
    let sticky = sticky_source.clone();
    let on_sticky = on_sticky_scroll.clone();
    div()
        .id("reader-tree")
        .relative()
        .debug_selector(|| "sidebar-tree-body".into())
        .key_context("ReaderTree")
        .track_focus(&tree_focus)
        .on_key_down(move |event, window, cx| on_key_down(event, window, cx))
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            on_mouse_down(event.position, window, cx)
        })
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .child(list.track_scroll(&tree_scroll).size_full())
        .child({
            let on_wheel = on_wheel_capture.clone();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let on_wheel = on_wheel.clone();
                    window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture && bounds.contains(&event.position) {
                            on_wheel(cx);
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        })
        .child(breadcrumbs)
        .child(gpui_base::Scrollbar::vertical(&tree_scroll).mode(gpui_base::ScrollbarMode::Always))
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, _, cx| {
                    let offset = f32::from(observed_scroll.0.borrow().base_handle.offset().y);
                    let first = ((-offset / TREE_ROW_HEIGHT).floor().max(0.)) as usize;
                    if last_first.replace(Some(first)) == Some(first) {
                        return;
                    }
                    on_sticky(first, sticky.clone(), cx);
                },
            )
            .absolute()
            .size_0(),
        )
        .into_any_element()
}
