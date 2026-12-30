//! Shaped lines kept longer than GPUI keeps them (#1312).
//!
//! GPUI keeps a shaped line only for the frame after the one that used it. A
//! large note lays a block out once when the list measures it below the
//! viewport and again a few frames later when it scrolls in, so the same
//! lines went to the platform shaper twice. This text system sits in front of
//! the shaper and answers a repeated `layout_line` with a copy of the layout
//! the shaper returned the first time.
//!
//! The key is everything `layout_line` receives: the text, the font size and
//! the runs (byte length and `FontId`). A `FontId` already names the family,
//! features, fallbacks, weight and style it was resolved from, and GPUI's own
//! line cache keys on the same three things. Wrapping and scale do not reach
//! the shaper: GPUI wraps a shaped line itself, DirectWrite lays out at a
//! fixed one pixel per DIP with an identity transform, and CoreText and
//! cosmic-text take only the font size. Even so, the cache is emptied when
//! fonts are loaded, when the theme changes, and when a window's scale factor
//! changes.
//!
//! Memory has a hard cap in bytes; the least recently used lines go first.
//! Nothing runs between calls: no timers, no idle work.

use super::text_diagnostics::{self, Work};
use anyhow::Result;
use gpui::{
    DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, Hsla, LineLayout, Pixels,
    PlatformTextSystem, RenderGlyphParams, ShapedGlyph, ShapedRun, Size, TextRenderingMode,
};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, Hash, Hasher, RandomState},
    sync::{Arc, Mutex, OnceLock},
};

/// The cap on the bytes the cached lines take. A long line of 200 glyphs is
/// about 7 KB, so this holds well over a thousand of them; a flick needs a
/// few dozen kept between the list measuring a block and showing it.
pub const SHAPED_LINES_MAX_BYTES: usize = 8 * 1024 * 1024;

/// A line larger than this share of the cap is shaped every time and never
/// stored, so one huge line cannot empty the cache.
const LARGEST_LINE_SHARE: usize = 8;

#[path = "shaped_line_cache/large.rs"]
mod large;
#[path = "shaped_line_cache/native_ascii.rs"]
mod native_ascii;

static INSTALLED: OnceLock<Arc<ShapedLineCache>> = OnceLock::new();

pub struct ShapedLineCache {
    shaper: Arc<dyn PlatformTextSystem>,
    hasher: RandomState,
    lines: Mutex<Lines>,
    large: Mutex<large::LargeLines>,
    #[cfg(test)]
    full_large_shapes: std::sync::atomic::AtomicUsize,
}

#[derive(Default)]
struct Lines {
    entries: HashMap<u64, Entry>,
    /// Use order, oldest first: (key hash, stamp). An item whose stamp is no
    /// longer its entry's stamp is stale and skipped.
    order: VecDeque<(u64, u64)>,
    bytes: usize,
    stamp: u64,
    max_bytes: usize,
    #[cfg(test)]
    hits: usize,
}

struct Entry {
    text: Box<str>,
    font_size: Pixels,
    runs: Box<[FontRun]>,
    layout: LineLayout,
    bytes: usize,
    stamp: u64,
}

impl ShapedLineCache {
    /// The application's cache over `shaper`, kept so it can be emptied when
    /// the theme or a window's scale factor changes.
    pub fn install(shaper: Arc<dyn PlatformTextSystem>) -> Arc<dyn PlatformTextSystem> {
        let cache = Arc::new(Self::new(shaper, SHAPED_LINES_MAX_BYTES));
        // Only the first application installs; another one (tests) still works.
        let _ = INSTALLED.set(cache.clone());
        cache
    }

    pub fn new(shaper: Arc<dyn PlatformTextSystem>, max_bytes: usize) -> Self {
        Self {
            shaper,
            hasher: RandomState::new(),
            large: Mutex::new(Default::default()),
            #[cfg(test)]
            full_large_shapes: Default::default(),
            lines: Mutex::new(Lines {
                max_bytes,
                ..Lines::default()
            }),
        }
    }

    /// Empty the application's cache.
    pub fn clear_installed() {
        if let Some(cache) = INSTALLED.get() {
            cache.clear();
        }
    }

    /// Empty the application's cache when this window's scale factor is not
    /// the one it last drew at. Per window, so two windows on displays with
    /// different scales do not empty it on every frame.
    pub fn note_scale_factor(window: &gpui::Window, cx: &gpui::App) {
        static SCALES: Mutex<Vec<(gpui::AnyWindowHandle, f32)>> = Mutex::new(Vec::new());
        let handle = window.window_handle();
        let scale = window.scale_factor();
        let mut scales = SCALES.lock().unwrap_or_else(|e| e.into_inner());
        match scales.iter_mut().find(|(seen, _)| *seen == handle) {
            Some((_, seen)) if *seen == scale => {}
            Some((_, seen)) => {
                *seen = scale;
                drop(scales);
                Self::clear_installed();
            }
            None => {
                // A new window: forget the ones that closed, so the list is
                // as long as the open windows.
                let open = cx.windows();
                scales.retain(|(seen, _)| open.contains(seen));
                scales.push((handle, scale));
            }
        }
    }

    pub fn clear(&self) {
        let mut lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        lines.entries.clear();
        lines.order.clear();
        lines.bytes = 0;
        drop(lines);
        let retired = std::mem::take(&mut *self.large.lock().unwrap_or_else(|e| e.into_inner()));
        drop(retired);
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.lines.lock().unwrap().bytes
    }

    #[cfg(test)]
    pub fn hits(&self) -> usize {
        self.lines.lock().unwrap().hits
    }

    fn key_hash(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> u64 {
        let mut hasher = self.hasher.build_hasher();
        text.hash(&mut hasher);
        f32::from(font_size).to_bits().hash(&mut hasher);
        runs.hash(&mut hasher);
        hasher.finish()
    }
}

impl Lines {
    fn get(
        &mut self,
        hash: u64,
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
    ) -> Option<LineLayout> {
        let entry = self.entries.get_mut(&hash)?;
        if &*entry.text != text || entry.font_size != font_size || &*entry.runs != runs {
            return None;
        }
        self.stamp += 1;
        entry.stamp = self.stamp;
        self.order.push_back((hash, self.stamp));
        #[cfg(test)]
        {
            self.hits += 1;
        }
        let layout = copy_layout(&entry.layout);
        self.compact_order();
        Some(layout)
    }

    fn insert(
        &mut self,
        hash: u64,
        text: &str,
        font_size: Pixels,
        runs: &[FontRun],
        layout: LineLayout,
    ) {
        let bytes = entry_bytes(text, runs, &layout);
        if bytes > self.max_bytes / LARGEST_LINE_SHARE {
            return;
        }
        self.stamp += 1;
        let entry = Entry {
            text: text.into(),
            font_size,
            runs: runs.into(),
            layout,
            bytes,
            stamp: self.stamp,
        };
        // A different line with the same hash is replaced.
        if let Some(old) = self.entries.insert(hash, entry) {
            self.bytes -= old.bytes;
        }
        self.bytes += bytes;
        self.order.push_back((hash, self.stamp));
        while self.bytes > self.max_bytes {
            let Some((hash, stamp)) = self.order.pop_front() else {
                break;
            };
            if self.entries.get(&hash).is_some_and(|e| e.stamp == stamp) {
                let old = self.entries.remove(&hash).expect("entry checked above");
                self.bytes -= old.bytes;
            }
        }
        self.compact_order();
    }

    /// Hits push a new use and leave the old one stale; drop stale uses once
    /// they outnumber the entries, so the queue stays bounded too.
    fn compact_order(&mut self) {
        if self.order.len() > 2 * self.entries.len() + 64 {
            let entries = &self.entries;
            self.order
                .retain(|(hash, stamp)| entries.get(hash).is_some_and(|e| e.stamp == *stamp));
        }
    }
}

fn copy_layout(layout: &LineLayout) -> LineLayout {
    LineLayout {
        font_size: layout.font_size,
        width: layout.width,
        ascent: layout.ascent,
        descent: layout.descent,
        runs: layout.runs.clone(),
        len: layout.len,
    }
}

/// What an entry holds, with its place in the map and the use order.
fn entry_bytes(text: &str, runs: &[FontRun], layout: &LineLayout) -> usize {
    let glyphs: usize = layout.runs.iter().map(|run| run.glyphs.len()).sum();
    size_of::<Entry>()
        + size_of::<u64>()
        + 2 * size_of::<(u64, u64)>()
        + text.len()
        + size_of_val(runs)
        + layout.runs.len() * size_of::<ShapedRun>()
        + glyphs * size_of::<ShapedGlyph>()
}

impl PlatformTextSystem for ShapedLineCache {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let _timing = text_diagnostics::time(Work::FontLookup);
        let result = self.shaper.add_fonts(fonts);
        // New fonts can change what an existing run falls back to.
        self.clear();
        result
    }
    fn all_font_names(&self) -> Vec<String> {
        let _timing = text_diagnostics::time(Work::FontLookup);
        self.shaper.all_font_names()
    }
    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        let _timing = text_diagnostics::time(Work::FontLookup);
        self.shaper.font_id(descriptor)
    }
    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        let _timing = text_diagnostics::time(Work::FontLookup);
        self.shaper.prewarm_fonts(font_ids)
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let _timing = text_diagnostics::time(Work::FontMetrics);
        self.shaper.font_metrics(font_id)
    }
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<gpui::Bounds<f32>> {
        let _timing = text_diagnostics::time(Work::FontMetrics);
        self.shaper.typographic_bounds(font_id, glyph_id)
    }
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let _timing = text_diagnostics::time(Work::FontMetrics);
        self.shaper.advance(font_id, glyph_id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let _timing = text_diagnostics::time(Work::GlyphLookup);
        self.shaper.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> Result<gpui::Bounds<DevicePixels>> {
        let _timing = text_diagnostics::time(Work::GlyphRaster);
        self.shaper.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: gpui::Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        let _timing = text_diagnostics::time(Work::GlyphRaster);
        let _bitmap_timing = text_diagnostics::time(Work::GlyphBitmap);
        self.shaper.rasterize_glyph(params, raster_bounds)
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let _timing = text_diagnostics::time(Work::LineLayout);
        if text.len() >= large::CACHE_MIN_TEXT {
            let mut lines = self.large.lock().unwrap_or_else(|e| e.into_inner());
            if !text.is_ascii() {
                lines.retire_incremental_for(text);
            }
            if let Some(exact) = lines.exact(text, font_size, runs) {
                drop(lines);
                return exact.copy_layout();
            }
            let previous = lines.take_candidate(text, font_size, runs);
            drop(lines);
            let refused = previous.as_ref().is_some_and(|(line, _)| line.refused);
            let reshaped = previous.and_then(|(previous, edit)| {
                previous.reshape(text, font_size, runs, edit, self.shaper.as_ref())
            });
            let (layout, next) = match reshaped {
                Some(reshaped) => reshaped,
                None => {
                    #[cfg(test)]
                    self.full_large_shapes
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let layout = {
                        let _timing = text_diagnostics::time(Work::PlatformShape);
                        self.shaper.layout_line(text, font_size, runs)
                    };
                    let next = large::LargeLine::new(
                        text,
                        font_size,
                        runs,
                        &layout,
                        self.shaper.as_ref(),
                        refused,
                    );
                    (layout, next)
                }
            };
            self.large
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(next);
            return layout;
        }
        let hash = self.key_hash(text, font_size, runs);
        let cached = self
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(hash, text, font_size, runs);
        if let Some(layout) = cached {
            return layout;
        }
        // Shape without the lock: another thread may shape meanwhile.
        let layout = {
            let _timing = text_diagnostics::time(Work::PlatformShape);
            self.shaper.layout_line(text, font_size, runs)
        };
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).insert(
            hash,
            text,
            font_size,
            runs,
            copy_layout(&layout),
        );
        layout
    }
    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.shaper.recommended_rendering_mode(font_id, font_size)
    }
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.shaper.glyph_dilation_for_color(color)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{px, FontFeatures, FontStyle, FontWeight};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(target_os = "macos")]
    static MAC_TEST_SHAPER: std::sync::OnceLock<Arc<dyn PlatformTextSystem>> =
        std::sync::OnceLock::new();

    // libtest runs even serial tests on worker threads. MacPlatform requires
    // the process main thread, whereas its PlatformTextSystem is Send + Sync.
    // Use the same Mach-O initializer section as ctor; no platform/window or
    // thread-affine Rc escapes the initializer, only the native text Arc.
    #[cfg(target_os = "macos")]
    #[used]
    #[unsafe(link_section = "__DATA,__mod_init_func,mod_init_funcs")]
    static INITIALIZE_MAC_TEST_SHAPER: extern "C" fn() = {
        extern "C" fn initialize() {
            // SAFETY: pthread_main_np only reads the calling thread's identity.
            if unsafe { libc::pthread_main_np() } == 1 {
                let platform = gpui_platform::current_platform(true);
                let _ = MAC_TEST_SHAPER.set(platform.text_system());
            }
        }
        initialize
    };

    /// The platform shaper the application uses (with the platform repairs).
    pub(crate) fn platform_shaper() -> Arc<dyn PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        let native = MAC_TEST_SHAPER
            .get()
            .expect("native Mac text system must be initialized on the process main thread")
            .clone();
        // Windows headless platforms use NoopTextSystem. Create DirectWrite
        // instead, keeping the platform alive through font registration below.
        #[cfg(windows)]
        let platform = gpui_platform::current_platform(false);
        #[cfg(not(any(target_os = "macos", windows)))]
        let platform = gpui_platform::current_platform(true);
        #[cfg(not(target_os = "macos"))]
        let native = platform.text_system();
        let shaper = super::super::text_platform::shaper(native);
        // The bundled fonts the reader uses (brand::load_fonts); scripts they
        // lack fall back to the system fonts, as in the application.
        shaper
            .add_fonts(vec![
                Cow::Borrowed(include_bytes!(
                    "../../../okilum-shell/assets/brand/fonts/noto-sans-400.ttf"
                )),
                Cow::Borrowed(include_bytes!(
                    "../../../okilum-shell/assets/brand/fonts/noto-sans-700.ttf"
                )),
                Cow::Borrowed(include_bytes!(
                    "../../../okilum-shell/assets/brand/fonts/cascadia-code-400.ttf"
                )),
            ])
            .unwrap();
        shaper
    }

    #[test]
    fn edit2803_native_shaper_fixture_uses_real_glyphs_and_main_thread_initialization() {
        let shaper = platform_shaper();
        #[cfg(target_os = "macos")]
        assert!(
            Arc::strong_count(MAC_TEST_SHAPER.get().unwrap()) >= 2,
            "platform_shaper must wrap the main-thread-initialized Mac text system"
        );
        let mono = shaper.font_id(&gpui::font("Cascadia Code")).unwrap();
        let a = shaper.glyph_for_char(mono, 'a').unwrap();
        let b = shaper.glyph_for_char(mono, 'b').unwrap();
        assert_ne!(
            a, b,
            "the fixture must use real font glyphs, not NoopTextSystem"
        );
    }

    // Native backends may split adjacent glyphs of one font into several
    // nonempty batches. Rendering and caret APIs consume their ordered glyphs
    // and per-glyph font identity, not those batch boundaries. Empty batches
    // retain the original strict contract: the painter observes their position.
    fn same_native_geometry(a: &LineLayout, b: &LineLayout) -> bool {
        if a.runs
            .iter()
            .chain(&b.runs)
            .any(|run| run.glyphs.is_empty())
        {
            return native_ascii::exact_geometry(a, b);
        }
        a.font_size == b.font_size
            && a.width == b.width
            && a.ascent == b.ascent
            && a.descent == b.descent
            && a.len == b.len
            && a.runs
                .iter()
                .flat_map(|run| {
                    run.glyphs.iter().map(move |glyph| {
                        (
                            run.font_id,
                            glyph.id,
                            glyph.index,
                            glyph.position,
                            glyph.is_emoji,
                        )
                    })
                })
                .eq(b.runs.iter().flat_map(|run| {
                    run.glyphs.iter().map(move |glyph| {
                        (
                            run.font_id,
                            glyph.id,
                            glyph.index,
                            glyph.position,
                            glyph.is_emoji,
                        )
                    })
                }))
    }

    fn native_geometry_batches() -> (LineLayout, LineLayout) {
        let glyphs = (0..14)
            .map(|i| ShapedGlyph {
                id: gpui::GlyphId(100 + i as u32),
                index: i,
                position: gpui::point(px(i as f32 * 10.), px(2.)),
                is_emoji: false,
            })
            .collect();
        let one = LineLayout {
            font_size: px(16.),
            width: px(140.),
            ascent: px(12.),
            descent: px(4.),
            len: 14,
            runs: vec![ShapedRun {
                font_id: FontId(3),
                glyphs,
            }],
        };
        let mut seven = copy_layout(&one);
        seven.runs = one.runs[0]
            .glyphs
            .chunks(2)
            .map(|glyphs| ShapedRun {
                font_id: FontId(3),
                glyphs: gpui::ShapedGlyphs::from_vec(glyphs.to_vec()),
            })
            .collect();
        (one, seven)
    }

    #[test]
    fn edit2803_bulk_glyph_copy_preserves_geometry_and_independent_storage() {
        fn bulk_copy<T: Copy>(values: &[T]) -> Vec<T> {
            values.to_vec()
        }
        let (one, seven) = native_geometry_batches();
        for source in [one, seven] {
            let original = copy_layout(&source);
            let mut copied = copy_layout(&source);
            for (to, from) in copied.runs.iter_mut().zip(&source.runs) {
                to.glyphs = gpui::ShapedGlyphs::from_vec(bulk_copy(&from.glyphs));
                assert_ne!(to.glyphs.as_ptr(), from.glyphs.as_ptr());
            }
            assert!(native_ascii::exact_geometry(&copied, &source));
            let mut first = std::mem::take(&mut copied.runs[0].glyphs).into_vec();
            first[0].position.x += px(1.);
            first[0].index += 1;
            copied.runs[0].glyphs = gpui::ShapedGlyphs::from_vec(first);
            assert!(!native_ascii::exact_geometry(&copied, &source));
            assert!(native_ascii::exact_geometry(&source, &original));
        }
    }

    #[test]
    fn edit2803_native_geometry_accepts_same_font_run_batches() {
        let (one, seven) = native_geometry_batches();
        assert_eq!((one.runs.len(), seven.runs.len()), (1, 7));
        assert!(
            !native_ascii::exact_geometry(&one, &seven),
            "negative control: the old predicate rejects equivalent native batching"
        );
        assert!(
            same_native_geometry(&one, &seven),
            "same-font native batching preserves exact geometry"
        );
        assert!(same_native_geometry(&seven, &one));
        for index in 0..=one.len {
            assert_eq!(one.x_for_index(index), seven.x_for_index(index));
            assert_eq!(one.font_id_for_index(index), seven.font_id_for_index(index));
            let (a, b) = one.split_at(index);
            let (c, d) = seven.split_at(index);
            assert!(same_native_geometry(&a, &c));
            assert!(same_native_geometry(&b, &d));
        }
        for x in -1..=141 {
            assert_eq!(
                one.index_for_x(px(x as f32)),
                seven.index_for_x(px(x as f32))
            );
            assert_eq!(
                one.closest_index_for_x(px(x as f32)),
                seven.closest_index_for_x(px(x as f32))
            );
        }
    }

    #[test]
    fn edit2803_native_geometry_rejects_corrupted_fields() {
        fn next(value: Pixels) -> Pixels {
            px(f32::from_bits(f32::from(value).to_bits() + 1))
        }
        let (one, seven) = native_geometry_batches();
        type Change = fn(&mut LineLayout);
        fn mutate_glyphs(run: &mut ShapedRun, f: impl FnOnce(&mut Vec<ShapedGlyph>)) {
            let mut v = std::mem::take(&mut run.glyphs).into_vec();
            f(&mut v);
            run.glyphs = gpui::ShapedGlyphs::from_vec(v);
        }
        let changes: [(&str, Change); 14] = [
            ("font_size", |line| line.font_size = next(line.font_size)),
            ("width", |line| line.width = next(line.width)),
            ("ascent", |line| line.ascent = next(line.ascent)),
            ("descent", |line| line.descent = next(line.descent)),
            ("len", |line| line.len += 1),
            ("per-glyph font", |line| line.runs[3].font_id = FontId(77)),
            ("glyph id", |line| {
                mutate_glyphs(&mut line.runs[3], |v| v[0].id = gpui::GlyphId(999));
            }),
            ("source index", |line| {
                mutate_glyphs(&mut line.runs[3], |v| v[0].index += 1);
            }),
            ("x", |line| {
                mutate_glyphs(&mut line.runs[3], |v| {
                    v[0].position.x = next(v[0].position.x)
                });
            }),
            ("y", |line| {
                mutate_glyphs(&mut line.runs[3], |v| {
                    v[0].position.y = next(v[0].position.y)
                });
            }),
            ("is_emoji", |line| {
                mutate_glyphs(&mut line.runs[3], |v| v[0].is_emoji = true);
            }),
            ("order", |line| {
                mutate_glyphs(&mut line.runs[3], |v| v.swap(0, 1));
            }),
            ("dropped glyph", |line| {
                let mut v = std::mem::take(&mut line.runs[3].glyphs).into_vec();
                v.pop();
                line.runs[3].glyphs = gpui::ShapedGlyphs::from_vec(v);
            }),
            ("duplicated glyph", |line| {
                let mut v = std::mem::take(&mut line.runs[3].glyphs).into_vec();
                let glyph = v[0];
                v.insert(1, glyph);
                line.runs[3].glyphs = gpui::ShapedGlyphs::from_vec(v);
            }),
        ];
        for (field, change) in changes {
            let mut changed = copy_layout(&seven);
            change(&mut changed);
            assert!(
                !same_native_geometry(&one, &changed),
                "changed {field} must fail"
            );
            assert!(
                !same_native_geometry(&changed, &one),
                "changed {field} must fail in reverse"
            );
        }
    }

    #[test]
    fn edit2803_native_geometry_retains_strict_empty_run_contract() {
        let (one, seven) = native_geometry_batches();
        for at in [0, 3, seven.runs.len()] {
            let mut empty = copy_layout(&seven);
            empty.runs.insert(
                at,
                ShapedRun {
                    font_id: FontId(3),
                    glyphs: gpui::ShapedGlyphs::default(),
                },
            );
            assert!(
                !same_native_geometry(&one, &empty),
                "empty run at {at} retains strict batching"
            );
            assert!(!same_native_geometry(&empty, &one));
            assert!(native_ascii::exact_geometry(&empty, &copy_layout(&empty)));
            assert!(
                same_native_geometry(&empty, &copy_layout(&empty)),
                "the empty-run path uses the original predicate, not an unconditional refusal"
            );
        }
    }

    fn font(family: &str, weight: FontWeight, style: FontStyle) -> Font {
        Font {
            family: family.to_string().into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight,
            style,
        }
    }

    /// Exact: the Debug form prints every field, floats as round-trip values.
    fn same(a: &LineLayout, b: &LineLayout) -> bool {
        format!("{a:?}") == format!("{b:?}")
    }

    /// #1312: on every script the reader shows, a cached line is exactly what
    /// the shaper returns. Runs through the same chain as the application, so
    /// on Windows it covers the right-to-left repair under the cache.
    #[test]
    fn cached_lines_equal_the_shaper_on_every_script() {
        let shaper = platform_shaper();
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let body = cache
            .font_id(&font("Noto Sans", FontWeight::NORMAL, FontStyle::Normal))
            .unwrap();
        let bold = cache
            .font_id(&font("Noto Sans", FontWeight::BOLD, FontStyle::Normal))
            .unwrap();
        let mono = cache
            .font_id(&font(
                "Cascadia Code",
                FontWeight::NORMAL,
                FontStyle::Normal,
            ))
            .unwrap();
        let long = "The quick brown fox jumps over the lazy dog. ".repeat(40);
        let corpus: Vec<(&str, Vec<FontRun>)> = vec![
            ("Plain Latin text, with punctuation!", vec![]),
            ("Кириллица: съешь же ещё этих мягких булок", vec![]),
            ("עברית: שלום עולם, mixed עם English 123", vec![]),
            ("مرحبا بالعالم", vec![]),
            ("中文排版测试，日本語のテキスト、한국어", vec![]),
            ("Emoji 👩‍💻 🇮🇱 👍🏽 and text", vec![]),
            (
                "Combining: e\u{301} a\u{308} n\u{303} \u{5d1}\u{5bc}",
                vec![],
            ),
            ("Tabs\tbetween\twords\t", vec![]),
            (&long, vec![]),
            (
                "bold and code",
                vec![
                    FontRun {
                        len: 5,
                        font_id: bold,
                    },
                    FontRun {
                        len: 4,
                        font_id: body,
                    },
                    FontRun {
                        len: 4,
                        font_id: mono,
                    },
                ],
            ),
        ];
        let mut glyphs = 0;
        for (text, runs) in &corpus {
            let runs = if runs.is_empty() {
                vec![FontRun {
                    len: text.len(),
                    font_id: body,
                }]
            } else {
                runs.clone()
            };
            for size in [px(13.), px(16.), px(21.5)] {
                let direct = shaper.layout_line(text, size, &runs);
                let first = cache.layout_line(text, size, &runs);
                let again = cache.layout_line(text, size, &runs);
                assert!(
                    same(&direct, &first),
                    "first shaping differs for {text:?} at {size:?}"
                );
                assert!(
                    same(&direct, &again),
                    "cached line differs for {text:?} at {size:?}"
                );
                glyphs += direct.runs.iter().map(|r| r.glyphs.len()).sum::<usize>();
            }
        }
        // Positive controls: the corpus really shaped, and every second call
        // was answered from the cache.
        assert!(glyphs > 1000, "the corpus shaped {glyphs} glyphs");
        assert_eq!(cache.hits(), corpus.len() * 3);
    }

    /// Counts the lines it shapes; every line is one glyph per byte.
    #[derive(Default)]
    struct CountingShaper(AtomicUsize, AtomicUsize);

    impl PlatformTextSystem for CountingShaper {
        fn add_fonts(&self, _: Vec<Cow<'static, [u8]>>) -> Result<()> {
            Ok(())
        }
        fn all_font_names(&self) -> Vec<String> {
            Vec::new()
        }
        fn font_id(&self, _: &Font) -> Result<FontId> {
            Ok(FontId(0))
        }
        fn font_metrics(&self, _: FontId) -> FontMetrics {
            FontMetrics {
                units_per_em: 16,
                ascent: 0.,
                descent: 0.,
                line_gap: 0.,
                underline_position: 0.,
                underline_thickness: 0.,
                cap_height: 0.,
                x_height: 0.,
                bounding_box: Default::default(),
            }
        }
        fn typographic_bounds(&self, _: FontId, _: GlyphId) -> Result<gpui::Bounds<f32>> {
            unimplemented!()
        }
        fn advance(&self, _: FontId, _: GlyphId) -> Result<Size<f32>> {
            Ok(gpui::size(1., 1.))
        }
        fn glyph_for_char(&self, _: FontId, ch: char) -> Option<GlyphId> {
            Some(GlyphId(ch as u32))
        }
        fn glyph_raster_bounds(&self, _: &RenderGlyphParams) -> Result<gpui::Bounds<DevicePixels>> {
            unimplemented!()
        }
        fn rasterize_glyph(
            &self,
            _: &RenderGlyphParams,
            _: gpui::Bounds<DevicePixels>,
        ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
            unimplemented!()
        }
        fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
            self.0.fetch_add(1, Ordering::Relaxed);
            self.1.fetch_add(text.len(), Ordering::Relaxed);
            let font_id = runs.first().map_or(FontId(0), |r| r.font_id);
            LineLayout {
                font_size,
                width: gpui::px(text.len() as f32),
                runs: vec![ShapedRun {
                    font_id,
                    glyphs: (0..text.len())
                        .map(|index| ShapedGlyph {
                            id: GlyphId(text.as_bytes()[index] as u32),
                            position: gpui::point(px(index as f32), px(0.)),
                            index,
                            is_emoji: false,
                        })
                        .collect(),
                }],
                len: text.len(),
                ..Default::default()
            }
        }
        fn recommended_rendering_mode(&self, _: FontId, _: Pixels) -> TextRenderingMode {
            TextRenderingMode::Grayscale
        }
    }

    fn run(text: &str) -> Vec<FontRun> {
        vec![FontRun {
            len: text.len(),
            font_id: FontId(1),
        }]
    }

    #[test]
    fn open_probe_observes_font_and_shape_without_changing_cache_results() {
        let shaper = Arc::new(CountingShaper::default());
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let probe = text_diagnostics::Probe::start();
        assert_eq!(cache.font_id(&gpui::font("probe")).unwrap(), FontId(0));
        let first = cache.layout_line("abc", px(14.), &run("abc"));
        let second = cache.layout_line("abc", px(14.), &run("abc"));
        assert!(same(&first, &second));
        assert_eq!(shaper.0.load(Ordering::Relaxed), 1);
        let report = probe.report();
        // Process-wide totals may also include other tests running concurrently.
        assert!(report["work"]["font_lookup"]["calls"].as_u64().unwrap() >= 1);
        assert!(report["work"]["line_layout"]["calls"].as_u64().unwrap() >= 2);
        assert!(report["work"]["platform_shape"]["calls"].as_u64().unwrap() >= 1);
        assert!(!report.to_string().contains("abc"));
    }

    #[test]
    #[ignore = "native timing probe; run with --nocapture --test-threads=1"]
    fn edit4371_native_long_line_cost() {
        use std::time::Instant;
        let shaper = platform_shaper();
        let font_id = shaper.font_id(&gpui::font("Cascadia Code")).unwrap();
        let advance = shaper
            .advance(font_id, shaper.glyph_for_char(font_id, 'x').unwrap())
            .unwrap()
            .width
            * 16.
            / shaper.font_metrics(font_id).units_per_em as f32;
        let mut whole_line_edits = Vec::new();
        let unit = "{\"key\":\"alpha beta gamma 123 ffi != ->\"} ";
        for kib in [200, 500, 1024, 4096] {
            let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
            let mut text = unit.repeat((kib * 1024usize).div_ceil(unit.len()));
            text.truncate(kib * 1024);
            let size = px(16.);
            let runs = |len| [FontRun { len, font_id }];
            let first = cache.layout_line(&text, size, &runs(text.len()));
            let mut pen = 0f32;
            let mut first_difference = None;
            let mut wide_differences = 0;
            for glyph in first.runs.iter().flat_map(|run| &run.glyphs) {
                if glyph.position.x != px(pen) && first_difference.is_none() {
                    first_difference = Some((glyph.index, glyph.position.x, pen));
                }
                if glyph.position.x != px((glyph.index as f64 * f64::from(advance)) as f32) {
                    wide_differences += 1;
                }
                pen += advance;
            }
            eprintln!("edit4371 {kib} KiB runs={} width={:?} f32_first={first_difference:?} f64_mismatches={wide_differences}", first.runs.len(), first.width);
            drop(first);
            assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), 1);
            let mut samples = [Vec::new(), Vec::new(), Vec::new()];
            let mut retained = None;
            for step in 0..6 {
                text.insert(kib * 512 + step, 'x');
                let runs = runs(text.len());
                native_ascii::REPLAY_CHECK_TIME.set(std::time::Duration::ZERO);
                let start = Instant::now();
                let actual = cache.layout_line(&text, size, &runs);
                let cached = start.elapsed() - native_ascii::REPLAY_CHECK_TIME.get();
                let start = Instant::now();
                let direct = shaper.layout_line(&text, size, &runs);
                let native = start.elapsed();
                let start = Instant::now();
                let entry =
                    large::LargeLine::new(&text, size, &runs, &direct, shaper.as_ref(), false);
                let prepare = start.elapsed();
                retained = entry.map(|line| (line.bytes, line.incremental));
                assert!(same_native_geometry(&actual, &direct));
                if step > 0 {
                    for (values, elapsed) in samples.iter_mut().zip([cached, native, prepare]) {
                        values.push(elapsed.as_micros());
                    }
                }
            }
            let medians = samples.map(|mut values| {
                values.sort_unstable();
                values[2]
            });
            let full = cache.full_large_shapes.load(Ordering::Relaxed) - 1;
            eprintln!("edit4371 {kib} KiB cache/native/prepare us={medians:?} retained={retained:?} full={full}/6");
            if full != 0 && kib <= 1024 {
                whole_line_edits.push((kib, full));
            }
        }
        assert!(
            whole_line_edits.is_empty(),
            "whole-line edits: {whole_line_edits:?}"
        );
    }

    #[test]
    fn edit4371_long_line_native_caret_and_selection() {
        let shaper = platform_shaper();
        let font_id = shaper.font_id(&gpui::font("Cascadia Code")).unwrap();
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let runs = |len| [FontRun { len, font_id }];
        let mut text = "alpha beta gamma ".repeat(62_000);
        let at = text.len() / 2;
        cache.layout_line(&text, px(16.), &runs(text.len()));
        for inserted in ["x", "->", "\t", "👩‍💻", "שלום"] {
            text.insert_str(at, inserted);
            let actual = cache.layout_line(&text, px(16.), &runs(text.len()));
            let direct = shaper.layout_line(&text, px(16.), &runs(text.len()));
            assert!(same_native_geometry(&actual, &direct), "{inserted:?}");
            check_edit_geometry(&text, at, inserted.len(), &actual, &direct);
            text.replace_range(at..at + inserted.len(), "");
            cache.layout_line(&text, px(16.), &runs(text.len()));
        }
    }

    #[test]
    fn edit2803_incremental_ascii_geometry_matches_the_real_platform_shaper() {
        let shaper = platform_shaper();
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let mono = cache.font_id(&gpui::font("Cascadia Code")).unwrap();
        let runs = |text: &str| {
            vec![FontRun {
                len: text.len(),
                font_id: mono,
            }]
        };
        let sources = [
            "{\"key\":\"alpha beta gamma 123 ffi != ->\"} ".repeat(2000),
            "{\"key\":\"alpha beta gamma 123 ffi != ->\"} ".repeat(60000),
            format!(
                "[{}]",
                (0..800000)
                    .map(|i| (i % 100).to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        ];
        for mut text in sources {
            let bounded_context = text.contains(' ');
            cache.layout_line(&text, px(16.), &runs(&text));
            let full_shapes = cache.full_large_shapes.load(Ordering::Relaxed);
            if cfg!(target_os = "linux") {
                assert!(
                    cache
                        .large
                        .lock()
                        .unwrap()
                        .entries
                        .back()
                        .unwrap()
                        .incremental,
                    "positive control: exact native replay must be admitted"
                );
            }
            for at in [14, text.len() / 2, text.len() - 14] {
                text.insert(at, 'x');
                let actual = cache.layout_line(&text, px(16.), &runs(&text));
                let direct = shaper.layout_line(&text, px(16.), &runs(&text));
                assert!(
                    same_native_geometry(&actual, &direct),
                    "all native coordinates, widths, glyphs and indices must match exactly"
                );
                if cfg!(target_os = "linux") && bounded_context {
                    assert_eq!(
                        cache.full_large_shapes.load(Ordering::Relaxed),
                        full_shapes,
                        "positive control: bounded edits must not fall back to whole-line native shaping"
                    );
                } else if !bounded_context {
                    assert!(
                        cache.full_large_shapes.load(Ordering::Relaxed) > full_shapes,
                        "numeric context above 64 KiB deliberately takes the complete native path"
                    );
                }
                for index in [0, at, text.len() / 2, text.len() - 12, text.len()] {
                    assert_eq!(actual.x_for_index(index), direct.x_for_index(index));
                    let x = direct.x_for_index(index);
                    for offset in [-3., 0., 3.] {
                        assert_eq!(
                            actual.closest_index_for_x(x + px(offset)),
                            direct.closest_index_for_x(x + px(offset)),
                            "far-end hit-testing"
                        );
                    }
                }
                for selection in [at..at + 8, text.len() - 64..text.len()] {
                    assert_eq!(
                        (
                            actual.x_for_index(selection.start),
                            actual.x_for_index(selection.end)
                        ),
                        (
                            direct.x_for_index(selection.start),
                            direct.x_for_index(selection.end)
                        ),
                        "far-end selection endpoints"
                    );
                }
                // Negative controls use the exact same acceptance predicate.
                let mut wrong = copy_layout(&actual);
                let mut v = std::mem::take(&mut wrong.runs[0].glyphs).into_vec();
                v.last_mut().unwrap().position.x += px(16.);
                wrong.runs[0].glyphs = gpui::ShapedGlyphs::from_vec(v);
                assert!(
                    !native_ascii::exact_geometry(&wrong, &direct),
                    "shifted far-end glyph must fail"
                );
                assert!(
                    !same_native_geometry(&wrong, &direct),
                    "shifted far-end glyph must fail independently of native batching"
                );
                let mut dropped = copy_layout(&actual);
                let mut v = std::mem::take(&mut dropped.runs[0].glyphs).into_vec();
                v.pop();
                dropped.runs[0].glyphs = gpui::ShapedGlyphs::from_vec(v);
                assert!(
                    !native_ascii::exact_geometry(&dropped, &direct),
                    "a lost glyph must fail"
                );
                assert!(
                    !same_native_geometry(&dropped, &direct),
                    "a lost glyph must fail independently of native batching"
                );
            }
        }
    }

    /// #4364: a shaper with one arrow glyph for `->`. CoreText leaves such
    /// substitutions out of a long line and applies them to a short piece.
    struct ArrowShaper {
        counting: CountingShaper,
        rounded: bool,
        /// The longest text whose arrows are joined.
        joins_up_to: usize,
    }

    const ARROW: [GlyphId; 2] = [GlyphId(900), GlyphId(901)];

    impl PlatformTextSystem for ArrowShaper {
        fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
            self.counting.add_fonts(fonts)
        }
        fn all_font_names(&self) -> Vec<String> {
            self.counting.all_font_names()
        }
        fn font_id(&self, font: &Font) -> Result<FontId> {
            self.counting.font_id(font)
        }
        fn font_metrics(&self, font: FontId) -> FontMetrics {
            self.counting.font_metrics(font)
        }
        fn typographic_bounds(&self, _: FontId, _: GlyphId) -> Result<gpui::Bounds<f32>> {
            unimplemented!()
        }
        fn advance(&self, font: FontId, glyph: GlyphId) -> Result<Size<f32>> {
            if self.rounded {
                return Ok(gpui::size(
                    if glyph == GlyphId(b'~' as u32) {
                        6.25
                    } else {
                        9.375
                    },
                    1.,
                ));
            }
            self.counting.advance(font, glyph)
        }
        fn glyph_for_char(&self, font: FontId, ch: char) -> Option<GlyphId> {
            self.counting.glyph_for_char(font, ch)
        }
        fn glyph_raster_bounds(&self, _: &RenderGlyphParams) -> Result<gpui::Bounds<DevicePixels>> {
            unimplemented!()
        }
        fn rasterize_glyph(
            &self,
            _: &RenderGlyphParams,
            _: gpui::Bounds<DevicePixels>,
        ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
            unimplemented!()
        }
        fn layout_line(&self, text: &str, size: Pixels, runs: &[FontRun]) -> LineLayout {
            let mut layout = self.counting.layout_line(text, size, runs);
            if self.rounded {
                let mut glyphs = std::mem::take(&mut layout.runs[0].glyphs).into_vec();
                let mut pen = 0f64;
                for glyph in &mut glyphs {
                    glyph.position.x = px(pen as f32);
                    pen += f64::from(self.advance(runs[0].font_id, glyph.id).unwrap().width);
                }
                layout.width = px(pen as f32);
                layout.runs[0].glyphs = gpui::ShapedGlyphs::from_vec(glyphs);
            }
            if text.len() <= self.joins_up_to {
                let mut glyphs = std::mem::take(&mut layout.runs[0].glyphs).into_vec();
                for (at, _) in text.match_indices("->") {
                    glyphs[at].id = ARROW[0];
                    glyphs[at + 1].id = ARROW[1];
                }
                layout.runs[0].glyphs = gpui::ShapedGlyphs::from_vec(glyphs);
            }
            layout
        }
        fn recommended_rendering_mode(&self, _: FontId, _: Pixels) -> TextRenderingMode {
            TextRenderingMode::Grayscale
        }
    }

    fn rounded_shaper() -> Arc<ArrowShaper> {
        Arc::new(ArrowShaper {
            counting: CountingShaper::default(),
            rounded: true,
            joins_up_to: 10_240,
        })
    }

    #[test]
    fn edit4371_round_once_at_each_glyph_including_the_replayed_suffix() {
        let shaper = rounded_shaper();
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let mut text = "alpha -> beta gamma ".repeat(52_430);
        cache.layout_line(&text, px(16.), &run(&text));
        assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), 1);
        for at in [6, text.len() / 2 + 6, text.len() - 14] {
            for (removed, inserted) in [(0, "x"), (1, ""), (0, "->"), (2, "")] {
                text.replace_range(at..at + removed, inserted);
                let before = shaper.counting.1.load(Ordering::Relaxed);
                let actual = cache.layout_line(&text, px(16.), &run(&text));
                let work = shaper.counting.1.load(Ordering::Relaxed) - before;
                let direct = shaper.layout_line(&text, px(16.), &run(&text));
                assert!(native_ascii::exact_geometry(&actual, &direct));
                check_edit_geometry(&text, at, inserted.len().max(1), &actual, &direct);
                assert!((1..4096).contains(&work), "shaped {work} bytes at {at}");
                assert!(cache.large.lock().unwrap().bytes <= large::MAX_BYTES);
            }
        }
        assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn edit4371_mixed_advance_refusal_is_not_retried_on_each_key() {
        let shaper = rounded_shaper();
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let mut text = "alpha -> beta gamma ".repeat(26_000);
        cache.layout_line(&text, px(16.), &run(&text));
        text.insert(12, '~');
        let mixed = cache.layout_line(&text, px(16.), &run(&text));
        assert!(native_ascii::exact_geometry(
            &mixed,
            &shaper.layout_line(&text, px(16.), &run(&text))
        ));
        assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), 2);
        let before = native_ascii::WORD_SCAN_BYTES.get();
        assert!(before >= text.len() - 1);
        for at in [24, 25, 26] {
            text.insert(at, 'x');
            let actual = cache.layout_line(&text, px(16.), &run(&text));
            assert!(native_ascii::exact_geometry(
                &actual,
                &shaper.layout_line(&text, px(16.), &run(&text))
            ));
        }
        assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), 5);
        assert_eq!(native_ascii::WORD_SCAN_BYTES.get(), before);
        cache.layout_line(&text, px(17.), &run(&text));
        assert!(native_ascii::WORD_SCAN_BYTES.get() > before);
    }

    #[test]
    fn edit4364_a_piece_gets_the_substitutions_of_its_whole_line() {
        let arrows = "alpha -> beta gamma ".repeat(3500);
        let words = "alpha beta gamma ".repeat(4100);
        // (longest joined text, line, full shapes the edits may take)
        for (joins_up_to, source, allowed) in [
            // Long lines are plain, and the start of this one alone is not.
            (32 * 1024, &arrows, 0),
            // No arrow yet: the first typed one needs the complete line once.
            (32 * 1024, &words, 1),
            // The platform joins arrows everywhere.
            (usize::MAX, &arrows, 0),
            (usize::MAX, &words, 1),
        ] {
            let shaper = Arc::new(ArrowShaper {
                counting: CountingShaper::default(),
                rounded: false,
                joins_up_to,
            });
            let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
            let mut text = source.clone();
            cache.layout_line(&text, px(16.), &run(&text));
            let before = cache.full_large_shapes.load(Ordering::Relaxed);
            let mut arrows_seen = 0;
            for start in [text.len() / 2, 6] {
                let mut at = start;
                for typed in "x -> y->".chars() {
                    text.insert(at, typed);
                    at += 1;
                    let actual = cache.layout_line(&text, px(16.), &run(&text));
                    let direct = shaper.layout_line(&text, px(16.), &run(&text));
                    assert!(
                        native_ascii::exact_geometry(&actual, &direct),
                        "joined up to {joins_up_to}: typing {typed:?} at {at}"
                    );
                    arrows_seen += actual.runs[0]
                        .glyphs
                        .iter()
                        .filter(|glyph| glyph.id == ARROW[0])
                        .count();
                }
                for _ in 0..3 {
                    at -= 1;
                    text.remove(at);
                    let actual = cache.layout_line(&text, px(16.), &run(&text));
                    let direct = shaper.layout_line(&text, px(16.), &run(&text));
                    assert!(native_ascii::exact_geometry(&actual, &direct));
                }
            }
            assert_eq!(
                arrows_seen > 0,
                joins_up_to == usize::MAX,
                "positive control: only one platform joins arrows in this line"
            );
            let full = cache.full_large_shapes.load(Ordering::Relaxed) - before;
            assert!(full <= allowed, "{full} complete shapes, {allowed} allowed");
        }
    }

    #[test]
    fn edit2803_large_line_reshapes_only_changed_word_context_with_a_bounded_cache() {
        let shaper = Arc::new(CountingShaper::default());
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let original = "alpha beta gamma ".repeat(128 * 1024);
        let mut text = original.clone();
        cache.layout_line(&text, px(16.), &run(&text));
        for at in [7, text.len() / 2, text.len() - 7] {
            text.insert(at, 'x');
            let bytes = shaper.1.load(Ordering::Relaxed);
            let actual = cache.layout_line(&text, px(16.), &run(&text));
            assert!(
                shaper.1.load(Ordering::Relaxed) - bytes < 128,
                "a small edit must not resubmit the full line to the native shaper"
            );
            let direct = CountingShaper::default().layout_line(&text, px(16.), &run(&text));
            assert_eq!(actual.len, direct.len);
            assert_eq!(actual.width, direct.width);
            for (a, b) in actual
                .runs
                .iter()
                .flat_map(|r| &r.glyphs)
                .zip(direct.runs.iter().flat_map(|r| &r.glyphs))
            {
                assert_eq!((a.index, a.id, a.position), (b.index, b.id, b.position));
            }
            assert!(cache.large.lock().unwrap().bytes <= large::MAX_BYTES);
        }
        for replacement in ["short", "a longer replacement", "gamma"] {
            text.replace_range(400..405, replacement);
            let bytes = shaper.1.load(Ordering::Relaxed);
            let actual = cache.layout_line(&text, px(16.), &run(&text));
            assert!(shaper.1.load(Ordering::Relaxed) - bytes < 128);
            let direct = CountingShaper::default().layout_line(&text, px(16.), &run(&text));
            assert_eq!(actual.width, direct.width);
            assert_eq!(actual.runs[0].glyphs.len(), direct.runs[0].glyphs.len());
            for (a, b) in actual.runs[0].glyphs.iter().zip(&direct.runs[0].glyphs) {
                assert_eq!((a.index, a.id, a.position), (b.index, b.id, b.position));
            }
        }
        cache.clear();
        assert!(cache.large.lock().unwrap().entries.is_empty());
        // Other scripts retain their complete contextual platform shaping.
        let rtl = format!("{}שלום", original);
        assert!(!large::eligible(&rtl, &run(&rtl)));
    }

    #[test]
    fn edit2803_multiple_large_rows_survive_frames_that_do_no_shaping() {
        let shaper = Arc::new(CountingShaper::default());
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let lines = [
            "alpha ".repeat(32 * 1024),
            "beta ".repeat(32 * 1024),
            "слово ".repeat(16 * 1024),
            "word\t".repeat(16 * 1024),
            "x".repeat(48 * 1024),
        ];
        for line in &lines {
            cache.layout_line(line, px(16.), &run(line));
        }
        for n in 0..4 {
            // A retained popup/caret frame bypasses GPUI's per-frame cache.
            // Editing an unrelated short row must still retain every long row.
            let short = format!("short edit {n}");
            cache.layout_line(&short, px(16.), &run(&short));
            let before = shaper.1.load(Ordering::Relaxed);
            for line in &lines {
                cache.layout_line(line, px(16.), &run(line));
            }
            assert_eq!(
                shaper.1.load(Ordering::Relaxed),
                before,
                "an unchanged large row must not reach the native shaper"
            );
            assert!(cache.large.lock().unwrap().bytes <= large::MAX_BYTES);
        }
    }

    #[test]
    fn edit2803_printability_classification_touches_only_changed_bytes() {
        let shaper = Arc::new(CountingShaper::default());
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let mut text = "{\"name\":\"an item with a description\"},".repeat(8192);
        let classified = || large::CLASSIFIED_BYTES.with(|count| count.get());
        let before = classified();
        cache.layout_line(&text, px(16.), &run(&text));
        assert!(
            classified() - before >= text.len(),
            "positive control: admission classifies the complete source"
        );
        assert!(
            cache
                .large
                .lock()
                .unwrap()
                .entries
                .back()
                .unwrap()
                .incremental
        );
        let full_shapes = cache.full_large_shapes.load(Ordering::Relaxed);
        for at in [0, text.len() / 2, text.len()] {
            for replacement in ["typed words", "", "[,] "] {
                let end = (at + 2).min(text.len());
                text.replace_range(at..end, replacement);
                let before = classified();
                let actual = cache.layout_line(&text, px(16.), &run(&text));
                let visited = classified() - before;
                assert!(
                    visited <= replacement.len(),
                    "printability classifier visited {visited} bytes for a {}-byte edit in a {}-byte row",
                    replacement.len(), text.len()
                );
                assert_eq!(actual.width, px(text.len() as f32));
            }
        }
        assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), full_shapes);
        // Invalid inserted bytes must still take the complete native path,
        // including ASCII controls and multi-byte Unicode. Candidate checking
        // operates on bytes, without slicing inside a UTF-8 character.
        for inserted in ["\t", "ש", "\u{7f}"] {
            let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
            cache.layout_line(&text, px(16.), &run(&text));
            assert!(
                cache
                    .large
                    .lock()
                    .unwrap()
                    .entries
                    .back()
                    .unwrap()
                    .incremental
            );
            let mut changed = text.clone();
            changed.insert_str(changed.len() / 2, inserted);
            let before = cache.full_large_shapes.load(Ordering::Relaxed);
            let actual = cache.layout_line(&changed, px(16.), &run(&changed));
            assert_eq!(cache.full_large_shapes.load(Ordering::Relaxed), before + 1);
            assert!(same(
                &actual,
                &shaper.layout_line(&changed, px(16.), &run(&changed))
            ));
        }
    }

    /// #2803: typing into a long line re-derives the native word ends near
    /// the edit only. Line-break analysis per keystroke must not grow with the
    /// line; every edit is also checked against the complete derivation.
    #[test]
    fn edit2803_long_line_keystrokes_analyse_only_nearby_words() {
        let unit = "{\"summary\":\"Retrieve an item\",\"description\":\"Returns the item if it exists.\",\"maxLength\":5000},";
        let scanned = || native_ascii::WORD_SCAN_BYTES.with(|n| n.get());
        let mut most_by_size = Vec::new();
        for bytes in [128 * 1024, 1024 * 1024] {
            let shaper = Arc::new(CountingShaper::default());
            let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
            let mut text = format!("[{}]", unit.repeat(bytes / unit.len()));
            let before = scanned();
            cache.layout_line(&text, px(16.), &run(&text));
            assert!(
                scanned() - before >= text.len(),
                "positive control: admission analyses the complete line and the counter observes it"
            );
            assert!(
                cache
                    .large
                    .lock()
                    .unwrap()
                    .entries
                    .back()
                    .unwrap()
                    .incremental,
                "positive control: incremental state admitted"
            );
            let full_shapes = cache.full_large_shapes.load(Ordering::Relaxed);
            let mut most = 0;
            for start in [text.len() / 2, 40, text.len() - 40] {
                let mut at = start;
                for c in "ab, \"c\": [1]".chars() {
                    text.insert(at, c);
                    at += 1;
                    let before = scanned();
                    let actual = cache.layout_line(&text, px(16.), &run(&text));
                    most = most.max(scanned() - before);
                    assert_eq!(actual.width, px(text.len() as f32));
                }
                for _ in 0..2 {
                    at -= 1;
                    text.remove(at);
                    let before = scanned();
                    cache.layout_line(&text, px(16.), &run(&text));
                    most = most.max(scanned() - before);
                }
                text.replace_range(at - 6..at, "replacement words");
                let before = scanned();
                cache.layout_line(&text, px(16.), &run(&text));
                most = most.max(scanned() - before);
            }
            assert_eq!(
                cache.full_large_shapes.load(Ordering::Relaxed),
                full_shapes,
                "no keystroke falls back to whole-line native shaping"
            );
            most_by_size.push(most);
        }
        // Two safe-pair windows (4 KiB each) plus the edited words.
        for (bytes, most) in [128 * 1024, 1024 * 1024].iter().zip(&most_by_size) {
            assert!(
                *most < 16 * 1024,
                "a keystroke analysed {most} bytes of a {bytes}-byte line"
            );
        }
    }

    /// Random edits of punctuation, numbers and spaces in a long JSON line:
    /// the spliced layout equals a complete shape (and, in `edit`, the
    /// complete word-end derivation and replay).
    #[test]
    fn edit2803_random_long_line_edits_match_complete_layout() {
        let shaper = Arc::new(CountingShaper::default());
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let mut text =
            "{\"a\":\"b c\",\"n\":[1,2.5,-3],\"s\":\"x--y  z\",\"t\":\"a/b (c) d!\"}".repeat(1500);
        cache.layout_line(&text, px(16.), &run(&text));
        let mut seed = 0x2803_u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let pieces = [
            " ", "  ", "a", "word", "\"", ",", ":", "{", "}", "[", "]", "1", "2.5", "-", "--",
            "!=", "->", "/", "x y", "(", ")", "!", "?", "%", "$1", "a-b",
        ];
        for _ in 0..300 {
            let at = next(text.len() + 1);
            let piece = pieces[next(pieces.len())];
            match next(3) {
                0 => text.insert_str(at, piece),
                1 => {
                    let end = (at + 1 + next(8)).min(text.len());
                    text.replace_range(at.min(end)..end, "");
                }
                _ => {
                    let end = (at + next(8)).min(text.len());
                    text.replace_range(at..end, piece);
                }
            }
            let actual = cache.layout_line(&text, px(16.), &run(&text));
            let direct = CountingShaper::default().layout_line(&text, px(16.), &run(&text));
            assert_eq!((actual.len, actual.width), (direct.len, direct.width));
            let a: Vec<_> = actual.runs.iter().flat_map(|r| &r.glyphs).collect();
            let b: Vec<_> = direct.runs.iter().flat_map(|r| &r.glyphs).collect();
            assert_eq!(a.len(), b.len());
            for (a, b) in a.into_iter().zip(b) {
                assert_eq!((a.index, a.id, a.position), (b.index, b.id, b.position));
            }
        }
        assert!(
            cache
                .large
                .lock()
                .unwrap()
                .entries
                .back()
                .unwrap()
                .incremental,
            "positive control: the edits stayed on the incremental path"
        );
    }

    #[test]
    fn edit2803_hebrew_insert_into_multi_mb_ascii_retires_incremental_state() {
        let shaper = platform_shaper();
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let font = cache.font_id(&gpui::font("Cascadia Code")).unwrap();
        let runs = |text: &str| {
            vec![FontRun {
                len: text.len(),
                font_id: font,
            }]
        };
        let mut text = "alpha beta gamma ".repeat(128 * 1024);
        cache.layout_line(&text, px(16.), &runs(&text));
        assert!(!cache.large.lock().unwrap().entries.is_empty());
        let at = text.len() / 2;
        for non_ascii in ["שלום", "русский", "\u{202e}", "👩\u{200d}💻", "e\u{301}"]
        {
            let mut next = text.clone();
            next.insert_str(at, non_ascii);
            assert!(!large::eligible(&next, &runs(&next)));
        }
        text.insert_str(at, "שלום ");
        let actual = cache.layout_line(&text, px(16.), &runs(&text));
        assert!(cache
            .large
            .lock()
            .unwrap()
            .entries
            .iter()
            .all(|e| !e.incremental));
        let direct = shaper.layout_line(&text, px(16.), &runs(&text));
        assert_eq!(
            (actual.len, actual.width, actual.ascent, actual.descent),
            (direct.len, direct.width, direct.ascent, direct.descent)
        );
        let a: Vec<_> = actual.runs.iter().flat_map(|r| &r.glyphs).collect();
        let b: Vec<_> = direct.runs.iter().flat_map(|r| &r.glyphs).collect();
        assert_eq!(a.len(), b.len());
        for (a, b) in a.into_iter().zip(b) {
            assert_eq!((a.index, a.id, a.position), (b.index, b.id, b.position));
        }
        check_edit_geometry(&text, at, "שלום".len(), &actual, &direct);
    }

    fn check_edit_geometry(
        text: &str,
        at: usize,
        len: usize,
        actual: &LineLayout,
        direct: &LineLayout,
    ) {
        use crate::vendor_bidi_geometry::{Affinity, Caret, Geometry};
        // Use the editor's native bidi geometry on the affected word and its
        // neighbours, extracted from each complete multi-MB shaped result.
        // This avoids building millions of unrelated selection cells twice.
        let start = at - 6;
        let end = at + len + 12;
        let geometry = |layout: &LineLayout| {
            let origin = layout.x_for_index(start);
            let clipped = LineLayout {
                font_size: layout.font_size,
                width: layout.x_for_index(end) - origin,
                ascent: layout.ascent,
                descent: layout.descent,
                len: end - start,
                runs: layout
                    .runs
                    .iter()
                    .map(|run| ShapedRun {
                        font_id: run.font_id,
                        glyphs: run
                            .glyphs
                            .iter()
                            .filter(|g| (start..end).contains(&g.index))
                            .map(|g| {
                                let mut g = *g;
                                g.index -= start;
                                g.position.x -= origin;
                                g
                            })
                            .collect(),
                    })
                    .collect(),
            };
            Geometry::from_layout(&text[start..end], &clipped)
        };
        let a = geometry(actual);
        let b = geometry(direct);
        for (index, _) in text[start..end].char_indices() {
            for affinity in [Affinity::Before, Affinity::After] {
                assert_eq!(
                    a.position(Caret { index, affinity }),
                    b.position(Caret { index, affinity })
                );
            }
        }
        for cell in &a.cells {
            let x = (cell.left + cell.right) / 2.;
            assert_eq!(a.hit(x), b.hit(x));
        }
        assert_eq!(
            a.selection(at - start..at - start + len),
            b.selection(at - start..at - start + len)
        );
    }

    /// #1312: a line shaped once is not sent to the shaper again, whatever
    /// happened in between; a different size, font or text is a new line.
    #[test]
    fn a_line_shaped_once_is_not_shaped_again() {
        let shaper = Arc::new(CountingShaper::default());
        let cache = ShapedLineCache::new(shaper.clone(), SHAPED_LINES_MAX_BYTES);
        let lines: Vec<String> = (0..200)
            .map(|i| format!("Block {i}: lorem ipsum"))
            .collect();
        for line in &lines {
            cache.layout_line(line, px(16.), &run(line));
        }
        for line in &lines {
            cache.layout_line(line, px(16.), &run(line));
        }
        assert_eq!(
            shaper.0.load(Ordering::Relaxed),
            200,
            "the second pass is answered from the cache"
        );

        let text = &lines[0];
        cache.layout_line(text, px(17.), &run(text));
        cache.layout_line(
            text,
            px(16.),
            &[FontRun {
                len: text.len(),
                font_id: FontId(2),
            }],
        );
        cache.layout_line(
            "Block 0: lorem ipsun",
            px(16.),
            &run("Block 0: lorem ipsun"),
        );
        assert_eq!(
            shaper.0.load(Ordering::Relaxed),
            203,
            "size, font and text are in the key"
        );
    }

    /// The byte cap holds; the least recently used lines go first, a huge line
    /// is never stored, and loading fonts empties the cache.
    #[test]
    fn the_cache_stays_under_its_byte_cap() {
        let shaper = Arc::new(CountingShaper::default());
        let cap = 64 * 1024;
        let cache = ShapedLineCache::new(shaper.clone(), cap);
        let lines: Vec<String> = (0..2000)
            .map(|i| format!("Line {i:05} {}", "x".repeat(40)))
            .collect();
        cache.layout_line(&lines[0], px(16.), &run(&lines[0]));
        for line in &lines[1..] {
            cache.layout_line(line, px(16.), &run(line));
            // Keep the first line in use.
            cache.layout_line(&lines[0], px(16.), &run(&lines[0]));
            assert!(
                cache.bytes() <= cap,
                "{} bytes over the cap {cap}",
                cache.bytes()
            );
        }
        let shaped = shaper.0.load(Ordering::Relaxed);
        assert_eq!(shaped, 2000, "positive control: every line shaped once");
        cache.layout_line(&lines[0], px(16.), &run(&lines[0]));
        cache.layout_line(&lines[1], px(16.), &run(&lines[1]));
        assert_eq!(
            shaper.0.load(Ordering::Relaxed),
            shaped + 1,
            "the line in use stays, the oldest unused one was evicted"
        );

        let huge = "y".repeat(cap);
        cache.layout_line(&huge, px(16.), &run(&huge));
        cache.layout_line(&huge, px(16.), &run(&huge));
        assert_eq!(
            shaper.0.load(Ordering::Relaxed),
            shaped + 2,
            "one large line uses its separate bounded cache"
        );
        assert!(cache.bytes() <= cap);

        cache.add_fonts(Vec::new()).unwrap();
        assert_eq!(cache.bytes(), 0, "loading fonts empties the cache");
    }
}
