//! A byte-bounded set of exact native layouts, with ASCII-only incremental work.
//! Native word boundaries retain complete ligature/shaping context.
use super::*;

pub(super) const MIN_TEXT: usize = 64 * 1024;
pub(super) const CACHE_MIN_TEXT: usize = 32 * 1024;
const MAX_TEXT: usize = 8 * 1024 * 1024;
pub(super) const MAX_BYTES: usize = 160 * 1024 * 1024;
const MAX_RESHAPE: usize = 64 * 1024;

/// Spare glyph capacity reserved when an edit outgrows an entry, so typing
/// edits the retained layout in place instead of reallocating it.
const GLYPH_SLACK: usize = 16 * 1024;

/// Whether the platform may shape a long line without the font's substitutions
/// although it applies them to a short piece of it. CoreText does (#4364): it
/// draws `->` as two characters in the line, and as one arrow in the piece.
///
/// Measured on macOS 15: complete texts of up to 10,240 characters are
/// substituted, longer ones are not. That limit is not documented, so each line
/// is judged by its own glyphs instead of by a length.
const PLAIN_LONG_LINES: bool = cfg!(any(target_os = "macos", test));

/// What the complete layout of a line says about the font's substitutions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Substitutions {
    /// The line has substituted glyphs, or the platform always applies them.
    Applied,
    /// Every glyph is its character's own, and so far no piece showed whether
    /// that is the text or the platform.
    Unseen,
    /// Every glyph is its character's own although a piece alone is not.
    Skipped,
}

/// The bytes at the start of a plain line that may also be shaped alone.
const SUBSTITUTION_SAMPLE: usize = 2048;

/// Each printable ASCII character's own glyph.
type OwnGlyphs = [Option<GlyphId>; 95];

fn own_glyphs(font: FontId, shaper: &dyn PlatformTextSystem) -> Arc<OwnGlyphs> {
    Arc::new(std::array::from_fn(|at| {
        shaper.glyph_for_char(font, (b' ' + at as u8) as char)
    }))
}

fn own_glyph(own: &OwnGlyphs, byte: u8) -> Option<GlyphId> {
    *own.get(usize::from(byte.checked_sub(b' ')?))?
}

/// Whether `layout` draws each character of `text` with its own glyph.
fn plain(own: &OwnGlyphs, text: &str, layout: &LineLayout) -> bool {
    let mut bytes = text.bytes().enumerate();
    layout.runs.iter().flat_map(|run| &run.glyphs).all(|glyph| {
        bytes
            .next()
            .is_some_and(|(at, byte)| glyph.index == at && own_glyph(own, byte) == Some(glyph.id))
    }) && bytes.next().is_none()
}

#[derive(Clone)]
pub(super) struct LargeLine {
    text: Arc<String>,
    font_size: Pixels,
    font: FontId,
    runs: Arc<[FontRun]>,
    layout: Arc<LineLayout>,
    native: Option<Arc<native_ascii::NativeAscii>>,
    own: Arc<OwnGlyphs>,
    pub(super) substitutions: Substitutions,
    pub(super) incremental: bool,
    pub(super) refused: bool,
    pub(super) bytes: usize,
}

pub(super) fn eligible(text: &str, runs: &[FontRun]) -> bool {
    eligible_shape(text, runs) && printable(text.as_bytes())
}

fn eligible_shape(text: &str, runs: &[FontRun]) -> bool {
    (MIN_TEXT..=MAX_TEXT).contains(&text.len()) && runs.len() == 1 && runs[0].len == text.len()
}

#[cfg(test)]
thread_local! {
    pub(super) static CLASSIFIED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn printable(bytes: &[u8]) -> bool {
    #[cfg(test)]
    CLASSIFIED_BYTES.with(|count| count.set(count.get() + bytes.len()));
    bytes.iter().all(|byte| (b' '..=b'~').contains(byte))
}

/// The bytes an entry accounts for.
fn line_bytes(text: &str, runs: &[FontRun], layout: &LineLayout) -> usize {
    entry_bytes(text, runs, layout)
        + size_of::<LargeLine>()
        + size_of::<LineLayout>()
        + 6 * size_of::<usize>()
}

impl LargeLine {
    pub(super) fn new(
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
        layout: &LineLayout,
        shaper: &dyn PlatformTextSystem,
        previously_refused: bool,
    ) -> Option<Self> {
        let bytes = line_bytes(text, runs, layout);
        if bytes > MAX_BYTES {
            return None;
        }
        let candidate = previously_refused || eligible(text, runs);
        let native = (!previously_refused
            && candidate
            && layout.runs.iter().all(|run| run.font_id == runs[0].font_id))
        .then(|| {
            native_ascii::NativeAscii::prepare(
                text,
                font_size,
                runs[0].font_id,
                layout,
                None,
                shaper,
            )
            .map(Arc::new)
        })
        .flatten();
        let native = native.filter(|data| bytes + data.bytes() <= MAX_BYTES);
        let bytes = bytes + native.as_ref().map_or(0, |data| data.bytes());
        let incremental = native.is_some();
        let (own, substitutions) = if PLAIN_LONG_LINES && incremental {
            let own = own_glyphs(runs[0].font_id, shaper);
            let seen = if plain(&own, text, layout) {
                Substitutions::Unseen
            } else {
                Substitutions::Applied
            };
            (own, seen)
        } else {
            (Arc::new([None; 95]), Substitutions::Applied)
        };
        Some(Self {
            text: Arc::new(text.into()),
            font_size,
            font: runs.first().map_or(FontId(0), |r| r.font_id),
            runs: runs.into(),
            layout: Arc::new(copy_layout(layout)),
            native,
            own,
            substitutions,
            incremental,
            refused: PLAIN_LONG_LINES && candidate && !incremental && text.len() >= 200 * 1024,
            bytes,
        })
    }

    /// Whether `alone`, the shape of `piece` by itself, has substitutions that
    /// the platform does not apply in this line. `old` is what the piece was
    /// before the edit. None when only the complete line can tell.
    fn skips_substitutions(
        &mut self,
        piece: &str,
        alone: &LineLayout,
        old: std::ops::Range<usize>,
        shaper: &dyn PlatformTextSystem,
    ) -> Option<bool> {
        if self.substitutions == Substitutions::Applied || plain(&self.own, piece, alone) {
            return Some(false);
        }
        if self.substitutions == Substitutions::Unseen {
            // The line shows no substitution. If its old piece or its start
            // alone has one, the platform skips them here; otherwise nothing
            // tells yet.
            let ends = &self.native.as_ref()?.boundaries;
            let start = ends.partition_point(|end| *end <= SUBSTITUTION_SAMPLE);
            let start = 0..ends[start.saturating_sub(1)];
            let substituted_alone = |part: std::ops::Range<usize>| {
                let part = &self.text[part];
                let alone = shaper.layout_line(
                    part,
                    self.font_size,
                    &[FontRun {
                        len: part.len(),
                        font_id: self.font,
                    }],
                );
                !plain(&self.own, part, &alone)
            };
            if !substituted_alone(old) && (start.is_empty() || !substituted_alone(start)) {
                return None;
            }
            self.substitutions = Substitutions::Skipped;
        }
        Some(true)
    }

    /// `piece` drawn with each character's own glyph. Its positions are not
    /// set: the edit replays them from the advances.
    fn own_layout(&self, piece: &str) -> Option<LineLayout> {
        let glyphs = piece
            .bytes()
            .enumerate()
            .map(|(index, byte)| {
                Some(ShapedGlyph {
                    id: own_glyph(&self.own, byte)?,
                    position: Default::default(),
                    index,
                    is_emoji: false,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(LineLayout {
            font_size: self.font_size,
            width: Pixels::ZERO,
            ascent: self.layout.ascent,
            descent: self.layout.descent,
            runs: vec![ShapedRun {
                font_id: self.font,
                glyphs: gpui::ShapedGlyphs::from_vec(glyphs),
            }],
            len: piece.len(),
        })
    }

    pub(super) fn matches(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> bool {
        self.font_size == font_size && self.runs.as_ref() == runs && self.text.as_str() == text
    }

    pub(super) fn copy_layout(&self) -> LineLayout {
        super::copy_layout(&self.layout)
    }

    /// Edits this entry in place into the layout of `text`, which keeps
    /// `prefix` and `suffix` bytes of this entry's text. The returned layout
    /// is the only full copy made per keystroke; the retained one is spliced.
    /// None leaves nothing worth keeping: the caller shapes `text` itself.
    pub(super) fn reshape(
        mut self,
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
        (prefix, suffix): (usize, usize),
        shaper: &dyn PlatformTextSystem,
    ) -> Option<(LineLayout, Option<Self>)> {
        if !self.incremental || self.font_size != font_size || self.font != runs[0].font_id {
            return None;
        }
        let native = self.native.as_deref()?;
        let old_len = self.text.len();
        let left_at = native
            .boundaries
            .partition_point(|end| *end <= prefix)
            .saturating_sub(2);
        let left = native.boundaries[left_at];
        let old_end = old_len - suffix;
        let right_at = (native.boundaries.partition_point(|end| *end < old_end) + 1)
            .min(native.boundaries.len() - 1);
        let right = native.boundaries[right_at];
        let new_right = text.len().checked_sub(old_len - right)?;
        let middle = text.get(left..new_right)?;
        if middle.len() > MAX_RESHAPE {
            return None;
        }
        let mut middle_layout = shaper.layout_line(
            middle,
            font_size,
            &[FontRun {
                len: middle.len(),
                font_id: self.font,
            }],
        );
        if middle_layout
            .runs
            .iter()
            .any(|run| run.font_id != self.font)
            || middle_layout.ascent != self.layout.ascent
            || middle_layout.descent != self.layout.descent
        {
            return None;
        }
        let skips = self.skips_substitutions(middle, &middle_layout, left..right, shaper)?;
        // Borrowed, not cloned: the in-place edit below must own it uniquely.
        let native = self.native.as_deref()?;
        let mut middle_native = native_ascii::NativeAscii::prepare(
            middle,
            font_size,
            self.font,
            &middle_layout,
            Some(native),
            shaper,
        )?;
        if skips {
            middle_layout = self.own_layout(middle)?;
            middle_native.add_advances(&middle_layout, font_size, self.font, shaper)?;
        }
        if !native.accepts_piece(&middle_native, &middle_layout) {
            return None;
        }
        let edit = native.plan_edit(
            &self.layout,
            text,
            (prefix, suffix, left_at),
            &middle_native,
            shaper,
            font_size,
            self.font,
        )?;
        Arc::make_mut(&mut self.text)
            .replace_range(prefix..old_end, &text[prefix..text.len() - suffix]);
        debug_assert_eq!(self.text.as_str(), text);
        if Arc::get_mut(&mut self.layout).is_none() {
            // An exact-hit copy is in flight on another thread.
            self.layout = Arc::new(copy_layout(&self.layout));
        }
        let layout = Arc::get_mut(&mut self.layout)?;
        if layout.runs.len() != 1 {
            // Native batches of one font become one run on the first edit.
            let glyphs = layout
                .runs
                .iter()
                .flat_map(|r| r.glyphs.iter().copied())
                .collect();
            layout.runs = vec![ShapedRun {
                font_id: self.font,
                glyphs,
            }];
        }
        let mut glyphs = std::mem::take(&mut layout.runs[0].glyphs).into_vec();
        let from = glyphs.partition_point(|g| g.index < left);
        let to = glyphs.partition_point(|g| g.index < right);
        let inserted: Vec<_> = middle_layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|glyph| ShapedGlyph {
                index: glyph.index + left,
                ..*glyph
            })
            .collect();
        let count = inserted.len();
        let grow = count.saturating_sub(to - from);
        if glyphs.capacity() - glyphs.len() < grow {
            glyphs.reserve_exact(grow + GLYPH_SLACK);
        }
        glyphs.splice(from..to, inserted).for_each(drop);
        layout.runs[0].glyphs = gpui::ShapedGlyphs::from_vec(glyphs);
        layout.len = text.len();
        Arc::make_mut(self.native.as_mut()?).apply_edit(
            edit,
            layout,
            &middle_native,
            native_ascii::GlyphSuffix {
                first: from + count,
                old_start: right,
                new_start: new_right,
            },
        );
        // Every test edit is checked against the complete derivation.
        #[cfg(test)]
        self.native.as_ref()?.assert_matches_full_replay(
            text,
            &self.layout,
            shaper,
            font_size,
            self.font,
        );
        self.runs = runs.into();
        let native_bytes = self.native.as_ref().map_or(0, |data| data.bytes());
        self.bytes = line_bytes(text, runs, &self.layout) + native_bytes;
        let layout = self.copy_layout();
        Some((layout, (self.bytes <= MAX_BYTES).then_some(self)))
    }
}

/// Length of the common prefix, compared a block at a time.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 4096;
    let n = a.len().min(b.len());
    let mut at = 0;
    while at + BLOCK <= n && a[at..at + BLOCK] == b[at..at + BLOCK] {
        at += BLOCK;
    }
    at + a[at..n]
        .iter()
        .zip(&b[at..n])
        .take_while(|(x, y)| x == y)
        .count()
}

/// Length of the common suffix, compared a block at a time.
fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 4096;
    let n = a.len().min(b.len());
    let mut at = 0;
    while at + BLOCK <= n
        && a[a.len() - at - BLOCK..a.len() - at] == b[b.len() - at - BLOCK..b.len() - at]
    {
        at += BLOCK;
    }
    at + a[..a.len() - at]
        .iter()
        .rev()
        .zip(b[..b.len() - at].iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
}

#[derive(Default)]
pub(super) struct LargeLines {
    pub(super) entries: VecDeque<LargeLine>,
    pub(super) bytes: usize,
}
impl LargeLines {
    pub(super) fn exact(
        &mut self,
        text: &str,
        size: Pixels,
        runs: &[FontRun],
    ) -> Option<LargeLine> {
        let at = self
            .entries
            .iter()
            .position(|e| e.matches(text, size, runs))?;
        let entry = self.entries.remove(at)?;
        self.entries.push_back(entry.clone());
        Some(entry)
    }
    /// Removes the retained incremental entry this text is an edit of, with
    /// the unchanged prefix and suffix byte counts.
    pub(super) fn take_candidate(
        &mut self,
        text: &str,
        size: Pixels,
        runs: &[FontRun],
    ) -> Option<(LargeLine, (usize, usize))> {
        if !eligible_shape(text, runs) {
            return None;
        }
        let (at, edit) = self.entries.iter().enumerate().rev().find_map(|(at, e)| {
            if !(e.incremental || e.refused)
                || e.font_size != size
                || runs.len() != 1
                || e.font != runs[0].font_id
                || e.text.len().abs_diff(text.len()) > MAX_RESHAPE
            {
                return None;
            }
            let old = e.text.as_bytes();
            let new = text.as_bytes();
            let prefix = common_prefix(old, new);
            let suffix = common_suffix(&old[prefix..], &new[prefix..]);
            // The retained entry already proved its unchanged bytes printable.
            // Reclassifying a multi-MB row on every key is needless work;
            // only the inserted/replaced bytes can change that contract.
            (old.len().max(new.len()) - prefix - suffix <= MAX_RESHAPE
                && printable(&new[prefix..new.len() - suffix]))
            .then_some((at, (prefix, suffix)))
        })?;
        let entry = self.entries.remove(at)?;
        self.bytes -= entry.bytes;
        Some((entry, edit))
    }
    pub(super) fn retire_incremental_for(&mut self, text: &str) {
        // Retire ASCII edit state on a Unicode transition. Immutable exact
        // entries for other source rows remain valid across cache-hit frames.
        for entry in &mut self.entries {
            if !entry.incremental {
                continue;
            }
            let old = entry.text.as_bytes();
            let new = text.as_bytes();
            let prefix = common_prefix(old, new);
            let suffix = common_suffix(&old[prefix..], &new[prefix..]);
            if old.len().saturating_sub(prefix + suffix) <= MAX_RESHAPE {
                entry.incremental = false;
            }
        }
    }
    pub(super) fn insert(&mut self, entry: Option<LargeLine>) {
        let Some(entry) = entry else {
            return;
        };
        while self.bytes + entry.bytes > MAX_BYTES || self.entries.len() >= 128 {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= old.bytes;
        }
        self.bytes += entry.bytes;
        self.entries.push_back(entry);
    }
}
