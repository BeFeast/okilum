//! File-viewer header layout and presentation state shared by the shell.
use crate::reader_layout::{Panels, Widths};
use gpui::{EntityId, SharedString};
use std::path::PathBuf;

pub mod overflow;
use overflow::{layout_with_widths, Disposition, LayoutItem, Order, OverflowStep};

/// Only presentation state invalidates the cached slot builders. A Reader
/// notification may describe editor bookkeeping that has no header consequence.
#[derive(PartialEq)]
pub struct HeaderKey<A> {
    pub file: (PathBuf, String, String),
    pub editing: Option<EntityId>,
    pub viewers: Vec<EntityId>,
    pub drawing_revision: Option<u64>,
    pub overflow_order: Order,
    pub geometry: (f32, Panels, Widths),
    pub navigation: (usize, usize, bool),
    pub labels: bool,
    pub full_width: bool,
    pub editable: bool,
    pub renaming: Option<(EntityId, Option<String>)>,
    pub actions: Vec<A>,
    pub views: Vec<bool>,
    pub compact_views: bool,
    pub find: Option<FindKey>,
    pub action_text: Option<SharedString>,
    pub action_text_after: Option<&'static str>,
    pub deleted: bool,
}

#[derive(PartialEq)]
pub struct FindKey {
    pub input: EntityId,
    pub scope: SharedString,
    pub large_file: bool,
}

pub struct HeaderLayout {
    pub items: Vec<LayoutItem>,
    pub states: Vec<Disposition>,
    pub widths: Vec<f32>,
    pub labels: bool,
    pub editable: bool,
    pub editing: bool,
    pub width_applies: bool,
    pub collapse_parents: bool,
    pub view_menu: bool,
}

impl HeaderLayout {
    pub fn shows(&self, id: &str) -> bool {
        self.items
            .iter()
            .zip(&self.states)
            .any(|(item, state)| item.id == id && *state != Disposition::Menu)
    }
    pub fn width(&self, id: &str) -> f32 {
        self.items
            .iter()
            .zip(&self.widths)
            .find(|(item, _)| item.id == id)
            .map_or(0., |(_, width)| *width)
    }
    pub fn collapsed(&self, id: &str) -> bool {
        self.items
            .iter()
            .zip(&self.states)
            .any(|(item, state)| item.id == id && *state == Disposition::Collapsed)
    }
}

/// Minimum width of the name slot, including its condensed parent and badges.
pub fn name_minimum(nested: bool, has_state: bool, badge_count: usize) -> f32 {
    136. + if nested { 32. } else { 0. }
        + if has_state { 32. } else { 0. }
        + 32. * badge_count as f32
}

/// Layout inputs in logical pixels. The caller supplies measured text widths
/// and the viewer-specific controls.
pub struct HeaderLayoutInput {
    pub width: f32,
    pub title_width: f32,
    pub nested: bool,
    pub parent_width: f32,
    pub toolbar_labels: bool,
    pub editing: bool,
    pub editable: bool,
    pub width_applies: bool,
    pub order: Order,
    pub compact_views: bool,
    pub view_count: usize,
    pub action_text: bool,
    pub find_large_file: Option<bool>,
    pub copy_in_menu: bool,
    pub open_in_widths: Option<(f32, f32)>,
    pub has_state: bool,
    pub badge_count: usize,
}

impl HeaderLayoutInput {
    pub fn layout(
        self,
        view_item: impl FnOnce() -> Option<LayoutItem>,
        action_items: impl FnOnce(bool) -> Vec<LayoutItem>,
    ) -> HeaderLayout {
        let Self {
            width,
            title_width,
            parent_width,
            editing,
            editable,
            width_applies,
            order,
            has_state,
            badge_count,
            ..
        } = self;
        let labels = self.toolbar_labels && width >= 1400.;
        let mut items = vec![LayoutItem::optional("reveal", 28., 28., order.reveal)];
        let view_menu = self.compact_views && width < 900.;
        if view_menu && self.view_count > 1 {
            items.push(LayoutItem::pinned("views", 68., 68.));
        } else {
            items.extend(view_item());
        }
        items.extend(action_items(labels));
        if self.action_text {
            items.push(LayoutItem::optional(
                "viewer-action-text",
                44.,
                44.,
                order.viewer_text,
            ));
        }
        if let Some(large_file) = self.find_large_file {
            let mut item = LayoutItem::pinned("find", 200., if large_file { 128. } else { 28. });
            item.steps = vec![OverflowStep {
                priority: order.find_narrow,
                width: 128.,
                disposition: Disposition::Collapsed,
            }];
            if !large_file {
                item.steps.push(OverflowStep {
                    priority: order.find_icon,
                    width: 28.,
                    disposition: Disposition::Collapsed,
                });
            }
            items.push(item);
        }
        if !self.copy_in_menu {
            items.push(LayoutItem::optional(
                "copy",
                if labels { 90. } else { 40. },
                40.,
                order.copy,
            ));
        }
        if editable {
            items.push(LayoutItem::pinned(
                "edit",
                if labels { 74. } else { 28. },
                28.,
            ));
        }
        if editing {
            items.push(LayoutItem::pinned("save", 44., 44.));
        }
        // «Open in <Editor>» (#1400) yields before «Open with», which still
        // lists the editors in its «Open in ▸».
        if let Some((wide, narrow)) = self.open_in_widths {
            items.push(LayoutItem::optional(
                "open-in",
                if labels { wide } else { narrow },
                narrow,
                order.open_with,
            ));
        }
        items.push(LayoutItem::optional(
            "open-with",
            if labels { 120. } else { 40. },
            40.,
            order.open_with,
        ));
        if width_applies {
            items.push(LayoutItem::optional("width", 28., 28., order.width));
        }
        items.push(LayoutItem::optional("maximize", 28., 28., order.maximize));
        items.push(LayoutItem::pinned("more", 28., 28.));
        // Optional controls yield before the name truncates. Once they have
        // yielded, the flex name slot may shrink down to its protected minimum.
        let title_budget =
            name_minimum(self.nested, has_state, badge_count) + (title_width - 120.).max(0.);
        let (states, widths) = layout_with_widths(width, 128., title_budget, &items);
        let compact_parent = if parent_width > 0. { 32. } else { 0. };
        let controls: f32 = states
            .iter()
            .zip(&widths)
            .filter(|(state, _)| **state != Disposition::Menu)
            .map(|(_, width)| width + 4.)
            .sum();
        let spare = width
            - 128.
            - controls
            - title_width
            - 16.
            - compact_parent
            - if has_state { 32. } else { 0. }
            - 32. * badge_count as f32;
        let collapse_parents = parent_width > compact_parent + spare.max(0.);

        HeaderLayout {
            items,
            states,
            widths,
            labels,
            editable,
            editing,
            width_applies,
            collapse_parents,
            view_menu,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(width: f32) -> HeaderLayoutInput {
        HeaderLayoutInput {
            width,
            title_width: 160.,
            nested: true,
            parent_width: 190.,
            toolbar_labels: true,
            editing: false,
            editable: false,
            width_applies: true,
            order: Order::default(),
            compact_views: true,
            view_count: 2,
            action_text: false,
            find_large_file: Some(false),
            copy_in_menu: false,
            open_in_widths: Some((116., 40.)),
            has_state: true,
            badge_count: 1,
        }
    }

    fn layout(input: HeaderLayoutInput) -> HeaderLayout {
        input.layout(|| Some(LayoutItem::pinned("views", 160., 64.)), |_| vec![])
    }

    #[test]
    fn labels_and_compact_view_menu_have_separate_width_thresholds() {
        let wide = layout(input(1400.));
        assert!(wide.labels);
        assert_eq!(wide.width("copy"), 90.);
        assert!(!layout(input(1399.)).labels);

        let full = layout(input(900.));
        assert!(!full.view_menu);
        assert_eq!(full.items[1].width, 160.);
        let compact = input(899.).layout(
            || panic!("compact menu needs no segmented control measurement"),
            |_| vec![],
        );
        assert!(compact.view_menu);
        assert_eq!(compact.width("views"), 68.);
    }

    #[test]
    fn narrow_headers_keep_save_and_the_matching_find_control() {
        for (large_file, find_width) in [(false, 28.), (true, 128.)] {
            let header = layout(HeaderLayoutInput {
                editing: true,
                editable: true,
                find_large_file: Some(large_file),
                ..input(460.)
            });
            assert_eq!(header.width("find"), find_width);
            assert!(header.collapsed("find"));
            assert_eq!(header.width("save"), 44.);
            assert!(header.shows("edit"));
            assert!(header.shows("more"));
            assert!(!header.shows("open-in"));
        }
    }

    #[test]
    fn measured_parent_width_and_badges_determine_breadcrumb_collapse() {
        let measured = HeaderLayoutInput {
            parent_width: 55.,
            width_applies: false,
            compact_views: false,
            view_count: 0,
            find_large_file: None,
            copy_in_menu: true,
            open_in_widths: None,
            ..input(540.)
        };
        let measure = |input: HeaderLayoutInput| input.layout(|| None, |_| vec![]);
        assert!(
            !measure(HeaderLayoutInput {
                badge_count: 0,
                ..measured
            })
            .collapse_parents
        );
        assert!(measure(measured).collapse_parents);
    }
}
