//! Sidebar tree column below the header: body list and chrome (epic #3241).
use crate::prelude::*;
use crate::reader_sidebar_actions::SideItem;
use crate::reader_sidebar_tree_body_ui::{
    render_sidebar_tree_body, SidebarTreeBodyProps, TreeBodyKeyDown, TreeBodyMouseDown,
    TreeBodyStickyScroll, TreeBodyWheelCapture,
};
use crate::reader_sidebar_tree_row_ui::{sidebar_tree_row_renderer, SidebarTreeRowHost};
use gpui::UniformListScrollHandle;
use okilum_shell_kit::{brand, reader_tree::Ancestors};

pub struct SidebarTreeColumnProps {
    pub tree_header: AnyElement,
    pub batch: Option<AnyElement>,
    pub rows: Vec<SideItem>,
    pub host: SidebarTreeRowHost,
    pub tree_focus: FocusHandle,
    pub tree_scroll: UniformListScrollHandle,
    pub breadcrumbs: AnyElement,
    pub on_mouse_down: TreeBodyMouseDown,
    pub on_key_down: TreeBodyKeyDown,
    pub on_wheel_capture: TreeBodyWheelCapture,
    pub on_sticky_scroll: TreeBodyStickyScroll,
}

pub fn render_sidebar_tree_column(props: SidebarTreeColumnProps, cx: &App) -> AnyElement {
    let SidebarTreeColumnProps {
        tree_header,
        batch,
        rows,
        host,
        tree_focus,
        tree_scroll,
        breadcrumbs,
        on_mouse_down,
        on_key_down,
        on_wheel_capture,
        on_sticky_scroll,
    } = props;
    let host = Rc::new(host);
    let render_row = sidebar_tree_row_renderer(host);
    let mut section_views = Vec::new();
    if !rows.is_empty() {
        let count = rows.len();
        let sticky_source = Rc::new(Ancestors::new(
            rows.iter()
                .map(|item| match item {
                    SideItem::Tree(row) => Some(row.clone()),
                    _ => None,
                })
                .collect(),
        ));
        let rows = Rc::new(rows);
        section_views.push(render_sidebar_tree_body(
            SidebarTreeBodyProps {
                row_count: count,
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
            },
            cx,
        ));
    }
    v_flex()
        .w_full()
        .h_full()
        .flex_none()
        .child(tree_header)
        .children(batch)
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .px_2()
                .pb_2()
                .overflow_hidden()
                .text_size(px(brand::READER_CHROME_FONT_SIZE))
                .children(section_views),
        )
        .into_any_element()
}
