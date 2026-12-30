//! Presentation-only edit mapping. Never reuse stale navigation or parser metadata.
use super::{
    decorations::{Kind, Marker},
    Classification, Reference, Style, StyleSpan, MAX_BYTES,
};
use crate::source_projection::{Active, Plan, Region, Snapshot};
use std::{
    ops::Range,
    sync::{Arc, Mutex},
};

#[path = "retained_cache.rs"]
mod retained_cache;

/// One immutable reveal decision and its projection for an exact source revision.
/// Native adapters additionally bind this value to their layout/gesture epoch.
/// Paint must consume this value, never reconstruct policy from a live caret.
#[derive(Clone)]
pub struct RevealSnapshot {
    active: Active,
    projection: Arc<crate::source_projection::Projection>,
}

impl RevealSnapshot {
    pub fn projection(&self) -> &Arc<crate::source_projection::Projection> {
        &self.projection
    }

    /// Stale identities and invalid cluster boundaries conservatively paint raw.
    pub fn is_raw(&self, current: &Snapshot, scope: &Range<usize>) -> bool {
        current != self.projection.snapshot()
            || self
                .projection
                .validate_active(&Active {
                    selection: Some(scope.clone()),
                    composition: None,
                })
                .is_err()
            || self.touches(scope)
    }

    fn touches(&self, scope: &Range<usize>) -> bool {
        [
            self.active.selection.as_ref(),
            self.active.composition.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|r| {
            if r.is_empty() {
                scope.start <= r.start && r.start <= scope.end
            } else {
                r.start < scope.end && scope.start < r.end
            }
        })
    }
}

#[derive(Clone)]
enum RevealCacheEntry {
    Base(Arc<crate::source_projection::Projection>),
    Custom(Vec<Region>, Arc<crate::source_projection::Projection>),
}

impl RevealCacheEntry {
    fn projection(&self) -> &Arc<crate::source_projection::Projection> {
        match self {
            Self::Base(projection) | Self::Custom(_, projection) => projection,
        }
    }
}

type RevealCache = Option<RevealCacheEntry>;

#[derive(Clone)]
pub struct RetainedPresentation {
    snapshot: Snapshot,
    base:
        Result<Arc<crate::source_projection::Projection>, crate::source_projection::SourceFallback>,
    plan: Plan,
    styles: Vec<StyleSpan>,
    marker_scopes: Vec<(Range<usize>, Range<usize>)>,
    /// Painted list, quote, task, rule and code markers, carried with the
    /// styles: without them every edit drew one raw frame of every container
    /// until the async classification came back (#1295).
    decorations: Vec<Marker>,
    contexts: Vec<Range<usize>>,
    /// Definitions change only through a full parse; local reparses reuse these.
    references: Arc<[Reference]>,
    // Shared only by remaps of this canonical classification. A fresh root gets
    // a fresh cache, so its immutable reference context cannot leak across roots.
    local_cache: Arc<Mutex<retained_cache::Cache<Classification>>>,
    last_reveal: Arc<Mutex<RevealCache>>,
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_RETAINED_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_REVEAL_PREPARES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl RetainedPresentation {
    /// The whole revision with nothing revealed.
    pub fn base_projection(&self) -> Option<&crate::source_projection::Projection> {
        self.base.as_deref().ok()
    }

    pub fn new(classified: &Classification) -> Self {
        Self::new_reusing(classified, None)
    }

    /// Worker refreshes reuse the exact predecessor's boundary indexes too.
    /// Reclassification must not undo incremental input-path work at adoption.
    pub fn new_reusing(classified: &Classification, previous: Option<&Self>) -> Self {
        #[cfg(test)]
        TEST_RETAINED_BUILDS.with(|count| count.set(count.get() + 1));
        Self {
            snapshot: classified.snapshot.clone(),
            base: crate::source_projection::project_reusing(
                &classified.snapshot,
                &classified.plan,
                &Active::default(),
                crate::source_projection::MAX_WORK,
                previous.and_then(|p| p.base.as_deref().ok()),
            )
            .map(Arc::new),
            plan: classified.plan.clone(),
            styles: classified.styles.clone(),
            marker_scopes: classified.marker_scopes.clone(),
            decorations: classified.decorations.clone(),
            contexts: classified.contexts.clone(),
            references: classified.references.clone().into(),
            local_cache: Default::default(),
            last_reveal: previous.map_or_else(Default::default, |p| p.last_reveal.clone()),
        }
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }
    #[cfg(test)]
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn styles(&self) -> &[StyleSpan] {
        &self.styles
    }
    /// Accepted prose geometry in canonical source coordinates. Consumers must
    /// bind it to this retained snapshot before deriving presentation geometry.
    pub fn prose_blocks(
        &self,
    ) -> impl Iterator<Item = (&std::ops::Range<usize>, &[std::ops::Range<usize>])> {
        self.plan
            .regions()
            .iter()
            .filter_map(|region| match region {
                Region::Conceal { block, markers } => Some((block, markers.as_slice())),
                Region::Source(_) => None,
            })
    }

    /// Paint markers of this exact retained revision.
    pub fn decorations(&self) -> &[Marker] {
        &self.decorations
    }

    /// Range validation must not construct another whole-document projection.
    pub fn validate_active(
        &self,
        active: &Active,
    ) -> Result<(), crate::source_projection::SourceFallback> {
        self.base
            .as_ref()
            .map_err(Clone::clone)?
            .validate_active(active)
    }

    /// Reveal the syntactic fragment touched by caret/selection/IME, not every
    /// link in its paragraph. Heading markers reveal for the whole heading.
    pub fn project(
        &self,
        active: &Active,
    ) -> Result<Arc<crate::source_projection::Projection>, crate::source_projection::SourceFallback>
    {
        self.prepare_reveal(active).map(|reveal| reveal.projection)
    }

    /// Prepare projection and marker visibility together. Replacement ranges must
    /// already have been validated and merged into composition by the adapter.
    pub fn prepare_reveal(
        &self,
        active: &Active,
    ) -> Result<RevealSnapshot, crate::source_projection::SourceFallback> {
        #[cfg(test)]
        TEST_REVEAL_PREPARES.with(|count| count.set(count.get() + 1));
        self.validate_active(active)?;
        let mut reveal = RevealSnapshot {
            active: active.clone(),
            projection: self.base.clone()?,
        };

        let plan_regions = self.plan.regions();
        // Every marker and its reveal scope lie within its region's block, and
        // `plan_regions` are strictly sorted and disjoint. Inspect only blocks
        // touched by the active selection or composition.
        let mut touched_regions = Vec::new();
        for range in [active.selection.as_ref(), active.composition.as_ref()]
            .into_iter()
            .flatten()
        {
            let first = plan_regions.partition_point(|r| r.block().end < range.start);
            for (offset, region) in plan_regions[first..].iter().enumerate() {
                if region.block().start > range.end {
                    break;
                }
                if let Region::Conceal { block, markers } = region {
                    if !markers.is_empty() && reveal.touches(block) {
                        touched_regions.push(first + offset);
                    }
                }
            }
        }
        touched_regions.sort_unstable();
        touched_regions.dedup();

        let heading_scope = |block: &Range<usize>, marker: &Range<usize>| {
            let s0 = self.styles.partition_point(|s| s.range.start < block.start);
            let h = self.styles[s0..]
                .iter()
                .take_while(|s| s.range.start <= block.end)
                .find(|s| {
                    matches!(s.style, Style::Heading(_))
                        && (s.range.start == marker.end || s.range.end == marker.start)
                })?;
            let text = self.snapshot.text();
            let line = text.line_bounds(h.range.start);
            // Untouched headings need no source-byte reads, including their
            // CRLF terminators. At a caret boundary only adjacent lines qualify.
            if !reveal.touches(&line) {
                return Some(line);
            }
            let start = line.start;
            let mut end = text.line_bounds(h.range.end).end;
            if end > 0 && text.byte(end - 1) == Some(b'\n') {
                end -= 1;
            }
            if end > 0 && text.byte(end - 1) == Some(b'\r') {
                end -= 1;
            }
            Some(start.min(marker.start)..end.min(block.end).max(marker.end))
        };
        let marker_touched = |block: &Range<usize>, marker: &Range<usize>| {
            let scope = heading_scope(block, marker).unwrap_or_else(|| {
                self.marker_scopes
                    .binary_search_by_key(&marker.start, |(m, _)| m.start)
                    .ok()
                    .map_or_else(|| marker.clone(), |i| self.marker_scopes[i].1.clone())
            });
            reveal.touches(&scope)
        };

        let mut updates: Vec<(usize, Vec<Range<usize>>)> = Vec::new();
        for &idx in &touched_regions {
            if let Region::Conceal { block, markers } = &plan_regions[idx] {
                if markers.iter().any(|m| marker_touched(block, m)) {
                    let kept = markers
                        .iter()
                        .filter(|m| !marker_touched(block, m))
                        .cloned()
                        .collect();
                    updates.push((idx, kept));
                }
            }
        }
        if updates.is_empty() {
            if let Ok(mut value) = self.last_reveal.lock() {
                *value = Some(RevealCacheEntry::Base(reveal.projection.clone()));
            }
            return Ok(reveal);
        }
        let mut regions = plan_regions.to_vec();
        for (idx, kept) in updates {
            if let Region::Conceal { markers, .. } = &mut regions[idx] {
                *markers = kept;
            }
        }
        let preceding = self.last_reveal.lock().ok().and_then(|value| value.clone());
        if let Some(RevealCacheEntry::Custom(previous_regions, previous)) = &preceding {
            if previous.snapshot() == &self.snapshot && previous_regions == &regions {
                reveal.projection = previous.clone();
                return Ok(reveal);
            }
        }
        reveal.projection = Arc::new(crate::source_projection::project_reusing(
            &self.snapshot,
            &Plan::new(&self.snapshot, regions.clone()),
            &Active::default(),
            crate::source_projection::MAX_WORK,
            preceding
                .as_ref()
                .map(|entry| entry.projection().as_ref())
                .or(self.base.as_deref().ok()),
        )?);
        if let Ok(mut value) = self.last_reveal.lock() {
            *value = Some(RevealCacheEntry::Custom(regions, reveal.projection.clone()));
        }
        Ok(reveal)
    }

    /// Map proven inline edits, or classify a bounded structural edit inside
    /// one accepted block. Nonlocal contexts still require fresh classification.
    /// Repeated edits map from the last retained revision, not the original parse.
    pub fn remap(&self, current: &Snapshot) -> Option<Self> {
        self.remap_inline(current)
            .or_else(|| self.reclassify_local_block(current))
    }

    /// The last resort while `current` waits for its classification (#1621):
    /// keep every block above the edited one as classified, and show the
    /// edited block and the rest of the note below it as source. Without it,
    /// an edit that neither the inline nor the local reparse can prove (Enter
    /// after a fenced block at the end of a note) drew the whole note raw.
    /// Rendered tables, images and headings above the caret then lost their
    /// height for a frame.
    ///
    /// Text below the cut cannot change how the text above it parses: the
    /// cut lies in no block, container or decoration, and a blank line or the
    /// closing line of a fenced code block is right above it. A container
    /// stays open across blank lines, so one ending in whitespace above the
    /// cut is cut with it. Reference definitions resolve links anywhere: the
    /// rest of the note must keep exactly the definitions it had.
    pub fn remap_raw_tail(&self, current: &Snapshot) -> Option<Self> {
        if self.snapshot.document() != current.document()
            || current.generation() <= self.snapshot.generation()
            || current.text().len() > MAX_BYTES
            || self.base.is_err()
        {
            return None;
        }
        let old = self.snapshot.text();
        let new = current.text();
        let edit = current.change_from(&self.snapshot)?;
        let start = edit.old.start;
        let line_start = |at: usize| old.line_bounds(at).start;
        let bounds: Vec<Range<usize>> = self
            .plan
            .regions()
            .iter()
            .map(|r| r.block().clone())
            .chain(self.contexts.iter().cloned())
            .chain(
                self.decorations
                    .iter()
                    .flat_map(|m| [m.range.clone(), m.scope.clone()]),
            )
            .chain(self.marker_scopes.iter().map(|(_, scope)| scope.clone()))
            .collect();
        // The last line of a fenced code block that a matching fence closes.
        let closed_fence = |line: Range<usize>| {
            self.decorations.iter().any(|m| {
                if m.kind != (Kind::CodeBlock { fenced: true })
                    || m.range.end != line.end
                    || m.range.start >= line.start
                {
                    return false;
                }
                let opener_line = old.slice(old.line_bounds(m.range.start));
                let opener = opener_line.trim_start();
                let Some(fence) = opener.chars().next().filter(|c| matches!(c, '`' | '~')) else {
                    return false;
                };
                let width = opener.chars().take_while(|&c| c == fence).count();
                let closer_line = old.slice(line.clone());
                let closer = closer_line.trim();
                width >= 3 && closer.len() >= width && closer.chars().all(|c| c == fence)
            })
        };
        let mut cut = line_start(start);
        while cut > 0 {
            if let Some(first) = bounds
                .iter()
                .filter(|r| r.start < cut && cut <= r.end)
                .map(|r| r.start)
                .min()
                .or_else(|| {
                    self.contexts
                        .iter()
                        .filter(|c| {
                            c.start < cut && c.end <= cut && old.slice(c.end..cut).trim().is_empty()
                        })
                        .map(|c| c.start)
                        .min()
                })
            {
                cut = line_start(first);
                continue;
            }
            let above = line_start(cut - 1);
            let above_text = old.slice(above..cut);
            let line = above_text.trim_end_matches(['\n', '\r']);
            if line.trim().is_empty() || closed_fence(above..above + line.len()) {
                break;
            }
            cut = above;
        }
        if cut == 0 {
            return None;
        }
        fn definitions(text: &str) -> Vec<&str> {
            let mut rows: Vec<&str> = text
                .lines()
                .map(|line| container_content(line).trim_end())
                .filter(|line| super::definition_row(line))
                .collect();
            rows.sort_unstable();
            rows
        }
        // Only edited complete lines can change their definition inventory;
        // receipt provenance proves every other tail byte unchanged.
        let changed_start = old.line_bounds(edit.old.start).start;
        let changed_end = old.line_bounds(edit.old.end).end;
        let new_end = changed_end - edit.old.end + edit.new_end();
        if definitions(&old.slice(changed_start..changed_end))
            != definitions(&new.slice(changed_start..new_end))
        {
            return None;
        }
        let above = |r: &Range<usize>| r.end <= cut;
        let regions = self
            .plan
            .regions()
            .iter()
            .filter(|r| above(r.block()))
            .cloned()
            .collect();
        let plan = Plan::new(current, regions);
        let base = crate::source_projection::project_reusing(
            current,
            &plan,
            &Active::default(),
            crate::source_projection::MAX_WORK,
            self.base.as_deref().ok(),
        )
        .ok()?;
        Some(Self {
            snapshot: current.clone(),
            base: Ok(Arc::new(base)),
            plan,
            styles: self
                .styles
                .iter()
                .filter(|s| above(&s.range))
                .cloned()
                .collect(),
            marker_scopes: self
                .marker_scopes
                .iter()
                .filter(|(m, s)| above(m) && above(s))
                .cloned()
                .collect(),
            decorations: self
                .decorations
                .iter()
                .filter(|m| above(&m.range) && above(&m.scope))
                .cloned()
                .collect(),
            contexts: self.contexts.iter().filter(|c| above(c)).cloned().collect(),
            references: self.references.clone(),
            local_cache: self.local_cache.clone(),
            last_reveal: self.last_reveal.clone(),
        })
    }

    /// Cache only local-coordinate metadata. All structural/context checks around
    /// the dirty run still execute on every request; no old projection or native
    /// lease is returned. The cache owner fixes references and parser policy.
    fn classify_local(&self, local: &Snapshot) -> Arc<Classification> {
        if let Some(hit) = self
            .local_cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(local.source()))
        {
            return hit;
        }
        let classified = Arc::new(super::classify_with(local, &self.references));
        if let Ok(mut cache) = self.local_cache.lock() {
            cache.insert(local.source(), classified.clone());
        }
        classified
    }

    /// Reclassify a bounded run of accepted top-level blocks and whitespace gaps.
    /// Unknown/global syntax remains a conservative fallback.
    fn reclassify_local_block(&self, current: &Snapshot) -> Option<Self> {
        const LOCAL_BYTES: usize = 4096;
        if self.snapshot.document() != current.document()
            || current.generation() <= self.snapshot.generation()
            || current.text().len() > MAX_BYTES
        {
            return None;
        }
        let old = self.snapshot.text();
        let new = current.text();
        let edit = current.change_from(&self.snapshot)?;
        let (mut start, mut end, mut new_end) = (edit.old.start, edit.old.end, edit.new_end());
        // Independent legacy snapshots discover the longest prefix. Only that
        // compatibility route needs the old whitespace-run normalization;
        // native receipts already name the place the user actually edited.
        if current.edit_from(&self.snapshot).is_none() {
            while start > 0 && (start == end) != (start == new_end) {
                let changed = if start == end {
                    new.byte(new_end - 1)?
                } else {
                    old.byte(end - 1)?
                };
                if !matches!(changed, b'\n' | b' ') || old.byte(start - 1) != Some(changed) {
                    break;
                }
                start -= 1;
                end -= 1;
                new_end -= 1;
            }
        }
        // Include both neighbors when an edit joins/splits their whitespace gap.
        // Never bridge unsupported containers hidden between accepted regions.
        let source_regions = self.plan.regions();
        let first = source_regions
            .iter()
            .rposition(|r| r.block().start <= start)?;
        let (last, document_end) = match source_regions.iter().position(|r| r.block().end >= end) {
            Some(last) => (last, false),
            // An edit at the end of the document (only whitespace after it)
            // belongs to the last block when only that block's own lines lie
            // between them: text typed after its last line (the inline path
            // does not move the block's end), lazy lines, trailing newlines.
            // Enter after the last list item, and its Undo, drew the whole
            // note raw (#1323). A blank line followed by text may start
            // another block: refuse.
            None => {
                let gap = old.get(source_regions.last()?.block().end..start)?;
                let new_block = gap
                    .trim_end()
                    .split('\n')
                    .skip(1)
                    .any(|line| line.trim().is_empty());
                if !old.slice(end..old.len()).trim().is_empty() || new_block {
                    return None;
                }
                (source_regions.len() - 1, true)
            }
        };
        // Blank lines added to or removed from the gap after a block, which
        // stays a blank-line gap before and after, join and split nothing:
        // the edit belongs to the block above, not to the block below. Undo
        // of Enter after a list item reparsed a following `[[link]]` and
        // refused it (#1332).
        let (last, document_end) = match last.checked_sub(1) {
            Some(above)
                if first <= above && {
                    let (gap_start, below) = (
                        source_regions[above].block().end,
                        source_regions[last].block().start,
                    );
                    let blank = |gap: Option<&str>| {
                        gap.is_some_and(|gap| {
                            gap.trim().is_empty() && gap.matches('\n').count() >= 2
                        })
                    };
                    // Only an edit wholly inside the gap; the next block moves
                    // by the edit's length.
                    gap_start <= start
                        && end <= below
                        && blank(old.get(gap_start..below).as_deref())
                        && blank(
                            (below + new_end)
                                .checked_sub(end)
                                .and_then(|moved| new.get(gap_start..moved))
                                .as_deref(),
                        )
                } =>
            {
                (above, true)
            }
            _ => (last, document_end),
        };
        if last < first {
            return None;
        }
        // A top-level list/quote is the parse context of every line in it, and
        // can absorb an indented or lazy line across whitespace. Reparse whole
        // containers that the dirty run touches or borders (#868).
        let mut dirty =
            source_regions[first].block().start..source_regions[last].block().end.max(end);
        let mut included = vec![false; self.contexts.len()];
        while let Some(index) = self.contexts.iter().enumerate().position(|(i, c)| {
            !included[i]
                && (c.start <= dirty.end && dirty.start <= c.end
                    || old
                        .get(c.end..dirty.start)
                        .is_some_and(|gap| gap.trim().is_empty())
                    || old
                        .get(dirty.end..c.start)
                        .is_some_and(|gap| gap.trim().is_empty()))
        }) {
            included[index] = true;
            let c = &self.contexts[index];
            dirty = dirty.start.min(c.start)..dirty.end.max(c.end);
        }
        let first = source_regions
            .iter()
            .position(|r| r.block().end > dirty.start)?;
        let last = source_regions
            .iter()
            .rposition(|r| r.block().start < dirty.end)?;
        if last < first {
            return None;
        }
        let affected = &source_regions[first..=last];
        // Reparse whole blocks: a container's parsed end can stop short of its
        // last block's (a different list type following directly), and a
        // fragment cut inside a block cannot be classified (#1094).
        let dirty = dirty.start.min(affected[0].block().start)
            ..dirty.end.max(affected[affected.len() - 1].block().end);
        // Between accepted blocks only whitespace, quote prefixes and bare
        // list markers (an empty item) may remain; anything else is an
        // unsupported block that this parse cannot prove.
        let container_gap = |gap: Option<&str>| {
            gap.is_some_and(|gap| {
                gap.split('\n').all(|line| {
                    let line = line.trim_start_matches(|c: char| c.is_whitespace() || c == '>');
                    line.is_empty() || bare_list_marker(line)
                })
            })
        };
        // A Source block inside a container the run reparses whole is decided
        // again by that parse (an unclosed `**` while typing, #1094); outside
        // one it may be an unsupported block this parse cannot prove.
        let in_container = |r: &Range<usize>| {
            self.contexts
                .iter()
                .zip(&included)
                .any(|(c, &included)| included && c.start <= r.start && r.end <= c.end)
        };
        if affected
            .iter()
            .any(|r| !matches!(r, Region::Conceal { .. }) && !in_container(r.block()))
            || !container_gap(old.get(dirty.start..affected[0].block().start).as_deref())
            // The tail was checked above: the last block's own lines at the
            // document end, or a blank-line gap edit.
            || !(document_end
                || container_gap(old.get(affected[affected.len() - 1].block().end..dirty.end).as_deref()))
            || affected
                .windows(2)
                .any(|pair| !container_gap(old.get(pair[0].block().end..pair[1].block().start).as_deref()))
        {
            return None;
        }
        let shift = |offset: usize| offset.checked_add(new_end)?.checked_sub(end);
        let updated = dirty.start..shift(dirty.end)?;
        let fragment = new.get(updated.clone())?;
        let spans: Vec<_> = self
            .contexts
            .iter()
            .zip(&included)
            .filter(|(_, &included)| included)
            .filter_map(|(c, _)| {
                let span_start = if c.start <= start {
                    c.start
                } else {
                    shift(c.start)?
                };
                let span_end = if c.end >= end { shift(c.end)? } else { c.end };
                Some(span_start..span_end)
            })
            .collect();
        // Bound parser input before entering Comrak, not after a long parse.
        // Fences/HTML/definitions can change nonlocal parsing. Inside a whole
        // container fences and HTML end with it; definitions stay global.
        let lines: Vec<_> = fragment
            .split_inclusive('\n')
            .scan(0, |offset, line| {
                let at = *offset;
                *offset += line.len();
                Some((at, line))
            })
            .collect();
        let in_spans = |at: usize| {
            spans
                .iter()
                .any(|span| span.start <= updated.start + at && updated.start + at < span.end)
        };
        if fragment.contains('\0')
            || lines.iter().any(|&(at, line)| {
                if in_spans(at) {
                    opens_definition(container_content(line))
                } else {
                    let line = line.trim_start();
                    line.starts_with(['`', '~', '<']) || opens_definition(line)
                }
            })
        {
            return None;
        }
        // YAML and TOML frontmatter openers make the rest of the document raw.
        let opener = fragment.trim_start_matches('\u{feff}');
        if updated.start == 0 && (opener.starts_with("---") || opener.starts_with("+++")) {
            return None;
        }
        // Containers extend past the dirty run: an indented first line can join
        // a preceding list, and a new list item can absorb an indented neighbor.
        let indented = |text: &crate::source_projection::revision::Text, at: usize| {
            matches!(text.byte(text.line_bounds(at).start), Some(b' ' | b'\t'))
        };
        let next_indented = source_regions
            .get(last + 1)
            .is_some_and(|next| indented(old, next.block().start));
        if (indented(new, updated.start)
            && self
                .plan
                .regions()
                .iter()
                .any(|r| r.block().start < dirty.start))
            || (next_indented && fragment.lines().any(opens_list_item))
        {
            return None;
        }
        // Only the document start may begin with a BOM; elsewhere it is text.
        if updated.start != 0 && fragment.starts_with('\u{feff}') {
            return None;
        }
        // The line above the run is outside the fragment. A paragraph there
        // can take a setext underline or block a list that cannot interrupt
        // it; only a blank line or an ATX heading is a proven boundary. So is
        // a run that opens a block quote: a quote interrupts any paragraph,
        // nothing inside it can underline a line outside it, and an
        // unindented `>` cannot continue a list item (indented first lines
        // were refused above). A quote right under a list item was drawn raw
        // until the full parse came back, and the note jumped (#1241).
        let above_line = updated
            .start
            .checked_sub(1)
            .map(|at| new.slice(new.line_bounds(at)));
        let above = above_line
            .as_deref()
            .map(|line| line.trim_end_matches(['\r', '\n']));
        // A list item of another type cannot continue the list item above it:
        // it starts a new list and interrupts its paragraph. Enter at the end
        // of a task list right under an ordered one drew the note raw (#1266).
        let first_line = fragment.lines().next().unwrap_or("");
        let new_list_under_item = above.is_some_and(|line| {
            opens_list_item(line)
                && opens_list_item(first_line)
                && !bare_list_marker(first_line.trim())
                && starts_new_list(first_line)
                && list_marker_kind(line) != list_marker_kind(first_line)
        });
        if above.is_some_and(|line| !line.trim().is_empty() && !atx_heading(line))
            && !fragment.starts_with('>')
            && !new_list_under_item
        {
            return None;
        }
        let local = Snapshot::new(current.document(), current.generation(), fragment.as_ref());
        // Oversized but context-local edits keep only their dirty run raw until
        // async adoption. Do not discard the already validated outer blocks.
        let classified = (dirty.len() <= LOCAL_BYTES && fragment.len() <= LOCAL_BYTES)
            .then(|| self.classify_local(&local));
        // Indented, tabbed and quote lines can attach to a container, and a
        // fence or HTML opener ends only with its container. Accept them only
        // inside a container of this parse, which includes every container the
        // run borders; old-coordinate spans may no longer hold after the edit.
        // A container reaching the run's end must not continue lazily into an
        // adjacent line outside it.
        let in_local = |at: usize| {
            classified
                .as_ref()
                .is_some_and(|c| c.contexts.iter().any(|ctx| ctx.start <= at && at < ctx.end))
        };
        // A whitespace-only line attaches to nothing: Enter at the end of a
        // nested last item keeps its indent and drew the note raw (#1266).
        let attaching = lines.iter().any(|&(at, line)| {
            let plain = line.trim_start();
            if plain.is_empty() {
                return false;
            }
            (line.len() - plain.len() >= 4
                || line.starts_with('\t')
                || plain.starts_with(['>', '`', '~', '<']))
                && !in_local(at)
        });
        let after_line = new.line_bounds((updated.end + 1).min(new.len())).end;
        let after_text = new.slice(updated.end..after_line);
        let after = after_text.as_ref();
        let after = after
            .strip_prefix("\r\n")
            .or_else(|| after.strip_prefix('\n'))
            .unwrap_or(after);
        let next = after
            .split('\n')
            .next()
            .map(|line| line.trim_end_matches('\r'));
        let next_blank = next.is_none_or(|line| line.trim().is_empty());
        // A line that interrupts a paragraph cannot continue it lazily: an ATX
        // heading, or a list item of another type that may start a new list
        // (a bullet, or ordered from 1) (#1094).
        let last_marker = fragment
            .lines()
            .rfind(|line| !line.starts_with([' ', '\t']) && opens_list_item(line))
            .map(list_marker_kind);
        let interrupts = next.is_some_and(|line| {
            atx_heading(line)
                || (opens_list_item(line)
                    && !line.starts_with([' ', '\t'])
                    && starts_new_list(line)
                    && last_marker.is_some_and(|kind| kind != list_marker_kind(line)))
        });
        let lazy = !next_blank
            && !interrupts
            && classified
                .as_ref()
                .is_some_and(|c| c.contexts.iter().any(|ctx| ctx.end == fragment.len()));
        if attaching || lazy {
            return None;
        }
        let offset = |r: &Range<usize>| updated.start + r.start..updated.start + r.end;
        let map = |r: &Range<usize>| -> Option<Range<usize>> {
            if r.end <= dirty.start {
                Some(r.clone())
            } else if r.start >= dirty.end {
                Some(shift(r.start)?..shift(r.end)?)
            } else {
                None
            }
        };
        let mut regions = Vec::new();
        for (index, region) in source_regions.iter().enumerate() {
            if index == first {
                if let Some(classified) = &classified {
                    regions.extend(classified.plan.regions().iter().map(|r| match r {
                        Region::Source(r) => Region::Source(offset(r)),
                        Region::Conceal { block, markers } => Region::Conceal {
                            block: offset(block),
                            markers: markers.iter().map(offset).collect(),
                        },
                    }));
                } else {
                    // Empty conceal inventory preserves local-context provenance
                    // for subsequent edits before the async classifier returns.
                    regions.push(Region::Conceal {
                        block: updated.clone(),
                        markers: Vec::new(),
                    });
                }
            }
            if index < first || index > last {
                regions.push(match region {
                    Region::Source(r) => Region::Source(map(r)?),
                    Region::Conceal { block, markers } => Region::Conceal {
                        block: map(block)?,
                        markers: markers.iter().map(map).collect::<Option<Vec<_>>>()?,
                    },
                });
            }
        }
        let mut styles: Vec<_> = self
            .styles
            .iter()
            .filter_map(|s| {
                Some(StyleSpan {
                    range: map(&s.range)?,
                    style: s.style,
                })
            })
            .collect();
        styles.extend(
            classified
                .iter()
                .flat_map(|c| &c.styles)
                .map(|s| StyleSpan {
                    range: offset(&s.range),
                    style: s.style,
                }),
        );
        styles.sort_by_key(|s| s.range.start);
        let mut marker_scopes: Vec<_> = self
            .marker_scopes
            .iter()
            .filter_map(|(m, s)| Some((map(m)?, map(s)?)))
            .collect();
        marker_scopes.extend(
            classified
                .iter()
                .flat_map(|c| &c.marker_scopes)
                .map(|(m, s)| (offset(m), offset(s))),
        );
        marker_scopes.sort_by_key(|(m, _)| m.start);
        // Markers of the reparsed run come from its parse; the rest only move.
        let mut decorations: Vec<_> = self
            .decorations
            .iter()
            .filter_map(|m| {
                Some(Marker {
                    range: map(&m.range)?,
                    scope: map(&m.scope)?,
                    kind: m.kind.clone(),
                })
            })
            .collect();
        decorations.extend(
            classified
                .iter()
                .flat_map(|c| &c.decorations)
                .map(|m| Marker {
                    range: offset(&m.range),
                    scope: offset(&m.scope),
                    kind: m.kind.clone(),
                }),
        );
        decorations.sort_by_key(|m| m.range.start);
        // An unclassified raw run has no proven containers: later edits in it
        // keep the strict outside-container line rules until adoption.
        let mut contexts: Vec<_> = self.contexts.iter().filter_map(map).collect();
        contexts.extend(classified.iter().flat_map(|c| &c.contexts).map(offset));
        contexts.sort_by_key(|c| c.start);
        let plan = Plan::new(current, regions);
        let base = crate::source_projection::project_reusing(
            current,
            &plan,
            &Active::default(),
            crate::source_projection::MAX_WORK,
            self.base.as_deref().ok(),
        )
        .ok()?;
        Some(Self {
            snapshot: current.clone(),
            base: Ok(Arc::new(base)),
            plan,
            styles,
            marker_scopes,
            decorations,
            contexts,
            references: self.references.clone(),
            local_cache: self.local_cache.clone(),
            last_reveal: self.last_reveal.clone(),
        })
    }

    fn remap_inline(&self, current: &Snapshot) -> Option<Self> {
        if self.snapshot.document() != current.document()
            || current.generation() < self.snapshot.generation()
            || current.text().len() > MAX_BYTES
        {
            return None;
        }
        let old = self.snapshot.text();
        let new = current.text();
        let edit = current.change_from(&self.snapshot)?;
        if edit.old.is_empty() && edit.inserted == 0 {
            return Some(Self {
                snapshot: current.clone(),
                base: crate::source_projection::project_reusing(
                    current,
                    &Plan::new(current, self.plan.regions().to_vec()),
                    &Active::default(),
                    crate::source_projection::MAX_WORK,
                    self.base.as_deref().ok(),
                )
                .map(Arc::new),
                plan: Plan::new(current, self.plan.regions().to_vec()),
                styles: self.styles.clone(),
                marker_scopes: self.marker_scopes.clone(),
                decorations: self.decorations.clone(),
                contexts: self.contexts.clone(),
                references: self.references.clone(),
                local_cache: self.local_cache.clone(),
                last_reveal: self.last_reveal.clone(),
            });
        }
        if current.generation() == self.snapshot.generation() {
            return None;
        }
        let (start, end, new_end) = (edit.old.start, edit.old.end, edit.new_end());
        if old.slice(start..end).contains(['\r', '\n', '\0'])
            || new.slice(start..new_end).contains(['\r', '\n', '\0'])
        {
            return None;
        }
        // Require an unchanged ordinary-text prefix on this source line. This
        // excludes edits that can turn the line into a fence, list, HTML block,
        // reference definition, frontmatter or setext underline.
        let line_start = old.line_bounds(start).start;
        let prefix_text = old.slice(line_start..start);
        let prefix = prefix_text.trim_start();
        let ordinary_start = |text: &crate::source_projection::revision::Text| {
            text.slice(text.line_bounds(line_start))
                .split('\n')
                .next()
                .unwrap_or("")
                .trim_start()
                .chars()
                .next()
                .is_some_and(char::is_alphabetic)
        };
        let fixed_prefix = prefix.chars().any(char::is_alphabetic)
            && !prefix.starts_with(['[', '<', '`', '~', '>']);
        let old_edit = old.slice(start..end);
        let new_edit = new.slice(start..new_end);
        let plain_edit = old_edit
            .chars()
            .chain(new_edit.chars())
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '\t'));
        let line_end = old.line_bounds(start).end;
        let line_end = if line_end > line_start && old.byte(line_end - 1) == Some(b'\n') {
            line_end - 1
        } else {
            line_end
        };
        let empty_line = old.slice(line_start..line_end).trim().is_empty();
        if !fixed_prefix && !((ordinary_start(old) || empty_line) && ordinary_start(new)) {
            return None;
        }
        // Indentation decides container membership (list continuation, code).
        let indent = |text: &crate::source_projection::revision::Text| {
            let line = text.slice(text.line_bounds(line_start));
            line.len() - line.trim_start_matches([' ', '\t']).len()
        };
        if indent(old) != indent(new) {
            return None;
        }
        let dirty = self
            .plan
            .regions()
            .iter()
            .find(|r| {
                let b = r.block();
                b.start <= start && end <= b.end
            })
            .map(|r| r.block().clone())
            .or_else(|| plain_edit.then_some(line_start..line_end))?;
        // Plain text outside all syntax fragments cannot change their inline
        // parse. Keep those fragments even within the edited paragraph.
        let preserve_inline = plain_edit
            && !self
                .marker_scopes
                .iter()
                .any(|(_, scope)| start <= scope.end && scope.start <= end);
        let shift = |offset: usize| offset.checked_add(new_end)?.checked_sub(end);
        let map = |r: &Range<usize>| -> Option<Range<usize>> {
            if preserve_inline {
                if r.end <= start {
                    Some(r.clone())
                } else if r.start >= end {
                    Some(shift(r.start)?..shift(r.end)?)
                } else if r.start <= start && r.end >= end {
                    Some(r.start..shift(r.end)?)
                } else {
                    None
                }
            } else if r.end <= dirty.start {
                Some(r.clone())
            } else if r.start >= dirty.end {
                Some(shift(r.start)?..shift(r.end)?)
            } else {
                None
            }
        };
        let mut regions = Vec::with_capacity(self.plan.regions().len());
        for region in self.plan.regions() {
            if region.block() == &dirty && !preserve_inline {
                regions.push(Region::Source(dirty.start..shift(dirty.end)?));
                continue;
            }
            // Text typed right after a block's last character is on its line,
            // so it is that block's text: extend the block. Left where it was,
            // a later Enter found the typed text outside every block and fell
            // back to a full parse (#1323, #1332). Inline styles keep their
            // ends: typing after `**bold**` does not extend the bold.
            let block = |b: &Range<usize>| {
                if start == end && b.end == start && b.start < start {
                    Some(b.start..shift(b.end)?)
                } else {
                    map(b)
                }
            };
            regions.push(match region {
                Region::Source(r) => Region::Source(block(r)?),
                Region::Conceal { block: b, markers } => Region::Conceal {
                    block: block(b)?,
                    markers: markers.iter().map(map).collect::<Option<Vec<_>>>()?,
                },
            });
        }
        // An edit inside a container extends it, including typing at its end.
        let contexts = self
            .contexts
            .iter()
            .map(|c| {
                if c.start <= start && end <= c.end {
                    Some(c.start..shift(c.end)?)
                } else if c.end <= start {
                    Some(c.clone())
                } else if c.start >= end {
                    Some(shift(c.start)?..shift(c.end)?)
                } else {
                    None
                }
            })
            .collect::<Option<Vec<_>>>()?;
        // A marker moves with the text; its container stretches over an edit
        // inside it. A marker the edit touches is dropped until adoption.
        let decorations = self
            .decorations
            .iter()
            .filter_map(|m| {
                let range = if m.range.end <= start {
                    m.range.clone()
                } else if m.range.start >= end {
                    shift(m.range.start)?..shift(m.range.end)?
                } else {
                    return None;
                };
                let scope = if m.scope.start <= start && end <= m.scope.end {
                    m.scope.start..shift(m.scope.end)?
                } else if m.scope.end <= start {
                    m.scope.clone()
                } else if m.scope.start >= end {
                    shift(m.scope.start)?..shift(m.scope.end)?
                } else {
                    return None;
                };
                Some(Marker {
                    range,
                    scope,
                    kind: m.kind.clone(),
                })
            })
            .collect();
        let plan = Plan::new(current, regions);
        // Build and validate once per revision, then reuse during reveal/IME.
        let base = crate::source_projection::project_reusing(
            current,
            &plan,
            &Active::default(),
            crate::source_projection::MAX_WORK,
            self.base.as_deref().ok(),
        )
        .ok()?;
        let result = Self {
            contexts,
            references: self.references.clone(),
            local_cache: self.local_cache.clone(),
            last_reveal: self.last_reveal.clone(),
            snapshot: current.clone(),
            base: Ok(Arc::new(base)),
            plan,
            marker_scopes: self
                .marker_scopes
                .iter()
                .filter_map(|(marker, scope)| Some((map(marker)?, map(scope)?)))
                .collect(),
            decorations,
            styles: self
                .styles
                .iter()
                .filter_map(|s| {
                    Some(StyleSpan {
                        range: map(&s.range)?,
                        style: s.style,
                    })
                })
                .collect(),
        };
        // This also checks grapheme boundaries after Unicode edits. No rounding
        // of an IME range or stale byte offset is ever accepted.
        Some(result)
    }
}

/// CommonMark list item opener: up to three spaces, then a bullet or an
/// ordinal of at most nine digits, followed by whitespace or end of line.
fn opens_list_item(line: &str) -> bool {
    let plain = line.trim_start_matches(' ');
    if line.len() - plain.len() > 3 {
        return false;
    }
    let digits = plain.bytes().take_while(u8::is_ascii_digit).count();
    let rest = match plain.as_bytes().get(digits) {
        Some(b'-' | b'*' | b'+') if digits == 0 => &plain[1..],
        Some(b'.' | b')') if (1..=9).contains(&digits) => &plain[digits + 1..],
        _ => return false,
    };
    rest.is_empty() || rest.starts_with([' ', '\t'])
}

/// An ATX heading line: up to three spaces, one to six `#`, then space or end.
fn atx_heading(line: &str) -> bool {
    let rest = line.trim_start_matches(' ');
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    line.len() - rest.len() <= 3
        && (1..=6).contains(&hashes)
        && rest[hashes..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t')
}

/// Line content after container prefixes: indentation, quote markers and
/// list/task markers.
/// Whether a line may open a link reference definition (`[label]: url`).
/// A label cannot contain an unescaped `[`, so a wiki link line (`[[note]]
/// tail`) never does. Typing in one fell back to a full parse on every key,
/// drawing the whole note raw while it ran (#1334).
fn opens_definition(line: &str) -> bool {
    line.starts_with('[') && !line.starts_with("[[")
}

fn container_content(line: &str) -> &str {
    let mut rest = line;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = rest.strip_prefix('>') {
            rest = after;
            continue;
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        // `[x]:` stays: that is a reference definition, not a task marker.
        let marker = if rest.starts_with(['-', '+', '*']) {
            1
        } else if ["[ ]", "[x]", "[X]"]
            .iter()
            .any(|task| rest.starts_with(task))
        {
            3
        } else if (1..=9).contains(&digits) && rest[digits..].starts_with(['.', ')']) {
            digits + 1
        } else {
            return rest;
        };
        match rest[marker..].chars().next() {
            Some(' ' | '\t') => rest = &rest[marker..],
            _ => return rest,
        }
    }
}

/// The kind of a list item's marker: its bullet, or an ordered delimiter.
fn list_marker_kind(line: &str) -> u8 {
    let plain = line.trim_start_matches(' ');
    let digits = plain.bytes().take_while(u8::is_ascii_digit).count();
    plain.as_bytes().get(digits).copied().unwrap_or(0) | if digits > 0 { 0x80 } else { 0 }
}

/// Whether a list item line may start a list after a paragraph: a bullet,
/// or an ordered item numbered 1.
fn starts_new_list(line: &str) -> bool {
    let plain = line.trim_start_matches(' ');
    let digits = plain.bytes().take_while(u8::is_ascii_digit).count();
    digits == 0 || &plain[..digits] == "1"
}

/// Only list item markers, nested empty items included (`-`, `- *`, `1.`).
fn bare_list_marker(line: &str) -> bool {
    let marker = |token: &str| {
        matches!(token, "-" | "*" | "+")
            || token.strip_suffix(['.', ')']).is_some_and(|n| {
                (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())
            })
    };
    let mut tokens = line.split_whitespace().peekable();
    tokens.peek().is_some() && tokens.all(marker)
}

#[cfg(test)]
mod tests {
    #[test]
    fn repeated_structural_edit_reuses_local_parse_and_rebases_current_maps() {
        let before = "**BEFORE**\n\n- a **b**\n  - c *d*\n- e\n\n**AFTER** [l](d)";
        let after = "**BEFORE**\n\n- a **b**\n  - c *d*\n  - new **x**\n- e\n\n**AFTER** [l](d)";
        let mut retained = RetainedPresentation::new(&classify(&snapshot(1, before)));
        for (generation, text, parses) in [(2, after, 1), (3, before, 1), (4, after, 0)] {
            let current = snapshot(generation, text);
            let calls = super::super::TEST_PARSE_CALLS.with(|calls| calls.get());
            retained = retained.remap(&current).expect("local structural edit");
            assert_eq!(
                super::super::TEST_PARSE_CALLS.with(|counter| counter.get()) - calls,
                parses,
                "generation {generation}: cold controls precede the actual hit"
            );
            let fresh = RetainedPresentation::new(&classify(&current));
            assert_eq!(retained.snapshot(), &current);
            assert_eq!(retained.styles(), fresh.styles());
            assert_eq!(retained.decorations(), fresh.decorations());
            assert_eq!(retained.contexts, fresh.contexts);
            let actual = retained.project(&Active::default()).unwrap();
            let expected = fresh.project(&Active::default()).unwrap();
            assert_eq!(actual.display(), expected.display());
            for offset in 0..=text.len() {
                assert_eq!(
                    actual.source_to_display(&current, offset),
                    expected.source_to_display(&current, offset)
                );
            }
            for offset in 0..=actual.display().len() {
                for bias in [Bias::Left, Bias::Right] {
                    assert_eq!(
                        actual.display_to_source(&current, offset, bias),
                        expected.display_to_source(&current, offset, bias)
                    );
                }
            }
        }
    }

    #[test]
    fn local_cache_is_owned_by_one_canonical_reference_context() {
        let first =
            RetainedPresentation::new(&classify(&snapshot(1, "[label][id]\n\n[id]: /first\n")));
        let second =
            RetainedPresentation::new(&classify(&snapshot(2, "[label][id]\n\n[id]: /second\n")));
        let fragment = snapshot(3, "[label][id]");
        let one = first.classify_local(&fragment);
        assert_eq!(one.links[0].target, "/first");
        let calls = super::super::TEST_PARSE_CALLS.with(|calls| calls.get());
        let two = second.classify_local(&fragment);
        assert_eq!(
            super::super::TEST_PARSE_CALLS.with(|counter| counter.get()) - calls,
            1
        );
        assert_eq!(two.links[0].target, "/second");
        assert!(Arc::ptr_eq(&one, &first.classify_local(&fragment)));
    }

    #[test]
    fn reveal_snapshot_keeps_projection_and_marker_policy_on_one_revision() {
        let text = "plain [first](one) and [second](two)";
        let source = snapshot(1, text);
        let retained = RetainedPresentation::new(&classify(&source));
        let first = text.find("[first]").unwrap()..text.find(" and").unwrap();
        let second = text.find("[second]").unwrap()..text.len();
        let mut active = Active {
            selection: Some(first.start + 2..first.start + 2),
            composition: None,
        };
        let frozen = retained.prepare_reveal(&active).unwrap();
        assert!(frozen.is_raw(&source, &first));
        assert!(!frozen.is_raw(&source, &second));
        assert_eq!(
            frozen.projection().display(),
            "plain [first](one) and second"
        );
        // Mutating the caller's selection cannot reinterpret an in-flight frame.
        active.selection = Some(second.start + 2..second.start + 2);
        let next = retained.prepare_reveal(&active).unwrap();
        assert!(frozen.is_raw(&source, &first));
        assert!(!frozen.is_raw(&source, &second));
        assert!(!next.is_raw(&source, &first));
        assert!(next.is_raw(&source, &second));
        active.composition = Some(first.clone());
        let ime = retained.prepare_reveal(&active).unwrap();
        assert_eq!(ime.projection().display(), text);
        assert!(ime.is_raw(&source, &first));
        assert!(ime.is_raw(&source, &second));
        for stale in [
            snapshot(2, text),
            snapshot(1, "different"),
            Snapshot::new("another-document", 1, text),
        ] {
            assert!(frozen.is_raw(&stale, &second));
        }
        assert!(frozen.is_raw(&source, &(0..usize::MAX)));
    }

    #[test]
    fn reveal_snapshot_rejects_subgrapheme_scope_and_caret() {
        let source = snapshot(1, "e\u{301} [label](target)");
        let retained = RetainedPresentation::new(&classify(&source));
        let reveal = retained.prepare_reveal(&Active::default()).unwrap();
        assert!(reveal.is_raw(&source, &(1..3)));
        assert!(!reveal.is_raw(&source, &(0..3)));
        assert!(retained
            .prepare_reveal(&Active {
                selection: Some(1..1),
                composition: None,
            })
            .is_err());
    }

    use super::*;
    use crate::source_classifier::classify;
    use crate::source_projection::{project, Bias};
    fn snapshot(generation: u64, text: &str) -> Snapshot {
        Snapshot::new("note", generation, text)
    }
    /// #1323: typing after the last item first takes the inline path, which
    /// keeps the block's end; Enter at the document end must still reparse
    /// locally, and match a fresh parse.
    #[test]
    fn enter_after_typing_at_the_document_end_reparses_locally() {
        let base = "# h\n\n> q\n\n- a\n- b";
        for trailing in ["", "\n"] {
            let mut text = format!("{base}{trailing}");
            let mut retained = RetainedPresentation::new(&classify(&snapshot(1, &text)));
            for (step, c) in " typed\nnew\nnext".chars().enumerate() {
                text.insert(base.len() + step, c);
                let current = snapshot(step as u64 + 2, &text);
                retained = retained
                    .remap(&current)
                    .unwrap_or_else(|| panic!("{text:?} fell back"));
                let fresh = RetainedPresentation::new(&classify(&current))
                    .project(&Active::default())
                    .unwrap();
                assert_eq!(
                    retained.project(&Active::default()).unwrap().display(),
                    fresh.display(),
                    "{text:?}"
                );
            }
        }
    }

    #[test]
    fn structural_edit_in_one_block_matches_fresh_classification() {
        for (before, after) in [
            ("plain text", "plain\ntext"),
            ("plain text", "plain\n\ntext"),
            ("plain\ntext", "plaintext"),
            ("plain text", "# plain text"),
            ("plain text", "- plain text"),
            ("plain text", "plain\nnew pasted paragraph\ntext"),
            ("plain שלום text", "plain שלום\r\ntext"),
        ] {
            let old = snapshot(
                1,
                &format!("**BEFORE**\n\n{before}\n\n**AFTER** [label](destination)"),
            );
            let current = snapshot(
                2,
                &format!("**BEFORE**\n\n{after}\n\n**AFTER** [label](destination)"),
            );
            let retained = RetainedPresentation::new(&classify(&old))
                .remap(&current)
                .unwrap();
            let actual = retained.project(&Active::default()).unwrap();
            let fresh = RetainedPresentation::new(&classify(&current))
                .project(&Active::default())
                .unwrap();
            assert_eq!(actual.display(), fresh.display(), "{after:?}");
            assert!(actual.display().starts_with("BEFORE\n"));
            assert!(actual.display().ends_with("AFTER label"));
            assert_eq!(
                current.copy_source(0..current.source().len()).unwrap(),
                current.source()
            );
        }
    }

    #[test]
    fn structural_cross_block_edits_match_full_parse_and_keep_outer_neighbors() {
        for (before, after) in [
            ("TOP text\n\n**bold**", "TOP text\n**bold**"),
            ("plain **one**\n\nother *two*", "plain **one**other *two*"),
            ("plain **one**\n\nother *two*", "plain **one**\nother *two*"),
            ("plain **one**\n\nother *two*", "plain replacement *two*"),
            (
                "plain **one**\r\n\r\nother *two*",
                "plain **one** other *two*",
            ),
            (
                "שלום **one**\n\nother *two*",
                "שלום **one**\nnew\nother *two*",
            ),
        ] {
            let old = snapshot(1, &format!("# BEFORE\n\n{before}\n\n# AFTER"));
            let new = snapshot(2, &format!("# BEFORE\n\n{after}\n\n# AFTER"));
            let retained = RetainedPresentation::new(&classify(&old))
                .remap(&new)
                .unwrap();
            let fresh = RetainedPresentation::new(&classify(&new));
            for caret in [
                0,
                new.source().find("plain").unwrap_or(12),
                new.source().len(),
            ] {
                let active = Active {
                    selection: Some(caret..caret),
                    composition: None,
                };
                let a = retained.project(&active).unwrap();
                let b = fresh.project(&active).unwrap();
                assert_eq!(a.display(), b.display(), "{before:?} -> {after:?}");
                for offset in 0..=new.source().len() {
                    assert_eq!(
                        a.source_to_display(&new, offset),
                        b.source_to_display(&new, offset)
                    );
                }
            }
            assert_eq!(retained.styles(), fresh.styles());
        }
    }

    #[test]
    fn structural_cross_block_edit_cannot_bridge_unsupported_source() {
        let old = snapshot(1, "plain **one**\n\n```\nopaque\n```\n\nother *two*");
        let new = snapshot(2, "plain replacement *two*");
        assert!(RetainedPresentation::new(&classify(&old))
            .remap(&new)
            .is_none());
    }

    #[test]
    fn structural_local_parse_refuses_global_context() {
        let old = snapshot(1, "plain text\n\n**AFTER**");
        for new in [
            "---\nplain text\n\n**AFTER**",
            "plain\n```\ntext\n\n**AFTER**",
            "plain\n[id]: destination\ntext\n\n**AFTER**",
            "plain\n<div>\ntext\n\n**AFTER**",
        ] {
            assert!(RetainedPresentation::new(&classify(&old))
                .remap(&snapshot(2, new))
                .is_none());
        }
    }

    /// Retained output may fall back to raw, but must never keep presentation
    /// that full classification no longer grants (#832), in either direction.
    #[test]
    fn local_edits_that_extend_document_or_container_context_match_full_parse() {
        for (before, after) in [
            ("plain\n\n**AFTER**", "+++\nplain\n\n**AFTER**"),
            (
                "\u{feff}plain\n\n**AFTER**",
                "\u{feff}+++\nplain\n\n**AFTER**",
            ),
            ("plain\n\n  **AFTER**", "- plain\n\n  **AFTER**"),
            ("plain\n\n  **AFTER**", "1. plain\n\n  **AFTER**"),
            ("plain\n\n   **AFTER**", "10) plain\n\n   **AFTER**"),
            ("- item\n\nplain *x*", "- item\n\n  plain *x*"),
            // #1266: Enter at the end of a list's last item, and typing there.
            ("1. one\n- [ ] task\n\nnext", "1. one\n- [ ] task\n\n\nnext"),
            (
                "1. one\n- [ ] task\n\nnext",
                "1. one\n- [ ] task\n*\n\nnext",
            ),
            (
                "1. one\n- [ ] task\n\nnext",
                "1. one\n- [ ] task\n**x**\n\nnext",
            ),
            ("- a\n  - b\n\n> q", "- a\n  - b\n  \n\n> q"),
            ("- a\n  - b\n\n> q", "- a\n  - b\n  **x**\n\n> q"),
            // The same marker continues the list above; text there is lazy.
            ("- one\n- two\n\nnext", "- one\n- two\n- three\n\nnext"),
            (
                "- one\nlazy\n- two\n\nnext",
                "- one\nlazy\n- two\nx\n\nnext",
            ),
            (
                "1. one\n- [ ] task\n\nnext",
                "1. one\n2. two\n- [ ] task\n\nnext",
            ),
            // #1332: Enter after the last item with another block after the list.
            ("- a\n- b\n\n[[l]]\n", "- a\n- b\n\n\n[[l]]\n"),
            ("- a\n- b\n\n[[l]]\n", "- a\n- b\n\n\n\n[[l]]\n"),
            ("- a\n- b x\n\n[[l]]", "- a\n- b x\n\n\n[[l]]"),
            ("- a\n- b\n\nplain", "- a\n- b\n\n\nplain"),
            ("- a\n- b\n\n\n[[l]]\n", "- a\n- b\n\n[[l]]\n"),
            ("- a\n- b\n\nplain", "- a\n- b\nplain"),
            ("- a\n- b\n\n\nplain", "- a\n- b\n\nplain"),
            // Deleting across a block into the gap must not underflow.
            ("a\n\nb\n\nc", "a\n\nc"),
            ("- a\n\n[[l]]\n\nc", "- a\n\nc"),
            ("- a\n\nb\n\n\nc", "- a\n\n\nc"),
            ("- a\n- b\n\n[x]: /u\n", "- a\n- b\n\n\n[x]: /u\n"),
            // #1334: typing, Enter, Undo in a wiki link paragraph; a definition
            // must still refuse.
            ("- a\n\n[[l]] tail", "- a\n\n[[l]] tail x"),
            ("- a\n\n[[l]] tail x", "- a\n\n[[l]] tail x\n"),
            ("- a\n\n[[l]] tail", "- a\n\n\n[[l]] tail"),
            ("> q\n\n[[l]] t", "> q\n\n[[l]] tx"),
            ("plain\n\nx", "plain\n\n[x]: /u"),
            ("plain\n\n[x]", "plain\n\n[x]: /u"),
            // Edge cases from review: a `[[` line comrak must not take as a
            // definition, and an escaped bracket that still refuses.
            ("plain\n\nx", "plain\n\n[[a]: /u"),
            ("plain\n\n[[a]", "plain\n\n[[a]: /u"),
            ("plain\n\n[[a]]", "plain\n\n[[a]]: /u"),
            ("plain\n\nx", "plain\n\n[\\[x]: /u"),
            ("- a\n  [[l]]", "- a\n  [[l]] x"),
            // #1323: Enter and text after the last item at the document end.
            ("> q\n\n- a\n- b", "> q\n\n- a\n- b\n"),
            ("> q\n\n- a\n- b\n", "> q\n\n- a\n- b\n\n"),
            ("> q\n\n- a\n- b\n", "> q\n\n- a\n- b\nlazy"),
            ("> q\n\n- a\n- b\nlazy", "> q\n\n- a\n- b\nlazy\n"),
            ("# h\n\n- a\n- b", "# h\n\n- a\n- b\n- c"),
            ("# h\n\n- a\n- b", "# h\n\n- a\n- b\n\n---"),
            ("# h\n\n- a\n- b", "# h\n\n- a\n- b\n\n```"),
            ("# h\n\n- a\n- b", "# h\n\n- a\n- b\n\nplain"),
            ("# h\n\n- a\n- b", "# h\n\n- a\n- b\n```"),
            ("# h\n\n- a\n- b", "# h\n\n- a\n- b\n---"),
        ] {
            for (from, to) in [(before, after), (after, before)] {
                let old = snapshot(1, from);
                let new = snapshot(2, to);
                let fresh = RetainedPresentation::new(&classify(&new))
                    .project(&Active::default())
                    .unwrap();
                let retained = RetainedPresentation::new(&classify(&old));
                if let Some(remapped) = retained.remap(&new) {
                    let actual = remapped.project(&Active::default()).unwrap();
                    assert_eq!(actual.display(), fresh.display(), "{from:?} -> {to:?}");
                    // Reversing before adoption maps from the retained revision.
                    if let Some(back) = remapped.remap(&snapshot(3, from)) {
                        let expected = RetainedPresentation::new(&classify(&old))
                            .project(&Active::default())
                            .unwrap();
                        let actual = back.project(&Active::default()).unwrap();
                        assert_eq!(actual.display(), expected.display(), "{to:?} -> {from:?}");
                    }
                } else {
                    // Fallback keeps the last accepted revision; undoing the
                    // edit before adoption must restore exactly its output.
                    let back = retained.remap(&snapshot(3, from)).unwrap();
                    assert_eq!(
                        back.project(&Active::default()).unwrap().display(),
                        retained.project(&Active::default()).unwrap().display()
                    );
                }
                assert_eq!(
                    new.copy_source(0..new.source().len()).unwrap(),
                    new.source()
                );
            }
        }
    }

    #[test]
    fn a_quote_right_under_a_list_or_paragraph_reparses_locally() {
        // #1241: the L1 IME note; typing at the end of the quote line, whose
        // paragraph continues lazily over the next two lines.
        let note = "# IME\n\n- list item: type here →\n> quote: type here →\nParagraph with **bold** then type here →\n| heading | after |\n";
        let quote_end = note.find("→\nParagraph").unwrap() + "→".len();
        let mut typed = note.to_owned();
        typed.insert(quote_end, 'x');
        let cases = [
            (note.to_owned(), typed),
            ("para\n> q **b**".into(), "para\n> qx **b**".into()),
            (
                "- item\n> q\nlazy **b**".into(),
                "- item\n> q\nlazyx **b**".into(),
            ),
            ("1. item\n> q *i*".into(), "1. item\n> q *i*\n> more".into()),
        ];
        for (from, to) in &cases {
            for (from, to) in [(from, to), (to, from)] {
                let old = snapshot(1, from);
                let new = snapshot(2, to);
                let remapped = RetainedPresentation::new(&classify(&old))
                    .remap(&new)
                    .unwrap_or_else(|| panic!("{from:?} -> {to:?} is local"));
                let fresh = RetainedPresentation::new(&classify(&new))
                    .project(&Active::default())
                    .unwrap();
                assert_eq!(
                    remapped.project(&Active::default()).unwrap().display(),
                    fresh.display(),
                    "{from:?} -> {to:?}"
                );
            }
        }
        // Positive control: the same run under a paragraph line that the edit
        // turns into a non-quote still has no proven boundary.
        let old = snapshot(1, "para\n> q **b**");
        let new = snapshot(2, "para\nq **b**");
        let retained = RetainedPresentation::new(&classify(&old));
        if let Some(remapped) = retained.remap(&new) {
            let fresh = RetainedPresentation::new(&classify(&new))
                .project(&Active::default())
                .unwrap();
            assert_eq!(
                remapped.project(&Active::default()).unwrap().display(),
                fresh.display()
            );
        }
        assert!(
            retained.reclassify_local_block(&new).is_none(),
            "a lazy line joining the paragraph above is not proven locally"
        );
    }

    #[test]
    fn structural_edits_in_containers_reparse_the_whole_container() {
        for (before, after) in [
            // Nested list, three depths, quote inside a list item.
            (
                "- a **b**\n  - c *d*\n- e",
                "- a **b**\n  - c *d*\n  - new **x**\n- e",
            ),
            (
                "1. a\n   - b\n     > c **d**",
                "1. a\n   - b\n     > c **d**\n     > e *f*",
            ),
            ("> a **b**\n> c", "> a **b**\n> new *x*\n> c"),
            ("> a **b**\n>\n> c", "> a **b**\n>\n> c\nlazy *x*"),
            ("- [ ] a **b**", "- [ ] a **b**\n- [x] c ~~d~~"),
            // A paragraph after a list is reparsed with the list it borders.
            ("- a\n\nplain *p*", "- a\n\nplain *p*\nmore **m**"),
            ("- a\n\nplain *p*", "- a\n\n  plain *p*\n  more"),
            // A new quote is parsed whole; a blank line ends it.
            ("plain *p*", "plain *p*\n> q **r**"),
        ] {
            let old = snapshot(1, &format!("**BEFORE**\n\n{before}\n\n**AFTER** [l](d)"));
            let current = snapshot(2, &format!("**BEFORE**\n\n{after}\n\n**AFTER** [l](d)"));
            let retained = RetainedPresentation::new(&classify(&old))
                .remap(&current)
                .unwrap_or_else(|| panic!("local container reparse: {after:?}"));
            let fresh = RetainedPresentation::new(&classify(&current));
            assert_eq!(
                retained.project(&Active::default()).unwrap().display(),
                fresh.project(&Active::default()).unwrap().display(),
                "{after:?}"
            );
            assert_eq!(retained.styles(), fresh.styles(), "{after:?}");
            assert_eq!(retained.contexts, fresh.contexts, "{after:?}");
        }
    }

    #[test]
    fn container_reparse_refuses_definitions_and_unsupported_content() {
        for (before, after) in [
            ("> a **b**\n> c", "> a **b**\n> [id]: /u\n> c"),
            ("- a **b**\n- c", "- a **b**\n- [id]: /u\n- c"),
            // An unsupported block inside the container cannot be proven.
            (
                "- a **b**\n\n      code\n- c",
                "- a **b**\n  more\n\n      code\n- c",
            ),
            // Indented blocks outside containers keep the conservative refusal.
            ("plain *p*", "plain *p*\n\n    code"),
            // A new quote would continue lazily into the adjacent paragraph.
            ("# H **b**\ntext *t*", "> H **b**\ntext *t*"),
        ] {
            let old = snapshot(1, &format!("{before}\n\n**AFTER**"));
            let current = snapshot(2, &format!("{after}\n\n**AFTER**"));
            assert!(
                RetainedPresentation::new(&classify(&old))
                    .remap(&current)
                    .is_none(),
                "{after:?}"
            );
        }
    }

    #[test]
    fn list_edits_and_undo_stay_local_instead_of_the_whole_note_raw() {
        // #1094's sequence on its fixture's list: End of the first item,
        // Enter, type **x**, Enter, Backspace twice, then Undo four times.
        let original = "# L1 containers\n\nIntro paragraph with **bold** and [[Target|alias]].\n\n\
            ## Lists\n\n- top **bold** and *em*\n  - nested `code` with [[Target|alias]]\n\
            \x20   - third level [ref link][Id] and ~~gone~~\n      > quote at depth four **q**\n\
            - second top item\n1. ordered *one*\n2. ordered **two**\n10. wide ordered marker **ten**\n\n\
            ## Tail\n\n> quote **strong** line\n\n[Id]: https://example.com/id\n";
        let at = original.find("*em*").unwrap() + "*em*".len();
        let mut texts = vec![original.to_string()];
        let mut text = original.to_string();
        let mut caret = at;
        for step in ["\n- ", "*", "*", "x", "*", "*", "\n- "] {
            text.insert_str(caret, step);
            caret += step.len();
            texts.push(text.clone());
        }
        for _ in 0..2 {
            caret -= 1;
            text.remove(caret);
            texts.push(text.clone());
        }
        let undo: Vec<_> = texts.iter().rev().skip(1).take(4).cloned().collect();
        texts.extend(undo);
        let mut retained = RetainedPresentation::new(&classify(&snapshot(1, &texts[0])));
        for (i, text) in texts.iter().enumerate().skip(1) {
            let current = snapshot(i as u64 + 1, text);
            // Before the async classifier returns, the edit maps locally: the
            // rest of the note keeps its presentation (no whole-note raw).
            let local = retained
                .remap(&current)
                .unwrap_or_else(|| panic!("step {i} fell back to the whole note raw"));
            let shown = local
                .project(&Active::default())
                .unwrap()
                .display()
                .to_owned();
            let fresh = RetainedPresentation::new(&classify(&current));
            let expected = fresh
                .project(&Active::default())
                .unwrap()
                .display()
                .to_owned();
            // A local result may keep the line being edited raw until the
            // fresh parse; every other line matches it.
            let edited = text[..caret.min(text.len())].matches('\n').count();
            for (n, (a, b)) in shown.lines().zip(expected.lines()).enumerate() {
                if n != edited && n + 1 != edited {
                    assert_eq!(a, b, "step {i}, line {n}");
                }
            }
            assert_eq!(shown.lines().count(), expected.lines().count(), "step {i}");
            retained = local;
        }
    }

    #[test]
    fn local_reparse_resolves_only_references_the_full_parse_resolved() {
        let tail = "\n\nplain\n\n[Id]: /x\n[Other]: /o\n";
        let old = snapshot(1, &format!("- a [l][Id]{tail}"));
        let retained = RetainedPresentation::new(&classify(&old));
        let known = snapshot(2, &format!("- a [l][Id]\n- b [m][Id]{tail}"));
        let local = retained.remap(&known).expect("local container reparse");
        let fresh = RetainedPresentation::new(&classify(&known));
        let shown = local
            .project(&Active::default())
            .unwrap()
            .display()
            .to_owned();
        assert_eq!(shown, fresh.project(&Active::default()).unwrap().display());
        assert!(shown.starts_with("- a l\n- b m\n"), "{shown:?}");
        // `Other` is defined but no use resolved it in the full parse. The
        // local reparse must not guess; the fresh parse does resolve it.
        let unknown = snapshot(3, &format!("- a [l][Id]\n- b [m][Other]{tail}"));
        let local = retained.remap(&unknown).expect("local container reparse");
        assert!(local
            .project(&Active::default())
            .unwrap()
            .display()
            .starts_with("- a l\n- b [m][Other]"));
        assert!(RetainedPresentation::new(&classify(&unknown))
            .project(&Active::default())
            .unwrap()
            .display()
            .starts_with("- a l\n- b m\n"));
        // Definitions change every use: only a full parse may adopt them.
        let redefined = snapshot(4, &format!("- a [l][Id]{}", tail.replace("/x", "/y")));
        assert!(retained.remap(&redefined).is_none());
    }

    #[test]
    fn local_reparse_is_refused_or_equal_to_a_fresh_parse() {
        // Review of #900: escaping fences/HTML and the paragraph above a run.
        for (before, after, refused) in [
            (
                "> a **b**\n> c *d*\n\n**AFTER**",
                "> a **b**\n```\n> c *d*\n\n**AFTER**",
                true,
            ),
            ("- a\n- b *c*\n\nz *w*", "- a\n~~~\n- b *c*\n\nz *w*", true),
            (
                "> a **b**\n> c\n\nz *w*",
                "> a **b**\n<script>\n> c\n\nz *w*",
                true,
            ),
            (
                "- a **b**\n- c\n\nz *w*",
                "- a **b**\n<pre>\n- c\n\nz *w*",
                true,
            ),
            ("Intro *t*:\n- a\n\nz", "Intro *t*:\n- \n\nz", true),
            ("Intro *t*:\n1. a **b**", "Intro *t*:\n0. a **b**", true),
            ("# H\n- a **b**", "# H\n- a **b**\n- c *d*", false),
            ("> a **b**\n> c", "> a **b**\n> ```\n> x\n> ```\n> c", false),
            // #832: a new list item next to an indented neighbor refuses.
            ("a **b**\n\n  c *d*", "- a **b**\n\n  c *d*", true),
            (
                "\u{feff}> a **b**\r\n> c",
                "\u{feff}> a **b**\r\n> ש *x*\r\n> c",
                false,
            ),
        ] {
            let old = snapshot(1, before);
            let current = snapshot(2, after);
            let local = RetainedPresentation::new(&classify(&old)).remap(&current);
            assert_eq!(local.is_none(), refused, "{after:?}");
            if let Some(local) = local {
                let fresh = RetainedPresentation::new(&classify(&current));
                assert_eq!(
                    local.project(&Active::default()).unwrap().display(),
                    fresh.project(&Active::default()).unwrap().display(),
                    "{after:?}"
                );
                assert_eq!(local.styles(), fresh.styles(), "{after:?}");
            }
        }
    }

    #[test]
    fn container_prefixes_are_stripped_before_the_definition_check() {
        for (line, content) in [
            ("> > - [ ] [x]: y", "[x]: y"),
            ("  10) text", "text"),
            ("-\t[X] task", "task"),
            ("-no space", "-no space"),
            ("[x]: def", "[x]: def"),
        ] {
            assert_eq!(container_content(line), content, "{line:?}");
        }
    }

    #[test]
    #[ignore = "manual same-host timing probe; run with --ignored --nocapture"]
    fn structural_edit_timing_probe() {
        use std::time::Instant;
        // Top-level blocks, then the L1 nested corpus (#868): separate lists
        // with quotes, the edit inside the first container, so the local
        // reparse widens to that container. Padding keeps it near 58 KiB.
        // A paragraph after each unit keeps every list a separate small container.
        let nested =
            "- item **bold** [label](destination)\n  > quote *q* [[Target|alias]]\n\npara **p**\n\n";
        for (kind, count, padding) in [
            ("top", 1, 0),
            ("top", 100, 0),
            ("top", 600, 0),
            ("top", 600, 40_000),
            // ~21 AST nodes per unit: 180 units stay under MAX_NODES (4096); a
            // larger nested note falls back to raw Source as a whole (S4 caps).
            ("nested", 180, 40_000),
        ] {
            let (block, edit) = if kind == "top" {
                (
                    "**bold** [label](destination)\n\n",
                    ("plain text", "plain\ntext"),
                )
            } else {
                (nested, ("- plain text", "- plain text\n- more *x*"))
            };
            // The top corpus stays byte-identical to the established probe.
            let separator = if kind == "top" { "" } else { "separator\n\n" };
            let original = format!(
                "{}\n\n{separator}{}{}",
                edit.0,
                block.repeat(count),
                "x".repeat(padding)
            );
            let base = RetainedPresentation::new(&classify(&snapshot(1, &original)));
            let mut local_times = Vec::new();
            let mut full_times = Vec::new();
            for iteration in 0..100 {
                let current = snapshot(2, &original.replacen(edit.0, edit.1, 1));
                let started = Instant::now();
                let mapped = base.remap(&current).unwrap();
                std::hint::black_box(mapped.project(&Active::default()).unwrap());
                local_times.push(started.elapsed().as_micros());
                let started = Instant::now();
                let fresh = RetainedPresentation::new(&classify(&current));
                std::hint::black_box(fresh.project(&Active::default()).unwrap());
                full_times.push(started.elapsed().as_micros());
                assert_eq!(
                    mapped.project(&Active::default()).unwrap().display(),
                    fresh.project(&Active::default()).unwrap().display(),
                    "iteration {iteration}"
                );
            }
            local_times.sort_unstable();
            full_times.sort_unstable();
            diagnostic_error!("corpus={kind} blocks={count} bytes={} local_us p50={} p95={} max={} full_us p50={} p95={} max={}",
                original.len(), local_times[50], local_times[95], local_times[99],
                full_times[50], full_times[95], full_times[99]);
        }
    }

    #[test]
    fn oversized_local_edits_keep_outer_projection_until_adoption() {
        let original = format!(
            "**BEFORE**\n\nplain {}\n\n**AFTER** [label](destination)",
            "x".repeat(4097)
        );
        let mut retained = RetainedPresentation::new(&classify(&snapshot(1, &original)));
        for generation in 2..6 {
            let text = original.replace(
                "plain ",
                &format!("plain{}", "\n".repeat(generation as usize)),
            );
            let current = snapshot(generation, &text);
            retained = retained.remap(&current).expect("bounded raw dirty run");
            let projected = retained.project(&Active::default()).unwrap();
            assert!(projected.display().starts_with("BEFORE\n\n"));
            assert!(projected.display().ends_with("AFTER label"));
            let label = projected.display().rfind("label").unwrap();
            let source = projected
                .display_to_source(&current, label, Bias::Right)
                .unwrap();
            assert_eq!(&text[source..source + 5], "label");
            assert_eq!(
                projected.display(),
                RetainedPresentation::new(&classify(&current))
                    .project(&Active::default())
                    .unwrap()
                    .display()
            );
        }
        let global = snapshot(6, &original.replace("plain ", "plain\n```\n"));
        assert!(
            retained.remap(&global).is_none(),
            "global context still invalidates retention"
        );
    }

    #[test]
    fn unchanged_fragments_reuse_projection_but_validate_each_active_range() {
        let source = snapshot(1, "plain e\u{301} text [label](destination)");
        let retained = RetainedPresentation::new(&classify(&source));
        let base = retained.project(&Active::default()).unwrap();
        for caret in [0, 1, 4] {
            let projected = retained
                .project(&Active {
                    selection: Some(caret..caret),
                    composition: None,
                })
                .unwrap();
            assert!(Arc::ptr_eq(&base, &projected));
        }
        // A scalar boundary inside a grapheme must not pass the cached path.
        assert!(retained
            .project(&Active {
                selection: Some(7..7),
                composition: None
            })
            .is_err());
        assert!(retained
            .validate_active(&Active {
                selection: None,
                composition: Some(usize::MAX..usize::MAX)
            })
            .is_err());
        let edited = snapshot(2, "Xplain e\u{301} text [label](destination)");
        let mapped = retained.remap(&edited).unwrap();
        let next = mapped.project(&Active::default()).unwrap();
        assert!(!Arc::ptr_eq(&base, &next));
        assert_eq!(next.snapshot(), &edited);
        assert!(mapped
            .project(&Active {
                selection: Some(8..8),
                composition: None
            })
            .is_err());
    }

    #[test]
    fn caret_anywhere_in_a_heading_reveals_its_markers_only() {
        let text = "## Title **b** [l](d) ##\n\nplain *e*";
        let retained = RetainedPresentation::new(&classify(&snapshot(1, text)));
        let shown = |caret: usize| {
            retained
                .project(&Active {
                    selection: Some(caret..caret),
                    composition: None,
                })
                .unwrap()
                .display()
                .to_owned()
        };
        // Positive control: on the blank line every marker is concealed.
        let blank = text.find("\n\n").unwrap() + 1;
        assert_eq!(shown(blank), "Title b l\n\nplain e");
        let title = text.find("itle").unwrap();
        // Mid-heading caret: `##` markers show; inline syntax elsewhere stays.
        assert_eq!(shown(title), "## Title b l ##\n\nplain e");
        assert_eq!(
            // Inside the closing hashes; their start touches the link's `](d)`.
            shown(text.find(" ##").unwrap() + 2),
            "## Title b l ##\n\nplain e"
        );
        // A caret in the link reveals the heading markers and that link only.
        let link = text.find("l]").unwrap();
        assert_eq!(shown(link), "## Title b [l](d) ##\n\nplain e");
        // A caret in one heading leaves another heading's markers hidden.
        let two = "# A\r\n\r\n> # B";
        let retained = RetainedPresentation::new(&classify(&snapshot(1, two)));
        let shown = |caret: usize| {
            retained
                .project(&Active {
                    selection: Some(caret..caret),
                    composition: None,
                })
                .unwrap()
                .display()
                .to_owned()
        };
        assert_eq!(shown(2), "# A\r\n\r\n> B");
        assert_eq!(shown(two.len()), "A\r\n\r\n> # B");
    }

    #[test]
    fn caret_reveals_only_its_fragment_not_all_links_in_paragraph() {
        let text = "plain [first](long-one) and [second](long-two) end";
        let retained = RetainedPresentation::new(&classify(&snapshot(1, text)));
        for caret in [0, text.find(" and").unwrap() + 2, text.len()] {
            assert_eq!(
                retained
                    .project(&Active {
                        selection: Some(caret..caret),
                        composition: None
                    })
                    .unwrap()
                    .display(),
                "plain first and second end"
            );
        }
        let caret = text.find("first").unwrap() + 2;
        assert_eq!(
            retained
                .project(&Active {
                    selection: Some(caret..caret),
                    composition: None
                })
                .unwrap()
                .display(),
            "plain [first](long-one) and second end"
        );
        let second = text.find("second").unwrap();
        assert_eq!(
            retained
                .project(&Active {
                    selection: None,
                    composition: Some(second..second + 1)
                })
                .unwrap()
                .display(),
            "plain first and [second](long-two) end"
        );
    }

    #[test]
    fn repeated_unicode_edits_retain_other_blocks_and_exact_maps() {
        let original = "TOP text\n\n**שלום** [label](long-destination)\n\nTAIL";
        let mut retained = RetainedPresentation::new(&classify(&snapshot(1, original)));
        for generation in 2..102 {
            let text = original.replace("TOP text", &format!("TOP текст{generation}é"));
            let current = snapshot(generation, &text);
            retained = retained.remap(&current).unwrap();
            let p = project(&current, retained.plan(), &Active::default()).unwrap();
            assert!(p.display().contains("שלום label"));
            let label = p.display().find("label").unwrap();
            let source_label = p.display_to_source(&current, label, Bias::Right).unwrap();
            assert_eq!(&text[source_label..source_label + 5], "label");
            assert_eq!(current.copy_source(0..text.len()).unwrap(), text);
        }
    }
    #[test]
    fn dirty_block_only_is_raw_and_styles_follow_suffix() {
        let old = snapshot(1, "TOP text\n\n**bold**\n\nTAIL");
        let current = snapshot(2, "TOP text more\n\n**bold**\n\nTAIL");
        let retained = RetainedPresentation::new(&classify(&old))
            .remap(&current)
            .unwrap();
        assert_eq!(
            project(&current, retained.plan(), &Active::default())
                .unwrap()
                .display(),
            "TOP text more\n\nbold\n\nTAIL"
        );
        assert_eq!(
            &current.source()[retained.styles()[0].range.clone()],
            "bold"
        );
        // Positive control: changing the bold block invalidates its projection.
        let next = snapshot(3, "TOP text more\n\n**bold!**\n\nTAIL");
        let retained = retained.remap(&next).unwrap();
        assert!(project(&next, retained.plan(), &Active::default())
            .unwrap()
            .display()
            .contains("**bold!**"));
    }
    #[test]
    fn typing_between_links_retains_the_same_paragraph() {
        let old = snapshot(1, "plain [first](long-one) and [second](long-two) end");
        let current = snapshot(2, "plain [first](long-one) andש [second](long-two) end");
        let retained = RetainedPresentation::new(&classify(&old))
            .remap(&current)
            .unwrap();
        assert_eq!(
            retained.project(&Active::default()).unwrap().display(),
            "plain first andש second end"
        );
        assert_eq!(
            retained.project(&Active::default()).unwrap().display(),
            RetainedPresentation::new(&classify(&current))
                .project(&Active::default())
                .unwrap()
                .display()
        );
    }

    #[test]
    fn starting_a_plain_paragraph_in_a_blank_line_retains_other_blocks() {
        let old = snapshot(1, "**bold**\n\n\nTAIL");
        let current = snapshot(2, "**bold**\n\nz\nTAIL");
        let retained = RetainedPresentation::new(&classify(&old))
            .remap(&current)
            .unwrap();
        assert_eq!(
            retained.project(&Active::default()).unwrap().display(),
            "bold\n\nz\nTAIL"
        );
        let next = snapshot(3, "**bold**\n\nzש\nTAIL");
        assert!(retained
            .remap(&next)
            .unwrap()
            .project(&Active::default())
            .unwrap()
            .display()
            .starts_with("bold\n"));
    }

    #[test]
    fn rejects_context_changes_stale_identity_and_invalid_revision() {
        for (old, new) in [
            ("TOP text\n\n**bold**", "```TOP text\n\n**bold**"),
            ("TOP text\n\n**bold**", "TOP text\n```\n\n**bold**"),
            ("[id] text\n\n**bold**", "[id]: dest\n\n**bold**"),
        ] {
            let retained = RetainedPresentation::new(&classify(&snapshot(2, old)));
            assert!(retained.remap(&snapshot(3, new)).is_none(), "{new}");
        }
        let retained = RetainedPresentation::new(&classify(&snapshot(2, "TOP text")));
        assert!(retained
            .remap(&Snapshot::new("other", 3, "TOP text!"))
            .is_none());
        assert!(retained.remap(&snapshot(1, "TOP text!")).is_none());
        assert!(retained.remap(&snapshot(2, "TOP text!")).is_none());
    }

    /// #1621: an edit neither reparse can prove keeps the blocks above the
    /// edited one as classified; only the rest of the note goes raw. Enter
    /// after a fenced block at the end of a note drew the whole note raw, and
    /// the heading, image and table above lost their height for a frame.
    #[test]
    fn unprovable_edits_keep_the_blocks_above_until_adoption() {
        let head = "# Days Gone\n\n![[cover.png]]\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n";
        let fence = "```css\n.x { color: red; }\n\n[hidden] { display: none; }\n```";
        let kinds = |r: &RetainedPresentation| {
            r.decorations()
                .iter()
                .map(|m| m.kind.clone())
                .collect::<Vec<_>>()
        };
        let heading =
            |r: &RetainedPresentation| r.styles().iter().any(|s| s.style == Style::Heading(1));
        // Enter on the blank lines after the fence: everything stays, the
        // closed fence included; the projection is the fresh one.
        let mut text = format!("{head}{fence}\n\n");
        let mut retained = RetainedPresentation::new(&classify(&snapshot(1, &text)));
        let classified = kinds(&retained);
        assert!(
            classified.contains(&Kind::Table)
                && classified.contains(&Kind::CodeBlock { fenced: true })
        );
        for generation in 2..8 {
            text.push('\n');
            let current = snapshot(generation, &text);
            assert!(
                retained.remap(&current).is_none(),
                "positive control: the local reparse refuses this edit"
            );
            retained = retained
                .remap_raw_tail(&current)
                .expect("blocks above kept");
            assert_eq!(kinds(&retained), classified);
            assert!(heading(&retained));
            assert_eq!(
                retained.project(&Active::default()).unwrap().display(),
                RetainedPresentation::new(&classify(&current))
                    .project(&Active::default())
                    .unwrap()
                    .display()
            );
        }
        // Enter on the closing fence line, and inside the table: that block
        // goes raw, the blocks above it stay.
        for (text, edited, kept) in [
            (
                format!("{head}{fence}"),
                Kind::CodeBlock { fenced: true },
                Kind::Table,
            ),
            (
                "# Days Gone\n\n![[cover.png]]\n\n| a | b |\n|---|---|\n| 1 | 2 |".to_owned(),
                Kind::Table,
                Kind::Image,
            ),
        ] {
            let retained = RetainedPresentation::new(&classify(&snapshot(1, &text)));
            let current = snapshot(2, &format!("{text}\n"));
            let tail = retained
                .remap_raw_tail(&current)
                .expect("blocks above kept");
            assert!(!kinds(&tail).contains(&edited), "{text:?}");
            assert!(kinds(&tail).contains(&kept), "{text:?}");
            assert!(heading(&tail));
            let display = tail
                .project(&Active::default())
                .unwrap()
                .display()
                .to_owned();
            assert!(display.starts_with("Days Gone\n"), "{display:?}");
        }
        // A new reference definition below can resolve links above: refused.
        let text = format!("[label] top\n\n{fence}\n");
        let retained = RetainedPresentation::new(&classify(&snapshot(1, &text)));
        assert!(retained
            .remap_raw_tail(&snapshot(2, &format!("{text}\n[label]: https://x.test\n")))
            .is_none());
        // An edit in the first block keeps nothing: that is the whole note raw.
        let retained = RetainedPresentation::new(&classify(&snapshot(1, "# A\nb")));
        assert!(retained.remap_raw_tail(&snapshot(2, "# A\n\nb")).is_none());
    }

    /// Verbatim main (`1696c79c9`) `prepare_reveal` + un-reused `project` oracle.
    fn main_oracle_prepare_reveal(
        retained: &RetainedPresentation,
        active: &Active,
    ) -> RevealSnapshot {
        let mut reveal = RevealSnapshot {
            active: active.clone(),
            projection: retained.base.clone().unwrap(),
        };
        let headings: Vec<_> = retained
            .styles
            .iter()
            .filter(|s| matches!(s.style, Style::Heading(_)))
            .map(|s| s.range.clone())
            .collect();
        let heading_scope = |marker: &Range<usize>| {
            let index = headings
                .binary_search_by_key(&marker.end, |h| h.start)
                .or_else(|_| headings.binary_search_by_key(&marker.start, |h| h.end))
                .ok()?;
            let h = &headings[index];
            let text = retained.snapshot.text();
            let line = text.line_bounds(h.start);
            if !reveal.touches(&line) {
                return Some(line);
            }
            let start = line.start;
            let mut end = text.line_bounds(h.end).end;
            if end > 0 && text.byte(end - 1) == Some(b'\n') {
                end -= 1;
            }
            if end > 0 && text.byte(end - 1) == Some(b'\r') {
                end -= 1;
            }
            let region = retained
                .plan
                .regions()
                .iter()
                .find(|r| r.block().start <= h.start && h.end <= r.block().end)?;
            Some(start.min(marker.start)..end.min(region.block().end).max(marker.end))
        };
        let mut revealed = false;
        let regions: Vec<_> = retained
            .plan
            .regions()
            .iter()
            .map(|region| match region {
                Region::Source(r) => Region::Source(r.clone()),
                Region::Conceal { block, markers } => {
                    let kept: Vec<_> = markers
                        .iter()
                        .filter(|marker| {
                            let scope = heading_scope(marker).unwrap_or_else(|| {
                                retained
                                    .marker_scopes
                                    .binary_search_by_key(&marker.start, |(m, _)| m.start)
                                    .ok()
                                    .map_or_else(
                                        || (*marker).clone(),
                                        |i| retained.marker_scopes[i].1.clone(),
                                    )
                            });
                            let keep = !reveal.touches(&scope);
                            revealed |= !keep;
                            keep
                        })
                        .cloned()
                        .collect();
                    Region::Conceal {
                        block: block.clone(),
                        markers: kept,
                    }
                }
            })
            .collect();
        if !revealed {
            return reveal;
        }
        reveal.projection = Arc::new(
            crate::source_projection::project(
                &retained.snapshot,
                &Plan::new(&retained.snapshot, regions),
                &Active::default(),
            )
            .unwrap(),
        );
        reveal
    }

    #[test]
    fn prepare_reveal_and_project_reusing_match_main_oracle_across_fixtures_and_edits() {
        let crlf_doc = concat!(
            "# Heading One\r\n\r\n",
            "Body with **bold**, *italic*, `code`, and $x^2 + y^2$.\r\n\r\n",
            "- [x] task one with **nested** text\r\n",
            "- [ ] task two\r\n\r\n",
            "> Quoted **line**\r\n\r\n",
            "## Heading Two\r\n\r\n",
            "Tail with ~~strike~~ and [[Target|Alias]].\r\n",
        );
        let mut ru_45k = String::with_capacity(48 * 1024);
        for i in 0..260usize {
            ru_45k.push_str(&format!(
                "## Раздел {i:03} с *курсивом* и **жирным**\n\nТекст абзаца {i}: $x^2 + y^2$, `код`, ~~зачеркнуто~~, [[Цель {i}|Ссылка]], -- \"кавычки\"...\n\n- [x] пункт {i}\n- [ ] задача {i}\n\n"
            ));
        }
        let ru_45k = ru_45k.as_str();
        let raw_60k = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/perf/editor/raw-tail-60k.md"
        ));

        for (label, doc) in [
            ("crlf", crlf_doc),
            ("ru-45k", ru_45k),
            ("raw-tail-60k", raw_60k),
        ] {
            let snap = snapshot(1, doc);
            let retained = RetainedPresentation::new(&classify(&snap));
            let len = doc.len();
            let mut offsets: Vec<usize> = (0..=24)
                .map(|k| {
                    let mut p = (len * k) / 24;
                    while p > 0 && !doc.is_char_boundary(p) {
                        p -= 1;
                    }
                    p
                })
                .collect();
            offsets.sort_unstable();
            offsets.dedup();
            for &at in &offsets {
                let mut end = (at + 12).min(len);
                while end > at && !doc.is_char_boundary(end) {
                    end -= 1;
                }
                for active in [
                    Active {
                        selection: Some(at..at),
                        composition: None,
                    },
                    Active {
                        selection: Some(at..end),
                        composition: None,
                    },
                    Active {
                        selection: Some(at..at),
                        composition: (end > at).then_some(at..end),
                    },
                ] {
                    if retained.validate_active(&active).is_err() {
                        continue;
                    }
                    let actual = retained.prepare_reveal(&active).unwrap();
                    let expected = main_oracle_prepare_reveal(&retained, &active);
                    assert_eq!(
                        actual.projection.display(),
                        expected.projection.display(),
                        "{label} @{at}..{end}: display mismatch"
                    );
                    for probe in [0, at, end, len] {
                        assert_eq!(
                            actual.projection.source_to_display(&snap, probe),
                            expected.projection.source_to_display(&snap, probe),
                            "{label} @{at}: source_to_display({probe})"
                        );
                    }
                }
            }
        }
    }
}
