#![allow(dead_code)]
//! Generic, immutable presentation of an editor's canonical source.
//!
//! Providers recompose previously classified data; they must not parse in an input
//! handler. The editor owns text, selection, composition and history. A provider
//! owns no mutable editor state. Returning `None` requests exact Source display.
use gpui_base::input::attribution::{Identity as TraceIdentity, Span as TraceSpan};
use std::{
    ops::Range,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

#[path = "source_text.rs"]
mod source_text;
pub use source_text::{take_flattened_bytes, EditDelta, SourceText};

thread_local! {
    static MATERIALIZED_VALUE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
pub(crate) fn record_materialized_value_bytes(bytes: usize) {
    MATERIALIZED_VALUE_BYTES.with(|count| count.set(count.get() + bytes));
}
/// Native value() copies, separate from immutable source snapshot flattening.
/// Explicit block commands check both; recovery snapshots have their own scope.
pub fn take_materialized_value_bytes() -> usize {
    MATERIALIZED_VALUE_BYTES.with(|count| count.replace(0))
        + gpui_base::input::take_materialized_value_bytes()
}

pub fn clip_hit_offset(text: &str, offset: usize, bias: ConcealBias) -> Option<usize> {
    use unicode_segmentation::UnicodeSegmentation as _;
    if offset > text.len() {
        return None;
    }
    if offset > 0
        && text.as_bytes().get(offset - 1) == Some(&b'\r')
        && text.as_bytes().get(offset) == Some(&b'\n')
    {
        return Some(offset - 1);
    }
    let mut previous = 0;
    for boundary in text
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
    {
        if boundary == offset {
            return Some(offset);
        }
        if boundary > offset {
            return Some(match bias {
                ConcealBias::Left => previous,
                ConcealBias::Right => boundary,
            });
        }
        previous = boundary;
    }
    Some(text.len())
}

/// Maximum canonical bytes admitted to native projected layout and anchoring.
pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceByte(pub usize);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectedByte(pub usize);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceUtf16(pub usize);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConcealBias {
    Left,
    Right,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WrapAffinity {
    #[default]
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceStamp {
    pub document: u64,
    pub generation: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutStamp {
    pub source: SourceStamp,
    pub presentation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveSource {
    /// Direction is retained: anchor may be greater than head.
    pub anchor: SourceByte,
    pub head: SourceByte,
    pub composition: Option<Range<SourceByte>>,
    /// An explicit native replacement can differ from the selection.
    pub replacement: Option<Range<SourceByte>>,
    pub affinity: WrapAffinity,
}
impl Default for ActiveSource {
    fn default() -> Self {
        Self {
            anchor: SourceByte(0),
            head: SourceByte(0),
            composition: None,
            replacement: None,
            affinity: WrapAffinity::Start,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SourceSnapshot {
    pub stamp: SourceStamp,
    pub text: SourceText,
}

/// A native click resolved against the current source layout. Consumers must
/// compare the stamp before using the byte offset; delivery may be deferred.
#[derive(Clone, Debug)]
pub struct SourceClick {
    pub stamp: SourceStamp,
    pub offset: SourceByte,
    pub event: gpui::MouseDownEvent,
}

/// Presentation styles over exact source. Runs share their line's font size
/// and row height (see [`LineScale`]); optional color does not alter them.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionStyle {
    pub range: Range<ProjectedByte>,
    pub font_family: Option<String>,
    /// None inherits the editor foreground. Used consistently by layout and paint.
    pub color: Option<gpui::Hsla>,
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
}

/// Theme decoration slots for one composition and where they apply (#3154).
/// Paint-only: none of it changes text, runs or layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectionDecorations {
    pub slots: gpui_base::text::TextDecorations,
    /// Projected lines of H2-H6 headings, sorted: the heading rule goes
    /// under each.
    pub heading_rule_lines: Vec<usize>,
    /// Projected link ranges, sorted, for the link marker.
    pub links: Vec<Range<ProjectedByte>>,
    /// Projected bold ranges painted letter by letter, sorted and disjoint.
    /// The provider gives their styles [`gpui_base::text::gradient_run_color`].
    pub bold: Vec<Range<ProjectedByte>>,
    /// Sorted and disjoint ranges of checked task text, coloured after shaping.
    pub checked_tasks: Vec<Range<ProjectedByte>>,
    /// Projected inline `#tag` ranges, sorted and disjoint, for tag pill paint.
    pub tags: Vec<Range<ProjectedByte>>,
}

/// Source-anchored, revision-bound paint metadata. Never changes text layout.
#[derive(Clone, Debug)]
pub enum MarkerKind {
    Bullet {
        depth: usize,
    },
    Quote {
        depth: usize,
    },
    Rule,
    CodeBlock,
    /// A visible syntax mark whose existing glyphs take a theme colour.
    FormattingMark {
        color: gpui::Hsla,
    },
    /// A task checkbox painted over its `- [ ]` / `- [x]` marker. A plain
    /// click on it is a [`MarkerClick`], not a caret move (S5, #1034).
    Task {
        checked: bool,
    },
}

/// A theme's task check/uncheck animation (#3155), installed by the app as a
/// GPUI global; no global, no animation. It runs only after a click toggles a
/// painted box, never with reduce motion, and only repaints: the box bounces
/// and the checkmark draws in (or out). Frames are requested while it runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TaskCheckAnimation {
    duration: std::time::Duration,
    bounce: f32,
}

impl gpui::Global for TaskCheckAnimation {}

/// One frame of a [`TaskCheckAnimation`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TaskCheckFrame {
    /// Scale of the box around its centre.
    pub(crate) scale: f32,
    /// Share of the checkmark drawn, `0.` none to `1.` whole.
    pub(crate) stroke: f32,
}

impl TaskCheckAnimation {
    /// `bounce` is the peak extra scale of the box: `0.2` = 120 % at the top.
    pub fn new(duration: std::time::Duration, bounce: f32) -> Self {
        Self {
            duration,
            bounce: bounce.max(0.),
        }
    }

    pub fn duration(&self) -> std::time::Duration {
        self.duration
    }

    pub fn bounce(&self) -> f32 {
        self.bounce
    }

    /// The frame `elapsed` after a toggle to `checked`; `None` once it ended.
    pub(crate) fn frame(
        &self,
        elapsed: std::time::Duration,
        checked: bool,
    ) -> Option<TaskCheckFrame> {
        if self.duration.is_zero() || elapsed >= self.duration {
            return None;
        }
        let t = elapsed.as_secs_f32() / self.duration.as_secs_f32();
        // The bounce takes the first 60 %, the stroke eases out over all of it.
        let bounce = (std::f32::consts::PI * (t / 0.6).min(1.)).sin();
        let drawn = 1. - (1. - t).powi(3);
        Some(TaskCheckFrame {
            scale: 1. + self.bounce * bounce,
            stroke: if checked { drawn } else { 1. - drawn },
        })
    }
}

/// A plain left click on a painted widget marker (a task checkbox). The editor
/// consumes the click, so the caret and selection stay where they were. The
/// app decides the edit; compare the stamp before using the range.
#[derive(Clone, Debug)]
pub struct MarkerClick {
    pub stamp: SourceStamp,
    pub range: Range<SourceByte>,
    pub kind: MarkerKind,
}
#[derive(Clone, Debug)]
pub struct ProjectionMarker {
    pub range: Range<SourceByte>,
    pub scope: Range<SourceByte>,
    pub kind: MarkerKind,
}

/// A projected line drawn at a multiple of the editor font size (headings).
/// Each of its rows is the editor line height times the same scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineScale {
    /// Line index in the projected text.
    pub line: usize,
    pub scale: f32,
    /// Projected bytes at the start of the line drawn in the left margin, so
    /// the text after them stays where it is when they are concealed: a
    /// revealed heading marker. 0 for none.
    pub hang: usize,
}

/// The largest line scale honoured; larger requests are clamped.
pub const MAX_LINE_SCALE: f32 = 4.;

/// The font scale of projected `line`: 1 unless listed, clamped to
/// `1..=MAX_LINE_SCALE` so a bad provider cannot collapse or explode rows.
pub fn line_scale(scales: &[LineScale], line: usize) -> f32 {
    match scales.binary_search_by_key(&line, |s| s.line) {
        Ok(ix) if scales[ix].scale.is_finite() => scales[ix].scale.clamp(1., MAX_LINE_SCALE),
        _ => 1.,
    }
}

/// A run of projected lines drawn as one element instead of their text (a
/// table, S7a #936). The editor measures the element at the text width and
/// spreads its height over the block's rows; caret, hit-testing and scrolling
/// follow those rows. A provider lists only blocks rendered in this
/// composition: one holding the caret or selection is left out, so its source
/// shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionBlock {
    /// Projected lines, end exclusive.
    pub lines: Range<usize>,
    /// The block's exact source.
    pub source: Range<SourceByte>,
    /// Stable identity of the block's content, for the element and height
    /// caches (e.g. a hash of its source bytes).
    pub key: u64,
}

/// Builds the element drawn for a rendered block at the given text width.
/// Where a press on a rendered block lands in the source: a block's element
/// records it while handling the press, before the editor does (#1067).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockPress {
    /// The press's window position, to match it to the editor's press.
    pub position: gpui::Point<gpui::Pixels>,
    pub offset: SourceByte,
}

/// Shared between the editor and the block elements it hosts; see
/// `InputState::block_press_slot`.
pub type BlockPressSlot = std::sync::Arc<std::sync::Mutex<Option<BlockPress>>>;

pub type BlockRenderer = std::rc::Rc<
    dyn Fn(
        &ProjectionBlock,
        &str,
        gpui::Pixels,
        &mut gpui::Window,
        &mut gpui::App,
    ) -> gpui::AnyElement,
>;

/// The hanging prefix of projected `line`, in bytes.
pub fn line_hang(scales: &[LineScale], line: usize) -> usize {
    scales
        .binary_search_by_key(&line, |s| s.line)
        .map_or(0, |ix| scales[ix].hang)
}

/// A projected line whose soft-wrapped continuation rows start under the
/// first byte after `prefix`: a list, task or quote prefix forms a gutter,
/// and wrapped rows of the item align with its text (#1641). The prefix must
/// not be concealed by a reveal, so entering or leaving the line keeps the
/// rows where they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineIndent {
    /// Line index in the projected text.
    pub line: usize,
    /// Projected bytes at the start of the line before its text.
    pub prefix: usize,
}

/// The continuation indent prefix of projected `line`, in bytes; 0 for none.
pub fn line_indent(indents: &[LineIndent], line: usize) -> usize {
    indents
        .binary_search_by_key(&line, |i| i.line)
        .map_or(0, |ix| indents[ix].prefix)
}

pub trait SourceProjection: Send + Sync {
    fn markers(&self) -> &[ProjectionMarker] {
        &[]
    }
    /// Lines drawn larger than the editor font, sorted by line without
    /// duplicates. Layout, wrapping, paint and hit-testing all honour them.
    fn line_scales(&self) -> &[LineScale] {
        &[]
    }
    /// Lines whose wrapped rows hang under their text, sorted by line without
    /// duplicates. Wrapping, paint and hit-testing all honour them.
    fn line_indents(&self) -> &[LineIndent] {
        &[]
    }
    /// Blocks rendered as elements, sorted by line, not overlapping.
    fn blocks(&self) -> &[ProjectionBlock] {
        &[]
    }
    /// Immutable reveal decision used to compose this projection. Providers that
    /// do not expose a policy retain raw marker foreground by default.
    fn marker_scope_is_raw(&self, _scope: &Range<SourceByte>) -> bool {
        true
    }

    /// Query the immutable source boundary index used to validate this mapping.
    /// Some(false) rejects a split grapheme; None requests canonical segmentation.
    /// Reuse requires the exact document, generation AND authored bytes. Reveal,
    /// selection and row geometry must still be checked against the current pin.
    fn source_boundary(&self, _current: &SourceSnapshot, _offset: SourceByte) -> Option<bool> {
        None
    }

    fn source(&self) -> &SourceSnapshot;
    fn text(&self) -> &str;
    /// Persistent display and its exact edit receipt. Legacy providers may keep
    /// the contiguous interface; the input never discovers edits for Rope ones.
    fn display_rope(&self) -> Option<&ropey::Rope> {
        None
    }
    fn display_revision(&self) -> Option<u64> {
        None
    }
    fn display_edit(&self, _previous: u64) -> Option<EditDelta> {
        None
    }
    fn text_rope(&self) -> ropey::Rope {
        self.display_rope()
            .cloned()
            .unwrap_or_else(|| ropey::Rope::from(self.text()))
    }
    fn clip_hit(&self, offset: usize, bias: ConcealBias) -> Option<usize> {
        if let Some(rope) = self.display_rope() {
            use gpui_base::input::RopeExt as _;
            if offset > rope.len() {
                return None;
            }
            let row = rope.offset_to_point(offset).row;
            let start = rope.line_start_offset(row);
            let end = (rope.line_end_offset(row) + 1).min(rope.len());
            let line = rope.slice(start..end).to_string();
            return clip_hit_offset(&line, offset - start, bias).map(|at| start + at);
        }
        clip_hit_offset(self.text(), offset, bias)
    }
    fn styles(&self) -> &[ProjectionStyle];
    /// Theme decorations of this composition; None draws none.
    fn decorations(&self) -> Option<&ProjectionDecorations> {
        None
    }
    fn to_projected(&self, source: SourceByte, bias: ConcealBias) -> Option<ProjectedByte>;
    fn to_source(&self, projected: ProjectedByte, bias: ConcealBias) -> Option<SourceByte>;
}

pub trait ProjectionProvider: Send + Sync {
    /// Only compose immutable, already classified ranges with current native
    /// active state. A stale classification or unrepresentable IME range returns
    /// None, keeping exact Source editable. Never round an IME replacement.
    fn compose(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceMutationReason {
    Edit,
    Preedit,
    Silent,
    Reset,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceMutation {
    pub stamp: SourceStamp,
    pub reason: SourceMutationReason,
}

/// One hit resolved against one displayed layout. Reveal/reflow may consume this
/// source target, but must never re-hit-test its original pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedSourceHit {
    pub source: SourceByte,
    pub bias: ConcealBias,
    pub affinity: WrapAffinity,
    pub stamp: LayoutStamp,
}

#[derive(Clone)]
pub struct PinnedProjection {
    pub stamp: LayoutStamp,
    pub projection: Arc<dyn SourceProjection>,
}
impl PinnedProjection {
    /// Paint-only policy bound to the projection that produced these visual rows.
    /// Pass the same prepaint's layout stamp, source and safety ranges. The live
    /// ranges may force raw foreground, but never recompose the pinned hit map.
    /// Missing/stale geometry must use original foreground without replacements.
    pub fn marker_scope_is_raw(
        &self,
        layout: LayoutStamp,
        current: &SourceSnapshot,
        scope: &Range<SourceByte>,
        safety: &ActiveSource,
    ) -> bool {
        let source = self.projection.source();
        if self.stamp != layout
            || layout.source != current.stamp
            || source.stamp != current.stamp
            || source.text != current.text
        {
            return true;
        }
        let valid = |range: &Range<SourceByte>| {
            range.start.0 <= range.end.0
                && self
                    .projection
                    .to_projected(range.start, ConcealBias::Left)
                    .is_some()
                && self
                    .projection
                    .to_projected(range.end, ConcealBias::Right)
                    .is_some()
        };
        if !valid(scope) {
            return true;
        }
        let selection = SourceByte(safety.anchor.0.min(safety.head.0))
            ..SourceByte(safety.anchor.0.max(safety.head.0));
        for range in [
            Some(&selection),
            safety.composition.as_ref(),
            safety.replacement.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !valid(range)
                || if range.start == range.end {
                    scope.start.0 <= range.start.0 && range.start.0 <= scope.end.0
                } else {
                    range.start.0 < scope.end.0 && scope.start.0 < range.end.0
                }
            {
                return true;
            }
        }
        self.projection.marker_scope_is_raw(scope)
    }

    /// Presentation changes alone do not invalidate the old *displayed* hit
    /// map. Source changes do: callers must defer instead of guessing an offset.
    pub fn resolve_hit(
        &self,
        current: SourceStamp,
        offset: ProjectedByte,
        bias: ConcealBias,
        affinity: WrapAffinity,
    ) -> Option<ResolvedSourceHit> {
        if self.stamp.source != current {
            return None;
        }
        Some(ResolvedSourceHit {
            source: self.projection.to_source(offset, bias)?,
            bias,
            affinity,
            stamp: self.stamp,
        })
    }
}

/// Authority bookkeeping shared by native input paths, never by undo history.
/// Advancing either epoch has no transaction or source Change side effects.
pub(crate) struct ProjectionSession {
    pub(crate) source_text: Option<SourceText>,
    pub(crate) enabled: bool,
    pub(crate) active_projection: bool,
    pub(crate) stamp: LayoutStamp,
    pub(crate) active: ActiveSource,
    pub(crate) provider: Option<Arc<dyn ProjectionProvider>>,
    pub(crate) current: Option<Arc<dyn SourceProjection>>,
}
impl Default for ProjectionSession {
    fn default() -> Self {
        static NEXT_DOCUMENT: AtomicU64 = AtomicU64::new(1);
        Self {
            source_text: Some(SourceText::from_rope(ropey::Rope::new())),
            enabled: false,
            active_projection: false,
            stamp: LayoutStamp {
                source: SourceStamp {
                    document: NEXT_DOCUMENT.fetch_add(1, Ordering::Relaxed),
                    generation: 0,
                },
                presentation: 0,
            },
            active: ActiveSource::default(),
            provider: None,
            current: None,
        }
    }
}
impl ProjectionSession {
    pub(crate) fn mutation(&mut self, reason: SourceMutationReason) -> SourceMutation {
        self.stamp.source.generation = self
            .stamp
            .source
            .generation
            .checked_add(1)
            .expect("editor source generation exhausted");
        self.presentation_changed();
        SourceMutation {
            stamp: self.stamp.source,
            reason,
        }
    }
    pub(crate) fn presentation_changed(&mut self) {
        self.stamp.presentation = self
            .stamp
            .presentation
            .checked_add(1)
            .expect("editor presentation epoch exhausted");
        self.current = None;
    }
    pub(crate) fn set_active(&mut self, active: ActiveSource) {
        if self.active != active {
            self.active = active;
            self.presentation_changed();
        }
    }
    #[cfg(test)]
    pub(crate) fn compose(&mut self, source: Arc<str>) {
        self.compose_text(source.into());
    }
    pub(crate) fn compose_rope(&mut self, rope: &ropey::Rope) {
        let text = self
            .source_text
            .get_or_insert_with(|| SourceText::from_rope(rope.clone()))
            .clone();
        self.compose_text(text);
    }
    fn compose_text(&mut self, source: SourceText) {
        let mut trace = TraceSpan::new(
            "provider_compose",
            TraceIdentity::new(
                self.stamp.source.document,
                self.stamp.source.generation,
                self.stamp.presentation,
                self.current.is_some(),
            ),
        );
        trace.counts([
            self.active.anchor.0 as u64,
            self.active.head.0 as u64,
            self.active.composition.is_some() as u64,
            self.active.replacement.is_some() as u64,
        ]);
        self.current = None;
        self.active_projection = false;
        let Some(provider) = &self.provider else {
            trace.outcome("no_provider");
            return;
        };
        let snapshot = SourceSnapshot {
            stamp: self.stamp.source,
            text: source,
        };
        let Some(projection) = provider.compose(&snapshot, &self.active) else {
            trace.outcome("provider_rejected");
            return;
        };
        // A provider cannot publish a mapping for a different document or bytes.
        if projection.source().stamp != snapshot.stamp || projection.source().text != snapshot.text
        {
            trace.outcome("source_mismatch");
            return;
        }
        trace.outcome("accepted");
        self.current = Some(projection);
        self.active_projection = true;
        trace.current(TraceIdentity::new(
            self.stamp.source.document,
            self.stamp.source.generation,
            self.stamp.presentation,
            true,
        ));
    }
    pub(crate) fn pin(&self) -> Option<PinnedProjection> {
        Some(PinnedProjection {
            stamp: self.stamp,
            projection: self.current.clone()?,
        })
    }
}

/// Validated native bridge. Out-of-range positions and the middle of a UTF-16
/// surrogate pair are rejected; valid scalar positions inside a grapheme remain
/// exact and may require Source presentation. No display coordinates are used.
pub fn source_utf16_to_byte(text: &str, offset: SourceUtf16) -> Option<SourceByte> {
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 == offset.0 {
            return Some(SourceByte(byte));
        }
        utf16 += ch.len_utf16();
        if utf16 > offset.0 {
            return None;
        }
    }
    (utf16 == offset.0).then_some(SourceByte(text.len()))
}
pub fn source_byte_to_utf16(text: &str, offset: SourceByte) -> Option<SourceUtf16> {
    Some(SourceUtf16(text.get(..offset.0)?.encode_utf16().count()))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Identity(SourceSnapshot);
    impl SourceProjection for Identity {
        fn source(&self) -> &SourceSnapshot {
            &self.0
        }
        fn text(&self) -> &str {
            &self.0.text
        }
        fn styles(&self) -> &[ProjectionStyle] {
            &[]
        }
        fn to_projected(&self, p: SourceByte, _: ConcealBias) -> Option<ProjectedByte> {
            self.text()
                .is_char_boundary(p.0)
                .then_some(ProjectedByte(p.0))
        }
        fn to_source(&self, p: ProjectedByte, _: ConcealBias) -> Option<SourceByte> {
            self.text().is_char_boundary(p.0).then_some(SourceByte(p.0))
        }
    }
    struct Provider;
    impl ProjectionProvider for Provider {
        fn compose(
            &self,
            s: &SourceSnapshot,
            _: &ActiveSource,
        ) -> Option<Arc<dyn SourceProjection>> {
            Some(Arc::new(Identity(s.clone())))
        }
    }
    #[test]
    fn displayed_hit_survives_reveal_but_never_source_aba() {
        let mut s = ProjectionSession {
            provider: Some(Arc::new(Provider)),
            ..ProjectionSession::default()
        };
        s.compose(Arc::from("**a**"));
        let displayed = s.pin().unwrap();
        s.set_active(ActiveSource {
            head: SourceByte(3),
            ..ActiveSource::default()
        });
        assert!(displayed
            .resolve_hit(
                s.stamp.source,
                ProjectedByte(3),
                ConcealBias::Right,
                WrapAffinity::End
            )
            .is_some());
        s.mutation(SourceMutationReason::Edit);
        s.compose(Arc::from("**b**"));
        s.mutation(SourceMutationReason::Silent);
        s.compose(Arc::from("**a**"));
        assert!(displayed
            .resolve_hit(
                s.stamp.source,
                ProjectedByte(3),
                ConcealBias::Right,
                WrapAffinity::End
            )
            .is_none());
    }
    #[test]
    fn exact_native_bridge_preserves_subgrapheme_preedit() {
        let text = "a\u{301}👩\u{200d}💻\r\n";
        assert_eq!(
            source_utf16_to_byte(text, SourceUtf16(1)),
            Some(SourceByte(1))
        );
        assert_eq!(source_utf16_to_byte(text, SourceUtf16(3)), None);
        for (byte, _) in text
            .char_indices()
            .chain(std::iter::once((text.len(), '\0')))
        {
            let native = source_byte_to_utf16(text, SourceByte(byte)).unwrap();
            assert_eq!(source_utf16_to_byte(text, native), Some(SourceByte(byte)));
        }
        assert_eq!(source_byte_to_utf16(text, SourceByte(2)), None);
        assert_eq!(source_utf16_to_byte(text, SourceUtf16(999)), None);
    }
}
