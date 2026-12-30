//! Right-to-left trailing whitespace on macOS (#4544). CoreText places
//! trailing whitespace of a right-to-left `CTLine` at negative x (left of the
//! line origin) while still including its width in `CTLineGetTypographicBounds`.
//! Inside the `[0, width]` fragment box, the leftmost visible glyph then sits
//! at `x = 0` (touching the neighbor on the left) and a blank gap of the same
//! width appears on the right.
//!
//! `repair` normalizes right-to-left lines with trailing whitespace so every
//! glyph lies in `[0, width]` with trailing whitespace on the left (`0..T`)
//! and visible glyphs to its right (`T..width`). Lines without right-to-left
//! characters or without trailing whitespace are returned untouched.
use anyhow::Result;
use gpui::{
    DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, Hsla, LineLayout, Pixels,
    PlatformTextSystem, RenderGlyphParams, ShapedGlyphs, Size, TextRenderingMode,
};
use std::{borrow::Cow, sync::Arc};
use unicode_bidi::{bidi_class, BidiClass};

/// Whether `text` is a right-to-left paragraph: its first strong character is
/// R or AL. ASCII, Latin and Cyrillic lines without RTL bytes return fast.
fn paragraph_is_rtl(text: &str) -> bool {
    if !text.bytes().any(|byte| byte >= 0xD6) {
        return false;
    }
    text.chars()
        .map(bidi_class)
        .find(|class| matches!(class, BidiClass::L | BidiClass::R | BidiClass::AL))
        .is_some_and(|class| matches!(class, BidiClass::R | BidiClass::AL))
}

/// Byte offset where UAX #9 L1 trailing whitespace begins.
fn trailing_whitespace_start(text: &str) -> usize {
    text.trim_end_matches(|c: char| {
        matches!(bidi_class(c), BidiClass::WS | BidiClass::S | BidiClass::B)
    })
    .len()
}

/// Normalize glyph x positions of a right-to-left line with trailing
/// whitespace so trailing whitespace occupies `0..T` and visible glyphs occupy
/// `T..width`.
pub fn repair(text: &str, mut layout: LineLayout) -> LineLayout {
    let trimmed = trailing_whitespace_start(text);
    if trimmed == text.len() || !paragraph_is_rtl(text) {
        return layout;
    }

    let min_trailing_x = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .filter(|glyph| glyph.index >= trimmed)
        .map(|glyph| glyph.position.x)
        .reduce(Pixels::min);

    // Case 1: CoreText placed trailing whitespace at negative x (left of 0),
    // shifting visible glyphs left by `T` while keeping `width = visible + T`.
    if let Some(min_x) = min_trailing_x.filter(|&x| x < Pixels::ZERO) {
        let shift = -min_x;
        for run in &mut layout.runs {
            let mut glyphs = std::mem::take(&mut run.glyphs).into_vec();
            for glyph in &mut glyphs {
                glyph.position.x += shift;
            }
            run.glyphs = ShapedGlyphs::from_vec(glyphs);
        }
        return layout;
    }

    // Case 2: Trailing whitespace was placed to the right of the visible text
    // instead of at the left end (`x = 0`) of a right-to-left line.
    let max_visible_x = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .filter(|glyph| glyph.index < trimmed)
        .map(|glyph| glyph.position.x)
        .reduce(Pixels::max);
    if let (Some(ws_start), Some(max_vis)) = (min_trailing_x, max_visible_x) {
        if ws_start > max_vis && ws_start < layout.width {
            let ws_width = layout.width - ws_start;
            for run in &mut layout.runs {
                let mut glyphs = std::mem::take(&mut run.glyphs).into_vec();
                for glyph in &mut glyphs {
                    if glyph.index >= trimmed {
                        glyph.position.x -= ws_start;
                    } else {
                        glyph.position.x += ws_width;
                    }
                }
                run.glyphs = ShapedGlyphs::from_vec(glyphs);
            }
        }
    }

    layout
}

pub struct BidiTextSystem(pub Arc<dyn PlatformTextSystem>);

impl PlatformTextSystem for BidiTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.0.add_fonts(fonts)
    }
    fn all_font_names(&self) -> Vec<String> {
        self.0.all_font_names()
    }
    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        self.0.font_id(descriptor)
    }
    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        self.0.prewarm_fonts(font_ids)
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.0.font_metrics(font_id)
    }
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<gpui::Bounds<f32>> {
        self.0.typographic_bounds(font_id, glyph_id)
    }
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.0.advance(font_id, glyph_id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.0.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> Result<gpui::Bounds<DevicePixels>> {
        self.0.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: gpui::Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.0.rasterize_glyph(params, raster_bounds)
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        repair(text, self.0.layout_line(text, font_size, runs))
    }
    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.0.recommended_rendering_mode(font_id, font_size)
    }
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.0.glyph_dilation_for_color(color)
    }
}
