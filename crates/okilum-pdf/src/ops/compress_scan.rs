//! Lossy scan PDF compression (#3884, epic #3369).
//!
//! Downsamples supported opaque scan images (DCT/JPEG, Flate, or raw RGB/Gray
//! at 8 bpc without SMask/Mask/Decode/ImageMask) to ~150 dpi effective
//! resolution based on their displayed page size, re-encodes them as JPEG at
//! quality 75, and replaces an image only when the result is smaller.
//!
//! Reuses the lossless source preflight (`preflight_document`), verifies page
//! geometry, order, searchable text, document outline, and the complete object
//! graph before atomic publication, and writes nothing when total output is
//! not strictly smaller.

use super::compress::{
    build_object_graph_baseline, preflight_document, sha256_bytes, verify_object_graph_baseline,
    CompressError, RecompressedImageMeta, MAX_COMPRESS_BYTES,
};
use crate::output::{check_cancel, verification_ink};
use crate::{
    write_output, OpenError, OutputCheck, OutputError, OutputTarget, PdfDocument, PublishedOutput,
};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{resize, FilterType};
use image::{
    DynamicImage, ExtendedColorType, GrayImage, ImageFormat, ImageReader, Limits, RgbImage,
};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId, Stream};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Cursor;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Target effective image resolution (DPI) for lossy scan compression (#3884).
pub const SCAN_TARGET_DPI: f64 = 150.0;

/// JPEG quality (1..=100) for lossy scan compression (#3884).
pub const SCAN_JPEG_QUALITY: u8 = 75;

const MAX_IMAGE_DIM: u32 = 32_768;
const MAX_IMAGE_PIXELS: u64 = 64_000_000;
const MAX_CONTENT_STREAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_CTM_STACK_DEPTH: usize = 128;
const MAX_FORM_RECURSION_DEPTH: usize = 8;
const MAX_FORM_INVOCATIONS_PER_PAGE: usize = 10_000;
const MAX_OPERATORS_PER_PAGE: usize = 5_000_000;
const MAX_OPERATORS_PER_DOCUMENT: usize = 50_000_000;

/// Summary of image XObjects inspected during lossy scan compression.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanImageReport {
    /// Total reachable image XObjects inspected.
    pub total_images: usize,
    /// Image XObjects recompressed and replaced because the JPEG result was smaller.
    pub recompressed_images: usize,
    /// Image XObjects left byte-identical (unsupported, non-opaque, unplaced, or no smaller).
    pub unchanged_images: usize,
}

/// Result of attempting lossy scan compression on a PDF file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanCompressOutcome {
    /// A strictly smaller, verified sibling PDF was atomically published.
    Compressed {
        published: PublishedOutput,
        original_bytes: u64,
        compressed_bytes: u64,
        images: ScanImageReport,
    },
    /// Compression produced no size reduction; no sibling copy was created.
    NoSavings {
        original_bytes: u64,
        candidate_bytes: u64,
        images: ScanImageReport,
    },
}

/// Downsample (~150 dpi) and JPEG-recompress (quality 75) supported opaque scan
/// images in `bytes`, publishing a verified `<stem> (compressed).pdf` sibling
/// copy only when strictly smaller than the source.
///
/// The source file is never modified. Encrypted, signed, incrementally updated,
/// damaged-xref, and oversized PDFs are refused by the shared lossless preflight.
pub fn save_scan_compressed_copy_with_cancel(
    source_path: &Path,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<ScanCompressOutcome, CompressError> {
    save_scan_compressed_copy_with_limit(source_path, bytes, MAX_COMPRESS_BYTES, cancel)
}

fn save_scan_compressed_copy_with_limit(
    source_path: &Path,
    bytes: &[u8],
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<ScanCompressOutcome, CompressError> {
    let original_bytes = bytes.len() as u64;

    let (proposed, graph_baseline, report) = {
        let (mut lopdf_doc, reachable) = preflight_document(bytes, max_bytes, cancel)?;

        // Collect maximum displayed size (in inches) for each drawn image XObject,
        // and any images reachable from unwalked or unmeasured contexts (/AP,
        // /Pattern, Type3 fonts, /ExtGState, deep Forms, unparsed pages, q overflow).
        let placement_scan = collect_image_placements(&lopdf_doc, cancel)?;

        let image_ids: Vec<ObjectId> = reachable
            .iter()
            .copied()
            .filter(|id| is_image_xobject(&lopdf_doc, *id))
            .collect();

        let mut report = ScanImageReport {
            total_images: image_ids.len(),
            recompressed_images: 0,
            unchanged_images: 0,
        };
        let mut recompressed_meta: BTreeMap<ObjectId, RecompressedImageMeta> = BTreeMap::new();

        for id in image_ids {
            if cancel.load(Ordering::Acquire) {
                return Err(CompressError::Cancelled);
            }
            if placement_scan.unmeasured.contains(&id) {
                report.unchanged_images += 1;
                continue;
            }
            let Some(&displayed_in) = placement_scan.placements.get(&id) else {
                report.unchanged_images += 1;
                continue;
            };
            let Some(replacement) = try_recompress_image_object(&lopdf_doc, id, displayed_in)
            else {
                report.unchanged_images += 1;
                continue;
            };

            if let Some(Object::Stream(stream)) = lopdf_doc.objects.get_mut(&id) {
                let raw_hash = sha256_bytes(&replacement.jpeg_bytes);
                stream.content = replacement.jpeg_bytes;
                stream
                    .dict
                    .set("Filter", Object::Name(b"DCTDecode".to_vec()));
                stream.dict.remove(b"DecodeParms");
                stream
                    .dict
                    .set("Width", Object::Integer(i64::from(replacement.new_width)));
                stream
                    .dict
                    .set("Height", Object::Integer(i64::from(replacement.new_height)));
                stream
                    .dict
                    .set("Length", Object::Integer(stream.content.len() as i64));
                recompressed_meta.insert(
                    id,
                    RecompressedImageMeta {
                        original_width: replacement.original_width,
                        original_height: replacement.original_height,
                        new_width: replacement.new_width,
                        new_height: replacement.new_height,
                        raw_hash,
                    },
                );
                report.recompressed_images += 1;
            } else {
                report.unchanged_images += 1;
            }
        }

        if report.recompressed_images == 0 {
            return Ok(ScanCompressOutcome::NoSavings {
                original_bytes,
                candidate_bytes: original_bytes,
                images: report,
            });
        }

        if cancel.load(Ordering::Acquire) {
            return Err(CompressError::Cancelled);
        }

        let baseline = build_object_graph_baseline(
            &lopdf_doc,
            reachable,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &recompressed_meta,
        );

        let mut proposed = Vec::with_capacity(bytes.len());
        lopdf_doc
            .save_to(&mut proposed)
            .map_err(|error| CompressError::SaveFailed(error.to_string()))?;

        // `lopdf_doc` drops here before PDFium opens the source document.
        (proposed, baseline, report)
    };

    let candidate_bytes = proposed.len() as u64;
    if candidate_bytes >= original_bytes {
        return Ok(ScanCompressOutcome::NoSavings {
            original_bytes,
            candidate_bytes,
            images: report,
        });
    }

    // Open source with PDFium, capture per-page baseline, then drop PDFium
    // source before `write_output` stages and verifies the compressed copy.
    let (expected_pages, expected_sizes, expected_outline, expected_texts, expected_has_ink) = {
        let source = PdfDocument::open(bytes.to_vec(), None).map_err(|error| match error {
            OpenError::NeedsPassword => CompressError::Encrypted,
            other => CompressError::Open(other),
        })?;
        if source.encryption().is_some() {
            return Err(CompressError::Encrypted);
        }
        let expected_pages = source.sizes().len();
        let expected_sizes = source.sizes().to_vec();
        let expected_outline = source.outline();
        let mut expected_texts = Vec::with_capacity(expected_pages);
        let mut expected_has_ink = Vec::with_capacity(expected_pages);
        for index in 0..expected_pages {
            check_cancel(Some(cancel)).map_err(|_| CompressError::Cancelled)?;
            let text = source.page_text(index).ok_or_else(|| {
                CompressError::Unreadable(format!("could not read text on page {}", index + 1))
            })?;
            expected_texts.push(text);
            let ink = verification_ink(&source, index).map_err(|error| match error {
                OutputError::Cancelled => CompressError::Cancelled,
                other => CompressError::Output(other),
            })?;
            expected_has_ink.push(ink > 0);
        }
        (
            expected_pages,
            expected_sizes,
            expected_outline,
            expected_texts,
            expected_has_ink,
        )
    };

    // Stage in a temp file in the same directory, verify readback, and atomically publish.
    let target =
        OutputTarget::tagged_next_to(source_path, "compressed").map_err(CompressError::Output)?;
    let check = OutputCheck::new()
        .expected_pages(expected_pages)
        .require_unencrypted()
        .with_cancel(cancel)
        .with_post_condition(move |verified| {
            if verified.bytes.len() as u64 >= original_bytes {
                return Err(format!(
                    "compressed output ({} bytes) is not smaller than original ({original_bytes} bytes)",
                    verified.bytes.len()
                ));
            }
            if verified.document.sizes().len() != expected_sizes.len() {
                return Err("compressed PDF page size count differs".into());
            }
            for (index, (got, want)) in verified
                .document
                .sizes()
                .iter()
                .zip(&expected_sizes)
                .enumerate()
            {
                if (got.width - want.width).abs() > 0.01 || (got.height - want.height).abs() > 0.01
                {
                    return Err(format!("page {} size changed after compression", index + 1));
                }
            }
            for (index, want_text) in expected_texts.iter().enumerate() {
                let got_text = verified.document.page_text(index).ok_or_else(|| {
                    format!("could not read text on compressed page {}", index + 1)
                })?;
                if got_text != *want_text {
                    return Err(format!("page {} text changed after compression", index + 1));
                }
            }
            for (index, (&had_ink, &got_ink)) in expected_has_ink
                .iter()
                .zip(verified.page_ink)
                .enumerate()
            {
                if had_ink && got_ink == 0 {
                    return Err(format!(
                        "page {} rendered blank after scan compression",
                        index + 1
                    ));
                }
            }
            if verified.document.outline() != expected_outline {
                return Err("document outline changed after compression".into());
            }

            let reopened = Document::load_mem_with_options(
                verified.bytes,
                LoadOptions {
                    strict: true,
                    ..Default::default()
                },
            )
            .map_err(|error| format!("lopdf strict reopen failed: {error}"))?;
            if reopened.was_encrypted() || reopened.trailer.has(b"Encrypt") {
                return Err("compressed PDF unexpectedly carries encryption".into());
            }
            if reopened.get_pages().len() != expected_pages {
                return Err(format!(
                    "lopdf reads {} pages, expected {expected_pages}",
                    reopened.get_pages().len()
                ));
            }
            verify_object_graph_baseline(&reopened, &graph_baseline)?;
            Ok(())
        });

    let published = write_output(source_path, &target, None, &proposed, check).map_err(
        |error| match error {
            OutputError::Cancelled => CompressError::Cancelled,
            other => CompressError::Output(other),
        },
    )?;

    Ok(ScanCompressOutcome::Compressed {
        published,
        original_bytes,
        compressed_bytes: candidate_bytes,
        images: report,
    })
}

#[derive(Debug, Clone, Copy)]
struct DisplayedSizeInches {
    width: f64,
    height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupportedColorSpace {
    DeviceRgb,
    DeviceGray,
}

impl SupportedColorSpace {
    fn channels(self) -> usize {
        match self {
            Self::DeviceRgb => 3,
            Self::DeviceGray => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupportedFilter {
    Raw,
    Flate,
    Dct,
}

struct ImageReplacement {
    original_width: u32,
    original_height: u32,
    new_width: u32,
    new_height: u32,
    jpeg_bytes: Vec<u8>,
}

/// Check that `(new_w, new_h)` preserves the aspect ratio of `(orig_w, orig_h)`
/// within integer rounding tolerance (at most 2%).
pub(super) fn aspect_ratios_match(orig_w: u32, orig_h: u32, new_w: u32, new_h: u32) -> bool {
    if orig_w == 0 || orig_h == 0 || new_w == 0 || new_h == 0 {
        return false;
    }
    let orig_ratio = f64::from(orig_w) / f64::from(orig_h);
    let new_ratio = f64::from(new_w) / f64::from(new_h);
    let rel_err = (new_ratio - orig_ratio).abs() / orig_ratio;
    let rounding_tol = (1.0 / f64::from(new_w)) + (1.0 / f64::from(new_h)) + 1e-6;
    rel_err <= rounding_tol.min(0.02)
}

fn try_recompress_image_object(
    doc: &Document,
    id: ObjectId,
    displayed_in: DisplayedSizeInches,
) -> Option<ImageReplacement> {
    let Object::Stream(stream) = doc.objects.get(&id)? else {
        return None;
    };
    let dict = &stream.dict;

    // Require an opaque image XObject with no masks or custom decode array.
    if dict.has(b"SMask") || dict.has(b"Mask") || dict.has(b"SMaskInData") || dict.has(b"Decode") {
        return None;
    }
    if let Ok(image_mask) = dict.get(b"ImageMask") {
        let resolved = resolve_object(doc, image_mask)?;
        if !matches!(resolved, Object::Boolean(false)) {
            return None;
        }
    }

    // Require 8 bits per component.
    let bpc = resolve_integer(doc, dict.get(b"BitsPerComponent").ok()?)?;
    if bpc != 8 {
        return None;
    }

    // Require positive bounded Width and Height.
    let orig_w = u32::try_from(resolve_integer(doc, dict.get(b"Width").ok()?)?).ok()?;
    let orig_h = u32::try_from(resolve_integer(doc, dict.get(b"Height").ok()?)?).ok()?;
    if orig_w == 0 || orig_h == 0 || orig_w > MAX_IMAGE_DIM || orig_h > MAX_IMAGE_DIM {
        return None;
    }
    let pixel_count = u64::from(orig_w).checked_mul(u64::from(orig_h))?;
    if pixel_count > MAX_IMAGE_PIXELS {
        return None;
    }

    // Require DeviceRGB or DeviceGray color space.
    let color_space = parse_supported_colorspace(doc, dict.get(b"ColorSpace").ok()?)?;

    // Reject non-empty DecodeParms (e.g. PNG predictors or non-standard JPEG transforms).
    if let Ok(parms) = dict.get(b"DecodeParms") {
        match resolve_object(doc, parms)? {
            Object::Null => {}
            Object::Dictionary(d) if d.is_empty() => {}
            _ => return None,
        }
    }

    let filter = parse_supported_filter(doc, dict.get(b"Filter").ok())?;

    // Decode into a verified pixel buffer.
    let decoded = decode_supported_image(stream, orig_w, orig_h, color_space, filter)?;

    // Compute target dimensions from the largest displayed size on any page.
    let eff_dpi_x = f64::from(orig_w) / displayed_in.width;
    let eff_dpi_y = f64::from(orig_h) / displayed_in.height;
    let eff_dpi = eff_dpi_x.min(eff_dpi_y);
    let (new_w, new_h) = if eff_dpi.is_finite() && eff_dpi > SCAN_TARGET_DPI {
        let scale = SCAN_TARGET_DPI / eff_dpi;
        let cand_w = ((f64::from(orig_w) * scale).round() as u32).clamp(1, orig_w);
        let cand_h = ((f64::from(orig_h) * scale).round() as u32).clamp(1, orig_h);
        if aspect_ratios_match(orig_w, orig_h, cand_w, cand_h) {
            (cand_w, cand_h)
        } else {
            (orig_w, orig_h)
        }
    } else {
        (orig_w, orig_h)
    };

    // Downsample when needed, then encode as baseline JPEG at SCAN_JPEG_QUALITY.
    let mut jpeg_bytes = Vec::new();
    match decoded {
        DecodedScanImage::Rgb(img) => {
            let resized = if (new_w, new_h) != (orig_w, orig_h) {
                resize(&img, new_w, new_h, FilterType::CatmullRom)
            } else {
                img
            };
            let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_bytes, SCAN_JPEG_QUALITY);
            encoder
                .encode(resized.as_raw(), new_w, new_h, ExtendedColorType::Rgb8)
                .ok()?;
        }
        DecodedScanImage::Gray(img) => {
            let resized = if (new_w, new_h) != (orig_w, orig_h) {
                resize(&img, new_w, new_h, FilterType::CatmullRom)
            } else {
                img
            };
            let mut encoder = JpegEncoder::new_with_quality(&mut jpeg_bytes, SCAN_JPEG_QUALITY);
            encoder
                .encode(resized.as_raw(), new_w, new_h, ExtendedColorType::L8)
                .ok()?;
        }
    }

    // Only replace the image when the re-encoded stream is strictly smaller.
    if jpeg_bytes.len() >= stream.content.len() {
        return None;
    }

    Some(ImageReplacement {
        original_width: orig_w,
        original_height: orig_h,
        new_width: new_w,
        new_height: new_h,
        jpeg_bytes,
    })
}

enum DecodedScanImage {
    Rgb(RgbImage),
    Gray(GrayImage),
}

fn decode_supported_image(
    stream: &Stream,
    width: u32,
    height: u32,
    color_space: SupportedColorSpace,
    filter: SupportedFilter,
) -> Option<DecodedScanImage> {
    let expected_len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(color_space.channels())?;

    match filter {
        SupportedFilter::Raw => {
            if stream.content.len() != expected_len {
                return None;
            }
            raw_pixels_to_image(stream.content.clone(), width, height, color_space)
        }
        SupportedFilter::Flate => {
            let raw = stream.decompressed_content_with_limit(expected_len).ok()?;
            if raw.len() != expected_len {
                return None;
            }
            raw_pixels_to_image(raw, width, height, color_space)
        }
        SupportedFilter::Dct => {
            let mut limits = Limits::default();
            limits.max_image_width = Some(width);
            limits.max_image_height = Some(height);
            limits.max_alloc = Some(
                u64::from(width)
                    .saturating_mul(u64::from(height))
                    .saturating_mul(4)
                    .saturating_add(4 * 1024 * 1024),
            );
            let mut reader =
                ImageReader::with_format(Cursor::new(&stream.content), ImageFormat::Jpeg);
            reader.limits(limits);
            let decoded = reader.decode().ok()?;
            if decoded.width() != width || decoded.height() != height {
                return None;
            }
            match (color_space, decoded) {
                (SupportedColorSpace::DeviceRgb, DynamicImage::ImageRgb8(rgb)) => {
                    Some(DecodedScanImage::Rgb(rgb))
                }
                (SupportedColorSpace::DeviceGray, DynamicImage::ImageLuma8(gray)) => {
                    Some(DecodedScanImage::Gray(gray))
                }
                _ => None,
            }
        }
    }
}

fn raw_pixels_to_image(
    raw: Vec<u8>,
    width: u32,
    height: u32,
    color_space: SupportedColorSpace,
) -> Option<DecodedScanImage> {
    match color_space {
        SupportedColorSpace::DeviceRgb => {
            RgbImage::from_raw(width, height, raw).map(DecodedScanImage::Rgb)
        }
        SupportedColorSpace::DeviceGray => {
            GrayImage::from_raw(width, height, raw).map(DecodedScanImage::Gray)
        }
    }
}

fn parse_supported_colorspace(doc: &Document, obj: &Object) -> Option<SupportedColorSpace> {
    match resolve_object(doc, obj)? {
        Object::Name(name) if name == b"DeviceRGB" => Some(SupportedColorSpace::DeviceRgb),
        Object::Name(name) if name == b"DeviceGray" => Some(SupportedColorSpace::DeviceGray),
        _ => None,
    }
}

fn parse_supported_filter(doc: &Document, obj: Option<&Object>) -> Option<SupportedFilter> {
    let Some(obj) = obj else {
        return Some(SupportedFilter::Raw);
    };
    let resolved = resolve_object(doc, obj)?;
    let name = match resolved {
        Object::Name(name) => name.as_slice(),
        Object::Array(items) if items.len() == 1 => match resolve_object(doc, &items[0])? {
            Object::Name(name) => name.as_slice(),
            _ => return None,
        },
        _ => return None,
    };
    match name {
        b"FlateDecode" => Some(SupportedFilter::Flate),
        b"DCTDecode" => Some(SupportedFilter::Dct),
        _ => None,
    }
}

fn resolve_object<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    let mut current = obj;
    for _ in 0..8 {
        match current {
            Object::Reference(id) => current = doc.objects.get(id)?,
            other => return Some(other),
        }
    }
    None
}

fn resolve_integer(doc: &Document, obj: &Object) -> Option<i64> {
    match resolve_object(doc, obj)? {
        Object::Integer(v) => Some(*v),
        _ => None,
    }
}

fn object_as_f64(obj: &Object) -> Option<f64> {
    match *obj {
        Object::Integer(v) => Some(v as f64),
        Object::Real(v) => Some(f64::from(v)),
        _ => None,
    }
}

fn multiply_matrix(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

struct PlacementScan {
    placements: BTreeMap<ObjectId, DisplayedSizeInches>,
    unmeasured: BTreeSet<ObjectId>,
    operators_visited: usize,
    form_decodes: usize,
}

enum CachedForm {
    Parsed {
        content: Rc<Content>,
        decoded_len: usize,
    },
    ParseFailed,
}

struct DocumentWalkState {
    forms: BTreeMap<ObjectId, CachedForm>,
    scanned_form_resources: BTreeSet<ObjectId>,
    marked_unmeasured_objects: BTreeSet<ObjectId>,
    remaining_operators: usize,
}

impl DocumentWalkState {
    fn new(max_document_operators: usize) -> Self {
        Self {
            forms: BTreeMap::new(),
            scanned_form_resources: BTreeSet::new(),
            marked_unmeasured_objects: BTreeSet::new(),
            remaining_operators: max_document_operators,
        }
    }
}

struct PageWalkBudget {
    remaining_content_bytes: usize,
    remaining_form_invocations: usize,
    remaining_operators: usize,
    charged_forms: BTreeSet<ObjectId>,
    failed_forms: BTreeSet<ObjectId>,
    work_exhausted: bool,
}

impl PageWalkBudget {
    fn new(content_limit: usize, max_form_invocations: usize, max_page_operators: usize) -> Self {
        Self {
            remaining_content_bytes: content_limit,
            remaining_form_invocations: max_form_invocations,
            remaining_operators: max_page_operators,
            charged_forms: BTreeSet::new(),
            failed_forms: BTreeSet::new(),
            work_exhausted: false,
        }
    }
}

fn mark_form_unmeasured(
    doc: &Document,
    form_id: ObjectId,
    inherited_resources: bool,
    form_resources: &Dictionary,
    visited: &mut BTreeSet<ObjectId>,
    unmeasured: &mut BTreeSet<ObjectId>,
) {
    mark_reachable_images_unmeasured(doc, &Object::Reference(form_id), visited, unmeasured);
    if inherited_resources {
        mark_reachable_images_unmeasured(
            doc,
            &Object::Dictionary(form_resources.clone()),
            visited,
            unmeasured,
        );
    }
}

fn is_image_xobject(doc: &Document, id: ObjectId) -> bool {
    matches!(
        doc.objects.get(&id),
        Some(Object::Stream(stream))
            if matches!(
                stream.dict.get(b"Subtype"),
                Ok(Object::Name(name)) if name == b"Image"
            )
    )
}

/// Mark every Image XObject reachable from `root` (skipping `/P` and `/Parent`
/// back-pointers so page trees are not traversed upward) as unmeasured.
///
/// Shares `visited` across calls within one scan so each object in the document
/// graph is expanded at most once even under repeated depth-limit or failure hits.
fn mark_reachable_images_unmeasured(
    doc: &Document,
    root: &Object,
    visited: &mut BTreeSet<ObjectId>,
    unmeasured: &mut BTreeSet<ObjectId>,
) {
    let mut queue = VecDeque::new();
    enqueue_non_parent_refs(root, &mut queue);

    while let Some(id) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        let Some(object) = doc.objects.get(&id) else {
            continue;
        };
        if is_image_xobject(doc, id) {
            unmeasured.insert(id);
        }
        enqueue_non_parent_refs(object, &mut queue);
    }
}

fn enqueue_non_parent_refs(object: &Object, queue: &mut VecDeque<ObjectId>) {
    match object {
        Object::Reference(id) => queue.push_back(*id),
        Object::Array(items) => {
            for item in items {
                enqueue_non_parent_refs(item, queue);
            }
        }
        Object::Dictionary(dict) => {
            for (key, value) in dict.iter() {
                if key.as_slice() == b"Parent" || key.as_slice() == b"P" {
                    continue;
                }
                enqueue_non_parent_refs(value, queue);
            }
        }
        Object::Stream(stream) => {
            for (key, value) in stream.dict.iter() {
                if key.as_slice() == b"Parent" || key.as_slice() == b"P" {
                    continue;
                }
                enqueue_non_parent_refs(value, queue);
            }
        }
        _ => {}
    }
}

/// Mark images reachable from unwalked entries of a `/Resources` dictionary
/// (`/Pattern`, `/ExtGState`, and Type3 `/Font` resources/CharProcs).
fn mark_unwalked_resource_images(
    doc: &Document,
    resources: &Dictionary,
    visited: &mut BTreeSet<ObjectId>,
    unmeasured: &mut BTreeSet<ObjectId>,
) {
    if let Ok(patterns) = resources.get(b"Pattern") {
        mark_reachable_images_unmeasured(doc, patterns, visited, unmeasured);
    }
    if let Ok(ext_gstate) = resources.get(b"ExtGState") {
        mark_reachable_images_unmeasured(doc, ext_gstate, visited, unmeasured);
    }
    if let Some(Object::Dictionary(fonts)) = resources
        .get(b"Font")
        .ok()
        .and_then(|o| resolve_object(doc, o))
    {
        for (_, font_ref) in fonts.iter() {
            if let Some(Object::Dictionary(font_dict)) = resolve_object(doc, font_ref) {
                if matches!(
                    font_dict.get(b"Subtype"),
                    Ok(Object::Name(name)) if name == b"Type3"
                ) {
                    mark_reachable_images_unmeasured(doc, font_ref, visited, unmeasured);
                }
            }
        }
    }
}

fn collect_image_placements(
    doc: &Document,
    cancel: &AtomicBool,
) -> Result<PlacementScan, CompressError> {
    collect_image_placements_with_limits(
        doc,
        MAX_CONTENT_STREAM_BYTES,
        MAX_FORM_INVOCATIONS_PER_PAGE,
        MAX_OPERATORS_PER_PAGE,
        MAX_OPERATORS_PER_DOCUMENT,
        cancel,
    )
}

#[cfg(test)]
fn collect_image_placements_with_limit(
    doc: &Document,
    content_limit: usize,
    cancel: &AtomicBool,
) -> Result<PlacementScan, CompressError> {
    collect_image_placements_with_limits(
        doc,
        content_limit,
        MAX_FORM_INVOCATIONS_PER_PAGE,
        MAX_OPERATORS_PER_PAGE,
        MAX_OPERATORS_PER_DOCUMENT,
        cancel,
    )
}

fn collect_image_placements_with_limits(
    doc: &Document,
    content_limit: usize,
    max_form_invocations: usize,
    max_page_operators: usize,
    max_document_operators: usize,
    cancel: &AtomicBool,
) -> Result<PlacementScan, CompressError> {
    let mut scan = PlacementScan {
        placements: BTreeMap::new(),
        unmeasured: BTreeSet::new(),
        operators_visited: 0,
        form_decodes: 0,
    };
    let mut doc_state = DocumentWalkState::new(max_document_operators);

    // Any image referenced from AcroForm (e.g., widget appearance streams /AP
    // or /DR) is outside page content streams and must stay untouched.
    if let Some(Object::Dictionary(catalog)) = doc
        .trailer
        .get(b"Root")
        .ok()
        .and_then(|o| resolve_object(doc, o))
    {
        if let Ok(acroform) = catalog.get(b"AcroForm") {
            mark_reachable_images_unmeasured(
                doc,
                acroform,
                &mut doc_state.marked_unmeasured_objects,
                &mut scan.unmeasured,
            );
        }
    }

    for (_page_num, page_id) in doc.get_pages() {
        if cancel.load(Ordering::Acquire) {
            return Err(CompressError::Cancelled);
        }
        let Some(Object::Dictionary(page_dict)) = doc.objects.get(&page_id) else {
            continue;
        };

        // Mark any images reachable from page annotations (e.g. /AP appearance streams).
        if let Ok(annots) = page_dict.get(b"Annots") {
            mark_reachable_images_unmeasured(
                doc,
                annots,
                &mut doc_state.marked_unmeasured_objects,
                &mut scan.unmeasured,
            );
        }

        let Some(resources) = resolve_page_resources(doc, page_dict) else {
            continue;
        };
        mark_unwalked_resource_images(
            doc,
            resources,
            &mut doc_state.marked_unmeasured_objects,
            &mut scan.unmeasured,
        );

        let user_unit = page_dict
            .get(b"UserUnit")
            .ok()
            .and_then(|o| resolve_object(doc, o))
            .and_then(object_as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);

        // If the page has no /Contents, nothing is drawn on it. If /Contents is
        // present but fails to decode (or exceeds `content_limit` or the
        // document operator cap), fail safe by marking every image reachable
        // from this page's /Resources as unmeasured.
        if !page_dict.has(b"Contents") {
            continue;
        }
        if doc_state.remaining_operators == 0 {
            mark_reachable_images_unmeasured(
                doc,
                &Object::Dictionary(resources.clone()),
                &mut doc_state.marked_unmeasured_objects,
                &mut scan.unmeasured,
            );
            continue;
        }
        let mut page_budget =
            PageWalkBudget::new(content_limit, max_form_invocations, max_page_operators);
        let Some(content_bytes) =
            collect_page_content_bytes(doc, page_dict, page_budget.remaining_content_bytes)
        else {
            mark_reachable_images_unmeasured(
                doc,
                &Object::Dictionary(resources.clone()),
                &mut doc_state.marked_unmeasured_objects,
                &mut scan.unmeasured,
            );
            continue;
        };
        page_budget.remaining_content_bytes = page_budget
            .remaining_content_bytes
            .saturating_sub(content_bytes.len());
        let Ok(page_content) = Content::decode(&content_bytes) else {
            mark_reachable_images_unmeasured(
                doc,
                &Object::Dictionary(resources.clone()),
                &mut doc_state.marked_unmeasured_objects,
                &mut scan.unmeasured,
            );
            continue;
        };
        if !walk_operations(
            doc,
            &page_content.operations,
            resources,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            user_unit,
            0,
            &mut page_budget,
            &mut doc_state,
            &mut scan,
            cancel,
        )? {
            mark_reachable_images_unmeasured(
                doc,
                &Object::Dictionary(resources.clone()),
                &mut doc_state.marked_unmeasured_objects,
                &mut scan.unmeasured,
            );
        }
    }
    Ok(scan)
}

fn resolve_page_resources<'a>(
    doc: &'a Document,
    page_dict: &'a Dictionary,
) -> Option<&'a Dictionary> {
    let mut current = page_dict;
    for _ in 0..16 {
        if let Ok(res_obj) = current.get(b"Resources") {
            if let Some(Object::Dictionary(dict)) = resolve_object(doc, res_obj) {
                return Some(dict);
            }
        }
        let parent_ref = current.get(b"Parent").ok()?;
        let Object::Dictionary(parent_dict) = resolve_object(doc, parent_ref)? else {
            return None;
        };
        current = parent_dict;
    }
    None
}

fn collect_page_content_bytes(
    doc: &Document,
    page_dict: &Dictionary,
    content_limit: usize,
) -> Option<Vec<u8>> {
    let contents = page_dict.get(b"Contents").ok()?;
    let resolved = resolve_object(doc, contents)?;
    match resolved {
        Object::Stream(stream) => stream_decoded_bytes(stream, content_limit),
        Object::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                let Object::Stream(stream) = resolve_object(doc, item)? else {
                    return None;
                };
                let remaining = content_limit.checked_sub(out.len())?;
                let chunk = stream_decoded_bytes(stream, remaining)?;
                let sep = usize::from(!out.is_empty());
                if out.len().saturating_add(sep).saturating_add(chunk.len()) > content_limit {
                    return None;
                }
                if sep == 1 {
                    out.push(b'\n');
                }
                out.extend_from_slice(&chunk);
            }
            Some(out)
        }
        _ => None,
    }
}

fn stream_decoded_bytes(stream: &Stream, limit: usize) -> Option<Vec<u8>> {
    if stream.is_compressed() {
        stream.decompressed_content_with_limit(limit).ok()
    } else if stream.content.len() <= limit {
        Some(stream.content.clone())
    } else {
        None
    }
}

/// Returns `Ok(true)` if the operations were completely and reliably walked,
/// or `Ok(false)` if a graphics-state limit, operator work budget, or page
/// Form invocation cap overflowed (caller must mark reachable images from
/// `resources` as unmeasured).
#[allow(clippy::too_many_arguments)]
fn walk_operations(
    doc: &Document,
    operations: &[Operation],
    resources: &Dictionary,
    initial_ctm: [f64; 6],
    user_unit: f64,
    depth: usize,
    page_budget: &mut PageWalkBudget,
    doc_state: &mut DocumentWalkState,
    scan: &mut PlacementScan,
    cancel: &AtomicBool,
) -> Result<bool, CompressError> {
    let mut stack = vec![initial_ctm];
    for op in operations {
        if page_budget.remaining_operators == 0 || doc_state.remaining_operators == 0 {
            page_budget.work_exhausted = true;
            return Ok(false);
        }
        page_budget.remaining_operators -= 1;
        doc_state.remaining_operators -= 1;
        scan.operators_visited += 1;
        if scan.operators_visited.is_multiple_of(4096) && cancel.load(Ordering::Acquire) {
            return Err(CompressError::Cancelled);
        }

        match op.operator.as_str() {
            "q" => {
                if stack.len() >= MAX_CTM_STACK_DEPTH {
                    return Ok(false);
                }
                if let Some(&top) = stack.last() {
                    stack.push(top);
                }
            }
            "Q" => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            "cm" => {
                if op.operands.len() != 6 {
                    return Ok(false);
                }
                let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                    object_as_f64(&op.operands[0]),
                    object_as_f64(&op.operands[1]),
                    object_as_f64(&op.operands[2]),
                    object_as_f64(&op.operands[3]),
                    object_as_f64(&op.operands[4]),
                    object_as_f64(&op.operands[5]),
                ) else {
                    return Ok(false);
                };
                if !(a.is_finite()
                    && b.is_finite()
                    && c.is_finite()
                    && d.is_finite()
                    && e.is_finite()
                    && f.is_finite())
                {
                    return Ok(false);
                }
                if let Some(top) = stack.last_mut() {
                    *top = multiply_matrix([a, b, c, d, e, f], *top);
                }
            }
            "Do" => {
                let Some(Object::Name(xobj_name)) = op.operands.first() else {
                    continue;
                };
                let Some(Object::Dictionary(xobjects)) = resources
                    .get(b"XObject")
                    .ok()
                    .and_then(|o| resolve_object(doc, o))
                else {
                    continue;
                };
                let Some(Object::Reference(xobj_id)) = xobjects.get(xobj_name).ok() else {
                    continue;
                };
                let Some(Object::Stream(xobj_stream)) = doc.objects.get(xobj_id) else {
                    continue;
                };
                let Some(&ctm) = stack.last() else {
                    continue;
                };
                match xobj_stream.dict.get(b"Subtype") {
                    Ok(Object::Name(subtype)) if subtype == b"Image" => {
                        let disp_w_in = ctm[0].hypot(ctm[1]) * user_unit / 72.0;
                        let disp_h_in = ctm[2].hypot(ctm[3]) * user_unit / 72.0;
                        if disp_w_in.is_finite()
                            && disp_h_in.is_finite()
                            && disp_w_in > 1e-4
                            && disp_h_in > 1e-4
                        {
                            scan.placements
                                .entry(*xobj_id)
                                .and_modify(|existing| {
                                    existing.width = existing.width.max(disp_w_in);
                                    existing.height = existing.height.max(disp_h_in);
                                })
                                .or_insert(DisplayedSizeInches {
                                    width: disp_w_in,
                                    height: disp_h_in,
                                });
                        } else {
                            scan.unmeasured.insert(*xobj_id);
                        }
                    }
                    Ok(Object::Name(subtype)) if subtype == b"Form" => {
                        let own_resources = xobj_stream
                            .dict
                            .get(b"Resources")
                            .ok()
                            .and_then(|o| resolve_object(doc, o))
                            .and_then(|o| match o {
                                Object::Dictionary(d) => Some(d),
                                _ => None,
                            });
                        let form_resources = own_resources.unwrap_or(resources);
                        if let Some(own_res) = own_resources {
                            if doc_state.scanned_form_resources.insert(*xobj_id) {
                                mark_unwalked_resource_images(
                                    doc,
                                    own_res,
                                    &mut doc_state.marked_unmeasured_objects,
                                    &mut scan.unmeasured,
                                );
                            }
                        }

                        if cancel.load(Ordering::Acquire) {
                            return Err(CompressError::Cancelled);
                        }

                        if page_budget.remaining_form_invocations == 0 {
                            page_budget.work_exhausted = true;
                            return Ok(false);
                        }
                        page_budget.remaining_form_invocations -= 1;

                        if depth >= MAX_FORM_RECURSION_DEPTH {
                            mark_form_unmeasured(
                                doc,
                                *xobj_id,
                                own_resources.is_none(),
                                form_resources,
                                &mut doc_state.marked_unmeasured_objects,
                                &mut scan.unmeasured,
                            );
                            continue;
                        }

                        if page_budget.failed_forms.contains(xobj_id) {
                            if own_resources.is_none() {
                                mark_reachable_images_unmeasured(
                                    doc,
                                    &Object::Dictionary(form_resources.clone()),
                                    &mut doc_state.marked_unmeasured_objects,
                                    &mut scan.unmeasured,
                                );
                            }
                            continue;
                        }

                        let form_matrix = match xobj_stream.dict.get(b"Matrix") {
                            Err(_) => Some([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
                            Ok(m_obj) => resolve_object(doc, m_obj).and_then(|o| match o {
                                Object::Array(items) if items.len() == 6 => {
                                    let vals = [
                                        object_as_f64(&items[0])?,
                                        object_as_f64(&items[1])?,
                                        object_as_f64(&items[2])?,
                                        object_as_f64(&items[3])?,
                                        object_as_f64(&items[4])?,
                                        object_as_f64(&items[5])?,
                                    ];
                                    vals.iter().all(|v| v.is_finite()).then_some(vals)
                                }
                                _ => None,
                            }),
                        };
                        let Some(form_matrix) = form_matrix else {
                            mark_form_unmeasured(
                                doc,
                                *xobj_id,
                                own_resources.is_none(),
                                form_resources,
                                &mut doc_state.marked_unmeasured_objects,
                                &mut scan.unmeasured,
                            );
                            continue;
                        };

                        let form_content = match doc_state.forms.get(xobj_id) {
                            Some(CachedForm::Parsed {
                                content,
                                decoded_len,
                            }) => {
                                if page_budget.charged_forms.insert(*xobj_id) {
                                    if *decoded_len > page_budget.remaining_content_bytes {
                                        page_budget.failed_forms.insert(*xobj_id);
                                        mark_form_unmeasured(
                                            doc,
                                            *xobj_id,
                                            own_resources.is_none(),
                                            form_resources,
                                            &mut doc_state.marked_unmeasured_objects,
                                            &mut scan.unmeasured,
                                        );
                                        continue;
                                    }
                                    page_budget.remaining_content_bytes -= *decoded_len;
                                }
                                Rc::clone(content)
                            }
                            Some(CachedForm::ParseFailed) => {
                                mark_form_unmeasured(
                                    doc,
                                    *xobj_id,
                                    own_resources.is_none(),
                                    form_resources,
                                    &mut doc_state.marked_unmeasured_objects,
                                    &mut scan.unmeasured,
                                );
                                continue;
                            }
                            None => {
                                let Some(form_bytes) = stream_decoded_bytes(
                                    xobj_stream,
                                    page_budget.remaining_content_bytes,
                                ) else {
                                    page_budget.failed_forms.insert(*xobj_id);
                                    mark_form_unmeasured(
                                        doc,
                                        *xobj_id,
                                        own_resources.is_none(),
                                        form_resources,
                                        &mut doc_state.marked_unmeasured_objects,
                                        &mut scan.unmeasured,
                                    );
                                    continue;
                                };
                                scan.form_decodes += 1;
                                let decoded_len = form_bytes.len();
                                page_budget.remaining_content_bytes = page_budget
                                    .remaining_content_bytes
                                    .saturating_sub(decoded_len);
                                page_budget.charged_forms.insert(*xobj_id);
                                match Content::decode(&form_bytes) {
                                    Ok(parsed) => {
                                        let content = Rc::new(parsed);
                                        doc_state.forms.insert(
                                            *xobj_id,
                                            CachedForm::Parsed {
                                                content: Rc::clone(&content),
                                                decoded_len,
                                            },
                                        );
                                        content
                                    }
                                    Err(_) => {
                                        doc_state.forms.insert(*xobj_id, CachedForm::ParseFailed);
                                        mark_form_unmeasured(
                                            doc,
                                            *xobj_id,
                                            own_resources.is_none(),
                                            form_resources,
                                            &mut doc_state.marked_unmeasured_objects,
                                            &mut scan.unmeasured,
                                        );
                                        continue;
                                    }
                                }
                            }
                        };

                        if !walk_operations(
                            doc,
                            &form_content.operations,
                            form_resources,
                            multiply_matrix(form_matrix, ctm),
                            user_unit,
                            depth + 1,
                            page_budget,
                            doc_state,
                            scan,
                            cancel,
                        )? {
                            if page_budget.work_exhausted {
                                return Ok(false);
                            }
                            mark_form_unmeasured(
                                doc,
                                *xobj_id,
                                own_resources.is_none(),
                                form_resources,
                                &mut doc_state.marked_unmeasured_objects,
                                &mut scan.unmeasured,
                            );
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn make_textured_rgb_pixels(width: u32, height: u32, seed: u32) -> Vec<u8> {
        let mut pixels = vec![0u8; (width as usize) * (height as usize) * 3];
        let mut state = 0x9E37_79B9u32.wrapping_add(seed.wrapping_mul(0x3C6E_F35F));
        for y in 0..height as usize {
            for x in 0..width as usize {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((state >> 24) & 0x1F) as u8;
                let dark = (y % 48) >= 10 && (y % 48) <= 14 && x >= 60 && x + 60 < width as usize;
                let base = if dark { 40 + (grain / 2) } else { 215 + grain };
                let idx = (y * width as usize + x) * 3;
                pixels[idx] = base;
                pixels[idx + 1] = base.saturating_sub(4);
                pixels[idx + 2] = base.saturating_sub(10);
            }
        }
        pixels
    }

    fn make_textured_gray_pixels(width: u32, height: u32, seed: u32) -> Vec<u8> {
        let mut pixels = vec![0u8; (width as usize) * (height as usize)];
        let mut state = 0x517C_C1B7u32.wrapping_add(seed.wrapping_mul(0x27D4_EB2D));
        for y in 0..height as usize {
            for x in 0..width as usize {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((state >> 24) & 0x1F) as u8;
                let dark = (y % 40) >= 8 && (y % 40) <= 12 && x >= 40 && x + 40 < width as usize;
                pixels[y * width as usize + x] = if dark { 35 + (grain / 2) } else { 215 + grain };
            }
        }
        pixels
    }

    fn build_scan_pdf_flate_rgb_with_ocr() -> Vec<u8> {
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let mut kids = Vec::new();
        for page_no in 1..=2u32 {
            // 600x800 displayed at 216x288 pt (3x4 in => 200 dpi).
            let raw = make_textured_rgb_pixels(600, 800, page_no);
            let mut img_stream = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 600,
                    "Height" => 800,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                raw,
            );
            img_stream.compress().unwrap();
            let img_id = doc.add_object(img_stream);

            let mut content = Stream::new(
                dictionary! {},
                format!(
                    "q 216 0 0 288 72 400 cm /Im1 Do Q\nBT /F1 16 Tf 3 Tr 72 700 Td (Hidden OCR layer page {page_no}) Tj ET"
                )
                .into_bytes(),
            );
            content.compress().unwrap();
            let content_id = doc.add_object(content);

            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "CropBox" => vec![18.into(), 18.into(), 594.into(), 774.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font_id },
                    "XObject" => dictionary! { "Im1" => img_id },
                },
                "Contents" => content_id,
            });
            kids.push(Object::Reference(page_id));
        }

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 2,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn scan_compresses_flate_rgb_and_preserves_ocr_text_and_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Scan.pdf");
        let original = build_scan_pdf_flate_rgb_with_ocr();
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
                .expect("scan compression should succeed");

        let ScanCompressOutcome::Compressed {
            published,
            original_bytes,
            compressed_bytes,
            images,
        } = outcome
        else {
            panic!("expected Compressed outcome, got {outcome:?}");
        };

        assert_eq!(original_bytes, original.len() as u64);
        assert!(compressed_bytes < original_bytes);
        assert_eq!(images.total_images, 2);
        assert_eq!(images.recompressed_images, 2);
        assert_eq!(images.unchanged_images, 0);
        // Source stayed byte-identical.
        assert_eq!(std::fs::read(&source).unwrap(), original);

        // Reopen with PDFium and verify searchable invisible OCR text + page sizes.
        let out_bytes = std::fs::read(&published.path).unwrap();
        let pdf = PdfDocument::open(out_bytes.clone(), None).unwrap();
        assert_eq!(pdf.sizes().len(), 2);
        assert!(pdf
            .page_text(0)
            .unwrap()
            .contains("Hidden OCR layer page 1"));
        assert!(pdf
            .page_text(1)
            .unwrap()
            .contains("Hidden OCR layer page 2"));

        // Verify images were downsampled from 600x800 (200 dpi) to 450x600 (150 dpi) DCTDecode.
        let reopened = Document::load_mem(&out_bytes).unwrap();
        let mut found_images = 0;
        for obj in reopened.objects.values() {
            if let Object::Stream(stream) = obj {
                if matches!(stream.dict.get(b"Subtype"), Ok(Object::Name(n)) if n == b"Image") {
                    found_images += 1;
                    assert_eq!(
                        stream.dict.get(b"Filter").unwrap(),
                        &Object::Name(b"DCTDecode".to_vec())
                    );
                    assert_eq!(stream.dict.get(b"Width").unwrap().as_i64().unwrap(), 450);
                    assert_eq!(stream.dict.get(b"Height").unwrap().as_i64().unwrap(), 600);
                }
            }
        }
        assert_eq!(found_images, 2);
    }

    #[test]
    fn scan_compresses_dct_jpeg_and_grayscale_and_leaves_smask_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Mixed.pdf");

        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        // 1. High-quality JPEG RGB at 300 dpi (600x600 at 2x2 in = 144x144 pt).
        let rgb_pixels = make_textured_rgb_pixels(600, 600, 7);
        let mut high_q_jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut high_q_jpeg, 98)
            .encode(&rgb_pixels, 600, 600, ExtendedColorType::Rgb8)
            .unwrap();
        let jpeg_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 600,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            high_q_jpeg,
        ));

        // 2. Flate Grayscale 8-bpc at 200 dpi (400x400 at 2x2 in = 144x144 pt).
        let gray_pixels = make_textured_gray_pixels(400, 400, 9);
        let mut gray_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 400,
                "Height" => 400,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            gray_pixels,
        );
        gray_stream.compress().unwrap();
        let gray_id = doc.add_object(gray_stream);

        // 3. Unsupported image with SMask (must stay byte-identical and counted as unchanged).
        let smask_raw = vec![128u8; 64 * 64];
        let smask_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 64,
                "Height" => 64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            smask_raw.clone(),
        ));
        let masked_raw = make_textured_rgb_pixels(64, 64, 11);
        let masked_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 64,
                "Height" => 64,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "SMask" => smask_id,
            },
            masked_raw.clone(),
        ));

        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 144 0 0 144 72 500 cm /ImJpeg Do Q\nq 144 0 0 144 250 500 cm /ImGray Do Q\nq 144 0 0 144 72 300 cm /ImMask Do Q"
                .to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "ImJpeg" => jpeg_id,
                    "ImGray" => gray_id,
                    "ImMask" => masked_id,
                },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
                .expect("mixed scan compression should succeed");

        let ScanCompressOutcome::Compressed {
            published, images, ..
        } = outcome
        else {
            panic!("expected Compressed, got {outcome:?}");
        };

        // 4 total images: ImJpeg, ImGray (recompressed), ImMask + its SMask (unchanged).
        assert_eq!(images.total_images, 4);
        assert_eq!(images.recompressed_images, 2);
        assert_eq!(images.unchanged_images, 2);

        let reopened = Document::load_mem(&std::fs::read(&published.path).unwrap()).unwrap();
        let Object::Stream(reopened_masked) = reopened.objects.get(&masked_id).unwrap() else {
            panic!("masked image missing");
        };
        assert_eq!(reopened_masked.content, masked_raw);
        let Object::Stream(reopened_smask) = reopened.objects.get(&smask_id).unwrap() else {
            panic!("smask image missing");
        };
        assert_eq!(reopened_smask.content, smask_raw);
    }

    #[test]
    fn scan_reports_no_savings_on_text_only_pdf_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Plain.pdf");
        let original = crate::fixture::pdf(&[(612.0, 792.0, [1.0, 1.0, 1.0])]);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
                .expect("plain PDF should return NoSavings");
        assert!(matches!(
            outcome,
            ScanCompressOutcome::NoSavings {
                images: ScanImageReport {
                    total_images: 0,
                    recompressed_images: 0,
                    unchanged_images: 0,
                },
                ..
            }
        ));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
    }

    #[test]
    fn scan_refuses_signed_and_cancelled_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();

        // Cancelled before start.
        let source = parent.join("Scan.pdf");
        let original = build_scan_pdf_flate_rgb_with_ocr();
        std::fs::write(&source, &original).unwrap();
        let err = save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(true))
            .unwrap_err();
        assert!(matches!(err, CompressError::Cancelled));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);

        // Signed PDF refused by shared preflight.
        let signed_source = parent.join("Signed.pdf");
        let mut signed_doc = Document::load_mem(&original).unwrap();
        let sig_id = signed_doc.add_object(dictionary! {
            "Type" => "Sig",
            "ByteRange" => vec![0.into(), 1.into(), 2.into(), 3.into()],
            "Contents" => Object::string_literal("synthetic"),
        });
        let catalog_id = signed_doc
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        signed_doc
            .get_object_mut(catalog_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Perms", dictionary! { "DocMDP" => sig_id });
        let mut signed = Vec::new();
        signed_doc.save_to(&mut signed).unwrap();
        std::fs::write(&signed_source, &signed).unwrap();
        let err =
            save_scan_compressed_copy_with_cancel(&signed_source, &signed, &AtomicBool::new(false))
                .unwrap_err();
        assert!(matches!(err, CompressError::Signed));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 2);

        // Encrypted PDF refused by shared preflight.
        let enc_source = parent.join("Encrypted.pdf");
        let mut enc_doc = Document::load_mem(&original).unwrap();
        let enc_id = enc_doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 1,
            "R" => 2,
        });
        enc_doc.trailer.set("Encrypt", enc_id);
        let mut encrypted = Vec::new();
        enc_doc.save_to(&mut encrypted).unwrap();
        std::fs::write(&enc_source, &encrypted).unwrap();
        let err =
            save_scan_compressed_copy_with_cancel(&enc_source, &encrypted, &AtomicBool::new(false))
                .unwrap_err();
        assert!(matches!(err, CompressError::Encrypted));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 3);
    }

    #[test]
    fn scan_uses_largest_placement_for_shared_image_xobject() {
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 600,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 600 * 600 * 3],
        ));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            // Drawn at 72x72 pt (1 in) and 288x288 pt (4 in).
            b"q 72 0 0 72 0 0 cm /Im1 Do Q\nq 288 0 0 288 100 100 cm /Im1 Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im1" => img_id },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let scan = collect_image_placements(&doc, &AtomicBool::new(false)).unwrap();
        assert!(!scan.unmeasured.contains(&img_id));
        let size = scan.placements.get(&img_id).unwrap();
        assert!((size.width - 4.0).abs() < 1e-6);
        assert!((size.height - 4.0).abs() < 1e-6);
    }

    #[test]
    fn scan_leaves_flate_bomb_image_and_content_stream_bounded() {
        // 1. Small compressed Flate bomb inside an Image XObject claiming 4x4 RGB (48 bytes)
        //    but expanding to 4 MiB of zeros: bounded decode refuses without full expansion.
        let mut bomb_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 4,
                "Height" => 4,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 4 * 1024 * 1024],
        );
        bomb_stream.compress().unwrap();
        assert!(bomb_stream.content.len() < 16 * 1024);

        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let bomb_id = doc.add_object(bomb_stream);
        let replaced = try_recompress_image_object(
            &doc,
            bomb_id,
            DisplayedSizeInches {
                width: 1.0,
                height: 1.0,
            },
        );
        assert!(
            replaced.is_none(),
            "Flate bomb image must be left untouched"
        );

        // 2. Flate bomb in a page content stream exceeding the content limit marks
        //    every image reachable from that page's /Resources as unmeasured.
        let mut doc2 = Document::with_version("1.4");
        doc2.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc2.new_object_id();
        let img_id = doc2.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 600,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 600 * 600 * 3],
        ));
        let mut big_content = Stream::new(dictionary! {}, vec![b' '; 256 * 1024]);
        big_content.compress().unwrap();
        assert!(big_content.content.len() < 2048);
        let content_id = doc2.add_object(big_content);
        let page_id = doc2.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Im1" => img_id },
            },
            "Contents" => content_id,
        });
        doc2.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc2.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc2.trailer.set("Root", catalog_id);

        let scan =
            collect_image_placements_with_limit(&doc2, 4096, &AtomicBool::new(false)).unwrap();
        assert!(
            scan.unmeasured.contains(&img_id),
            "over-limit content stream must mark page images unmeasured"
        );
    }

    #[test]
    fn scan_leaves_image_shared_with_annotation_ap_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("SharedAp.pdf");

        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        // Image 1: used BOTH on the page (at 1x1 in -> would be downsampled) AND in an
        // annotation /AP appearance stream -> must stay byte-identical and counted unchanged.
        let shared_raw = make_textured_rgb_pixels(600, 600, 21);
        let mut shared_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 600,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            shared_raw,
        );
        shared_stream.compress().unwrap();
        let shared_compressed_bytes = shared_stream.content.clone();
        let shared_img_id = doc.add_object(shared_stream);

        // Image 2: only drawn on the page (at 3x4 in -> 200 dpi -> downsampled to 150 dpi).
        let page_only_raw = make_textured_rgb_pixels(600, 800, 22);
        let mut page_only_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 800,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            page_only_raw,
        );
        page_only_stream.compress().unwrap();
        let page_only_img_id = doc.add_object(page_only_stream);

        let ap_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImShared" => shared_img_id },
                },
            },
            b"q 400 0 0 400 0 0 cm /ImShared Do Q".to_vec(),
        ));
        let page_id = doc.new_object_id();
        let annot_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => vec![72.into(), 72.into(), 472.into(), 472.into()],
            "P" => page_id,
            "AP" => dictionary! { "N" => ap_form_id },
        });
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 72 0 0 72 72 600 cm /ImShared Do Q\nq 216 0 0 288 200 300 cm /ImPage Do Q".to_vec(),
        ));
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! {
                        "ImShared" => shared_img_id,
                        "ImPage" => page_only_img_id,
                    },
                },
                "Contents" => content_id,
                "Annots" => vec![Object::Reference(annot_id)],
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
                .expect("compression should succeed for page-only image while preserving AP image");

        let ScanCompressOutcome::Compressed {
            published, images, ..
        } = outcome
        else {
            panic!("expected Compressed, got {outcome:?}");
        };
        assert_eq!(images.total_images, 2);
        assert_eq!(images.recompressed_images, 1);
        assert_eq!(images.unchanged_images, 1);

        let reopened = Document::load_mem(&std::fs::read(&published.path).unwrap()).unwrap();
        let Object::Stream(reopened_shared) = reopened.objects.get(&shared_img_id).unwrap() else {
            panic!("shared AP image missing");
        };
        assert_eq!(reopened_shared.content, shared_compressed_bytes);
        assert_eq!(
            reopened_shared
                .dict
                .get(b"Width")
                .unwrap()
                .as_i64()
                .unwrap(),
            600
        );
        let Object::Stream(reopened_page_only) = reopened.objects.get(&page_only_img_id).unwrap()
        else {
            panic!("page-only image missing");
        };
        assert_eq!(
            reopened_page_only.dict.get(b"Filter").unwrap(),
            &Object::Name(b"DCTDecode".to_vec())
        );
    }

    #[test]
    fn scan_marks_q_overflow_deep_form_and_pattern_images_unmeasured() {
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        let q_img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 200,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 200 * 200 * 3],
        ));
        // 130 nested `q` operators exceed MAX_CTM_STACK_DEPTH (128).
        let mut q_content = "q ".repeat(130);
        q_content.push_str("72 0 0 72 0 0 cm /ImQ Do ");
        q_content.push_str(&"Q ".repeat(130));
        let q_content_id = doc.add_object(Stream::new(dictionary! {}, q_content.into_bytes()));
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "ImQ" => q_img_id },
            },
            "Contents" => q_content_id,
        });

        // Pattern referencing an image on page 2.
        let pat_img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 200,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 200 * 200 * 3],
        ));
        let pat_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "Pattern",
                "PatternType" => 1,
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImPat" => pat_img_id },
                },
            },
            b"q 200 0 0 200 0 0 cm /ImPat Do Q".to_vec(),
        ));
        // Deep Form chain (depth 9 > MAX_FORM_RECURSION_DEPTH = 8).
        let deep_img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 200,
                "Height" => 200,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            vec![0u8; 200 * 200 * 3],
        ));
        let mut cur_form = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImDeep" => deep_img_id },
                },
            },
            b"q 100 0 0 100 0 0 cm /ImDeep Do Q".to_vec(),
        ));
        for _ in 0..=MAX_FORM_RECURSION_DEPTH {
            cur_form = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "F" => cur_form },
                    },
                },
                b"/F Do".to_vec(),
            ));
        }
        let page2_content_id = doc.add_object(Stream::new(dictionary! {}, b"/F0 Do".to_vec()));
        let page2_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Pattern" => dictionary! { "P1" => pat_id },
                "XObject" => dictionary! { "F0" => cur_form },
            },
            "Contents" => page2_content_id,
        });

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
                "Count" => 2,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let scan = collect_image_placements(&doc, &AtomicBool::new(false)).unwrap();
        assert!(
            scan.unmeasured.contains(&q_img_id),
            "q overflow image must be unmeasured"
        );
        assert!(
            scan.unmeasured.contains(&pat_img_id),
            "pattern image must be unmeasured"
        );
        assert!(
            scan.unmeasured.contains(&deep_img_id),
            "deep form image must be unmeasured"
        );
    }

    #[test]
    fn scan_fanout_form_tree_finishes_fast_and_marks_images_unmeasured() {
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        let raw = make_textured_rgb_pixels(600, 800, 31);
        let mut img_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 800,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            raw,
        );
        img_stream.compress().unwrap();
        let leaf_img_id = doc.add_object(img_stream);

        // 8-level Form tree (within MAX_FORM_RECURSION_DEPTH = 8) where each level
        // draws its child k = 10 times -> 10^8 theoretical leaf invocations.
        let mut leaf_form = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 216.into(), 288.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImLeaf" => leaf_img_id },
                },
            },
            b"q 216 0 0 288 0 0 cm /ImLeaf Do Q".to_vec(),
        );
        leaf_form.compress().unwrap();
        let mut cur_form = doc.add_object(leaf_form);

        let fanout_ops = "/F Do\n".repeat(10).into_bytes();
        for _ in 1..MAX_FORM_RECURSION_DEPTH {
            let mut form_stream = Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 216.into(), 288.into()],
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "F" => cur_form },
                    },
                },
                fanout_ops.clone(),
            );
            form_stream.compress().unwrap();
            cur_form = doc.add_object(form_stream);
        }

        let mut page_content = Stream::new(dictionary! {}, fanout_ops);
        page_content.compress().unwrap();
        let content_id = doc.add_object(page_content);
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "F" => cur_form },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let started = std::time::Instant::now();
        let scan = collect_image_placements(&doc, &AtomicBool::new(false)).unwrap();
        let elapsed = started.elapsed();
        assert!(
            scan.form_decodes <= MAX_FORM_RECURSION_DEPTH,
            "each Form in the tree must be decoded at most once (got {} decodes)",
            scan.form_decodes
        );
        assert!(
            scan.operators_visited <= MAX_FORM_INVOCATIONS_PER_PAGE * 10,
            "fan-out walk visited {} operators, expected bounded by invocation cap",
            scan.operators_visited
        );
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "fan-out Form tree took {elapsed:?}, expected < 10s"
        );
        assert!(
            scan.unmeasured.contains(&leaf_img_id),
            "fan-out Form tree leaf image must be marked unmeasured"
        );

        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Fanout.pdf");
        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
                .expect("fan-out PDF should return NoSavings rather than failing");
        assert!(matches!(
            outcome,
            ScanCompressOutcome::NoSavings {
                images: ScanImageReport {
                    total_images: 1,
                    recompressed_images: 0,
                    unchanged_images: 1,
                },
                ..
            }
        ));
    }

    #[test]
    fn scan_nested_form_measures_largest_ctm_and_compresses() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("NestedForm.pdf");

        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        let raw = make_textured_rgb_pixels(600, 800, 37);
        let mut img_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 600,
                "Height" => 800,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            raw,
        );
        img_stream.compress().unwrap();
        let img_id = doc.add_object(img_stream);

        let inner_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 108.into(), 144.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImNested" => img_id },
                },
            },
            b"q 108 0 0 144 0 0 cm /ImNested Do Q".to_vec(),
        ));
        let outer_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 108.into(), 144.into()],
                "Matrix" => vec![2.into(), 0.into(), 0.into(), 2.into(), 0.into(), 0.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Inner" => inner_form_id },
                },
            },
            b"/Inner Do".to_vec(),
        ));
        // Invoked twice with different CTMs: 0.5x => 1.5x2 in, 1.0x => 3x4 in (largest wins).
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 0.5 0 0 0.5 72 500 cm /Outer Do Q\nq 1 0 0 1 200 300 cm /Outer Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "Outer" => outer_form_id },
            },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let scan = collect_image_placements(&doc, &AtomicBool::new(false)).unwrap();
        assert!(!scan.unmeasured.contains(&img_id));
        let size = scan.placements.get(&img_id).unwrap();
        assert!((size.width - 3.0).abs() < 1e-6);
        assert!((size.height - 4.0).abs() < 1e-6);

        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_scan_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
                .expect("nested form scan compression should succeed");
        let ScanCompressOutcome::Compressed {
            published, images, ..
        } = outcome
        else {
            panic!("expected Compressed, got {outcome:?}");
        };
        assert_eq!(images.total_images, 1);
        assert_eq!(images.recompressed_images, 1);
        assert_eq!(images.unchanged_images, 0);

        let reopened = Document::load_mem(&std::fs::read(&published.path).unwrap()).unwrap();
        let Object::Stream(reopened_img) = reopened.objects.get(&img_id).unwrap() else {
            panic!("nested image missing");
        };
        assert_eq!(
            reopened_img.dict.get(b"Width").unwrap().as_i64().unwrap(),
            450
        );
        assert_eq!(
            reopened_img.dict.get(b"Height").unwrap().as_i64().unwrap(),
            600
        );
    }

    #[test]
    fn scan_shares_page_content_budget_and_caches_repeated_forms() {
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        let make_img = |doc: &mut Document| {
            doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 600,
                    "Height" => 600,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                vec![0u8; 600 * 600 * 3],
            ))
        };
        let img1_id = make_img(&mut doc);
        let img2_id = make_img(&mut doc);
        let img_cached_id = make_img(&mut doc);

        let pad_2k = " ".repeat(2048);
        let form1_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 144.into(), 144.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im1" => img1_id },
                },
            },
            format!("{pad_2k}q 144 0 0 144 0 0 cm /Im1 Do Q").into_bytes(),
        ));
        let form2_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 144.into(), 144.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im2" => img2_id },
                },
            },
            format!("{pad_2k}q 144 0 0 144 0 0 cm /Im2 Do Q").into_bytes(),
        ));
        let cached_form_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImCached" => img_cached_id },
                },
            },
            format!("{pad_2k}q 1 0 0 1 0 0 cm /ImCached Do Q").into_bytes(),
        ));

        // Page 1: ~2 KiB page content + ~2 KiB Form1 fits in 5 KiB; Form2 pushes total
        // past 5 KiB, so Im1 is measured and Im2 is marked unmeasured.
        let page1_content_id = doc.add_object(Stream::new(
            dictionary! {},
            format!("{pad_2k}/F1 Do\n/F2 Do").into_bytes(),
        ));
        let page1_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "F1" => form1_id,
                    "F2" => form2_id,
                },
            },
            "Contents" => page1_content_id,
        });

        // Page 2: invokes the same ~2 KiB Form 10 times with different CTMs. Without
        // per-Form caching, 10 * 2 KiB = 20 KiB would exceed the 5 KiB budget; with
        // caching it is decoded and charged once and the largest CTM (720 pt = 10 in) wins.
        let mut page2_ops = String::new();
        for step in 1..=10 {
            let scale = step * 72;
            page2_ops.push_str(&format!("q {scale} 0 0 {scale} 0 0 cm /FC Do Q\n"));
        }
        let page2_content_id = doc.add_object(Stream::new(dictionary! {}, page2_ops.into_bytes()));
        let page2_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "XObject" => dictionary! { "FC" => cached_form_id },
            },
            "Contents" => page2_content_id,
        });

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page1_id), Object::Reference(page2_id)],
                "Count" => 2,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let scan =
            collect_image_placements_with_limit(&doc, 5 * 1024, &AtomicBool::new(false)).unwrap();
        assert!(!scan.unmeasured.contains(&img1_id));
        let size1 = scan.placements.get(&img1_id).unwrap();
        assert!((size1.width - 2.0).abs() < 1e-6);
        assert!(
            scan.unmeasured.contains(&img2_id),
            "Form exceeding shared page content budget must mark its images unmeasured"
        );
        assert!(
            !scan.unmeasured.contains(&img_cached_id),
            "cached Form invoked 10 times must stay within shared page content budget"
        );
        let size_cached = scan.placements.get(&img_cached_id).unwrap();
        assert!((size_cached.width - 10.0).abs() < 1e-6);
        assert!((size_cached.height - 10.0).abs() < 1e-6);
    }

    #[test]
    fn scan_caps_repeated_large_form_operators_per_page_and_per_document() {
        let make_img = |doc: &mut Document| {
            doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 600,
                    "Height" => 600,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                vec![0u8; 600 * 600 * 3],
            ))
        };

        // Part 1: Deterministic per-page and per-document operator cap checks.
        // One Form with 200 `cm` ops + 1 `/Im Do` (201 ops) shared across 4 pages:
        // - Page 1: 5 invocations (~1,010 ops <= 2,000 page cap) -> measured.
        // - Page 2: 20 invocations (~4,040 ops > 2,000 page cap) -> hits per-page cap.
        // - Page 3: 8 invocations (~1,616 ops <= 2,000 page cap, cumulative > 3,500 doc cap) -> hits per-doc cap.
        // - Page 4: 1 invocation -> doc cap already exhausted -> marked unmeasured without walking.
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();

        let img1_id = make_img(&mut doc);
        let img2_id = make_img(&mut doc);
        let img3_id = make_img(&mut doc);
        let img4_id = make_img(&mut doc);

        // Form without own /Resources so each page binds its own /ImX image.
        let mut big_form_ops = "1 0 0 1 0 0 cm\n".repeat(200);
        big_form_ops.push_str("/ImX Do\n");
        let mut shared_form = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 144.into(), 144.into()],
            },
            big_form_ops.into_bytes(),
        );
        shared_form.compress().unwrap();
        let shared_form_id = doc.add_object(shared_form);

        let mut kids = Vec::new();
        for (img_id, repeat) in [(img1_id, 5usize), (img2_id, 20), (img3_id, 8), (img4_id, 1)] {
            let mut page_ops = String::from("q 144 0 0 144 0 0 cm\n");
            for _ in 0..repeat {
                page_ops.push_str("/BigF Do\n");
            }
            page_ops.push_str("Q\n");
            let content_id = doc.add_object(Stream::new(dictionary! {}, page_ops.into_bytes()));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! {
                        "BigF" => shared_form_id,
                        "ImX" => img_id,
                    },
                },
                "Contents" => content_id,
            });
            kids.push(Object::Reference(page_id));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 4,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let scan = collect_image_placements_with_limits(
            &doc,
            MAX_CONTENT_STREAM_BYTES,
            MAX_FORM_INVOCATIONS_PER_PAGE,
            2_000,
            3_500,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            scan.form_decodes, 1,
            "shared Form must be decoded once across all pages"
        );
        assert!(
            scan.operators_visited <= 3_500,
            "document operator cap must bound total visited operators (got {})",
            scan.operators_visited
        );
        assert!(!scan.unmeasured.contains(&img1_id));
        assert!(scan.placements.contains_key(&img1_id));
        assert!(
            scan.unmeasured.contains(&img2_id),
            "page exceeding per-page operator cap must mark its image unmeasured"
        );
        assert!(
            scan.unmeasured.contains(&img3_id),
            "page tripping per-document operator cap must mark its image unmeasured"
        );
        assert!(
            scan.unmeasured.contains(&img4_id),
            "subsequent page after per-document cap exhaustion must mark its image unmeasured"
        );

        // Part 2: Large Form (500 `cm` ops + `/ImHeavy Do`) invoked 200 times on each of
        // 3 pages (300,600 ops if uncapped), bounded by per-page (50,000) and per-document
        // (120,000) operator caps. Runs fast in debug builds while deterministically
        // verifying single decode, bounded operator count, and unmeasured fallback.
        let mut big_doc = Document::with_version("1.4");
        big_doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let big_pages_id = big_doc.new_object_id();
        let big_img_id = make_img(&mut big_doc);
        let mut heavy_ops = "1 0 0 1 0 0 cm\n".repeat(500);
        heavy_ops.push_str("/ImHeavy Do\n");
        let mut heavy_form = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 144.into(), 144.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "ImHeavy" => big_img_id },
                },
            },
            heavy_ops.into_bytes(),
        );
        heavy_form.compress().unwrap();
        let heavy_form_id = big_doc.add_object(heavy_form);

        let mut big_kids = Vec::new();
        let page_invocations = "/HeavyF Do\n".repeat(200).into_bytes();
        for _ in 0..3 {
            let mut content = Stream::new(dictionary! {}, page_invocations.clone());
            content.compress().unwrap();
            let content_id = big_doc.add_object(content);
            let page_id = big_doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => big_pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "HeavyF" => heavy_form_id },
                },
                "Contents" => content_id,
            });
            big_kids.push(Object::Reference(page_id));
        }
        big_doc.objects.insert(
            big_pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => big_kids,
                "Count" => 3,
            }),
        );
        let big_catalog_id = big_doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => big_pages_id,
        });
        big_doc.trailer.set("Root", big_catalog_id);

        let started = std::time::Instant::now();
        let big_scan = collect_image_placements_with_limits(
            &big_doc,
            MAX_CONTENT_STREAM_BYTES,
            MAX_FORM_INVOCATIONS_PER_PAGE,
            50_000,
            120_000,
            &AtomicBool::new(false),
        )
        .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(big_scan.form_decodes, 1);
        assert!(
            big_scan.operators_visited <= 120_000,
            "visited {} operators, expected <= 120_000",
            big_scan.operators_visited
        );
        assert!(
            big_scan.unmeasured.contains(&big_img_id),
            "repeated heavy Form exceeding operator cap must mark image unmeasured"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "repeated heavy Form walk took {elapsed:?}, expected < 10s"
        );
    }
}
