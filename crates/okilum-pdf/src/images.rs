//! Image extraction (#3376, PDF tool slice S6).
//!
//! Every image object on every page is visited, including images drawn by
//! Form XObjects and inline images. Each one becomes an in-memory
//! [`ExtractedImage`]:
//!
//! - a baseline JPEG (`/DCTDecode`) with one or three components, an ordinary
//!   grey or RGB colour space and no soft mask passes through byte-identical
//!   as `.jpg`;
//! - every other image is rendered by PDFium at its own pixel size (soft mask
//!   applied, CMYK, `/Decode`, indexed and 1-bit images converted to RGB) and
//!   stored as PNG, with an alpha channel only when the image has one.
//!
//! Identical outputs are kept once, so an image drawn several times is
//! written once; [`ExtractedImage::pages`] lists every placement. Writing to
//! disk goes through an [`ImageSink`]: the safe output writer (S2) implements
//! it. This module writes no files.

use crate::doc::PdfDocument;
use crate::engine::with_engine;
use pdfium_render::prelude::{
    PdfiumLibraryBindings, FPDF_BITMAP, FPDF_DOCUMENT, FPDF_IMAGEOBJ_METADATA, FPDF_PAGE,
    FPDF_PAGEOBJECT, FPDF_PAGEOBJ_FORM, FPDF_PAGEOBJ_IMAGE, FS_MATRIX,
};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ptr::null_mut;

/// Largest image rendered for conversion, in pixels (256 MiB as RGBA).
pub const MAX_IMAGE_PIXELS: u64 = 1 << 26;
/// Form XObjects nested deeper than this are not entered.
const MAX_FORM_DEPTH: usize = 32;

// `FPDF_COLORSPACE_*` from `fpdf_edit.h`. pdfium-render keeps its bindgen
// module private, so the values are mirrored here (same in every binding
// from pdfium_5961 to pdfium_8125).
const COLORSPACE_DEVICE_GRAY: i32 = 1;
const COLORSPACE_DEVICE_RGB: i32 = 2;
const COLORSPACE_CAL_GRAY: i32 = 4;
const COLORSPACE_CAL_RGB: i32 = 5;
const COLORSPACE_ICC_BASED: i32 = 7;
// `FPDFBitmap_*` formats from `fpdfview.h`.
const BITMAP_GRAY: i32 = 1;
const BITMAP_BGR: i32 = 2;
const BITMAP_BGRX: i32 = 3;
const BITMAP_BGRA: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    /// The original JPEG stream, unchanged.
    Jpeg,
    Png,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

/// One distinct image, ready to be written or copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedImage {
    /// Suggested file name, `page-<p>-image-<n>.<ext>`, from its first placement.
    pub name: String,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    /// Whether the PNG carries an alpha channel (from `/SMask` or a mask).
    pub has_alpha: bool,
    pub bytes: Vec<u8>,
    /// Zero-based page of every placement, in drawing order; duplicates add here.
    pub pages: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Larger than [`MAX_IMAGE_PIXELS`].
    TooLarge { width: u32, height: u32 },
    /// PDFium could not decode or render the image.
    Unreadable,
}

/// An image placement that produced no output. It stays visible to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkippedImage {
    pub page: usize,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedImages {
    /// Distinct images in order of first placement.
    pub images: Vec<ExtractedImage>,
    pub skipped: Vec<SkippedImage>,
    /// Image placements visited, including duplicates and skipped ones.
    pub placements: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractError {
    /// The caller requested cancellation before extraction completed.
    Cancelled,
    /// The document forbids copying content and no owner password was given.
    CopyNotAllowed,
    /// The PDFium engine is unavailable.
    Engine,
    /// The image under the pointer could not be extracted.
    Image(SkipReason),
}

/// Destination for extracted images. The S2 output writer implements it;
/// [`ExtractedImages::write_to`] calls it once per distinct image.
pub trait ImageSink {
    type Error;
    fn write_image(&mut self, image: &ExtractedImage) -> Result<(), Self::Error>;
}

impl ExtractedImages {
    /// Hand every distinct image to `sink` once, in order. Returns the count.
    pub fn write_to<S: ImageSink>(&self, sink: &mut S) -> Result<usize, S::Error> {
        for image in &self.images {
            sink.write_image(image)?;
        }
        Ok(self.images.len())
    }
}

impl PdfDocument {
    /// Extract every image of the document, one engine job per page so
    /// viewer renders can interleave.
    pub fn extract_images(&self) -> Result<ExtractedImages, ExtractError> {
        self.extract_images_until(|| false)
    }

    /// Extract the topmost image at normalized displayed-page coordinates.
    /// Only the hit image is decoded, even on a page with many images.
    pub fn image_at(
        &self,
        index: usize,
        x: f32,
        y: f32,
    ) -> Result<Option<ExtractedImage>, ExtractError> {
        if !(0. ..=1.).contains(&x) || !(0. ..=1.).contains(&y) {
            return Ok(None);
        }
        let id = self.id;
        with_engine(move |engine| match engine.allow_copy(id) {
            None => Err(ExtractError::Engine),
            Some(false) => Err(ExtractError::CopyNotAllowed),
            Some(true) => engine
                .page(id, index, |page, api, source| {
                    const GRID: i32 = 1_000_000;
                    let (mut px, mut py) = (0., 0.);
                    let ok = unsafe {
                        api.FPDF_DeviceToPage(
                            page,
                            0,
                            0,
                            GRID,
                            GRID,
                            0,
                            (x * GRID as f32).round() as i32,
                            (y * GRID as f32).round() as i32,
                            &mut px,
                            &mut py,
                        )
                    };
                    if ok == 0 {
                        return Err(ExtractError::Engine);
                    }
                    let point = (px as f32, py as f32);
                    for i in (0..unsafe { api.FPDFPage_CountObjects(page) }).rev() {
                        let object = unsafe { api.FPDFPage_GetObject(page, i) };
                        if let Some(image) = hit_image(api, object, point, 0) {
                            let image = extract(api, source.handle, page, image)
                                .map_err(ExtractError::Image)?;
                            return Ok(Some(image.named(index, 1)));
                        }
                    }
                    Ok(None)
                })
                .ok_or(ExtractError::Engine)?,
        })
        .map_err(|_| ExtractError::Engine)?
    }

    /// Extract images while checking cancellation between page scans.
    pub fn extract_images_until(
        &self,
        cancelled: impl Fn() -> bool,
    ) -> Result<ExtractedImages, ExtractError> {
        let mut out = ExtractedImages::default();
        let mut seen: HashMap<u64, Vec<usize>> = HashMap::new();
        for page in 0..self.sizes.len() {
            if cancelled() {
                return Err(ExtractError::Cancelled);
            }
            let id = self.id;
            let found = with_engine(move |engine| match engine.allow_copy(id) {
                None => Err(ExtractError::Engine),
                Some(false) => Err(ExtractError::CopyNotAllowed),
                Some(true) => Ok(engine
                    .page(id, page, |handle, api, source| {
                        page_images(api, source.handle, handle)
                    })
                    .unwrap_or_else(|| vec![Err(SkipReason::Unreadable)])),
            })
            .map_err(|_| ExtractError::Engine)??;
            let mut on_page = 0;
            for image in found {
                out.placements += 1;
                let image = match image {
                    Ok(image) => image,
                    Err(reason) => {
                        out.skipped.push(SkippedImage { page, reason });
                        continue;
                    }
                };
                let mut hasher = DefaultHasher::new();
                (image.format, &image.bytes).hash(&mut hasher);
                let same = seen.entry(hasher.finish()).or_default();
                if let Some(&index) = same.iter().find(|&&index| {
                    let known = &out.images[index];
                    known.format == image.format && known.bytes == image.bytes
                }) {
                    out.images[index].pages.push(page);
                    continue;
                }
                on_page += 1;
                same.push(out.images.len());
                out.images.push(image.named(page, on_page));
            }
        }
        if cancelled() {
            return Err(ExtractError::Cancelled);
        }
        Ok(out)
    }
}

struct PageImage {
    format: ImageFormat,
    width: u32,
    height: u32,
    has_alpha: bool,
    bytes: Vec<u8>,
}

impl PageImage {
    fn named(self, page: usize, number: usize) -> ExtractedImage {
        ExtractedImage {
            name: format!(
                "page-{}-image-{number}.{}",
                page + 1,
                self.format.extension()
            ),
            format: self.format,
            width: self.width,
            height: self.height,
            has_alpha: self.has_alpha,
            bytes: self.bytes,
            pages: vec![page],
        }
    }
}

fn hit_image(
    api: &dyn PdfiumLibraryBindings,
    object: FPDF_PAGEOBJECT,
    (x, y): (f32, f32),
    depth: usize,
) -> Option<FPDF_PAGEOBJECT> {
    if object.is_null() || depth > MAX_FORM_DEPTH {
        return None;
    }
    let kind = unsafe { api.FPDFPageObj_GetType(object) };
    if kind != FPDF_PAGEOBJ_IMAGE as i32 && kind != FPDF_PAGEOBJ_FORM as i32 {
        return None;
    }
    let mut matrix = FS_MATRIX {
        a: 0.,
        b: 0.,
        c: 0.,
        d: 0.,
        e: 0.,
        f: 0.,
    };
    if unsafe { api.FPDFPageObj_GetMatrix(object, &mut matrix) } == 0 {
        return None;
    }
    // Map the point into this object's local space. Image objects occupy the
    // unit square, and children of a form use their own local transforms.
    let FS_MATRIX { a, b, c, d, e, f } = matrix;
    let det = a * d - b * c;
    if det == 0. || !det.is_finite() {
        return None;
    }
    let u = (d * (x - e) - c * (y - f)) / det;
    let v = (a * (y - f) - b * (x - e)) / det;
    if kind == FPDF_PAGEOBJ_IMAGE as i32 {
        return ((0. ..=1.).contains(&u) && (0. ..=1.).contains(&v)).then_some(object);
    }
    let count = unsafe { api.FPDFFormObj_CountObjects(object) };
    (0..count).rev().find_map(|index| {
        let child = unsafe { api.FPDFFormObj_GetObject(object, index as _) };
        hit_image(api, child, (u, v), depth + 1)
    })
}

fn page_images(
    api: &dyn PdfiumLibraryBindings,
    document: FPDF_DOCUMENT,
    page: FPDF_PAGE,
) -> Vec<Result<PageImage, SkipReason>> {
    let mut objects = Vec::new();
    let count = unsafe { api.FPDFPage_CountObjects(page) };
    for index in 0..count.max(0) {
        let object = unsafe { api.FPDFPage_GetObject(page, index) };
        collect(api, object, 0, &mut objects);
    }
    objects
        .into_iter()
        .map(|object| extract(api, document, page, object))
        .collect()
}

/// Image objects under `object` in drawing order, entering Form XObjects.
fn collect(
    api: &dyn PdfiumLibraryBindings,
    object: FPDF_PAGEOBJECT,
    depth: usize,
    out: &mut Vec<FPDF_PAGEOBJECT>,
) {
    if object.is_null() {
        return;
    }
    let kind = unsafe { api.FPDFPageObj_GetType(object) };
    if kind == FPDF_PAGEOBJ_IMAGE as i32 {
        out.push(object);
    } else if kind == FPDF_PAGEOBJ_FORM as i32 && depth < MAX_FORM_DEPTH {
        let count = unsafe { api.FPDFFormObj_CountObjects(object) };
        for index in 0..count.max(0) {
            let child = unsafe { api.FPDFFormObj_GetObject(object, index as _) };
            collect(api, child, depth + 1, out);
        }
    }
}

fn extract(
    api: &dyn PdfiumLibraryBindings,
    document: FPDF_DOCUMENT,
    page: FPDF_PAGE,
    object: FPDF_PAGEOBJECT,
) -> Result<PageImage, SkipReason> {
    let (mut width, mut height) = (0, 0);
    if unsafe { api.FPDFImageObj_GetImagePixelSize(object, &mut width, &mut height) } == 0
        || width == 0
        || height == 0
    {
        return Err(SkipReason::Unreadable);
    }
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(SkipReason::TooLarge { width, height });
    }
    let rgba = render_at_pixel_size(api, document, page, object, width, height)
        .ok_or(SkipReason::Unreadable)?;
    let has_alpha = rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 255);
    if !has_alpha {
        if let Some(jpeg) = passthrough_jpeg(api, page, object, width, height) {
            return Ok(PageImage {
                format: ImageFormat::Jpeg,
                width,
                height,
                has_alpha,
                bytes: jpeg,
            });
        }
    }
    let bytes = encode_png(&rgba, width, height, has_alpha).ok_or(SkipReason::Unreadable)?;
    Ok(PageImage {
        format: ImageFormat::Png,
        width,
        height,
        has_alpha,
        bytes,
    })
}

/// The raw stream of a plain grey or RGB JPEG, or `None` when it must be converted.
fn passthrough_jpeg(
    api: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
    object: FPDF_PAGEOBJECT,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let filters = unsafe { api.FPDFImageObj_GetImageFilterCount(object) };
    // Inline images may use the abbreviation `DCT`.
    if filters != 1 || !matches!(filter_name(api, object, 0)?.as_str(), "DCTDecode" | "DCT") {
        return None;
    }
    let mut metadata = FPDF_IMAGEOBJ_METADATA {
        width: 0,
        height: 0,
        horizontal_dpi: 0.,
        vertical_dpi: 0.,
        bits_per_pixel: 0,
        colorspace: 0,
        marked_content_id: 0,
    };
    if unsafe { api.FPDFImageObj_GetImageMetadata(object, page, &mut metadata) } == 0 {
        return None;
    }
    // CMYK, Lab, Separation, DeviceN and Indexed need conversion; so does a
    // missing colour space (an image mask).
    if !matches!(
        metadata.colorspace,
        COLORSPACE_DEVICE_GRAY
            | COLORSPACE_DEVICE_RGB
            | COLORSPACE_CAL_GRAY
            | COLORSPACE_CAL_RGB
            | COLORSPACE_ICC_BASED
    ) {
        return None;
    }
    let raw = raw_data(api, object)?;
    let frame = jpeg_frame(&raw)?;
    (matches!(frame.components, 1 | 3)
        && u32::from(frame.width) == width
        && u32::from(frame.height) == height)
        .then_some(raw)
}

fn filter_name(
    api: &dyn PdfiumLibraryBindings,
    object: FPDF_PAGEOBJECT,
    index: i32,
) -> Option<String> {
    let len = unsafe { api.FPDFImageObj_GetImageFilter(object, index, null_mut(), 0) };
    if len == 0 {
        return None;
    }
    let mut buffer = vec![0u8; len as usize];
    let written =
        unsafe { api.FPDFImageObj_GetImageFilter(object, index, buffer.as_mut_ptr().cast(), len) };
    if written != len {
        return None;
    }
    buffer.pop(); // NUL terminator
    String::from_utf8(buffer).ok()
}

fn raw_data(api: &dyn PdfiumLibraryBindings, object: FPDF_PAGEOBJECT) -> Option<Vec<u8>> {
    let len = unsafe { api.FPDFImageObj_GetImageDataRaw(object, null_mut(), 0) };
    if len == 0 {
        return None;
    }
    let mut buffer = vec![0u8; len as usize];
    let written =
        unsafe { api.FPDFImageObj_GetImageDataRaw(object, buffer.as_mut_ptr().cast(), len) };
    (written == len).then_some(buffer)
}

/// Render the image object alone, one image pixel per bitmap pixel, as
/// non-premultiplied RGBA. The object's matrix is restored afterwards.
fn render_at_pixel_size(
    api: &dyn PdfiumLibraryBindings,
    document: FPDF_DOCUMENT,
    page: FPDF_PAGE,
    object: FPDF_PAGEOBJECT,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let mut original = FS_MATRIX {
        a: 0.,
        b: 0.,
        c: 0.,
        d: 0.,
        e: 0.,
        f: 0.,
    };
    if unsafe { api.FPDFPageObj_GetMatrix(object, &mut original) } == 0 {
        return None;
    }
    // FPDFImageObj_GetRenderedBitmap sizes its output from matrix a/d and
    // draws with the full matrix, so an upright pixel-sized matrix gives the
    // image at its own resolution, independent of placement or rotation.
    let native = FS_MATRIX {
        a: width as f32,
        b: 0.,
        c: 0.,
        d: height as f32,
        e: 0.,
        f: 0.,
    };
    if unsafe { api.FPDFPageObj_SetMatrix(object, &native) } == 0 {
        return None;
    }
    let bitmap = unsafe { api.FPDFImageObj_GetRenderedBitmap(document, page, object) };
    unsafe { api.FPDFPageObj_SetMatrix(object, &original) };
    if bitmap.is_null() {
        return None;
    }
    let rgba = bitmap_rgba(api, bitmap, width, height);
    unsafe { api.FPDFBitmap_Destroy(bitmap) };
    rgba
}

fn bitmap_rgba(
    api: &dyn PdfiumLibraryBindings,
    bitmap: FPDF_BITMAP,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let (w, h, stride, format, buffer) = unsafe {
        (
            api.FPDFBitmap_GetWidth(bitmap),
            api.FPDFBitmap_GetHeight(bitmap),
            api.FPDFBitmap_GetStride(bitmap),
            api.FPDFBitmap_GetFormat(bitmap),
            api.FPDFBitmap_GetBuffer(bitmap),
        )
    };
    if w != width as i32 || h != height as i32 || buffer.is_null() || stride <= 0 {
        return None;
    }
    let source_bpp = match format {
        BITMAP_GRAY => 1,
        BITMAP_BGR => 3,
        BITMAP_BGRX | BITMAP_BGRA => 4,
        _ => return None,
    };
    let (width, height, stride) = (width as usize, height as usize, stride as usize);
    if stride < width * source_bpp {
        return None;
    }
    // SAFETY: PDFium owns `stride * height` bytes until FPDFBitmap_Destroy.
    let data = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), stride * height) };
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in data.chunks_exact(stride) {
        for pixel in row[..width * source_bpp].chunks_exact(source_bpp) {
            rgba.extend_from_slice(&match format {
                BITMAP_GRAY => [pixel[0], pixel[0], pixel[0], 255],
                BITMAP_BGRA => [pixel[2], pixel[1], pixel[0], pixel[3]],
                _ => [pixel[2], pixel[1], pixel[0], 255],
            });
        }
    }
    Some(rgba)
}

fn encode_png(rgba: &[u8], width: u32, height: u32, alpha: bool) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    let result = if alpha {
        encoder.write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
    } else {
        let rgb: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        encoder.write_image(&rgb, width, height, image::ExtendedColorType::Rgb8)
    };
    result.ok().map(|()| out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JpegFrame {
    pub(crate) width: u16,
    pub(crate) height: u16,
    pub(crate) components: u8,
}

/// The first SOF segment of a JPEG stream.
pub(crate) fn jpeg_frame(data: &[u8]) -> Option<JpegFrame> {
    if data.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xFF {
            return None;
        }
        // Fill bytes may precede a marker.
        while *data.get(at + 1)? == 0xFF {
            at += 1;
        }
        let marker = *data.get(at + 1)?;
        at += 2;
        if matches!(marker, 0x01 | 0xD0..=0xD7) {
            continue;
        }
        let len = usize::from(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
        if len < 2 {
            return None;
        }
        // SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let segment = data.get(at + 2..at + len)?;
            if segment.len() < 6 {
                return None;
            }
            return Some(JpegFrame {
                height: u16::from_be_bytes([segment[1], segment[2]]),
                width: u16::from_be_bytes([segment[3], segment[4]]),
                components: segment[5],
            });
        }
        if marker == 0xDA {
            return None; // scan data before any frame header
        }
        at += len;
    }
}
