//! Page sizing and BGRA bitmap rendering on the engine thread.

use crate::doc::PdfDocument;
use crate::engine::{with_engine, with_render_engine, Engine};

pub const MAX_SIDE: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
}

/// An opaque page bitmap in BGRA byte order (8 bits per channel).
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl PdfDocument {
    pub fn render(&self, index: usize, px_width: u32) -> Option<Bitmap> {
        self.render_page(index, px_width, true)
    }

    pub(crate) fn render_for_verification(&self, index: usize, px_width: u32) -> Option<Bitmap> {
        self.render_page(index, px_width, false)
    }

    fn render_page(&self, index: usize, px_width: u32, interactive: bool) -> Option<Bitmap> {
        let size = *self.sizes.get(index)?;
        let (width, height) = bitmap_size(size, px_width);
        let id = self.id;
        let render = move |engine: &mut Engine| {
            engine
                .page(id, index, |page, api, source| {
                    let (w, h) = (width as i32, height as i32);
                    let mut bgra = vec![255; (width * height * 4) as usize];
                    // FPDFBitmap_BGRA = 4, FPDF_ANNOT = 1. The backing buffer
                    // outlives the bitmap and has an explicit four-byte stride.
                    unsafe {
                        let bitmap =
                            api.FPDFBitmap_CreateEx(w, h, 4, bgra.as_mut_ptr().cast(), w * 4);
                        if bitmap.is_null() {
                            return None;
                        }
                        api.FPDF_RenderPageBitmap(bitmap, page, 0, 0, w, h, 0, 1);
                        if interactive {
                            crate::forms::draw_widgets(api, source.handle, page, bitmap, w, h);
                        }
                        api.FPDFBitmap_Destroy(bitmap);
                    }
                    Some(Bitmap {
                        width,
                        height,
                        bgra,
                    })
                })
                .flatten()
        };
        if interactive {
            with_render_engine(render)
        } else {
            with_engine(render)
        }
        .ok()
        .flatten()
    }
}

/// Render width and proportional height, both capped at MAX_SIDE.
pub fn bitmap_size(page: PageSize, px_width: u32) -> (u32, u32) {
    let width = px_width.clamp(1, MAX_SIDE);
    let height = page.height * width as f32 / page.width;
    if height <= MAX_SIDE as f32 {
        return (width, (height.round() as u32).clamp(1, MAX_SIDE));
    }
    let width = page.width * MAX_SIDE as f32 / page.height;
    ((width.round() as u32).clamp(1, MAX_SIDE), MAX_SIDE)
}
