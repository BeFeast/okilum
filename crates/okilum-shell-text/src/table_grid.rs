//! Revision-bound projection and native undo grouping for an active table grid.
use gpui_component::input::RopeExt as _;
use okilum_shell_editor::projection::{
    ActiveSource, ConcealBias, LineIndent, LineScale, ProjectedByte, ProjectionBlock,
    ProjectionDecorations, ProjectionMarker, ProjectionProvider, ProjectionStyle, SourceByte,
    SourceProjection, SourceSnapshot, SourceStamp,
};
use std::{ops::Range, sync::Arc};

#[derive(Clone, Copy)]
pub enum HistoryDirection {
    Undo,
    Redo,
}

#[derive(Clone, Copy)]
struct HistoryGroup {
    cell: Option<(usize, usize)>,
    steps: usize,
}

/// Only transaction counts: the canonical editor retains every preimage,
/// redo record and source selection. A cell's Textarea owns no edit history.
/// `replace_source_edits` creates one Atomic source transaction per update;
/// consecutive committed updates of one cell form one user-facing cell edit.
#[derive(Default)]
pub struct SourceHistory {
    revision: Option<SourceStamp>,
    undo: Vec<HistoryGroup>,
    redo: Vec<HistoryGroup>,
    boundary: bool,
}

impl SourceHistory {
    // Matches the vendored UndoManager bound. Never promise a group containing
    // transactions the canonical editor may already have evicted.
    const LIMIT: usize = 1000;

    pub fn end_group(&mut self) {
        self.boundary = true;
    }

    pub fn sync(&mut self, revision: SourceStamp) {
        if self.revision != Some(revision) {
            self.undo.clear();
            self.redo.clear();
            self.revision = Some(revision);
            self.boundary = true;
        }
    }

    pub fn record(
        &mut self,
        before: SourceStamp,
        after: SourceStamp,
        cell: Option<(usize, usize)>,
    ) {
        self.sync(before);
        self.redo.clear();
        if !self.boundary
            && cell.is_some()
            && self
                .undo
                .last()
                .is_some_and(|group| group.cell == cell && group.steps < Self::LIMIT)
        {
            self.undo.last_mut().unwrap().steps += 1;
        } else {
            self.undo.push(HistoryGroup { cell, steps: 1 });
        }
        while self.undo.iter().map(|group| group.steps).sum::<usize>() > Self::LIMIT {
            self.undo.remove(0);
        }
        self.revision = Some(after);
        self.boundary = cell.is_none();
    }

    pub fn steps(&mut self, direction: HistoryDirection, revision: SourceStamp) -> usize {
        self.sync(revision);
        let stack = match direction {
            HistoryDirection::Undo => &self.undo,
            HistoryDirection::Redo => &self.redo,
        };
        stack.last().map_or(1, |group| group.steps)
    }

    pub fn completed(&mut self, direction: HistoryDirection, revision: SourceStamp) {
        let group = match direction {
            HistoryDirection::Undo => self.undo.pop(),
            HistoryDirection::Redo => self.redo.pop(),
        }
        .unwrap_or(HistoryGroup {
            cell: None,
            steps: 1,
        });
        match direction {
            HistoryDirection::Undo => self.redo.push(group),
            HistoryDirection::Redo => self.undo.push(group),
        }
        self.revision = Some(revision);
        self.boundary = true;
    }
}

/// A presentation lease for exactly the grid-owned source revision. It only
/// substitutes the active table block; all mappings, marker policies, fonts
/// and other rendered blocks come from the regular cached provider.
pub struct GridProvider {
    base: Arc<dyn ProjectionProvider>,
    source: SourceSnapshot,
    table: Range<usize>,
}

impl GridProvider {
    pub fn new(
        base: Arc<dyn ProjectionProvider>,
        source: SourceSnapshot,
        table: Range<usize>,
    ) -> Self {
        Self {
            base,
            source,
            table,
        }
    }
}

impl ProjectionProvider for GridProvider {
    fn compose(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>> {
        let current = source.stamp == self.source.stamp && source.text == self.source.text;
        // The host's snapshot carries no edit receipt; the grid's own snapshot
        // of the same revision does, so the base can remap the grid's exact
        // edit instead of failing until a fresh classification arrives.
        let projection = self
            .base
            .compose(if current { &self.source } else { source }, active)?;
        if !current || active.composition.is_some() || active.replacement.is_some() {
            return Some(projection);
        }
        let from = projection
            .to_projected(SourceByte(self.table.start), ConcealBias::Left)?
            .0;
        let to = projection
            .to_projected(SourceByte(self.table.end), ConcealBias::Right)?
            .0;
        let (first, last) = if let Some(text) = projection.display_rope() {
            if from > text.len() || to > text.len() {
                return None;
            }
            (
                text.offset_to_point(from).row,
                text.offset_to_point(to).row + 1,
            )
        } else {
            let text = projection.text();
            (
                text.get(..from)?.bytes().filter(|&b| b == b'\n').count(),
                text.get(..to)?.bytes().filter(|&b| b == b'\n').count() + 1,
            )
        };
        let mut blocks: Vec<_> = projection
            .blocks()
            .iter()
            .filter(|block| {
                block.source.end.0 <= self.table.start || self.table.end <= block.source.start.0
            })
            .cloned()
            .collect();
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        if self.table.start > self.table.end
            || !self.source.text.is_char_boundary(self.table.start)
            || !self.source.text.is_char_boundary(self.table.end)
        {
            return None;
        }
        self.source
            .text
            .rope()
            .slice(self.table.clone())
            .to_string()
            .hash(&mut hash);
        blocks.push(ProjectionBlock {
            source: SourceByte(self.table.start)..SourceByte(self.table.end),
            lines: first..last,
            key: hash.finish(),
        });
        blocks.sort_by_key(|block| block.lines.start);
        Some(Arc::new(GridProjection {
            base: projection,
            blocks,
        }))
    }
}

struct GridProjection {
    base: Arc<dyn SourceProjection>,
    blocks: Vec<ProjectionBlock>,
}

impl SourceProjection for GridProjection {
    fn source(&self) -> &SourceSnapshot {
        self.base.source()
    }
    fn text(&self) -> &str {
        self.base.text()
    }
    fn display_rope(&self) -> Option<&gpui_component::Rope> {
        self.base.display_rope()
    }
    fn display_revision(&self) -> Option<u64> {
        self.base.display_revision()
    }
    fn display_edit(&self, previous: u64) -> Option<okilum_shell_editor::projection::EditDelta> {
        self.base.display_edit(previous)
    }
    fn styles(&self) -> &[ProjectionStyle] {
        self.base.styles()
    }
    fn decorations(&self) -> Option<&ProjectionDecorations> {
        self.base.decorations()
    }
    fn markers(&self) -> &[ProjectionMarker] {
        self.base.markers()
    }
    fn line_scales(&self) -> &[LineScale] {
        self.base.line_scales()
    }
    fn line_indents(&self) -> &[LineIndent] {
        self.base.line_indents()
    }
    fn blocks(&self) -> &[ProjectionBlock] {
        &self.blocks
    }
    fn marker_scope_is_raw(&self, range: &Range<SourceByte>) -> bool {
        self.base.marker_scope_is_raw(range)
    }
    fn source_boundary(&self, source: &SourceSnapshot, at: SourceByte) -> Option<bool> {
        self.base.source_boundary(source, at)
    }
    fn to_projected(&self, source: SourceByte, bias: ConcealBias) -> Option<ProjectedByte> {
        self.base.to_projected(source, bias)
    }
    fn to_source(&self, projected: ProjectedByte, bias: ConcealBias) -> Option<SourceByte> {
        self.base.to_source(projected, bias)
    }
}

#[cfg(test)]
mod source_history_tests {
    use super::*;

    fn stamp(generation: u64) -> SourceStamp {
        SourceStamp {
            document: 1,
            generation,
        }
    }

    #[test]
    fn a_committed_cell_edit_routes_all_source_transactions_and_redoes_the_same_group() {
        let mut history = SourceHistory::default();
        for generation in 0..23 {
            history.record(stamp(generation), stamp(generation + 1), Some((1, 0)));
        }
        assert_eq!(history.steps(HistoryDirection::Undo, stamp(23)), 23);
        history.completed(HistoryDirection::Undo, stamp(46));
        assert_eq!(history.steps(HistoryDirection::Redo, stamp(46)), 23);
        history.completed(HistoryDirection::Redo, stamp(69));
        assert_eq!(history.steps(HistoryDirection::Undo, stamp(69)), 23);
    }

    #[test]
    fn navigation_cell_changes_and_structural_actions_are_distinct_source_boundaries() {
        let mut history = SourceHistory::default();
        history.record(stamp(0), stamp(1), Some((1, 0)));
        history.record(stamp(1), stamp(2), Some((1, 0)));
        history.boundary = true;
        history.record(stamp(2), stamp(3), Some((1, 0)));
        history.record(stamp(3), stamp(4), Some((1, 1)));
        history.record(stamp(4), stamp(5), None);
        assert_eq!(
            history
                .undo
                .iter()
                .map(|group| group.steps)
                .collect::<Vec<_>>(),
            [2, 1, 1, 1]
        );
    }

    #[test]
    fn an_external_source_revision_never_reuses_the_old_native_transaction_count() {
        let mut history = SourceHistory::default();
        for generation in 0..8 {
            history.record(stamp(generation), stamp(generation + 1), Some((1, 0)));
        }
        assert_eq!(
            history.steps(HistoryDirection::Undo, stamp(8)),
            8,
            "positive control: owned source revision"
        );
        assert_eq!(
            history.steps(HistoryDirection::Undo, stamp(10)),
            1,
            "external edit+Undo ABA invalidates the ledger"
        );
        assert!(history.undo.is_empty());
        assert!(history.redo.is_empty());
    }

    #[test]
    fn editing_after_undo_discards_only_the_old_group_mapping_for_redo() {
        let mut history = SourceHistory::default();
        history.record(stamp(0), stamp(1), Some((1, 0)));
        history.record(stamp(1), stamp(2), Some((1, 0)));
        history.completed(HistoryDirection::Undo, stamp(4));
        assert_eq!(history.redo[0].steps, 2);
        history.record(stamp(4), stamp(5), Some((1, 0)));
        assert!(history.redo.is_empty());
        assert_eq!(history.steps(HistoryDirection::Undo, stamp(5)), 1);
    }

    #[test]
    fn groups_never_include_transactions_evicted_by_the_native_history_bound() {
        let mut history = SourceHistory::default();
        for generation in 0..1100 {
            history.record(stamp(generation), stamp(generation + 1), Some((1, 0)));
        }
        assert_eq!(history.steps(HistoryDirection::Undo, stamp(1100)), 100);
        assert!(
            history.undo.iter().map(|group| group.steps).sum::<usize>() <= SourceHistory::LIMIT
        );
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::source_presentation::CachedProvider;

    #[test]
    fn grid_wrapper_keeps_native_display_receipts_without_flattening_notes() {
        use gpui_component::Rope;
        use okilum_core::source_projection::revision::{reset_work, take_work};
        use okilum_shell_editor::projection::{take_flattened_bytes, SourceText};
        let text = "Before **bold**\n\n| A |\n|---|\n| row |\n\nAfter\n";
        let source = SourceSnapshot {
            stamp: SourceStamp {
                document: 2403,
                generation: 1,
            },
            text: SourceText::from_rope(Rope::from_str(text)),
        };
        let table = text.find('|').unwrap()..text.find("\n\nAfter").unwrap();
        let base: Arc<dyn ProjectionProvider> = Arc::new(CachedProvider::classify(source.clone()));
        let active = ActiveSource::default();
        let before = GridProvider {
            base: base.clone(),
            source: source.clone(),
            table: table.clone(),
        }
        .compose(&source, &active)
        .unwrap();
        assert!(before.display_rope().is_some());
        let revision = before.display_revision().unwrap();
        let mut rope = source.text.rope().clone();
        rope.remove(1..2);
        rope.insert(1, "q");
        let edited = SourceSnapshot {
            stamp: SourceStamp {
                generation: 2,
                ..source.stamp
            },
            text: source.text.edited(rope, 1..2, 1),
        };
        let provider = GridProvider {
            base,
            source: edited.clone(),
            table,
        };
        reset_work();
        take_flattened_bytes();
        let after = provider.compose(&edited, &active).unwrap();
        let work = take_work();
        assert_eq!(take_flattened_bytes(), 0);
        assert_eq!(work.flattened_bytes, 0);
        assert_eq!(work.display_builds, 0);
        assert!(after.display_edit(revision).is_some());
        assert_eq!(before.blocks()[0].lines, after.blocks()[0].lines);
        assert_eq!(before.blocks()[0].key, after.blocks()[0].key);
        // Fresh uncached native text proves this probe detects a full snapshot.
        let control = SourceText::from_rope(edited.text.rope().clone());
        let _ = control.as_ref();
        assert!(take_flattened_bytes() >= text.len());
    }

    struct Linear(SourceSnapshot);
    impl ProjectionProvider for Linear {
        fn compose(
            &self,
            source: &SourceSnapshot,
            _: &ActiveSource,
        ) -> Option<Arc<dyn SourceProjection>> {
            Some(Arc::new(Linear(source.clone())))
        }
    }
    impl SourceProjection for Linear {
        fn source(&self) -> &SourceSnapshot {
            &self.0
        }
        fn text(&self) -> &str {
            &self.0.text
        }
        fn styles(&self) -> &[ProjectionStyle] {
            &[]
        }
        fn line_indents(&self) -> &[LineIndent] {
            &[LineIndent { line: 0, prefix: 1 }]
        }
        fn marker_scope_is_raw(&self, _: &Range<SourceByte>) -> bool {
            false
        }
        fn source_boundary(&self, source: &SourceSnapshot, at: SourceByte) -> Option<bool> {
            (source.stamp == self.0.stamp).then(|| source.text.is_char_boundary(at.0))
        }
        fn to_projected(&self, at: SourceByte, _: ConcealBias) -> Option<ProjectedByte> {
            self.0
                .text
                .is_char_boundary(at.0)
                .then_some(ProjectedByte(at.0))
        }
        fn to_source(&self, at: ProjectedByte, _: ConcealBias) -> Option<SourceByte> {
            self.0
                .text
                .is_char_boundary(at.0)
                .then_some(SourceByte(at.0))
        }
    }

    fn fixture() -> (GridProvider, SourceSnapshot, ActiveSource) {
        let source = SourceSnapshot {
            stamp: SourceStamp {
                document: 4,
                generation: 2,
            },
            text: okilum_shell_editor::projection::SourceText::from(
                "Before\n\n| A | B |\n|---|---|\n| one | two |\n\nAfter",
            ),
        };
        let table = source.text.find('|').unwrap()..source.text.find("\n\nAfter").unwrap();
        let active = ActiveSource {
            anchor: SourceByte(table.start + 2),
            head: SourceByte(table.start + 2),
            ..ActiveSource::default()
        };
        let provider = GridProvider {
            base: Arc::new(Linear(source.clone())),
            source: source.clone(),
            table,
        };
        (provider, source, active)
    }

    #[test]
    fn grid_projection_keeps_the_active_table_and_forwards_mapping_metadata() {
        let (provider, source, active) = fixture();
        let plain = provider.base.compose(&source, &active).unwrap();
        assert!(
            plain.blocks().is_empty(),
            "positive control: source caret normally reveals this table"
        );
        let grid = provider.compose(&source, &active).unwrap();
        assert_eq!(grid.blocks().len(), 1);
        assert_eq!(grid.blocks()[0].lines, 2..5);
        assert_eq!(
            grid.blocks()[0].source,
            SourceByte(provider.table.start)..SourceByte(provider.table.end)
        );
        assert_eq!(grid.text(), source.text.as_ref());
        assert_eq!(grid.line_indents()[0].prefix, 1);
        assert!(!grid.marker_scope_is_raw(&(SourceByte(0)..SourceByte(1))));
        assert_eq!(grid.source_boundary(&source, SourceByte(1)), Some(true));
        assert_eq!(
            grid.to_source(ProjectedByte(1), ConcealBias::Left),
            Some(SourceByte(1))
        );
    }

    #[test]
    fn grid_projection_never_substitutes_a_stale_revision_bytes_or_ime_range() {
        let (provider, source, active) = fixture();
        assert_eq!(
            provider.compose(&source, &active).unwrap().blocks().len(),
            1
        );
        let mut stale = source.clone();
        stale.stamp.generation += 1;
        assert!(provider
            .compose(&stale, &active)
            .unwrap()
            .blocks()
            .is_empty());
        stale = source.clone();
        stale.text =
            okilum_shell_editor::projection::SourceText::from(source.text.replace("one", "new"));
        assert!(provider
            .compose(&stale, &active)
            .unwrap()
            .blocks()
            .is_empty());
        let composing = ActiveSource {
            composition: Some(active.anchor..active.head),
            ..active
        };
        assert!(provider
            .compose(&source, &composing)
            .unwrap()
            .blocks()
            .is_empty());
    }
}
