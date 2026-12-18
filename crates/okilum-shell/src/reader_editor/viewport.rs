//! Note editor viewport parity (#3939, #3957, #4007).
//!
//! In Live Preview the `LivePreviewHost` paints the note and the native
//! `EditorState` is not laid out, so its geometry and scroll are empty.
//! These accessors read whichever editor is painted, with the native input's
//! units: window coordinates for bounds, a non-positive vertical offset.
use super::Editing;
use gpui::{App, Bounds, Pixels, Point};
use std::ops::Range;

impl Editing {
    /// Whether the Live Preview host, not the native input, is painted.
    pub(crate) fn live_host_painted(&self) -> bool {
        self.live_preview.enabled && self.markdown
    }

    pub(crate) fn top_visible_line(&self, cx: &App) -> Option<usize> {
        if self.live_host_painted() {
            self.live_host.read(cx).top_visible_line(cx)
        } else {
            self.input.read(cx).top_visible_line()
        }
    }

    #[cfg(test)]
    pub(crate) fn visible_row_range(&self, cx: &App) -> Option<Range<usize>> {
        if self.live_host_painted() {
            self.live_host.read(cx).visible_row_range(cx)
        } else {
            self.input.read(cx).visible_row_range()
        }
    }

    pub(crate) fn scroll_offset(&self, cx: &App) -> Point<Pixels> {
        if self.live_host_painted() {
            self.live_host.read(cx).scroll_offset()
        } else {
            self.input.read(cx).scroll_offset()
        }
    }

    #[cfg(any(test, feature = "reader-test-support"))]
    pub(crate) fn input_bounds(&self, cx: &App) -> Bounds<Pixels> {
        if self.live_host_painted() {
            self.live_host.read(cx).input_bounds()
        } else {
            self.input.read(cx).input_bounds()
        }
    }

    pub(crate) fn range_to_bounds(&self, range: &Range<usize>, cx: &App) -> Option<Bounds<Pixels>> {
        if self.live_host_painted() {
            self.live_host.read(cx).range_to_bounds(range)
        } else {
            self.input.read(cx).range_to_bounds(range)
        }
    }

    #[cfg(test)]
    pub(crate) fn cursor_layout(&self, cx: &App) -> Option<(Bounds<Pixels>, Pixels)> {
        if self.live_host_painted() {
            self.live_host.read(cx).cursor_layout(cx)
        } else {
            self.input.read(cx).cursor_layout()
        }
    }

    pub(crate) fn scroll_line_to_top(&self, line: usize, cx: &mut App) {
        if self.live_host_painted() {
            self.live_host
                .update(cx, |host, cx| host.scroll_line_to_top(line, cx));
        } else {
            self.input
                .update(cx, |input, cx| input.scroll_line_to_top(line, cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn set_scroll_offset(&self, offset: Point<Pixels>, cx: &mut App) {
        if self.live_host_painted() {
            self.live_host
                .update(cx, |host, cx| host.set_scroll_offset(offset, cx));
        } else {
            self.input
                .update(cx, |input, cx| input.set_scroll_offset(offset, cx));
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::Reader;
    use gpui::{Entity, VisualTestContext};

    fn with_editing<R>(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
        f: impl FnOnce(&Editing, &App) -> R,
    ) -> R {
        reader.read_with(visual, |reader, cx| {
            f(reader.pane.editing.as_ref().expect("editing"), cx)
        })
    }

    pub(crate) fn range_to_bounds(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
        range: &Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        with_editing(reader, visual, |editing, cx| {
            editing.range_to_bounds(range, cx)
        })
    }

    pub(crate) fn scroll_offset(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
    ) -> Point<Pixels> {
        with_editing(reader, visual, |editing, cx| editing.scroll_offset(cx))
    }

    pub(crate) fn input_bounds(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
    ) -> Bounds<Pixels> {
        with_editing(reader, visual, |editing, cx| editing.input_bounds(cx))
    }

    pub(crate) fn top_visible_line(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
    ) -> Option<usize> {
        with_editing(reader, visual, |editing, cx| editing.top_visible_line(cx))
    }

    pub(crate) fn cursor_layout(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
    ) -> Option<(Bounds<Pixels>, Pixels)> {
        with_editing(reader, visual, |editing, cx| editing.cursor_layout(cx))
    }

    pub(crate) fn visible_row_range(
        reader: &Entity<Reader>,
        visual: &VisualTestContext,
    ) -> Option<Range<usize>> {
        with_editing(reader, visual, |editing, cx| editing.visible_row_range(cx))
    }

    pub(crate) fn scroll_line_to_top(
        reader: &Entity<Reader>,
        visual: &mut VisualTestContext,
        line: usize,
    ) {
        reader.update(visual, |reader, cx| {
            let editing = reader.pane.editing.as_ref().expect("editing");
            editing.scroll_line_to_top(line, cx);
        });
    }

    pub(crate) fn set_scroll_offset(
        reader: &Entity<Reader>,
        visual: &mut VisualTestContext,
        offset: Point<Pixels>,
    ) {
        reader.update(visual, |reader, cx| {
            let editing = reader.pane.editing.as_ref().expect("editing");
            editing.set_scroll_offset(offset, cx);
        });
    }
}
