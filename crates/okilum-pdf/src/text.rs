//! Glyph geometry and per-page text search on the engine thread.

use crate::doc::PdfDocument;
use crate::engine::{with_engine, with_render_engine};
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_PAGE};

/// Box in normalized displayed-page coordinates, with the origin at top left.
#[derive(Clone, Copy, Debug)]
pub struct TextBox {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub struct Glyph {
    pub bounds: Option<TextBox>,
    pub text: Option<char>,
}

pub struct SearchHit {
    pub page: usize,
    pub boxes: Vec<TextBox>,
}

impl PdfDocument {
    pub fn glyphs(&self, index: usize) -> Option<Vec<Glyph>> {
        let id = self.id;
        with_render_engine(move |engine| {
            engine.text(id, index, |page, text, api, source| unsafe {
                (0..api.FPDFText_CountChars(text))
                    .map(|index| {
                        let (mut left, mut top, mut right, mut bottom) = (0., 0., 0., 0.);
                        let bounds = (api.FPDFText_GetCharBox(
                            text,
                            index,
                            &mut left,
                            &mut right,
                            &mut bottom,
                            &mut top,
                        ) != 0)
                            .then(|| display_box(api, page, left, top, right, bottom))
                            .flatten();
                        Glyph {
                            bounds,
                            text: source
                                .allow_copy
                                .then(|| char::from_u32(api.FPDFText_GetUnicode(text, index)))
                                .flatten()
                                .filter(|&c| c != '\0'),
                        }
                    })
                    .collect()
            })
        })
        .ok()
        .flatten()
    }

    /// Search one page at a time so visible renders can interleave with a scan.
    pub fn find_on_page(&self, index: usize, term: &str, limit: usize) -> Vec<SearchHit> {
        let id = self.id;
        with_engine(|engine| {
            engine.text(id, index, |page, text, api, _| unsafe {
                let search = api.FPDFText_FindStart_str(text, term, 0, 0);
                if search.is_null() {
                    return Vec::new();
                }
                let mut hits = Vec::new();
                while hits.len() < limit && api.FPDFText_FindNext(search) != 0 {
                    let start = api.FPDFText_GetSchResultIndex(search);
                    let count = api.FPDFText_GetSchCount(search);
                    let boxes = (0..api.FPDFText_CountRects(text, start, count))
                        .filter_map(|rect| {
                            let (mut left, mut top, mut right, mut bottom) = (0., 0., 0., 0.);
                            (api.FPDFText_GetRect(
                                text,
                                rect,
                                &mut left,
                                &mut top,
                                &mut right,
                                &mut bottom,
                            ) != 0)
                                .then(|| display_box(api, page, left, top, right, bottom))
                                .flatten()
                        })
                        .collect::<Vec<_>>();
                    if !boxes.is_empty() {
                        hits.push(SearchHit { page: index, boxes });
                    }
                }
                api.FPDFText_FindClose(search);
                hits
            })
        })
        .ok()
        .flatten()
        .unwrap_or_default()
    }
}

fn display_box(
    api: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
) -> Option<TextBox> {
    const GRID: i32 = 65_536;
    let convert = |x, y| {
        let (mut dx, mut dy) = (0, 0);
        let ok =
            unsafe { api.FPDF_PageToDevice(page, 0, 0, GRID, GRID, 0, x, y, &mut dx, &mut dy) };
        (ok != 0).then(|| {
            (
                (dx as f32 / GRID as f32).clamp(0., 1.),
                (dy as f32 / GRID as f32).clamp(0., 1.),
            )
        })
    };
    let a = convert(left, top)?;
    let b = convert(right, bottom)?;
    let bounds = TextBox {
        left: a.0.min(b.0),
        top: a.1.min(b.1),
        right: a.0.max(b.0),
        bottom: a.1.max(b.1),
    };
    (bounds.left < bounds.right && bounds.top < bounds.bottom).then_some(bounds)
}
