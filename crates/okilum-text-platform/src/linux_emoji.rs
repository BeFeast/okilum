//! Resolve Linux emoji through the platform's working glyph fallback path.
//!
//! GPUI 0.3.3's named-family loader removes faces without a Latin `m`, including
//! Ubuntu's Noto Color Emoji. Its glyph-fallback loader accepts the same face
//! and already supports CBDT rasterization. Obtain that existing platform font
//! ID without invoking the destructive named lookup; all shaping and drawing
//! remain in the platform text system. No GPUI core or font bytes are patched.
use anyhow::{anyhow, Context as _, Result};
use gpui::{
    font, px, Bounds, DevicePixels, Font, FontId, FontMetrics, FontRun, GlyphId, Hsla, LineLayout,
    Pixels, PlatformTextSystem, RenderGlyphParams, Size, TextRenderingMode,
};
use std::{
    borrow::Cow,
    sync::{Arc, Mutex},
};

pub struct EmojiTextSystem {
    inner: Arc<dyn PlatformTextSystem>,
    body: &'static str,
    emoji: Mutex<Option<Result<FontId, String>>>,
}

impl EmojiTextSystem {
    /// `body` names the font whose fallback finds the emoji font.
    pub fn new(inner: Arc<dyn PlatformTextSystem>, body: &'static str) -> Self {
        Self {
            inner,
            body,
            emoji: Mutex::new(None),
        }
    }

    fn emoji_font(&self) -> Result<FontId> {
        let mut cached = self.emoji.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(result) = cached.as_ref() {
            return result.clone().map_err(|error| anyhow!(error));
        }
        let result = (|| {
            // The embedded body face has Latin coverage but no emoji. Several
            // default emoji exercise normal fallback so one absent glyph in
            // an older or subset face cannot disable the whole color font.
            let body = self.inner.font_id(&font(self.body))?;
            let sample = "😀🐕🧠";
            let line = self.inner.layout_line(
                sample,
                px(16.),
                &[FontRun {
                    len: sample.len(),
                    font_id: body,
                }],
            );
            line.runs
                .iter()
                .find_map(|run| {
                    run.glyphs
                        .iter()
                        .any(|glyph| glyph.id.0 != 0 && glyph.is_emoji)
                        .then_some(run.font_id)
                })
                .context("Noto Color Emoji is unavailable through platform glyph fallback")
        })();
        let result = result.map_err(|error: anyhow::Error| error.to_string());
        *cached = Some(result.clone());
        result.map_err(|error| anyhow!(error))
    }
}

impl PlatformTextSystem for EmojiTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let mut cached = self.emoji.lock().unwrap_or_else(|error| error.into_inner());
        let result = self.inner.add_fonts(fonts);
        *cached = None;
        result
    }
    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }
    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        if descriptor.family.as_ref() == "Noto Color Emoji" {
            return self.emoji_font();
        }
        self.inner.font_id(descriptor)
    }
    fn prewarm_fonts(&self, font_ids: &[FontId]) {
        self.inner.prewarm_fonts(font_ids)
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.inner.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.inner.rasterize_glyph(params, bounds)
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        super::linux_bidi::layout_line(&*self.inner, text, font_size, runs)
    }
    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        self.inner.glyph_dilation_for_color(color)
    }
}
