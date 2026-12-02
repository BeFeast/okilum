//! The independent-reader check: a written PDF must open in PDFium, lopdf
//! and hayro with the same page count, and every page must carry ink in both
//! renderers. hayro is a second, pure-Rust renderer, so an output that only
//! PDFium tolerates fails.

use crate::PdfDocument;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Render width, in pixels, used for ink counts.
const INK_WIDTH: u32 = 200;
/// A channel below this value counts as ink on a white background.
const INK_LEVEL: u8 = 240;

/// What each reader saw in a file that passed [`readable_everywhere`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readback {
    pub pages: usize,
    /// Non-white pixels per page in a PDFium render 200 px wide.
    pub pdfium_ink: Vec<usize>,
    /// Non-white pixels per page in a hayro render about 200 px wide.
    pub hayro_ink: Vec<usize>,
}

/// An RGBA render (straight alpha, opaque on white) from hayro.
pub struct RgbaBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RgbaBitmap {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * self.width + x) * 4) as usize;
        self.rgba[at..at + 4].try_into().unwrap()
    }

    /// Non-white pixels inside `[x0, y0, x1, y1)` (pixel coordinates, top-left origin).
    pub fn ink_in(&self, [x0, y0, x1, y1]: [u32; 4]) -> usize {
        (y0..y1.min(self.height))
            .flat_map(|y| (x0..x1.min(self.width)).map(move |x| (x, y)))
            .filter(|&(x, y)| self.pixel(x, y)[..3].iter().any(|&c| c < INK_LEVEL))
            .count()
    }

    pub fn ink(&self) -> usize {
        self.ink_in([0, 0, self.width, self.height])
    }
}

/// Renders page `index` of `bytes` with hayro, `px_width` wide, on white.
///
/// Parses the document again on every call; a parse failure, a missing page
/// or a panic inside hayro gives `None`.
pub fn hayro_render(bytes: &[u8], index: usize, px_width: u32) -> Option<RgbaBitmap> {
    let pdf = catch_unwind(AssertUnwindSafe(|| Pdf::new(bytes.to_vec()).ok()))
        .ok()
        .flatten()?;
    hayro_page(&pdf, &RenderCache::new(), index, px_width)
}

fn hayro_page<'a>(
    pdf: &'a Pdf,
    cache: &RenderCache<'a>,
    index: usize,
    px_width: u32,
) -> Option<RgbaBitmap> {
    catch_unwind(AssertUnwindSafe(|| {
        let page = pdf.pages().get(index)?;
        let (width, height) = page.render_dimensions();
        if !(width.is_finite() && height.is_finite() && width > 0. && height > 0.) {
            return None;
        }
        let scale = px_width as f32 / width;
        let pixmap = hayro::render(
            page,
            cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
        // Opaque white background: premultiplied and straight alpha are the same bytes.
        let rgba = pixmap.take_rgba8(ImageAlphaType::AlphaPremultiplied);
        (width > 0 && height > 0).then_some(RgbaBitmap {
            width,
            height,
            rgba,
        })
    }))
    .ok()
    .flatten()
}

fn pdfium_ink(bytes: &[u8]) -> Result<Vec<usize>, String> {
    let document = PdfDocument::open(bytes.to_vec(), None)
        .map_err(|error| format!("PDFium cannot open the file: {error:?}"))?;
    (0..document.sizes().len())
        .map(|index| {
            let bitmap = document
                .render(index, INK_WIDTH)
                .ok_or_else(|| format!("PDFium cannot render page {}", index + 1))?;
            Ok(bitmap
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[..3].iter().any(|&c| c < INK_LEVEL))
                .count())
        })
        .collect()
}

fn lopdf_pages(bytes: &[u8]) -> Result<usize, String> {
    let document = catch_unwind(AssertUnwindSafe(|| lopdf::Document::load_mem(bytes)))
        .map_err(|_| "lopdf panicked".to_string())?
        .map_err(|error| format!("lopdf cannot load the file: {error}"))?;
    let pages = document.get_pages();
    for (number, id) in &pages {
        document
            .get_dictionary(*id)
            .map_err(|error| format!("lopdf cannot read page {number}: {error}"))?;
    }
    Ok(pages.len())
}

fn hayro_ink(bytes: &[u8]) -> Result<Vec<usize>, String> {
    let pdf = catch_unwind(AssertUnwindSafe(|| Pdf::new(bytes.to_vec())))
        .map_err(|_| "hayro panicked".to_string())?
        .map_err(|error| format!("hayro cannot load the file: {error:?}"))?;
    let cache = RenderCache::new();
    (0..pdf.pages().len())
        .map(|index| {
            hayro_page(&pdf, &cache, index, INK_WIDTH)
                .map(|bitmap| bitmap.ink())
                .ok_or_else(|| format!("hayro cannot render page {}", index + 1))
        })
        .collect()
}

/// Opens `bytes` in PDFium, lopdf and hayro. `Err` names the first reader
/// that failed, a page-count disagreement, or a page without ink.
pub fn readable_everywhere(bytes: &[u8]) -> Result<Readback, String> {
    readable_everywhere_with_blank_pages(bytes, &[])
}

/// Like [`readable_everywhere`], with explicit zero-based pages that must render without ink.
pub fn readable_everywhere_with_blank_pages(
    bytes: &[u8],
    blank_pages: &[usize],
) -> Result<Readback, String> {
    let pdfium_ink = pdfium_ink(bytes)?;
    let lopdf_pages = lopdf_pages(bytes)?;
    let hayro_ink = hayro_ink(bytes)?;
    let pages = pdfium_ink.len();
    if pages == 0 || lopdf_pages != pages || hayro_ink.len() != pages {
        return Err(format!(
            "page counts differ: PDFium {pages}, lopdf {lopdf_pages}, hayro {}",
            hayro_ink.len()
        ));
    }
    if let Some(index) = blank_pages.iter().find(|&&index| index >= pages) {
        return Err(format!(
            "expected blank page {} is missing",
            index.saturating_add(1)
        ));
    }
    for (reader, ink) in [("PDFium", &pdfium_ink), ("hayro", &hayro_ink)] {
        for (index, &count) in ink.iter().enumerate() {
            match (count == 0, blank_pages.contains(&index)) {
                (true, false) => return Err(format!("{reader} renders page {} blank", index + 1)),
                (false, true) => {
                    return Err(format!(
                        "{reader} renders ink on expected blank page {}",
                        index + 1
                    ))
                }
                _ => {}
            }
        }
    }
    Ok(Readback {
        pages,
        pdfium_ink,
        hayro_ink,
    })
}

/// Panics unless [`readable_everywhere`] accepts `bytes`.
#[track_caller]
pub fn assert_readable_everywhere(bytes: &[u8]) -> Readback {
    readable_everywhere(bytes).unwrap_or_else(|error| panic!("not readable everywhere: {error}"))
}
