//! Only a committed edit can arm formatting. Every mutation cancels the old
//! task; both the document revision and its bytes are checked after background
//! classification. Caret-only movement does not authorize another table.
use super::*;
use okilum_shell_editor::projection::SourceMutationReason;

const PAUSE: std::time::Duration = std::time::Duration::from_millis(750);

fn touched(before: &str, after: &str) -> Option<Range<usize>> {
    if before == after {
        return None;
    }
    let start = before
        .chars()
        .zip(after.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let suffix = before[start..]
        .chars()
        .rev()
        .zip(after[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    Some(start..after.len() - suffix)
}

// Source Undo may restore a format in a table before the currently open one.
// Preserve the active table's location only when the changed span is strictly
// before it; overlapping edits keep the existing classifier admission path.
pub(super) fn restored_start(before: &str, after: &str, start: usize) -> usize {
    match (touched(after, before), touched(before, after)) {
        (Some(old), Some(new)) if old.end < start => start - old.len() + new.len(),
        _ => start,
    }
}

fn table_range(text: &str, touched: Range<usize>) -> Option<Range<usize>> {
    if text.len() > source_classifier::MAX_BYTES {
        return None;
    }
    let snapshot = Snapshot::new("table-idle", 0, text);
    let classified = source_classifier::classify(&snapshot);
    classified
        .decorations_for(&snapshot)
        .ok()?
        .iter()
        .find(|marker| {
            marker.kind == Kind::Table
                && marker.range.start <= touched.start
                && touched.end <= marker.range.end
        })
        .map(|marker| marker.range.clone())
}

impl TableGrid {
    /// Clipboard Applied follows the exact API's Silent source event. Claim
    /// its preimage now, then defer past the Reader callback's entity borrow.
    /// A later buffer revision invalidates this intent before it can arm.
    pub(in crate::reader_editor) fn claim_paste_edit(
        &mut self,
        stamp: SourceStamp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, before)) = self
            .pending_silent
            .take()
            .filter(|(pending, _)| *pending == stamp)
        else {
            return;
        };
        cx.defer_in(window, move |this, window, cx| {
            if this.input.read(cx).source_stamp() != stamp {
                return;
            }
            this.seen_document = before;
            this.source_changed(
                SourceMutation {
                    stamp,
                    reason: SourceMutationReason::Edit,
                },
                window,
                cx,
            );
        });
    }

    pub(super) fn source_changed(
        &mut self,
        event: SourceMutation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.idle = None;
        self.pending_silent = None;
        // Several native transactions may publish before subscribers run.
        // Only the event for the current stamp advances the observed preimage.
        if self.input.read(cx).source_stamp() != event.stamp {
            return;
        }
        // Compare an IME commit with the last committed source, not its
        // preedit. A candidate can commit with identical bytes to preedit.
        if event.reason == SourceMutationReason::Preedit {
            if self.binding.is_some() || self.error.is_some() {
                cx.notify();
            }
            return;
        }
        // Persistent Rope clones keep whole-note copying/scanning off the
        // typing path shared with Live Preview layout (#1679).
        let text = self.input.read(cx).text().clone();
        let before = std::mem::replace(&mut self.seen_document, text.clone());
        if self.binding.is_some() || self.error.is_some() {
            cx.notify();
        }
        let owned_range = self
            .committed_table_edit
            .take()
            .filter(|(stamp, _)| *stamp == event.stamp)
            .map(|(_, range)| range);
        let owned_edit = owned_range.is_some();
        if self.formatted_stamp.take() == Some(event.stamp) {
            return;
        }
        if event.reason != SourceMutationReason::Edit && !owned_edit {
            if event.reason == SourceMutationReason::Silent {
                self.pending_silent = Some((event.stamp, before));
            }
            return;
        }
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        if !reader
            .read(cx)
            .pane
            .editing
            .as_ref()
            .is_some_and(|editing| {
                editing.input == self.input && editing.markdown && editing.live_preview.enabled
            })
        {
            return;
        }
        if text.len() > source_classifier::MAX_BYTES {
            return;
        }
        self.idle = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let candidate = cx
                .background_executor()
                .spawn(async move {
                    let before = before.to_string();
                    let text = text.to_string();
                    // A structural deletion can leave its minimal diff just
                    // beyond the final table newline. Use the accepted table
                    // command's exact postimage intent, never an adjacent table
                    // inferred from an unrelated buffer edit.
                    let touched = owned_range.or_else(|| touched(&before, &text))?;
                    let range = table_range(&text, touched)?;
                    Some((text, range))
                })
                .await;
            if let Some((text, range)) = candidate {
                let _ = cx.update(|window, app| {
                    this.update(app, |this, cx| {
                        this.format_idle(event.stamp, &text, range, window, cx);
                    })
                });
            }
        }));
    }

    fn format_idle(
        &mut self,
        stamp: SourceStamp,
        text: &str,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.input.read(cx);
        if state.source_stamp() != stamp
            || state.value().as_ref() != text
            || !state.is_editable()
            || state.ime_composing()
            || state.ime_settling(cx)
        {
            return;
        }
        let Some(reader) = self.reader.upgrade() else {
            return;
        };
        if !reader
            .read(cx)
            .pane
            .editing
            .as_ref()
            .is_some_and(|editing| {
                editing.input == self.input && editing.markdown && editing.live_preview.enabled
            })
        {
            return;
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|binding| binding.table == range)
        {
            if !self.current(cx) || self.retain_pending_cells(cx) {
                return;
            }
            // Keep the same native inputs, caret, selection and authored spaces.
            let Some((cells, change)) = self
                .binding
                .as_ref()
                .unwrap()
                .cells
                .format(self.selected.0, self.selected.1)
            else {
                return;
            };
            if change.source == text[range] {
                return;
            }
            if self.apply(change, None, window, cx) {
                self.binding.as_mut().unwrap().cells = cells;
                self.formatted_stamp = Some(self.input.read(cx).source_stamp());
            }
            return;
        }
        // Only disjoint leases can be relocated. Never retain old cell spans
        // after replacing an overlapping, differently classified table range.
        if self.binding.as_ref().is_some_and(|binding| {
            binding.table.start < range.end && range.start < binding.table.end
        }) {
            return;
        }
        // A click into another table is not a buffer mutation. Format the
        // touched table and relocate the other grid's lease without rebuilding
        // its native inputs or discarding pending composition/text.
        if self.binding.is_some() && (!self.current(cx) || self.retain_pending_cells(cx)) {
            return;
        }
        let selection = self.input.read(cx).selected_range();
        let source = &text[range.clone()];
        let Some(table) = model::Table::parse(source) else {
            return;
        };
        let inside = range.start <= selection.start && selection.end <= range.end;
        let relative = if inside {
            selection.start - range.start..selection.end - range.start
        } else {
            table.ranges[0][0].clone()
        };
        let Some(change) = model::edit(source, relative, Command::Format) else {
            return;
        };
        if change.source == source {
            return;
        }
        let map = |at: usize| {
            if at >= range.end {
                at - range.len() + change.source.len()
            } else {
                at
            }
        };
        let selection = if inside {
            range.start + change.selection.start..range.start + change.selection.end
        } else if selection.start < range.end && selection.end > range.start {
            return;
        } else {
            map(selection.start)..map(selection.end)
        };
        let input = self.input.clone();
        let replacement_len = change.source.len();
        let edited_range = range.clone();
        if reader.update(cx, |reader, cx| {
            reader.apply_edit_out_of_view(
                &input,
                ListEdit {
                    edits: vec![(range, change.source)],
                    selection,
                    revert: None,
                },
                window,
                cx,
            )
        }) {
            self.advance_lineage(stamp, edited_range.clone(), replacement_len, cx);
            let state = self.input.read(cx);
            let after = state.source_stamp();
            if let Some(binding) = &mut self.binding {
                self.source_history.record(stamp, after, None);
                if edited_range.end <= binding.table.start {
                    binding.table = binding.table.start - edited_range.len() + replacement_len
                        ..binding.table.end - edited_range.len() + replacement_len;
                }
                binding.stamp = after;
                binding.document = state.value().to_string();
                self.installed_epoch = None;
            }
            self.formatted_stamp = Some(after);
            cx.notify();
        }
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
impl Reader {
    pub(crate) fn tables_idle_table_range(
        text: &str,
        touched: Range<usize>,
    ) -> Option<Range<usize>> {
        table_range(text, touched)
    }

    pub(crate) fn tables_idle_delete_row_action() -> Box<dyn gpui::Action> {
        Box::new(TableDeleteRow)
    }

    pub(crate) fn tables_idle_input(&self) -> Entity<gpui_component::input::EditorState> {
        self.pane.editing.as_ref().unwrap().input.clone()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tables_idle_open_cell(
        reader: &Entity<Self>,
        range: Range<usize>,
        stamp: okilum_shell_editor::projection::SourceStamp,
        source: &str,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let grid = reader
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .clone();
        grid.update(cx, |grid, cx| {
            grid.open_cell(range, stamp, source, row, col, window, cx)
        })
    }

    pub(crate) fn tables_idle_grid_cell(
        &self,
        row: usize,
        col: usize,
        cx: &App,
    ) -> Entity<gpui_component::input::TextareaState> {
        self.pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .read(cx)
            .cells[row][col]
            .clone()
    }

    pub(crate) fn tables_idle_grid_cells_len(&self, cx: &App) -> usize {
        self.pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .read(cx)
            .cells
            .len()
    }

    pub(crate) fn tables_idle_grid_selected(&self, cx: &App) -> (usize, usize) {
        self.pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .read(cx)
            .selected
    }

    pub(crate) fn tables_idle_grid_focus_cell(
        reader: &Entity<Self>,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut App,
    ) {
        let grid = reader
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .clone();
        grid.update(cx, |grid, cx| grid.focus_cell(row, col, window, cx));
    }

    pub(crate) fn tables_idle_grid_format_idle(
        reader: &Entity<Self>,
        stamp: okilum_shell_editor::projection::SourceStamp,
        text: &str,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let grid = reader
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .clone();
        grid.update(cx, |grid, cx| {
            grid.format_idle(stamp, text, range, window, cx)
        });
    }

    pub(crate) fn tables_idle_grid_active_range_start(&self, cx: &App) -> Option<usize> {
        self.pane
            .editing
            .as_ref()
            .unwrap()
            .table_grid
            .read(cx)
            .active_range(cx)
            .map(|r| r.start)
    }

    pub(crate) fn tables_idle_focus_live_host(
        reader: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let host = reader
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .live_host
            .clone();
        host.focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn tables_idle_save_source(&mut self, cx: &mut Context<Self>) -> bool {
        self.save_source(cx)
    }
}
