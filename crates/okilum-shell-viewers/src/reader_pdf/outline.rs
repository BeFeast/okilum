//! PDF outline (Table of Contents) sidebar (#3430).
//!
//! The outline is read off the UI thread after the document opens, as a tool
//! job on the PDFium engine thread, so the first visible pages render ahead of
//! it. A document without an outline shows no sidebar and no toggle.
use super::*;
use crate::pdf_engine::OutlineEntry;

/// Sidebar width at the left of the pages.
pub(super) const OUTLINE_WIDTH: f32 = 230.;
const ROW_HEIGHT: f32 = 26.;
const INDENT: f32 = 14.;

#[derive(Default)]
pub(super) struct Outline {
    /// Flattened entries; empty while loading or when the document has none.
    entries: Arc<[OutlineEntry]>,
    /// Entries whose children are listed.
    expanded: HashSet<usize>,
    /// Entry indices of the listed rows, recomputed on expand/collapse.
    visible: Vec<usize>,
    /// The entry last jumped to.
    current: Option<usize>,
    pub(super) shown: bool,
    scroll: UniformListScrollHandle,
    task: Option<Task<()>>,
}

impl Outline {
    pub(super) fn new() -> Self {
        Self {
            shown: true,
            ..Default::default()
        }
    }

    /// Forget the previous document's outline (and stop reading it).
    pub(super) fn clear(&mut self) {
        self.task = None;
        self.entries = Arc::from([]);
        self.expanded.clear();
        self.visible.clear();
        self.current = None;
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn set(&mut self, entries: Vec<OutlineEntry>) {
        self.expanded = entries
            .iter()
            .enumerate()
            .filter(|(index, entry)| entry.open && entry.subtree_end > index + 1)
            .map(|(index, _)| index)
            .collect();
        self.entries = entries.into();
        self.current = None;
        self.relist();
    }

    fn relist(&mut self) {
        self.visible = visible_rows(&self.entries, &self.expanded);
    }

    fn toggle(&mut self, index: usize) {
        if !self.expanded.remove(&index) {
            self.expanded.insert(index);
        }
        self.relist();
    }
}

/// Entry indices shown when only `expanded` entries list their children.
pub(super) fn visible_rows(entries: &[OutlineEntry], expanded: &HashSet<usize>) -> Vec<usize> {
    let mut rows = Vec::new();
    let mut index = 0;
    while index < entries.len() {
        rows.push(index);
        let end = entries[index].subtree_end.clamp(index + 1, entries.len());
        index = if end > index + 1 && !expanded.contains(&index) {
            end
        } else {
            index + 1
        };
    }
    rows
}

impl PdfViewer {
    /// Read the outline of a just-opened document in the background.
    pub(super) fn load_outline(&mut self, document: Arc<PdfDocument>, cx: &mut Context<Self>) {
        self.outline.clear();
        let opened = Arc::downgrade(&document);
        self.outline.task = Some(cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move { document.outline() })
                .await;
            let _ = this.update(cx, |this, cx| {
                let current = this.document.as_ref().map(Arc::downgrade);
                if current.is_some_and(|current| current.ptr_eq(&opened)) {
                    this.outline.task = None;
                    this.outline.set(entries);
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn outline_visible(&self) -> bool {
        self.outline.shown && !self.outline.is_empty()
    }

    pub(super) fn toggle_outline(&mut self, cx: &mut Context<Self>) {
        self.outline.shown = !self.outline.shown;
        cx.notify();
    }

    /// Scroll to the top of an entry's destination page; a parent also opens.
    fn jump_to_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.outline.entries.get(index) else {
            return;
        };
        let page = entry.page;
        let parent = entry.subtree_end > index + 1;
        if parent && !self.outline.expanded.contains(&index) {
            self.outline.toggle(index);
        }
        self.outline.current = Some(index);
        if let (Some(page), Some(count)) = (page, self.page_count()) {
            if page < count {
                self.restore = None;
                self.pane.list.scroll_to(ListOffset {
                    item_ix: page,
                    offset_in_item: px(0.),
                });
            }
        }
        cx.notify();
    }

    pub(super) fn render_outline_toggle(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (!self.outline.is_empty()).then(|| {
            Button::new("pdf-outline-toggle")
                .small()
                .icon(IconName::PanelLeft)
                .selected(self.outline.shown)
                .tooltip(if self.outline.shown {
                    "Hide outline"
                } else {
                    "Show outline"
                })
                .on_click(cx.listener(|this, _, _, cx| this.toggle_outline(cx)))
                .into_any_element()
        })
    }

    pub(super) fn render_outline(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.outline.visible.len();
        v_flex()
            .id("pdf-outline")
            .debug_selector(|| "pdf-outline".into())
            .flex_none()
            .w(px(OUTLINE_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Outline"),
            )
            .child(
                uniform_list(
                    "pdf-outline-rows",
                    rows,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .map(|row| this.render_outline_row(row, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.outline.scroll)
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    fn render_outline_row(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let index = self.outline.visible[row];
        let entry = &self.outline.entries[index];
        let parent = entry.subtree_end > index + 1;
        let open = self.outline.expanded.contains(&index);
        let current = self.outline.current == Some(index);
        let muted = cx.theme().muted_foreground;
        let chevron = if parent {
            div()
                .id(("pdf-outline-chevron", index))
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(12.)),
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.outline.toggle(index);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            div().flex_none().size(px(16.)).into_any_element()
        };
        h_flex()
            .id(("pdf-outline-row", index))
            .debug_selector(move || format!("pdf-outline-row-{index}"))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .overflow_hidden()
            .items_center()
            .gap_1()
            .pl(px(8. + entry.depth.min(12) as f32 * INDENT))
            .pr_2()
            .text_sm()
            .when(entry.page.is_none(), |row| row.text_color(muted))
            .when(current, |row| row.bg(brand::palette(cx).selected))
            .hover(|row| row.bg(cx.theme().secondary))
            .cursor_pointer()
            .child(chevron)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(entry.title.clone())),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.jump_to_entry(index, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn entry(depth: usize, end: usize) -> OutlineEntry {
        OutlineEntry {
            title: String::new(),
            page: Some(0),
            depth,
            subtree_end: end,
            open: false,
        }
    }

    #[test]
    fn collapsed_parents_hide_their_subtrees() {
        // 0, 1 [2, 3 [4]], 5
        let entries = [
            entry(0, 1),
            entry(0, 5),
            entry(1, 3),
            entry(1, 5),
            entry(2, 5),
            entry(0, 6),
        ];
        assert_eq!(visible_rows(&entries, &HashSet::new()), [0, 1, 5]);
        assert_eq!(visible_rows(&entries, &HashSet::from([1])), [0, 1, 2, 3, 5]);
        assert_eq!(
            visible_rows(&entries, &HashSet::from([1, 3])),
            [0, 1, 2, 3, 4, 5]
        );
        // An open child under a closed parent stays hidden.
        assert_eq!(visible_rows(&entries, &HashSet::from([3])), [0, 1, 5]);
    }
}
