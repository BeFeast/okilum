//! Probes for Reader integration tests that mount the actual Contents view.
use super::*;

pub use super::SnapshotState;

pub struct ColumnProbe<'a> {
    pub names: &'a [(String, String)],
    pub current: Option<usize>,
}

pub struct SnapshotProbe<'a> {
    pub active: bool,
    pub doc: &'a Option<Arc<Document>>,
    pub state: SnapshotState,
    pub rows: &'a [tree::Row],
    pub current: Option<usize>,
    pub editing: bool,
    pub columns: Option<ColumnProbe<'a>>,
    pub ui_child_steps: usize,
}

impl View {
    pub fn snapshot_for_test(&self) -> SnapshotProbe<'_> {
        let snapshot = &self.snapshot;
        SnapshotProbe {
            active: snapshot.active,
            doc: &snapshot.doc,
            state: snapshot.state,
            rows: &snapshot.rows,
            current: snapshot.current,
            editing: snapshot.edit.is_some(),
            columns: snapshot.columns.as_ref().map(|columns| ColumnProbe {
                names: &columns.names,
                current: columns.current,
            }),
            ui_child_steps: snapshot.ui_child_steps,
        }
    }

    pub fn replace_document_for_test(&mut self, doc: Arc<Document>) {
        self.snapshot.doc = Some(doc);
    }

    pub fn reset_child_steps_for_test(&mut self) {
        self.snapshot.ui_child_steps = 0;
    }

    pub fn input_for_test(&self) -> Option<Entity<EditorState>> {
        self.input.clone()
    }

    pub fn current_for_test(&self) -> Option<usize> {
        self.current
    }

    pub fn sample_pending_for_test(&self) -> bool {
        self.sample_pending
    }

    pub fn list_for_test(&self) -> &ListState {
        &self.list
    }

    pub fn sync_for_test(&mut self, cx: &mut Context<Self>) {
        self.sync_current(cx);
    }

    pub fn jump_snapshot_for_test(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_snapshot(index, window, cx);
    }

    pub fn toggle_snapshot_row_for_test(&mut self, row: &tree::Row, cx: &mut Context<Self>) {
        self.toggle_snapshot_row(row, cx);
    }

    pub fn jump_column_for_test(
        &mut self,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump_column(column, window, cx);
    }

    pub fn jump_for_test(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.jump(row, window, cx);
    }

    pub fn toggle_for_test(&mut self, row: usize, cx: &mut Context<Self>) {
        self.toggle(row, cx);
    }
}
